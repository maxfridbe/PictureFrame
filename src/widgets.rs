// Rust guideline compliant 2026-02-21

//! Modular overlay widget system with 1.5x background-inverting clock, NWS weather below clock,
//! EXIF photo age in Through Your Lens, touch-proximity card backgrounds, timers, and internet radio.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use crate::time::Instant;

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Timelike};
use egui::{
    Align2, Color32, Frame, Margin, Pos2, Rect, RichText, Rounding, Sense, Stroke, Vec2,
};
use serde::{Deserialize, Serialize};

use crate::calendar_ui::{
    CalendarModalState, draw_calendar_fullscreen, event_closeness, parse_event_datetime,
};
use crate::config::{ClockStyle, DisplayMode, WidgetToggles};
use crate::icons;
use crate::net_services::{DayForecast, NetSnapshot};
use crate::photos::PhotoDate;
use crate::quickshare::{ConversionStatus, PendingQuickShare};
use crate::radio::RadioStatus;
use crate::techhurts::{
    CalculatorState, GoesInspector, SatelliteWidgets, draw_alarm_dial, draw_timer_dial,
    send_tv_remote_key,
};
use crate::webserver::PendingPair;

/// Symmetric left margin matching the right margin (left taskbar auto-hides during playback).
pub const LEFT_MARGIN: f32 = 36.0;

/// How often to poll `<photo_dir>/widgets.json` and local system metrics.
const FEED_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Distance in pixels from a widget card within which touch illuminates its background tint.
const WIDGET_PROXIMITY_PX: f32 = 180.0;

/// Duration a touched widget's background tint remains lit before smoothly fading back to clear.
const WIDGET_REVEAL_HOLD: Duration = Duration::from_secs(4);

/// Hold duration required on a widget before its drag outline appears and it becomes draggable.
const WIDGET_DRAG_HOLD: Duration = Duration::from_secs(3);

/// Maximum pointer drift in pixels during the 3-second hold-to-drag gesture.
const WIDGET_DRAG_HOLD_SLOP_PX: f32 = 34.0;

/// Synodic lunar month length in days (new moon to new moon).
const SYNODIC_MONTH_DAYS: f64 = 29.530_588_67;

/// Known new moon reference epoch (2000-01-06 18:14 UTC) as Unix timestamp seconds.
const KNOWN_NEW_MOON_UNIX: f64 = 947_182_440.0;

/// Seconds per day for lunar phase calculation.
const SECS_PER_DAY: f64 = 86_400.0;

/// Optional custom right-rail activity card loaded from `widgets.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityCard {
    /// Small uppercase category header.
    pub category: String,
    /// Primary display line.
    pub title: String,
    /// Secondary detail line.
    pub subtitle: String,
    /// Optional hex tint color (`#RRGGBB`).
    #[serde(default)]
    pub tint: Option<String>,
}

/// Upcoming event card shown in the bottom row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpcomingItem {
    /// Short date/time label.
    pub when: String,
    /// Event title.
    pub title: String,
    /// Short caption below title.
    pub subtitle: String,
    /// Optional glyph badge (`heart`, `music`, `film`, `calendar`, `star`).
    #[serde(default)]
    pub badge: String,
}

/// Externalizable widget feed stored at `<photo_dir>/widgets.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetFeed {
    /// Top-left home title.
    pub home_title: String,
    /// Top-center status pill text.
    pub status_pill: String,
    /// Subtle note below the upcoming events row.
    #[serde(default)]
    pub footer_note: String,
    /// Extra custom right-rail activity cards (optional).
    #[serde(default)]
    pub cards: Vec<ActivityCard>,
    /// Upcoming event cards along the bottom.
    #[serde(default)]
    pub upcoming: Vec<UpcomingItem>,
}

impl Default for WidgetFeed {
    fn default() -> Self {
        Self {
            home_title: "Picture Frame 159K".to_owned(),
            status_pill: "Home • Ready".to_owned(),
            footer_note: String::new(),
            cards: Vec::new(),
            upcoming: vec![
                UpcomingItem {
                    when: "Live Weather".to_owned(),
                    title: "NOAA / weather.gov".to_owned(),
                    subtitle: "Auto-updates every 15 min".to_owned(),
                    badge: "star".to_owned(),
                },
                UpcomingItem {
                    when: "Streaming".to_owned(),
                    title: "Internet Radio".to_owned(),
                    subtitle: "Tap Play in the Radio widget".to_owned(),
                    badge: "music".to_owned(),
                },
                UpcomingItem {
                    when: "Controls".to_owned(),
                    title: "Swipe or Hold".to_owned(),
                    subtitle: "Swipe to browse • Hold for menu".to_owned(),
                    badge: "calendar".to_owned(),
                },
            ],
        }
    }
}

/// Live local hardware telemetry shown in the built-in System widget.
#[derive(Debug, Clone, Default)]
pub struct SystemMetrics {
    /// Free / total RAM in MiB.
    pub mem_free_mb: u64,
    pub mem_total_mb: u64,
    /// SoC temperature in Celsius, if readable.
    pub cpu_temp_c: Option<f32>,
    /// CPU model name (Linux: first `model name` from /proc/cpuinfo).
    pub cpu_model: Option<String>,
}

/// Interactive countdown timer state with total duration tracking for the circular dial.
#[derive(Debug, Default)]
pub struct CountdownTimer {
    /// Target end time when running.
    end_at: Option<Instant>,
    /// Initial duration in seconds for dial progress calculation.
    total_secs: u64,
    /// Set to `true` once a running timer reaches zero until dismissed.
    finished: bool,
}

impl CountdownTimer {
    /// Adds `mins` minutes to the countdown and starts it immediately.
    pub fn add_minutes(&mut self, mins: u64) {
        let now = Instant::now();
        let add = mins * 60;
        let base = self.end_at.filter(|&e| e > now).unwrap_or(now);
        let new_end = base + Duration::from_secs(add);
        let new_rem = (new_end - now).as_secs();
        self.total_secs = self.total_secs.max(new_rem);
        self.end_at = Some(new_end);
        self.finished = false;
    }

    /// Resets and clears the timer.
    pub fn reset(&mut self) {
        self.end_at = None;
        self.total_secs = 0;
        self.finished = false;
    }

    /// Returns `(remaining_secs, total_secs)` and updates `finished` if expired.
    pub fn remaining_and_total(&mut self) -> (u64, u64) {
        let Some(end) = self.end_at else {
            return (0, self.total_secs);
        };
        let now = Instant::now();
        if now >= end {
            self.end_at = None;
            self.finished = true;
            (0, self.total_secs)
        } else {
            ((end - now).as_secs(), self.total_secs)
        }
    }

    /// Whether the timer has finished and is alerting.
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

/// Persisted alarm clock settings stored in `<photo_dir>/alarm.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedAlarm {
    hour: u8,
    minute: u8,
    enabled: bool,
    repeat_daily: bool,
}

/// Interactive daily/one-shot alarm clock widget state that works like [`CountdownTimer`].
#[derive(Debug)]
pub struct ClockAlarm {
    /// Target alarm hour (`0..=23`).
    hour: u8,
    /// Target alarm minute (`0..=59`).
    minute: u8,
    /// Whether the alarm is armed.
    enabled: bool,
    /// When `true`, alarm stays armed after firing (daily); when `false`, disarms after firing once.
    repeat_daily: bool,
    /// Set to `true` when the alarm triggers until silenced or snoozed.
    ringing: bool,
    /// Optional snooze target `(hour, minute)` set by tapping Snooze.
    snooze_until: Option<(u8, u8)>,
    /// Last `(year, month, day, hour, minute)` that fired, preventing duplicate triggers in the same minute.
    last_fired_key: Option<(i32, u32, u32, u8, u8)>,
    /// Persistence file path (`<photo_dir>/alarm.json`).
    save_path: PathBuf,
}

impl ClockAlarm {
    /// Loads persisted alarm state from `<photo_dir>/alarm.json`, defaulting to `07:00` (off, daily).
    pub fn load(photo_dir: &str) -> Self {
        let save_path = Path::new(photo_dir).join("alarm.json");
        let persisted = fs::read_to_string(&save_path)
            .ok()
            .and_then(|s| serde_json::from_str::<PersistedAlarm>(&s).ok());
        let (hour, minute, enabled, repeat_daily) = persisted
            .map(|p| (p.hour % 24, p.minute % 60, p.enabled, p.repeat_daily))
            .unwrap_or((7, 0, false, true));
        Self {
            hour,
            minute,
            enabled,
            repeat_daily,
            ringing: false,
            snooze_until: None,
            last_fired_key: None,
            save_path,
        }
    }

    /// Updates the persistence path when the photo directory changes.
    pub fn set_photo_dir(&mut self, photo_dir: &str) {
        self.save_path = Path::new(photo_dir).join("alarm.json");
    }

    fn save(&self) {
        let data = PersistedAlarm {
            hour: self.hour,
            minute: self.minute,
            enabled: self.enabled,
            repeat_daily: self.repeat_daily,
        };
        if let Ok(json) = serde_json::to_string_pretty(&data) {
            let _ = fs::write(&self.save_path, json);
        }
    }

    /// Adjusts the alarm hour by `delta` (wrapping `0..=23`) and arms the alarm.
    pub fn step_hours(&mut self, delta: i32) {
        self.hour = (self.hour as i32 + delta).rem_euclid(24) as u8;
        self.enabled = true;
        self.snooze_until = None;
        self.last_fired_key = None;
        self.save();
    }

    /// Adjusts the alarm minute by `delta` (wrapping hours as needed) and arms the alarm.
    pub fn step_minutes(&mut self, delta: i32) {
        let total = (self.hour as i32 * 60 + self.minute as i32 + delta).rem_euclid(24 * 60);
        self.hour = (total / 60) as u8;
        self.minute = (total % 60) as u8;
        self.enabled = true;
        self.snooze_until = None;
        self.last_fired_key = None;
        self.save();
    }

    /// Toggles whether the alarm is armed.
    pub fn toggle_enabled(&mut self) {
        self.enabled = !self.enabled;
        if !self.enabled {
            self.ringing = false;
            self.snooze_until = None;
        } else {
            self.last_fired_key = None;
        }
        self.save();
    }

    /// Toggles between Daily repeat and Once.
    pub fn toggle_repeat(&mut self) {
        self.repeat_daily = !self.repeat_daily;
        self.save();
    }

    /// Silences a ringing alarm and clears any pending snooze.
    pub fn dismiss(&mut self) {
        self.ringing = false;
        self.snooze_until = None;
    }

    /// Silences a ringing alarm and schedules a snooze `mins` minutes from `now`.
    pub fn snooze(&mut self, now: &DateTime<FixedOffset>, mins: i32) {
        self.ringing = false;
        let total = (now.hour() as i32 * 60 + now.minute() as i32 + mins).rem_euclid(24 * 60);
        self.snooze_until = Some(((total / 60) as u8, (total % 60) as u8));
    }

    /// Polls the current local clock and triggers the alarm when the target minute arrives.
    pub fn poll(&mut self, now: &DateTime<FixedOffset>) {
        if self.ringing {
            return;
        }
        let cur_h = now.hour() as u8;
        let cur_m = now.minute() as u8;
        let key = (now.year(), now.month(), now.day(), cur_h, cur_m);
        if self.last_fired_key == Some(key) {
            return;
        }
        if let Some((sh, sm)) = self.snooze_until {
            if cur_h == sh && cur_m == sm {
                self.snooze_until = None;
                self.ringing = true;
                self.last_fired_key = Some(key);
            }
            return;
        }
        if self.enabled && cur_h == self.hour && cur_m == self.minute {
            self.ringing = true;
            self.last_fired_key = Some(key);
            if !self.repeat_daily {
                self.enabled = false;
                self.save();
            }
        }
    }

    /// Whether the alarm is currently ringing and unacknowledged.
    pub fn is_ringing(&self) -> bool {
        self.ringing
    }

    /// Returns a 12-hour formatted alarm time string (e.g. `"7:00 AM"`).
    pub fn formatted_time(&self) -> String {
        let (h, m) = self.snooze_until.unwrap_or((self.hour, self.minute));
        let h12 = match h % 12 {
            0 => 12,
            n => n,
        };
        let ampm = if h < 12 { "AM" } else { "PM" };
        format!("{h12}:{m:02} {ampm}")
    }

    /// Returns a concise status subtitle showing countdown to next ring.
    pub fn status_label(&self, now: &DateTime<FixedOffset>) -> String {
        if self.ringing {
            return "ALARM!".to_owned();
        }
        let target = if let Some(s) = self.snooze_until {
            Some((s, true))
        } else if self.enabled {
            Some(((self.hour, self.minute), false))
        } else {
            None
        };
        let Some(((th, tm), is_snooze)) = target else {
            return "Off".to_owned();
        };
        let cur_mins = now.hour() as i32 * 60 + now.minute() as i32;
        let tgt_mins = th as i32 * 60 + tm as i32;
        let mut diff = tgt_mins - cur_mins;
        if diff <= 0 {
            diff += 24 * 60;
        }
        let hrs = diff / 60;
        let mins = diff % 60;
        let prefix = if is_snooze { "Snooze " } else { "In " };
        if hrs > 0 {
            format!("{prefix}{hrs}h {mins:02}m")
        } else {
            format!("{prefix}{mins}m")
        }
    }
}

/// Actions emitted by interactive elements on the widget overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetAction {
    None,
    OpenConfig,
    OpenMenu,
    TogglePhotoOnly,
    TogglePause,
    PrevPhoto,
    NextPhoto,
    RadioToggle,
    RadioPrev,
    RadioNext,
    RadioSelect(usize),
    RadioVolUp,
    RadioVolDown,
    WidgetMoved,
    DisableWidget(String),
    DenyPair,
    AcceptQuickShare(String),
    RejectQuickShare(String),
}

/// Renders the 1.5x larger clock into the dedicated offscreen FBO in pure white
/// so it composites with pixel-level background inversion (`GL_ONE_MINUS_DST_COLOR`).
pub fn draw_inverted_clock(
    ctx: &egui::Context,
    tz_offset_hours: i32,
    clock_24h: bool,
    net: &NetSnapshot,
) {
    let unix_secs = net.ntp.now_unix_secs();
    let offset = FixedOffset::east_opt(tz_offset_hours * 3600)
        .unwrap_or_else(|| FixedOffset::west_opt(6 * 3600).unwrap());
    let now_utc = DateTime::from_timestamp(unix_secs, 0).unwrap_or_default();
    let now_local = now_utc.with_timezone(&offset);

    let date_str = format!(
        "{} / {} {}",
        now_local.format("%A").to_string().to_uppercase(),
        now_local.format("%B").to_string().to_uppercase(),
        now_local.day()
    );
    let (time_str, ampm) = if clock_24h {
        (format!("{:02}:{:02}", now_local.hour(), now_local.minute()), "")
    } else {
        let hour12 = now_local.hour12().1;
        let ap = if now_local.hour12().0 { "pm" } else { "am" };
        (format!("{hour12}:{:02}", now_local.minute()), ap)
    };

    egui::Area::new(egui::Id::new("w_inverted_clock"))
        .fixed_pos(Pos2::new(0.0, 0.0))
        .interactable(false)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 2.0);
            ui.label(RichText::new(date_str).size(18.0).strong().color(Color32::WHITE));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(time_str)
                        .size(156.0)
                        .color(Color32::WHITE),
                );
                if !ampm.is_empty() {
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.add_space(102.0);
                        ui.label(RichText::new(ampm).size(38.0).color(Color32::WHITE));
                    });
                }
            });
        });
}

/// Renders the hero ambient clock directly in the main overlay pass for non-invert styles
/// (`ShadowWhite`, `FrostedPill`, `WarmGold`, `DarkInk`) with high legibility on any photo.
pub fn draw_styled_clock(
    ctx: &egui::Context,
    pos: Pos2,
    tz_offset_hours: i32,
    clock_24h: bool,
    clock_shadow: bool,
    style: ClockStyle,
    net: &NetSnapshot,
) {
    let unix_secs = net.ntp.now_unix_secs();
    let offset = FixedOffset::east_opt(tz_offset_hours * 3600)
        .unwrap_or_else(|| FixedOffset::west_opt(6 * 3600).unwrap());
    let now_utc = DateTime::from_timestamp(unix_secs, 0).unwrap_or_default();
    let now_local = now_utc.with_timezone(&offset);

    let date_str = format!(
        "{} / {} {}",
        now_local.format("%A").to_string().to_uppercase(),
        now_local.format("%B").to_string().to_uppercase(),
        now_local.day()
    );
    let (time_str, ampm) = if clock_24h {
        (format!("{:02}:{:02}", now_local.hour(), now_local.minute()), "")
    } else {
        let hour12 = now_local.hour12().1;
        let ap = if now_local.hour12().0 { "pm" } else { "am" };
        (format!("{hour12}:{:02}", now_local.minute()), ap)
    };

    let (fg, shadow, pill_bg) = match style {
        ClockStyle::ShadowWhite => (
            Color32::WHITE,
            Color32::from_rgba_unmultiplied(0, 0, 0, 195),
            None,
        ),
        ClockStyle::FrostedPill => (
            Color32::WHITE,
            Color32::from_rgba_unmultiplied(0, 0, 0, 95),
            // Light airy frosted glass instead of heavy dark block
            Some(Color32::from_rgba_unmultiplied(15, 22, 34, 92)),
        ),
        ClockStyle::WarmGold => (
            Color32::from_rgb(252, 211, 77),
            Color32::from_rgba_unmultiplied(12, 8, 2, 210),
            None,
        ),
        ClockStyle::DarkInk => (
            Color32::from_rgb(15, 23, 42),
            Color32::from_rgba_unmultiplied(255, 255, 255, 210),
            None,
        ),
        ClockStyle::Invert => return,
    };

    egui::Area::new(egui::Id::new("w_styled_clock"))
        .fixed_pos(pos)
        .interactable(false)
        .show(ctx, |ui| {
            let frame = if let Some(bg) = pill_bg {
                Frame::none()
                    .fill(bg)
                    .stroke(Stroke::new(
                        1.0_f32,
                        Color32::from_rgba_unmultiplied(255, 255, 255, 42),
                    ))
                    .rounding(Rounding::same(16.0))
                    .inner_margin(Margin::symmetric(16.0, 8.0))
            } else {
                Frame::none()
            };
            frame.show(ui, |ui| {
                let date_font = egui::FontId::proportional(18.0);
                let time_font = egui::FontId::proportional(156.0);
                let ampm_font = egui::FontId::proportional(38.0);

                // Measure exact text bounds so Frosted Glass hugs the clock tightly with no wasted space
                let (date_w, time_w, time_h, ap_w) = ui.fonts(|f| {
                    let dw = f
                        .layout_no_wrap(date_str.clone(), date_font.clone(), fg)
                        .size()
                        .x;
                    let tg = f.layout_no_wrap(time_str.clone(), time_font.clone(), fg);
                    let aw = if ampm.is_empty() {
                        0.0
                    } else {
                        f.layout_no_wrap(ampm.to_owned(), ampm_font.clone(), fg)
                            .size()
                            .x
                            + 10.0
                    };
                    (dw, tg.size().x, tg.size().y, aw)
                });
                let box_w = date_w.max(time_w + ap_w);
                let box_h = 22.0 + time_h * 0.88;

                let origin = ui.cursor().min;
                let (rect, _) = ui.allocate_exact_size(Vec2::new(box_w, box_h), Sense::hover());
                let painter = ui.painter();
                let p0 = rect.min.max(origin);

                if clock_shadow {
                    for &(dx, dy) in &[(0.0_f32, 3.0_f32), (2.0, 2.0), (-1.5, 1.5), (0.0, -1.0)] {
                        painter.text(
                            p0 + Vec2::new(dx, dy),
                            Align2::LEFT_TOP,
                            &date_str,
                            date_font.clone(),
                            shadow,
                        );
                        painter.text(
                            p0 + Vec2::new(dx, 14.0 + dy),
                            Align2::LEFT_TOP,
                            &time_str,
                            time_font.clone(),
                            shadow,
                        );
                    }
                }
                painter.text(p0, Align2::LEFT_TOP, &date_str, date_font, fg);
                painter.text(
                    p0 + Vec2::new(0.0, 14.0),
                    Align2::LEFT_TOP,
                    &time_str,
                    time_font,
                    fg,
                );
                if !ampm.is_empty() {
                    let ap_pos = p0 + Vec2::new(time_w + 10.0, 114.0);
                    if clock_shadow {
                        for &(dx, dy) in &[(0.0_f32, 2.0_f32), (1.5, 1.5)] {
                            painter.text(
                                ap_pos + Vec2::new(dx, dy),
                                Align2::LEFT_TOP,
                                ampm,
                                ampm_font.clone(),
                                shadow,
                            );
                        }
                    }
                    painter.text(ap_pos, Align2::LEFT_TOP, ampm, ampm_font, fg);
                }
            });
        });
}

/// Interactive fullscreen overlay state for viewing a shared Text or PDF document.
struct DocViewerState {
    open_doc: Option<crate::docs::SharedDoc>,
    text_content: String,
    text_font_size: f32,
    pdf_page: usize,
    pdf_page_count: usize,
    pdf_zoom: f32,
    pdf_pan: Vec2,
    pdf_tex: Option<egui::TextureHandle>,
    pdf_loading: bool,
    pdf_error: Option<String>,
    pdf_drag_accum_x: f32,
    #[cfg(not(target_arch = "wasm32"))]
    pdf_slot: std::sync::Arc<std::sync::Mutex<Option<Result<crate::docs::RenderedPdfPage, String>>>>,
}

impl Default for DocViewerState {
    fn default() -> Self {
        Self {
            open_doc: None,
            text_content: String::new(),
            text_font_size: 22.0,
            pdf_page: 0,
            pdf_page_count: 1,
            pdf_zoom: 1.0,
            pdf_pan: Vec2::ZERO,
            pdf_tex: None,
            pdf_loading: false,
            pdf_error: None,
            pdf_drag_accum_x: 0.0,
            #[cfg(not(target_arch = "wasm32"))]
            pdf_slot: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }
}

impl DocViewerState {
    fn is_open(&self) -> bool {
        self.open_doc.is_some()
    }

    #[allow(dead_code)]
    fn is_pdf_open(&self) -> bool {
        self.open_doc
            .as_ref()
            .is_some_and(|d| d.kind == crate::docs::DocKind::Pdf)
    }

    fn open(&mut self, doc: crate::docs::SharedDoc) {
        self.pdf_tex = None;
        self.pdf_error = None;
        self.pdf_page = 0;
        self.pdf_page_count = 1;
        self.pdf_zoom = 1.0;
        self.pdf_pan = Vec2::ZERO;
        self.pdf_drag_accum_x = 0.0;
        match doc.kind {
            crate::docs::DocKind::Text => {
                self.text_content = crate::docs::read_text_preview(&doc.path);
                self.pdf_loading = false;
            }
            crate::docs::DocKind::Pdf => {
                self.text_content.clear();
                self.request_pdf_page(&doc.path, 0);
            }
        }
        self.open_doc = Some(doc);
    }

    fn close(&mut self) {
        self.open_doc = None;
        self.pdf_tex = None;
        self.pdf_loading = false;
    }

    #[cfg(target_os = "android")]
    fn apply_pinch(&mut self, factor: f32) {
        if self.is_pdf_open() {
            self.pdf_zoom = (self.pdf_zoom * factor).clamp(1.0, 3.5);
            if self.pdf_zoom <= 1.02 {
                self.pdf_pan = Vec2::ZERO;
            }
        }
    }

    fn request_pdf_page(&mut self, path: &Path, page: usize) {
        self.pdf_loading = true;
        self.pdf_error = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Ok(mut g) = self.pdf_slot.lock() {
                *g = None;
            }
            crate::docs::render_pdf_page_async(
                path.to_path_buf(),
                page,
                1600.0,
                std::sync::Arc::clone(&self.pdf_slot),
            );
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (path, page);
            self.pdf_loading = false;
            self.pdf_error = Some("PDF rendering is available on Android / Linux".to_owned());
        }
    }

    fn poll_pdf(&mut self, ctx: &egui::Context) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(mut g) = self.pdf_slot.lock()
            && let Some(res) = g.take()
        {
            self.pdf_loading = false;
            match res {
                Ok(rendered) => {
                    self.pdf_page = rendered.page_index;
                    self.pdf_page_count = rendered.page_count.max(1);
                    let img = egui::ColorImage::from_rgba_unmultiplied(
                        [rendered.width, rendered.height],
                        &rendered.rgba,
                    );
                    self.pdf_tex = Some(ctx.load_texture(
                        "shared_pdf_page",
                        img,
                        egui::TextureOptions::LINEAR,
                    ));
                }
                Err(err) => {
                    self.pdf_error = Some(err);
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = ctx;
    }
}

/// Holds hot-reloaded widget feed, countdown timer, system metrics, and touch-proximity fades.
pub struct WidgetState {
    feed: WidgetFeed,
    metrics: SystemMetrics,
    timer: CountdownTimer,
    alarm: ClockAlarm,
    satellites: SatelliteWidgets,
    goes_inspector: GoesInspector,
    calc: CalculatorState,
    feed_path: PathBuf,
    last_mtime: Option<SystemTime>,
    last_poll: Instant,
    active_tab: usize,
    last_touch_pos: Option<Pos2>,
    last_touch_at: Option<Instant>,
    card_rects: HashMap<egui::Id, Rect>,
    card_reveal: HashMap<egui::Id, f32>,
    /// Named draggable widget bounding boxes (`key -> Rect`) for 3-second hold-to-drag.
    drag_rects: HashMap<String, Rect>,
    drag_hold_key: Option<String>,
    drag_hold_start: Option<Instant>,
    drag_hold_origin: Pos2,
    drag_active_key: Option<String>,
    drag_grab_offset: Vec2,
    drag_current_pos: Option<Pos2>,
    drag_just_finished: bool,
    /// Bottom-center trash drop zone shown while actively dragging a widget.
    trash_zone_rect: Option<Rect>,
    /// True while the dragged widget pointer is hovering over the trash zone.
    drag_over_trash: bool,
    /// Widget key dropped onto the trash zone, awaiting `WidgetAction::DisableWidget`.
    pending_disable_key: Option<String>,
    /// Whether the lower-right web portal QR code is expanded.
    qr_expanded: bool,
    /// Cached QR module matrix `(width, bits)` for the last encoded URL.
    qr_cache: Option<(String, usize, Vec<bool>)>,
    /// Auto-close deadline for the 20-second 7-day weather forecast popup.
    forecast_until: Option<Instant>,
    /// Start time used to pulse the full-screen flashing timer alarm overlay.
    alarm_flash_t0: Instant,
    /// Fullscreen Skylight-style 4x2 editable week calendar modal.
    calendar_modal: CalendarModalState,
    /// Whether the scrollable internet radio station picker modal is open.
    radio_picker_open: bool,
    /// Persisted shared Text and PDF documents pinned as collapsed icon widgets.
    shared_docs: Vec<crate::docs::SharedDoc>,
    /// Fullscreen interactive viewer overlay for an opened Text or PDF document.
    doc_viewer: DocViewerState,
}

impl WidgetState {
    /// Creates a new widget state bound to `<photo_dir>/widgets.json`.
    pub fn new(photo_dir: &str) -> Self {
        let feed_path = Path::new(photo_dir).join("widgets.json");
        let mut state = Self {
            feed: WidgetFeed::default(),
            metrics: read_system_metrics(),
            timer: CountdownTimer::default(),
            alarm: ClockAlarm::load(photo_dir),
            satellites: SatelliteWidgets::start(),
            goes_inspector: GoesInspector::default(),
            calc: CalculatorState::default(),
            feed_path,
            last_mtime: None,
            last_poll: Instant::now().checked_sub(FEED_POLL_INTERVAL).unwrap_or_else(Instant::now),
            active_tab: 0,
            last_touch_pos: None,
            last_touch_at: None,
            card_rects: HashMap::new(),
            card_reveal: HashMap::new(),
            drag_rects: HashMap::new(),
            drag_hold_key: None,
            drag_hold_start: None,
            drag_hold_origin: Pos2::ZERO,
            drag_active_key: None,
            drag_grab_offset: Vec2::ZERO,
            drag_current_pos: None,
            drag_just_finished: false,
            trash_zone_rect: None,
            drag_over_trash: false,
            pending_disable_key: None,
            qr_expanded: false,
            qr_cache: None,
            forecast_until: None,
            alarm_flash_t0: Instant::now(),
            calendar_modal: CalendarModalState::default(),
            radio_picker_open: false,
            shared_docs: crate::docs::load_shared_docs(photo_dir),
            doc_viewer: DocViewerState::default(),
        };
        state.poll_if_due();
        state
    }

    /// Returns whether the countdown timer or alarm clock is currently alarming (unacknowledged).
    pub fn is_timer_alarming(&self) -> bool {
        self.timer.is_finished() || self.alarm.is_ringing()
    }

    /// Returns whether the fullscreen GOES East satellite inspector or PDF viewer is open (for 2-finger pinch).
    #[cfg(target_os = "android")]
    pub fn is_goes_inspector_open(&self) -> bool {
        self.goes_inspector.open || self.doc_viewer.is_pdf_open()
    }

    /// Applies a 2-finger pinch zoom factor to the fullscreen GOES East inspector or PDF viewer.
    #[cfg(target_os = "android")]
    pub fn apply_goes_pinch(&mut self, factor: f32) {
        if self.doc_viewer.is_pdf_open() {
            self.doc_viewer.apply_pinch(factor);
        } else {
            self.goes_inspector.apply_pinch(factor);
        }
    }

    /// Adds a newly shared Text/PDF document as a collapsed icon widget and immediately opens its overlay.
    pub fn add_and_open_doc(&mut self, doc: crate::docs::SharedDoc) {
        if let Some(existing) = self.shared_docs.iter_mut().find(|d| d.id == doc.id) {
            *existing = doc.clone();
        } else {
            self.shared_docs.push(doc.clone());
        }
        self.doc_viewer.open(doc);
    }

    /// Permanently removes a shared document widget and deletes its file from disk.
    pub fn remove_shared_doc(&mut self, key: &str) -> bool {
        if let Some(pos) = self.shared_docs.iter().position(|d| d.id == key) {
            let removed = self.shared_docs.remove(pos);
            crate::docs::delete_doc_file(&removed.path);
            if self
                .doc_viewer
                .open_doc
                .as_ref()
                .is_some_and(|d| d.id == key)
            {
                self.doc_viewer.close();
            }
            return true;
        }
        false
    }

    /// Returns whether a fullscreen or foreground modal is open (suppresses slideshow swipe/hold).
    pub fn is_modal_open(&self, has_pending_pair: bool, has_pending_quickshare: bool) -> bool {
        self.goes_inspector.open
            || self.calendar_modal.open
            || self.radio_picker_open
            || self.doc_viewer.is_open()
            || self.forecast_until.is_some()
            || self.timer.is_finished()
            || has_pending_pair
            || has_pending_quickshare
    }

    /// Replaces the upcoming calendar events immediately without waiting for disk polling.
    pub fn set_upcoming_events(&mut self, items: Vec<UpcomingItem>) {
        self.feed.upcoming = items;
        self.last_mtime = fs::metadata(&self.feed_path)
            .ok()
            .and_then(|m| m.modified().ok());
    }

    /// TEST HOOK: opens the fullscreen calendar in the given view (used by the
    /// xdotool screenshot/swipe checks); otherwise behaves like `open_view`.
    #[allow(dead_code)] // only the native PF_OPEN_CALENDAR hook uses it
    pub fn open_calendar_view(&mut self, view: crate::calendar_dates::CalView) {
        self.calendar_modal.open_view_with(view);
    }

    /// Opens the fullscreen week calendar directly to the date/week of a newly imported `.ics` event.
    pub fn open_calendar_to_event(
        &mut self,
        when: &str,
        title: Option<String>,
        tz_offset_hours: i32,
        net: &NetSnapshot,
    ) {
        let unix_secs = net.ntp.now_unix_secs();
        let offset = FixedOffset::east_opt(tz_offset_hours * 3600)
            .unwrap_or_else(|| FixedOffset::west_opt(6 * 3600).unwrap());
        let now_local = DateTime::from_timestamp(unix_secs, 0)
            .unwrap_or_default()
            .with_timezone(&offset);
        let today = now_local.date_naive();
        let target = parse_event_datetime(when, now_local)
            .map(|(d, _)| d)
            .unwrap_or(today);
        self.calendar_modal.open_to_date(target, today, title);
    }

    /// Records pointer down for touch-proximity fade and 3-second hold-to-drag detection.
    pub fn on_touch_down(&mut self, x: f32, y: f32) {
        let pos = Pos2::new(x, y);
        self.last_touch_pos = Some(pos);
        self.last_touch_at = Some(Instant::now());
        self.drag_active_key = None;
        self.drag_hold_key = None;
        self.drag_hold_start = None;
        for (key, rect) in &self.drag_rects {
            if rect.contains(pos) {
                self.drag_hold_key = Some(key.clone());
                self.drag_hold_start = Some(Instant::now());
                self.drag_hold_origin = pos;
                self.drag_grab_offset = pos - rect.min;
                break;
            }
        }
    }

    /// Updates touch proximity and active widget drag position.
    pub fn on_touch_move(&mut self, x: f32, y: f32) {
        let pos = Pos2::new(x, y);
        self.last_touch_pos = Some(pos);
        self.last_touch_at = Some(Instant::now());
        if self.drag_active_key.is_some() {
            self.drag_current_pos = Some(pos);
        } else if let Some(start) = self.drag_hold_start {
            if pos.distance(self.drag_hold_origin) > WIDGET_DRAG_HOLD_SLOP_PX {
                self.drag_hold_key = None;
                self.drag_hold_start = None;
            } else if start.elapsed() >= WIDGET_DRAG_HOLD {
                self.drag_active_key = self.drag_hold_key.clone();
                self.drag_current_pos = Some(pos);
            }
        }
    }

    /// Finishes any active widget drag (hiding the outline) and clears hold state.
    pub fn on_touch_up(&mut self) {
        if let Some(key) = self.drag_active_key.take() {
            if self.drag_over_trash {
                self.pending_disable_key = Some(key);
            } else {
                self.drag_just_finished = true;
            }
        }
        self.drag_hold_key = None;
        self.drag_hold_start = None;
        self.drag_current_pos = None;
        self.drag_over_trash = false;
        self.trash_zone_rect = None;
    }

    /// Polls whether a 3-second widget hold has matured into active drag mode.
    pub fn poll_drag_hold(&mut self) -> bool {
        if self.drag_active_key.is_some() {
            return true;
        }
        if let (Some(key), Some(start)) = (self.drag_hold_key.clone(), self.drag_hold_start)
            && start.elapsed() >= WIDGET_DRAG_HOLD {
                self.drag_active_key = Some(key);
                self.drag_current_pos = Some(self.drag_hold_origin);
                return true;
            }
        false
    }

    /// Returns `true` while holding or dragging a widget (suppresses global quick menu & swipe).
    pub fn is_holding_or_dragging(&self) -> bool {
        self.drag_active_key.is_some() || self.drag_hold_key.is_some()
    }

    /// Updates the watched directory when the user changes `photo_dir`.
    pub fn set_photo_dir(&mut self, photo_dir: &str) {
        self.feed_path = Path::new(photo_dir).join("widgets.json");
        self.alarm.set_photo_dir(photo_dir);
        self.last_mtime = None;
        self.last_poll = Instant::now().checked_sub(FEED_POLL_INTERVAL).unwrap_or_else(Instant::now);
        self.poll_if_due();
    }

    /// Periodically reloads `widgets.json` (if modified) and refreshes system metrics.
    pub fn poll_if_due(&mut self) {
        if self.last_poll.elapsed() < FEED_POLL_INTERVAL {
            return;
        }
        self.last_poll = Instant::now();
        self.metrics = read_system_metrics();

        if let Ok(meta) = fs::metadata(&self.feed_path) {
            let mtime = meta.modified().ok();
            if mtime != self.last_mtime
                && let Ok(raw) = fs::read_to_string(&self.feed_path)
                    && let Ok(parsed) = serde_json::from_str::<WidgetFeed>(&raw) {
                        self.feed = parsed;
                        self.last_mtime = mtime;
                    }
        }
    }

    /// Updates and returns the smooth `[0.0, 1.0]` background reveal factor for a widget card.
    fn card_reveal_alpha(&mut self, id: egui::Id, dt: f32) -> f32 {
        let active = self
            .last_touch_at
            .is_some_and(|t| t.elapsed() < WIDGET_REVEAL_HOLD);
        let target = if active {
            if let (Some(pos), Some(&rect)) = (self.last_touch_pos, self.card_rects.get(&id)) {
                let dist = rect_distance(rect, pos);
                if dist <= WIDGET_PROXIMITY_PX {
                    1.0
                } else {
                    0.0
                }
            } else {
                0.0
            }
        } else {
            0.0
        };
        let entry = self.card_reveal.entry(id).or_insert(0.0);
        let speed = if target > *entry { 9.0 } else { 2.5 };
        *entry += (target - *entry) * (speed * dt).clamp(0.0, 1.0);
        if *entry < 0.005 && target == 0.0 {
            *entry = 0.0;
        }
        *entry
    }

    /// Renders enabled ambient widgets over the live slideshow.
    ///
    /// Note: The big 1.5x clock itself is rendered separately via [`draw_inverted_clock`]
    /// into an offscreen FBO so it inverts the photo pixels behind it.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        ctx: &egui::Context,
        dt: f32,
        display_mode: DisplayMode,
        toggles: &WidgetToggles,
        tz_offset_hours: i32,
        net: &NetSnapshot,
        radio: &RadioStatus,
        photo_name: &str,
        photo_date: Option<PhotoDate>,
        camera_model: Option<&str>,
        photo_count: usize,
        paused: bool,
        tv_ip: &str,
        widget_positions: &mut HashMap<String, [f32; 2]>,
        web_url: Option<&str>,
        pending_pair: Option<&PendingPair>,
        pending_quickshare: Option<&PendingQuickShare>,
        converting: Option<&ConversionStatus>,
    ) -> WidgetAction {
        self.poll_if_due();
        self.poll_drag_hold();

        let mut action = if let Some(key) = self.pending_disable_key.take() {
            WidgetAction::DisableWidget(key)
        } else if self.drag_just_finished {
            self.drag_just_finished = false;
            WidgetAction::WidgetMoved
        } else {
            WidgetAction::None
        };
        let screen = ctx.screen_rect();
        let w = screen.width();
        let h = screen.height();

        // Update dragged widget position live while user is dragging (works in Widgets and Photo+Time).
        if let (Some(key), Some(cur_pos)) = (self.drag_active_key.as_ref(), self.drag_current_pos) {
            let new_min = cur_pos - self.drag_grab_offset;
            let clamped = [
                new_min.x.clamp(8.0, (w - 140.0).max(8.0)),
                new_min.y.clamp(8.0, (h - 80.0).max(8.0)),
            ];
            widget_positions.insert(key.clone(), clamped);
        }

        // Render Quick Share conversion progress bar in any display mode.
        if let Some(conv) = converting {
            draw_converting_banner(ctx, conv);
        }

        // Render incoming Android Quick Share consent / progress modal in any display mode.
        if let Some(qs) = pending_quickshare
            && let Some(qs_action) = draw_quickshare_overlay(ctx, qs) {
                return qs_action;
            }

        // Render the 7-digit Web Portal pairing PIN overlay in any display mode.
        if let Some(pp) = pending_pair
            && draw_pairing_pin_overlay(ctx, pp) {
                return WidgetAction::DenyPair;
            }

        // Register movable clock hitbox in Photo+Time mode too (so user can 3s-hold drag the clock).
        if display_mode == DisplayMode::PhotoAndTime {
            self.drag_rects.clear();
            let clk_pos = widget_positions
                .get("clock")
                .map(|p| Pos2::new(p[0], p[1]))
                .unwrap_or(Pos2::new(LEFT_MARGIN, 32.0));
            let clk_rect = Rect::from_min_size(clk_pos, Vec2::new(580.0, 230.0));
            self.drag_rects.insert("clock".to_owned(), clk_rect);
            if self.drag_active_key.as_deref() == Some("clock") {
                let p = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Foreground,
                    egui::Id::new("clock_drag_outline"),
                ));
                p.rect_stroke(
                    clk_rect,
                    Rounding::same(16.0),
                    Stroke::new(3.0_f32, Color32::from_rgb(96, 165, 250)),
                );
                self.draw_trash_drop_zone(ctx, screen);
            }
            return action;
        }

        if display_mode != DisplayMode::Widgets {
            self.drag_rects.clear();
            return action;
        }
        self.drag_rects.clear();
        self.satellites
            .sync(ctx, toggles.goes_east, toggles.himawari8);
        self.goes_inspector.sync(ctx);

        let unix_secs = net.ntp.now_unix_secs();
        let offset = FixedOffset::east_opt(tz_offset_hours * 3600)
            .unwrap_or_else(|| FixedOffset::west_opt(6 * 3600).unwrap());
        let now_utc = DateTime::from_timestamp(unix_secs, 0).unwrap_or_default();
        let now_local = now_utc.with_timezone(&offset);
        self.alarm.poll(&now_local);

        // Subtle edge scrims only when top/bottom bars are explicitly enabled.
        let bg = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::new("widget_vignette"),
        ));
        if toggles.top_bar {
            bg.rect_filled(
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(w, 110.0)),
                0.0,
                Color32::from_rgba_unmultiplied(6, 10, 18, 90),
            );
        }
        if toggles.bottom_bar {
            bg.rect_filled(
                Rect::from_min_max(Pos2::new(0.0, h - 130.0), Pos2::new(w, h)),
                0.0,
                Color32::from_rgba_unmultiplied(6, 10, 18, 120),
            );
        }

        let location_label = net
            .weather
            .as_ref()
            .map(|wd| wd.location_name.to_uppercase())
            .unwrap_or_else(|| "WEATHER.GOV".to_owned());

        // 1. Optional Top bar
        if toggles.top_bar {
            egui::Area::new(egui::Id::new("w_top_left"))
                .fixed_pos(Pos2::new(LEFT_MARGIN, 20.0))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(icons::PHOTO)
                                .size(22.0)
                                .color(Color32::from_rgb(251, 191, 36)),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(&self.feed.home_title)
                                .size(22.0)
                                .strong()
                                .color(Color32::from_rgba_unmultiplied(248, 250, 252, 240)),
                        );
                    });
                });

            egui::Area::new(egui::Id::new("w_top_center"))
                .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 18.0))
                .show(ctx, |ui| {
                    let pill_text = if net.ntp.synced {
                        format!("{}  •  NTP {}", self.feed.status_pill, net.ntp.server)
                    } else {
                        format!("{}  •  Syncing time...", self.feed.status_pill)
                    };
                    if glass_pill(ui, &pill_text, 14.0) {
                        action = WidgetAction::OpenMenu;
                    }
                });

            egui::Area::new(egui::Id::new("w_top_right"))
                .anchor(Align2::RIGHT_TOP, Vec2::new(-28.0, 18.0))
                .show(ctx, |ui| {
                    ui.with_layout(egui::Layout::top_down(egui::Align::RIGHT), |ui| {
                        ui.label(
                            RichText::new(&location_label)
                                .size(13.0)
                                .color(Color32::from_rgba_unmultiplied(226, 232, 240, 215)),
                        );
                        ui.add_space(6.0);
                        if glass_pill(ui, "Edit widgets", 14.0) {
                            action = WidgetAction::OpenConfig;
                        }
                    });
                });
        }

        // 2. Clock drag hitbox & left column below clock (Weather + Through Your Lens)
        let clock_default_y = if toggles.top_bar { 108.0 } else { 32.0 };
        if toggles.clock {
            let clk_pos = widget_positions
                .get("clock")
                .map(|p| Pos2::new(p[0], p[1]))
                .unwrap_or(Pos2::new(LEFT_MARGIN, clock_default_y));
            let clk_rect = Rect::from_min_size(clk_pos, Vec2::new(580.0, 230.0));
            self.drag_rects.insert("clock".to_owned(), clk_rect);
            let holding_clock = self.drag_hold_key.as_deref() == Some("clock");
            if self.drag_active_key.as_deref() == Some("clock") || holding_clock {
                let p = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Foreground,
                    egui::Id::new("clock_drag_outline"),
                ));
                let col = if self.drag_active_key.as_deref() == Some("clock") {
                    Color32::from_rgb(96, 165, 250)
                } else {
                    Color32::from_rgba_unmultiplied(148, 163, 184, 150)
                };
                p.rect_stroke(clk_rect, Rounding::same(16.0), Stroke::new(3.0_f32, col));
            }
        }
        let mut left_y = clock_default_y + if toggles.clock { 222.0 } else { 0.0 };
        // 2a. NWS Weather directly below the clock (draggable after 3s hold, tap for 7-day forecast)
        if toggles.weather_widget {
            let wx_id = egui::Id::new("card_weather");
            let reveal = self.card_reveal_alpha(wx_id, dt);
            let fill = scaled_fill(12, 46, 74, 175, reveal);
            let dragging_this = self.drag_active_key.as_deref() == Some("weather");
            let wx_pos = widget_positions
                .get("weather")
                .map(|p| Pos2::new(p[0], p[1]))
                .unwrap_or(Pos2::new(LEFT_MARGIN, left_y));
            let mut open_7day = false;
            let resp = egui::Area::new(egui::Id::new("w_weather_left"))
                .fixed_pos(wx_pos)
                .show(ctx, |ui| {
                    let frame_resp = glass_card_outlined(fill, dragging_this).show(ui, |ui| {
                        ui.set_min_width(if w < 1500.0 { 240.0 } else { 300.0 });
                        ui.label(
                            RichText::new(format!("WEATHER.GOV • {location_label}"))
                                .size(12.0)
                                .strong()
                                .color(Color32::from_rgba_unmultiplied(186, 230, 253, 245)),
                        );
                        ui.add_space(4.0);
                        if let Some(wd) = net.weather.as_ref() {
                            ui.horizontal(|ui| {
                                draw_weather_icon(ui, &wd.short_forecast);
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(format!("{}°{}", wd.temp, wd.unit))
                                        .size(34.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.add_space(10.0);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&wd.short_forecast)
                                            .size(16.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    let hum = wd
                                        .humidity
                                        .map(|h| format!(" • {h}% RH"))
                                        .unwrap_or_default();
                                    ui.label(
                                        RichText::new(format!("Wind {}{hum}", wd.wind))
                                            .size(13.0)
                                            .color(Color32::from_rgba_unmultiplied(
                                                226, 232, 240, 235,
                                            )),
                                    );
                                });
                            });
                            if !wd.next_period.is_empty() {
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new(&wd.next_period)
                                        .size(13.0)
                                        .color(Color32::from_rgba_unmultiplied(203, 213, 225, 225)),
                                );
                            }
                        } else {
                            let msg = net
                                .weather_error
                                .as_deref()
                                .unwrap_or("Fetching api.weather.gov...");
                            ui.label(
                                RichText::new(msg)
                                    .size(14.0)
                                    .color(Color32::from_rgba_unmultiplied(226, 232, 240, 225)),
                            );
                        }
                    });
                    if ui
                        .interact(frame_resp.response.rect, egui::Id::new("wx_tap"), Sense::click())
                        .clicked()
                    {
                        open_7day = true;
                    }
                });
            if open_7day && !dragging_this {
                self.forecast_until = Some(Instant::now() + Duration::from_secs(20));
            }
            self.card_rects.insert(wx_id, resp.response.rect);
            self.drag_rects.insert("weather".to_owned(), resp.response.rect);
            left_y += resp.response.rect.height() + 12.0;
        }

        // 2b. Through Your Lens (EXIF capture age + camera metadata, draggable after 3s hold)
        if toggles.photo_card {
            let lens_id = egui::Id::new("card_lens");
            let reveal = self.card_reveal_alpha(lens_id, dt);
            let fill = scaled_fill(15, 23, 42, 165, reveal);
            let dragging_this = self.drag_active_key.as_deref() == Some("lens");
            let lens_pos = widget_positions
                .get("lens")
                .map(|p| Pos2::new(p[0], p[1]))
                .unwrap_or(Pos2::new(LEFT_MARGIN, left_y));
            let count_word = if photo_count == 1 { "photo" } else { "photos" };
            let taken_line = match photo_date {
                Some(d) => format_relative_photo_date(d, now_local.date_naive()),
                None => format!("{photo_name}  •  {photo_count} {count_word}"),
            };
            let detail_line = match camera_model {
                Some(model) => format!("{model}  •  {photo_name}"),
                // No date and no camera model: the title line already shows
                // "name • N photos" — never repeat it verbatim below.
                None if photo_date.is_none() => String::new(),
                None => format!("{photo_name}  •  {photo_count} {count_word}"),
            };

            let resp = egui::Area::new(egui::Id::new("w_photo_card"))
                .fixed_pos(lens_pos)
                .show(ctx, |ui| {
                    glass_card_outlined(fill, dragging_this).show(ui, |ui| {
                        ui.set_min_width(if w < 1500.0 { 210.0 } else { 280.0 });
                        ui.label(
                            RichText::new("THROUGH YOUR LENS")
                                .size(12.0)
                                .strong()
                                .color(Color32::from_rgba_unmultiplied(203, 213, 225, 230)),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(taken_line)
                                .size(20.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        if !detail_line.is_empty() {
                            ui.label(
                                RichText::new(detail_line)
                                    .size(13.0)
                                    .color(Color32::from_rgba_unmultiplied(226, 232, 240, 220)),
                            );
                        }
                    });
                });
            self.card_rects.insert(lens_id, resp.response.rect);
            self.drag_rects.insert("lens".to_owned(), resp.response.rect);
        }

        // 3. Right-side Individual Draggable Widgets (stack neatly by default, each draggable after 3s hold)
        let rail_w = if w < 1500.0 { 285.0 } else { 320.0 };
        if toggles.right_rail {
            let rail_x = (w - rail_w - 24.0).max(8.0);
            let mut rail_y = if toggles.top_bar { 102.0 } else { 36.0 };

            // 3a. Live Internet Radio Widget (stays lit while playing, with Vol- / Vol+)
            if toggles.radio_widget {
                let id = egui::Id::new("card_radio");
                let touch_reveal = self.card_reveal_alpha(id, dt);
                let reveal = if radio.playing { 1.0 } else { touch_reveal };
                let fill = scaled_fill(52, 24, 78, 175, reveal);
                let dragging = self.drag_active_key.as_deref() == Some("radio");
                let pos = widget_positions
                    .get("radio")
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(Pos2::new(rail_x, rail_y));
                let resp = egui::Area::new(egui::Id::new("w_radio"))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        glass_card_outlined(fill, dragging).show(ui, |ui| {
                            ui.set_width(rail_w - 28.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{}  INTERNET RADIO • {}",
                                        icons::RADIO,
                                        radio.state_text.to_uppercase()
                                    ))
                                    .size(11.0)
                                    .strong()
                                    .color(Color32::from_rgba_unmultiplied(216, 180, 254, 240)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!("{}%", radio.volume_pct))
                                                .size(11.0)
                                                .color(Color32::from_rgba_unmultiplied(
                                                    216, 180, 254, 220,
                                                )),
                                        );
                                    },
                                );
                            });
                            ui.add_space(2.0);
                            let name_resp = ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{}  ▾", radio.station_name))
                                        .size(19.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .sense(Sense::click()),
                            );
                            if name_resp.clicked() && !dragging {
                                self.radio_picker_open = true;
                            }
                            ui.label(
                                RichText::new(&radio.station_desc)
                                    .size(12.0)
                                    .color(Color32::from_rgba_unmultiplied(226, 232, 240, 225)),
                            );
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if mini_btn(ui, icons::PREV, reveal) {
                                    action = WidgetAction::RadioPrev;
                                }
                                let play_lbl = if radio.playing {
                                    format!("{} Stop", icons::STOP)
                                } else {
                                    format!("{} Play", icons::PLAY)
                                };
                                if mini_btn(ui, &play_lbl, reveal) {
                                    action = WidgetAction::RadioToggle;
                                }
                                if mini_btn(ui, icons::NEXT, reveal) {
                                    action = WidgetAction::RadioNext;
                                }
                                ui.add_space(4.0);
                                if mini_btn(ui, "Vol-", reveal) {
                                    action = WidgetAction::RadioVolDown;
                                }
                                if mini_btn(ui, "Vol+", reveal) {
                                    action = WidgetAction::RadioVolUp;
                                }
                            });
                        });
                    });
                self.card_rects.insert(id, resp.response.rect);
                self.drag_rects.insert("radio".to_owned(), resp.response.rect);
                if !widget_positions.contains_key("radio") {
                    rail_y += resp.response.rect.height() + 8.0;
                }
            }

            // 3b. TechHurts Circular Countdown Dial Timer Widget (stays lit while active)
            if toggles.timer_widget {
                let id = egui::Id::new("card_timer");
                let touch_reveal = self.card_reveal_alpha(id, dt);
                let (rem, total) = self.timer.remaining_and_total();
                let finished = self.timer.is_finished();
                let reveal = if rem > 0 || finished { 1.0 } else { touch_reveal };
                let fill = if finished {
                    Color32::from_rgba_unmultiplied(154, 52, 18, 210)
                } else {
                    scaled_fill(68, 44, 18, 175, reveal)
                };
                let dragging = self.drag_active_key.as_deref() == Some("timer");
                let pos = widget_positions
                    .get("timer")
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(Pos2::new(rail_x, rail_y));
                let resp = egui::Area::new(egui::Id::new("w_timer"))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        glass_card_outlined(fill, dragging).show(ui, |ui| {
                            ui.set_width(rail_w - 28.0);
                            ui.horizontal(|ui| {
                                draw_timer_dial(ui, rem, total, finished);
                                ui.add_space(6.0);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(format!("{}  TIMER", icons::TIMER))
                                            .size(11.0)
                                            .strong()
                                            .color(Color32::from_rgba_unmultiplied(
                                                253, 230, 138, 240,
                                            )),
                                    );
                                    let status_lbl = if finished {
                                        "TIME'S UP!"
                                    } else if rem > 0 {
                                        "Counting down"
                                    } else {
                                        "Ready"
                                    };
                                    ui.label(
                                        RichText::new(status_lbl)
                                            .size(15.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        if mini_btn(ui, "+1m", reveal) {
                                            self.timer.add_minutes(1);
                                        }
                                        if mini_btn(ui, "+5m", reveal) {
                                            self.timer.add_minutes(5);
                                        }
                                        if mini_btn(ui, "+10m", reveal) {
                                            self.timer.add_minutes(10);
                                        }
                                        if mini_btn(ui, "Rst", reveal) {
                                            self.timer.reset();
                                        }
                                    });
                                });
                            });
                        });
                    });
                self.card_rects.insert(id, resp.response.rect);
                self.drag_rects.insert("timer".to_owned(), resp.response.rect);
                if !widget_positions.contains_key("timer") {
                    rail_y += resp.response.rect.height() + 8.0;
                }
            }

            // 3b1. Daily / One-Shot Alarm Clock Widget (stays lit while armed or ringing)
            if toggles.alarm_widget {
                let id = egui::Id::new("card_alarm");
                let touch_reveal = self.card_reveal_alpha(id, dt);
                let armed = self.alarm.enabled || self.alarm.snooze_until.is_some();
                let ringing = self.alarm.is_ringing();
                let reveal = if armed || ringing { 1.0 } else { touch_reveal };
                let fill = if ringing {
                    Color32::from_rgba_unmultiplied(154, 52, 18, 210)
                } else {
                    scaled_fill(18, 42, 68, 175, reveal)
                };
                let dragging = self.drag_active_key.as_deref() == Some("alarm");
                let pos = widget_positions
                    .get("alarm")
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(Pos2::new(rail_x, rail_y));
                let (disp_h, disp_m) = self
                    .alarm
                    .snooze_until
                    .unwrap_or((self.alarm.hour, self.alarm.minute));
                let status_lbl = self.alarm.status_label(&now_local);
                let repeat_lbl = if self.alarm.repeat_daily {
                    "Daily"
                } else {
                    "Once"
                };
                let on_lbl = if armed { "ON" } else { "OFF" };
                let resp = egui::Area::new(egui::Id::new("w_alarm"))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        glass_card_outlined(fill, dragging).show(ui, |ui| {
                            ui.set_width(rail_w - 28.0);
                            ui.horizontal(|ui| {
                                draw_alarm_dial(ui, disp_h, disp_m, armed, ringing);
                                ui.add_space(6.0);
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("{}  ALARM", icons::TIMER))
                                                .size(11.0)
                                                .strong()
                                                .color(Color32::from_rgba_unmultiplied(
                                                    125, 211, 252, 240,
                                                )),
                                        );
                                        if mini_btn(ui, on_lbl, reveal) {
                                            self.alarm.toggle_enabled();
                                        }
                                        if mini_btn(ui, repeat_lbl, reveal) {
                                            self.alarm.toggle_repeat();
                                        }
                                    });
                                    ui.label(
                                        RichText::new(&status_lbl)
                                            .size(15.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        if mini_btn(ui, "H-", reveal) {
                                            self.alarm.step_hours(-1);
                                        }
                                        if mini_btn(ui, "H+", reveal) {
                                            self.alarm.step_hours(1);
                                        }
                                        if mini_btn(ui, "-5m", reveal) {
                                            self.alarm.step_minutes(-5);
                                        }
                                        if mini_btn(ui, "+5m", reveal) {
                                            self.alarm.step_minutes(5);
                                        }
                                        if mini_btn(ui, "+1m", reveal) {
                                            self.alarm.step_minutes(1);
                                        }
                                    });
                                });
                            });
                        });
                    });
                self.card_rects.insert(id, resp.response.rect);
                self.drag_rects
                    .insert("alarm".to_owned(), resp.response.rect);
                if !widget_positions.contains_key("alarm") {
                    rail_y += resp.response.rect.height() + 8.0;
                }
            }

            // 3b2. TechHurts GOES-19 East Live Satellite Widget (right-aligned, tap for fullscreen hi-res)
            if toggles.goes_east {
                let id = egui::Id::new("card_goes_east");
                let reveal = self.card_reveal_alpha(id, dt);
                let fill = scaled_fill(12, 26, 48, 175, reveal);
                let dragging = self.drag_active_key.as_deref() == Some("goes_east");
                let pos = widget_positions
                    .get("goes_east")
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(Pos2::new(rail_x, rail_y));
                let mut open_goes_hires = false;
                let resp = egui::Area::new(egui::Id::new("w_goes_east"))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        let frame_resp = glass_card_outlined(fill, dragging).show(ui, |ui| {
                            let dim = if w < 1500.0 { 164.0 } else { 204.0 };
                            ui.set_width(dim + 12.0);
                            ui.with_layout(egui::Layout::top_down(egui::Align::RIGHT), |ui| {
                                ui.label(
                                    RichText::new("GOES EAST • LIVE SATELLITE")
                                        .size(11.0)
                                        .strong()
                                        .color(Color32::from_rgba_unmultiplied(125, 211, 252, 240)),
                                );
                                ui.add_space(4.0);
                                if let Some(tex) = self.satellites.goes_tex.as_ref() {
                                    ui.add(
                                        egui::Image::new((tex.id(), Vec2::splat(dim)))
                                            .rounding(Rounding::same(16.0)),
                                    );
                                    ui.label(
                                        RichText::new(&self.satellites.goes_label)
                                            .size(11.0)
                                            .color(Color32::from_rgba_unmultiplied(
                                                203, 213, 225, 220,
                                            )),
                                    );
                                } else {
                                    let msg = self
                                        .satellites
                                        .goes_error
                                        .as_deref()
                                        .unwrap_or("Fetching GOES-19 GEOCOLOR...");
                                    ui.label(
                                        RichText::new(msg)
                                            .size(12.0)
                                            .color(Color32::from_rgba_unmultiplied(
                                                203, 213, 225, 210,
                                            )),
                                    );
                                }
                            });
                        });
                        if ui
                            .interact(
                                frame_resp.response.rect,
                                egui::Id::new("goes_east_tap"),
                                Sense::click(),
                            )
                            .clicked()
                        {
                            open_goes_hires = true;
                        }
                    });
                if open_goes_hires && !dragging {
                    self.goes_inspector.open_and_fetch();
                }
                self.card_rects.insert(id, resp.response.rect);
                self.drag_rects.insert("goes_east".to_owned(), resp.response.rect);
                if !widget_positions.contains_key("goes_east") {
                    rail_y += resp.response.rect.height() + 8.0;
                }
            }

            // 3b3. TechHurts Himawari-8/9 Live Satellite Widget (right-aligned)
            if toggles.himawari8 {
                let id = egui::Id::new("card_himawari8");
                let reveal = self.card_reveal_alpha(id, dt);
                let fill = scaled_fill(12, 26, 48, 175, reveal);
                let dragging = self.drag_active_key.as_deref() == Some("himawari8");
                let pos = widget_positions
                    .get("himawari8")
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(Pos2::new(rail_x, rail_y));
                let resp = egui::Area::new(egui::Id::new("w_himawari8"))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        glass_card_outlined(fill, dragging).show(ui, |ui| {
                            let dim = if w < 1500.0 { 164.0 } else { 204.0 };
                            ui.set_width(dim + 12.0);
                            ui.with_layout(egui::Layout::top_down(egui::Align::RIGHT), |ui| {
                                ui.label(
                                    RichText::new("HIMAWARI-8 • LIVE SATELLITE")
                                        .size(11.0)
                                        .strong()
                                        .color(Color32::from_rgba_unmultiplied(125, 211, 252, 240)),
                                );
                                ui.add_space(4.0);
                                if let Some(tex) = self.satellites.himawari_tex.as_ref() {
                                    ui.add(
                                        egui::Image::new((tex.id(), Vec2::splat(dim)))
                                            .rounding(Rounding::same(16.0)),
                                    );
                                    ui.label(
                                        RichText::new(&self.satellites.himawari_label)
                                            .size(11.0)
                                            .color(Color32::from_rgba_unmultiplied(
                                                203, 213, 225, 220,
                                            )),
                                    );
                                } else {
                                    let msg = self
                                        .satellites
                                        .himawari_error
                                        .as_deref()
                                        .unwrap_or("Fetching Himawari-8 GEOCOLOR...");
                                    ui.label(
                                        RichText::new(msg)
                                            .size(12.0)
                                            .color(Color32::from_rgba_unmultiplied(
                                                203, 213, 225, 210,
                                            )),
                                    );
                                }
                            });
                        });
                    });
                self.card_rects.insert(id, resp.response.rect);
                self.drag_rects.insert("himawari8".to_owned(), resp.response.rect);
                if !widget_positions.contains_key("himawari8") {
                    rail_y += resp.response.rect.height() + 8.0;
                }
            }

            // 3b4. TechHurts Calculator Widget (stays lit while active)
            if toggles.calculator {
                let id = egui::Id::new("card_calc");
                let touch_reveal = self.card_reveal_alpha(id, dt);
                let reveal = if self.calc.active { 1.0 } else { touch_reveal };
                let fill = scaled_fill(22, 30, 44, 185, reveal);
                let dragging = self.drag_active_key.as_deref() == Some("calculator");
                let pos = widget_positions
                    .get("calculator")
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(Pos2::new(rail_x, rail_y));
                let resp = egui::Area::new(egui::Id::new("w_calc"))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        glass_card_outlined(fill, dragging).show(ui, |ui| {
                            ui.set_width(rail_w - 28.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("CALCULATOR")
                                        .size(11.0)
                                        .strong()
                                        .color(Color32::from_rgba_unmultiplied(148, 163, 184, 230)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(self.calc.text())
                                                .size(22.0)
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                    },
                                );
                            });
                            ui.add_space(4.0);
                            for row in [
                                ["7", "8", "9", "/"],
                                ["4", "5", "6", "*"],
                                ["1", "2", "3", "-"],
                                ["C", "0", "=", "+"],
                            ] {
                                ui.horizontal(|ui| {
                                    for k in row {
                                        if mini_btn(ui, k, reveal) {
                                            self.calc.press(k);
                                        }
                                    }
                                });
                            }
                        });
                    });
                self.card_rects.insert(id, resp.response.rect);
                self.drag_rects.insert("calculator".to_owned(), resp.response.rect);
                if !widget_positions.contains_key("calculator") {
                    rail_y += resp.response.rect.height() + 8.0;
                }
            }

            // 3b5. TechHurts Wi-Fi TV Remote Widget (Roku/Hisense ECP)
            if toggles.tv_remote {
                let id = egui::Id::new("card_tv_remote");
                let reveal = self.card_reveal_alpha(id, dt);
                let fill = scaled_fill(24, 34, 48, 185, reveal);
                let dragging = self.drag_active_key.as_deref() == Some("tv_remote");
                let pos = widget_positions
                    .get("tv_remote")
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(Pos2::new(rail_x, rail_y));
                let resp = egui::Area::new(egui::Id::new("w_tv_remote"))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        glass_card_outlined(fill, dragging).show(ui, |ui| {
                            ui.set_width(rail_w - 28.0);
                            ui.label(
                                RichText::new(format!("TV REMOTE • {tv_ip}"))
                                    .size(11.0)
                                    .strong()
                                    .color(Color32::from_rgba_unmultiplied(148, 163, 184, 230)),
                            );
                            ui.add_space(4.0);
                            for row in [
                                [("Pwr", "Power"), ("Mute", "VolumeMute"), ("Vol-", "VolumeDown"), ("Vol+", "VolumeUp")],
                                [("Home", "Home"), ("Up", "Up"), ("Back", "Back"), ("Play", "Play")],
                                [("Left", "Left"), ("OK", "Select"), ("Right", "Right"), ("Down", "Down")],
                            ] {
                                ui.horizontal(|ui| {
                                    for (lbl, key) in row {
                                        if mini_btn(ui, lbl, reveal) {
                                            send_tv_remote_key(tv_ip, key);
                                        }
                                    }
                                });
                            }
                        });
                    });
                self.card_rects.insert(id, resp.response.rect);
                self.drag_rects.insert("tv_remote".to_owned(), resp.response.rect);
                if !widget_positions.contains_key("tv_remote") {
                    rail_y += resp.response.rect.height() + 8.0;
                }
            }

            // 3d. Live System card (hidden on web: no local hardware telemetry
            // in the browser; Android shows RK3326 + RAM; Linux shows the host
            // CPU model + RAM + temperature).
            if toggles.system_widget && !cfg!(target_arch = "wasm32") {
                let id = egui::Id::new("card_system");
                let reveal = self.card_reveal_alpha(id, dt);
                let fill = scaled_fill(15, 28, 44, 170, reveal);
                let dragging = self.drag_active_key.as_deref() == Some("system");
                let pos = widget_positions
                    .get("system")
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(Pos2::new(rail_x, rail_y));
                let temp_str = self
                    .metrics
                    .cpu_temp_c
                    .map(|t| format!("{t:.0}°C"))
                    .unwrap_or_else(|| "—".to_owned());
                let cpu_name = if cfg!(target_os = "android") {
                    match self.metrics.cpu_model.as_deref() {
                        Some(m) if m.eq_ignore_ascii_case("sun8i") => "A33".to_owned(),
                        Some(m) if !m.is_empty() && !m.contains("Generic") => shorten_cpu_name(m),
                        _ => "RK3326".to_owned(),
                    }
                } else {
                    shorten_cpu_name(
                        self.metrics
                            .cpu_model
                            .as_deref()
                            .unwrap_or("Linux"),
                    )
                };
                let resp = egui::Area::new(egui::Id::new("w_system"))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        glass_card_outlined(fill, dragging).show(ui, |ui| {
                            ui.set_width(rail_w - 28.0);
                            ui.horizontal(|ui| {
                                let name_font = egui::FontId::proportional(15.0);
                                let ram_font = egui::FontId::proportional(12.0);
                                let ram_text = format!(
                                    "RAM {}M free / {}M",
                                    self.metrics.mem_free_mb, self.metrics.mem_total_mb
                                );
                                let temp_text = format!("{}  {temp_str}", icons::CHIP);
                                // Measure the right-hand texts so the CPU name can
                                // never overlap them.
                                let ram_w = ui
                                    .fonts(|f| {
                                        f.layout_no_wrap(ram_text.clone(), ram_font, Color32::WHITE)
                                            .size()
                                            .x
                                    })
                                    .min(150.0);
                                let temp_w = ui
                                    .fonts(|f| {
                                        f.layout_no_wrap(temp_text.clone(), name_font.clone(), Color32::WHITE)
                                            .size()
                                            .x
                                    })
                                    .min(60.0);
                                let avail = (rail_w - 28.0) - 28.0 - ram_w - temp_w;
                                let name = truncate_to_width(ui, &cpu_name, name_font, avail.max(40.0));
                                ui.label(
                                    RichText::new(format!("{name}  {temp_str}"))
                                        .size(15.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(ram_text)
                                                .size(12.0)
                                                .color(Color32::from_rgba_unmultiplied(
                                                    226, 232, 240, 225,
                                                )),
                                        );
                                    },
                                );
                            });
                        });
                    });
                self.card_rects.insert(id, resp.response.rect);
                self.drag_rects.insert("system".to_owned(), resp.response.rect);
                if !widget_positions.contains_key("system") {
                    rail_y += resp.response.rect.height() + 8.0;
                }
            }

            // 3e. Moon Phase card
            if toggles.moon_widget {
                let id = egui::Id::new("card_moon");
                let reveal = self.card_reveal_alpha(id, dt);
                let fill = scaled_fill(15, 23, 42, 170, reveal);
                let dragging = self.drag_active_key.as_deref() == Some("moon");
                let pos = widget_positions
                    .get("moon")
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(Pos2::new(rail_x, rail_y));
                let (phase_name, illum_pct, phase_frac) = lunar_phase_info(unix_secs as f64);
                let resp = egui::Area::new(egui::Id::new("w_moon"))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        glass_card_outlined(fill, dragging).show(ui, |ui| {
                            ui.set_width((rail_w - 28.0).min(235.0));
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(format!("{}  MOON PHASE", icons::MOON))
                                            .size(11.0)
                                            .strong()
                                            .color(Color32::from_rgba_unmultiplied(
                                                186, 200, 220, 235,
                                            )),
                                    );
                                    ui.label(
                                        RichText::new(phase_name)
                                            .size(17.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    ui.label(
                                        RichText::new(format!("{illum_pct:.0}% illuminated"))
                                            .size(12.0)
                                            .color(Color32::from_rgba_unmultiplied(
                                                226, 232, 240, 225,
                                            )),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        draw_moon_disc(ui, phase_frac);
                                    },
                                );
                            });
                        });
                    });
                self.card_rects.insert(id, resp.response.rect);
                self.drag_rects.insert("moon".to_owned(), resp.response.rect);
                let _ = rail_y;
            }
        }

        // 4. Bottom Upcoming Calendar Events Row (draggable after 3s hold, big & bold)
        if toggles.upcoming && !self.feed.upcoming.is_empty() {
            // NOTE: on small web canvases the whole UI is scaled via egui
            // pixels_per_point (see pointer.rs web_ui_scale), so no
            // per-widget row shifting is needed here.
            let row_y = if toggles.bottom_bar { h - 285.0 } else { h - 196.0 };
            let card_w = ((w - LEFT_MARGIN - rail_w - 72.0) / 3.0).clamp(185.0, 340.0);
            let dragging_up = self.drag_active_key.as_deref() == Some("upcoming");
            let up_pos = widget_positions
                .get("upcoming")
                .map(|p| Pos2::new(p[0], p[1]))
                .unwrap_or(Pos2::new(LEFT_MARGIN, row_y));
            let up_resp = egui::Area::new(egui::Id::new("w_upcoming"))
                .fixed_pos(up_pos)
                .show(ctx, |ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("UPCOMING • CALENDAR EVENTS")
                                .size(13.0)
                                .strong()
                                .color(Color32::from_rgba_unmultiplied(226, 232, 240, 235)),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            let count = self.feed.upcoming.len().min(3);
                            let mut open_cal = false;
                            for idx in 0..count {
                                let id = egui::Id::new(("card_upcoming", idx));
                                let reveal = self.card_reveal_alpha(id, dt);
                                let item = &self.feed.upcoming[idx];
                                let (closeness, urgency_badge) =
                                    event_closeness(&item.when, now_local);
                                // Proximity solidification: ramps smoothly from transparent to solid
                                // high-contrast dark slate as the event date/time approaches now.
                                let eff_alpha = reveal.max(closeness);
                                let base_a = if closeness > 0.01 { 248.0 } else { 160.0 };
                                let a = (base_a * eff_alpha).round() as u8;
                                let fill = if closeness > 0.55 {
                                    // High-contrast deep navy/indigo fill when imminent
                                    Color32::from_rgba_unmultiplied(12, 22, 46, a)
                                } else {
                                    Color32::from_rgba_unmultiplied(15, 23, 42, a)
                                };
                                let border = if dragging_up {
                                    Stroke::new(2.5_f32, Color32::from_rgb(96, 165, 250))
                                } else if closeness > 0.35 {
                                    let ba = (235.0 * closeness).round() as u8;
                                    Stroke::new(
                                        1.5_f32 + closeness,
                                        Color32::from_rgba_unmultiplied(251, 191, 36, ba),
                                    )
                                } else {
                                    Stroke::NONE
                                };
                                let inner = Frame::none()
                                    .fill(fill)
                                    .stroke(border)
                                    .rounding(Rounding::same(14.0))
                                    .inner_margin(Margin::symmetric(14.0, 11.0))
                                    .show(ui, |ui| {
                                        ui.set_width(card_w - 28.0);
                                        ui.set_min_height(124.0);
                                        ui.vertical(|ui| {
                                            let icon = match item.badge.as_str() {
                                                "heart" => icons::HEART,
                                                "music" => icons::MUSIC,
                                                "film" => icons::FILM,
                                                "star" => icons::STAR,
                                                _ => icons::CALENDAR,
                                            };
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(icon).size(20.0).color(
                                                        if closeness > 0.5 {
                                                            Color32::from_rgb(251, 191, 36)
                                                        } else {
                                                            Color32::from_rgba_unmultiplied(
                                                                226, 232, 240, 235,
                                                            )
                                                        },
                                                    ),
                                                );
                                                if let Some(ref b) = urgency_badge {
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            Frame::none()
                                                                .fill(Color32::from_rgb(
                                                                    245, 158, 11,
                                                                ))
                                                                .rounding(Rounding::same(6.0))
                                                                .inner_margin(Margin::symmetric(
                                                                    7.0, 2.0,
                                                                ))
                                                                .show(ui, |ui| {
                                                                    ui.label(
                                                                        RichText::new(b)
                                                                            .size(11.0)
                                                                            .strong()
                                                                            .color(Color32::from_rgb(
                                                                                15, 23, 42,
                                                                            )),
                                                                    );
                                                                });
                                                        },
                                                    );
                                                }
                                            });
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new(&item.when).size(15.0).color(
                                                    if closeness > 0.5 {
                                                        Color32::from_rgb(253, 230, 138)
                                                    } else {
                                                        Color32::from_rgba_unmultiplied(
                                                            226, 232, 240, 230,
                                                        )
                                                    },
                                                ),
                                            );
                                            ui.label(
                                                RichText::new(&item.title)
                                                    .size(22.0)
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            );
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new(&item.subtitle)
                                                    .size(14.0)
                                                    .color(Color32::from_rgba_unmultiplied(
                                                        203, 213, 225, 235,
                                                    )),
                                            );
                                        });
                                    });
                                if ui
                                    .interact(
                                        inner.response.rect,
                                        egui::Id::new(("upcoming_tap", idx)),
                                        Sense::click(),
                                    )
                                    .clicked()
                                    && !dragging_up
                                {
                                    open_cal = true;
                                }
                                self.card_rects.insert(id, inner.response.rect);
                                ui.add_space(12.0);
                            }
                            if open_cal {
                                self.calendar_modal.open_view();
                            }
                        });
                        if !self.feed.footer_note.is_empty() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(&self.feed.footer_note)
                                    .size(13.0)
                                    .color(Color32::from_rgba_unmultiplied(203, 213, 225, 200)),
                            );
                        }
                    });
                });
            self.drag_rects
                .insert("upcoming".to_owned(), up_resp.response.rect);
        }

        // 4b. Tiny Expandable QR Code in Lower-Bottom-Right Corner (when Web Portal is enabled)
        if let Some(url) = web_url {
            self.draw_corner_qr(ctx, url);
        }

        // 4b2. Collapsed Icon-Only Widgets for Shared Text & PDF Documents (tap to open, hold-drag to move/trash)
        if !self.shared_docs.is_empty() {
            let mut open_doc_req: Option<crate::docs::SharedDoc> = None;
            let docs_snapshot = self.shared_docs.clone();
            for (i, doc) in docs_snapshot.iter().enumerate() {
                let default_pos = Pos2::new(LEFT_MARGIN + (i as f32) * 74.0, (h - 210.0).max(200.0));
                let pos = widget_positions
                    .get(&doc.id)
                    .map(|p| Pos2::new(p[0], p[1]))
                    .unwrap_or(default_pos);
                let dragging = self.drag_active_key.as_deref() == Some(doc.id.as_str());
                let is_pdf = doc.kind == crate::docs::DocKind::Pdf;
                let accent = if is_pdf {
                    Color32::from_rgb(239, 68, 68)
                } else {
                    Color32::from_rgb(56, 189, 248)
                };
                let resp = egui::Area::new(egui::Id::new(format!("w_{}", doc.id)))
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        let fill = if dragging {
                            Color32::from_rgba_unmultiplied(15, 23, 42, 235)
                        } else {
                            Color32::from_rgba_unmultiplied(15, 23, 42, 185)
                        };
                        let stroke = if dragging {
                            Stroke::new(2.0_f32, Color32::from_rgb(56, 189, 248))
                        } else {
                            Stroke::new(1.0_f32, accent.linear_multiply(0.7))
                        };
                        Frame::none()
                            .fill(fill)
                            .stroke(stroke)
                            .rounding(Rounding::same(14.0))
                            .inner_margin(Margin::same(8.0))
                            .show(ui, |ui| {
                                let (rect, click_resp) =
                                    ui.allocate_exact_size(Vec2::splat(44.0), Sense::click());
                                draw_doc_badge_icon(ui.painter(), rect, is_pdf, accent);
                                if click_resp.clicked() && !dragging {
                                    open_doc_req = Some(doc.clone());
                                }
                            });
                    });
                self.drag_rects.insert(doc.id.clone(), resp.response.rect);
            }
            if let Some(doc) = open_doc_req {
                self.doc_viewer.open(doc);
            }
        }

        // 4c. 20-Second 7-Day NWS Forecast Popup — 7 vertical bars with Day (top) & Night (bottom)
        if let Some(until) = self.forecast_until {
            let now = Instant::now();
            if now >= until {
                self.forecast_until = None;
            } else {
                let secs_left = (until - now).as_secs() + 1;
                let mut close_now = false;
                egui::Area::new(egui::Id::new("w_7day_forecast"))
                    .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        Frame::none()
                            .fill(Color32::from_rgba_unmultiplied(12, 16, 26, 245))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 56, 78)))
                            .rounding(Rounding::same(18.0))
                            .inner_margin(Margin::same(20.0))
                            .show(ui, |ui| {
                                let popup_w =
                                    1140.0_f32.min((screen.width() - 64.0).max(520.0));
                                ui.set_width(popup_w);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "7-DAY FORECAST  •  {location_label}"
                                        ))
                                        .size(20.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if glass_pill(ui, &format!("Close ({secs_left}s)"), 14.0)
                                            {
                                                close_now = true;
                                            }
                                        },
                                    );
                                });
                                ui.add_space(14.0);
                                if let Some(wd) = net.weather.as_ref() {
                                    let days = group_forecast_7day(&wd.forecast_7day);
                                    if days.is_empty() {
                                        ui.label(
                                            RichText::new("Loading 7-day forecast...")
                                                .size(16.0)
                                                .color(Color32::from_rgb(180, 190, 205)),
                                        );
                                    } else {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 10.0;
                                            let col_w = ((popup_w - 60.0) / 7.0).floor().max(64.0);
                                            for bar in &days {
                                                Frame::none()
                                                    .fill(Color32::from_rgba_unmultiplied(
                                                        18, 25, 40, 230,
                                                    ))
                                                    .stroke(Stroke::new(
                                                        1.0_f32,
                                                        Color32::from_rgba_unmultiplied(
                                                            148, 163, 184, 48,
                                                        ),
                                                    ))
                                                    .rounding(Rounding::same(12.0))
                                                    .inner_margin(Margin::same(0.0))
                                                    .show(ui, |ui| {
                                                        ui.set_width(col_w);
                                                        ui.vertical(|ui| {
                                                            ui.spacing_mut().item_spacing.y = 0.0;
                                                            // Day header bar
                                                            Frame::none()
                                                                .fill(Color32::from_rgba_unmultiplied(
                                                                    30, 41, 59, 240,
                                                                ))
                                                                .rounding(Rounding {
                                                                    nw: 12.0,
                                                                    ne: 12.0,
                                                                    sw: 0.0,
                                                                    se: 0.0,
                                                                })
                                                                .inner_margin(Margin::symmetric(
                                                                    6.0, 8.0,
                                                                ))
                                                                .show(ui, |ui| {
                                                                    ui.set_width(col_w - 12.0);
                                                                    ui.vertical_centered(|ui| {
                                                                        ui.label(
                                                                            RichText::new(&bar.label)
                                                                                .size(15.0)
                                                                                .strong()
                                                                                .color(Color32::WHITE),
                                                                        );
                                                                    });
                                                                });
                                                            // Top half: DAY
                                                            draw_forecast_half(
                                                                ui,
                                                                col_w,
                                                                "DAY",
                                                                bar.day,
                                                                true,
                                                            );
                                                            // Divider between Day and Night
                                                            let sep = ui
                                                                .allocate_space(Vec2::new(
                                                                    col_w, 1.0,
                                                                ))
                                                                .1;
                                                            ui.painter().line_segment(
                                                                [
                                                                    sep.left_center(),
                                                                    sep.right_center(),
                                                                ],
                                                                Stroke::new(
                                                                    1.0_f32,
                                                                    Color32::from_rgba_unmultiplied(
                                                                        148, 163, 184, 70,
                                                                    ),
                                                                ),
                                                            );
                                                            // Bottom half: NIGHT
                                                            draw_forecast_half(
                                                                ui,
                                                                col_w,
                                                                "NIGHT",
                                                                bar.night,
                                                                false,
                                                            );
                                                        });
                                                    });
                                            }
                                        });
                                    }
                                }
                            });
                    });
                if close_now {
                    self.forecast_until = None;
                }
            }
        }

        // 4e. Fullscreen High-Res Pan/Zoom GOES East Satellite Inspector
        if self.goes_inspector.open {
            self.draw_goes_inspector(ctx, screen);
        }

        // 4f. Scrollable Internet Radio Station Picker Modal
        if self.radio_picker_open
            && let Some(picked_idx) = self.draw_radio_picker(ctx, screen, radio)
        {
            action = WidgetAction::RadioSelect(picked_idx);
        }

        // 4g. Fullscreen Shared Document (Text / PDF) Viewer Overlay
        if self.doc_viewer.is_open() {
            self.draw_doc_viewer(ctx, screen);
        }

        // 4d. Full-Screen Flashing Timer / Clock Alarm Overlay (tap anywhere to silence; Snooze +5m for alarm)
        let timer_alarm = self.timer.is_finished();
        let clock_alarm = self.alarm.is_ringing();
        if timer_alarm || clock_alarm {
            let phase = (self.alarm_flash_t0.elapsed().as_secs_f32() * 4.5).sin() * 0.5 + 0.5;
            let bg_a = (130.0 + 95.0 * phase) as u8;
            let r = (185.0 + 55.0 * phase) as u8;
            let g = (25.0 + 35.0 * phase) as u8;
            let mut clear_alarm = false;
            let mut snooze_alarm = false;
            let headline = if clock_alarm {
                format!("{}  ALARM  {}", icons::TIMER, self.alarm.formatted_time())
            } else {
                format!("{}  TIME'S UP!", icons::TIMER)
            };
            egui::Area::new(egui::Id::new("w_timer_alarm_flash"))
                .fixed_pos(Pos2::ZERO)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
                    ui.painter().rect_filled(
                        rect,
                        0.0,
                        Color32::from_rgba_unmultiplied(r, g, 20, bg_a),
                    );
                    ui.painter().text(
                        Pos2::new(w * 0.5, h * 0.40),
                        Align2::CENTER_CENTER,
                        headline,
                        egui::FontId::proportional(84.0),
                        Color32::WHITE,
                    );
                    ui.painter().text(
                        Pos2::new(w * 0.5, h * 0.55),
                        Align2::CENTER_CENTER,
                        "Tap anywhere to silence alarm",
                        egui::FontId::proportional(34.0),
                        Color32::from_rgba_unmultiplied(255, 255, 255, 235),
                    );
                    if clock_alarm {
                        let snooze_rect = Rect::from_center_size(
                            Pos2::new(w * 0.5, h * 0.70),
                            Vec2::new(280.0, 68.0),
                        );
                        ui.painter().rect_filled(
                            snooze_rect,
                            Rounding::same(34.0),
                            Color32::from_rgba_unmultiplied(15, 23, 42, 215),
                        );
                        ui.painter().rect_stroke(
                            snooze_rect,
                            Rounding::same(34.0),
                            Stroke::new(2.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 200)),
                        );
                        ui.painter().text(
                            snooze_rect.center(),
                            Align2::CENTER_CENTER,
                            "Snooze +5 min",
                            egui::FontId::proportional(28.0),
                            Color32::WHITE,
                        );
                        let snooze_resp = ui.interact(
                            snooze_rect,
                            egui::Id::new("w_alarm_snooze_btn"),
                            Sense::click(),
                        );
                        if snooze_resp.clicked() {
                            snooze_alarm = true;
                        } else if resp.clicked() {
                            clear_alarm = true;
                        }
                    } else if resp.clicked() {
                        clear_alarm = true;
                    }
                });
            if snooze_alarm {
                self.alarm.snooze(&now_local, 5);
            } else if clear_alarm {
                if timer_alarm {
                    self.timer.reset();
                }
                if clock_alarm {
                    self.alarm.dismiss();
                }
            }
        }

        // 5. Optional Bottom Dock Bar (hidden by default)
        if toggles.bottom_bar {
            egui::Area::new(egui::Id::new("w_caption"))
                .fixed_pos(Pos2::new(LEFT_MARGIN, h - 98.0))
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(format!("PICTURES / {}", photo_name.to_uppercase()))
                            .size(12.0)
                            .color(Color32::from_rgba_unmultiplied(203, 213, 225, 195)),
                    );
                });

            egui::Area::new(egui::Id::new("w_controls"))
                .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-28.0, -76.0))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if glass_pill(ui, "‹", 16.0) {
                            action = WidgetAction::PrevPhoto;
                        }
                        let pause_lbl = if paused { "Resume photos" } else { "Pause photos" };
                        if glass_pill(ui, pause_lbl, 14.0) {
                            action = WidgetAction::TogglePause;
                        }
                        if glass_pill(ui, "›", 16.0) {
                            action = WidgetAction::NextPhoto;
                        }
                        ui.add_space(4.0);
                        if glass_pill(ui, "Photo only", 14.0) {
                            action = WidgetAction::TogglePhotoOnly;
                        }
                    });
                });

            let dock_rect = Rect::from_min_max(Pos2::new(0.0, h - 62.0), Pos2::new(w, h));
            bg.rect_filled(dock_rect, 0.0, Color32::from_rgba_unmultiplied(10, 14, 22, 215));
            bg.line_segment(
                [Pos2::new(0.0, h - 62.0), Pos2::new(w, h - 62.0)],
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 25)),
            );

            egui::Area::new(egui::Id::new("w_dock_tabs"))
                .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -10.0))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        for (idx, label) in
                            ["Today", "Photos", "Widgets", "Menu"].iter().enumerate()
                        {
                            let selected = self.active_tab == idx;
                            let fill = if selected {
                                Color32::from_rgba_unmultiplied(255, 255, 255, 30)
                            } else {
                                Color32::TRANSPARENT
                            };
                            let btn = egui::Button::new(
                                RichText::new(*label).size(16.0).color(if selected {
                                    Color32::WHITE
                                } else {
                                    Color32::from_rgb(148, 163, 184)
                                }),
                            )
                            .fill(fill)
                            .rounding(Rounding::same(8.0))
                            .min_size(Vec2::new(92.0, 40.0));
                            if ui.add(btn).clicked() {
                                self.active_tab = idx;
                                match idx {
                                    1 => action = WidgetAction::TogglePhotoOnly,
                                    2 => action = WidgetAction::OpenConfig,
                                    3 => action = WidgetAction::OpenMenu,
                                    _ => {}
                                }
                            }
                        }
                    });
                });

            egui::Area::new(egui::Id::new("w_dock_settings"))
                .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-28.0, -10.0))
                .show(ctx, |ui| {
                    if glass_pill(ui, "Settings", 15.0) {
                        action = WidgetAction::OpenConfig;
                    }
                });
        }

        // 6. Fullscreen Skylight-style 4x2 editable week calendar view
        if self.calendar_modal.open {
            let changed = draw_calendar_fullscreen(
                ctx,
                &mut self.calendar_modal,
                &mut self.feed.upcoming,
                now_local,
            );
            if changed
                && let Ok(json) = serde_json::to_string_pretty(&self.feed) {
                    let _ = fs::write(&self.feed_path, json);
                    self.last_mtime = fs::metadata(&self.feed_path)
                        .ok()
                        .and_then(|m| m.modified().ok());
                }
        }

        // Show bottom-center trashcan drop zone while dragging any widget.
        if self.drag_active_key.is_some() {
            self.draw_trash_drop_zone(ctx, screen);
        } else {
            self.trash_zone_rect = None;
            self.drag_over_trash = false;
            // Auto-space overlapping visible widgets so they both fit cleanly.
            if self.drag_rects.len() >= 2 {
                let adjustments = resolve_widget_overlaps(&self.drag_rects, screen, 12.0);
                for (key, pos) in adjustments {
                    widget_positions.insert(key, pos);
                }
            }
        }

        action
    }

    /// Draws the bottom-center trashcan drop zone during active widget drag
    /// and tracks whether the pointer is currently hovering over it.
    fn draw_trash_drop_zone(&mut self, ctx: &egui::Context, screen: Rect) {
        let base_w = 248.0_f32.min((screen.width() - 40.0).max(160.0));
        let base_h = 68.0_f32;
        let center = Pos2::new(screen.center().x, (screen.max.y - 54.0).max(base_h));
        let hit_rect = Rect::from_center_size(center, Vec2::new(base_w + 24.0, base_h + 24.0));
        let hovering = self
            .drag_current_pos
            .is_some_and(|p| hit_rect.contains(p));
        self.trash_zone_rect = Some(hit_rect);
        self.drag_over_trash = hovering;

        let draw_rect = if hovering {
            Rect::from_center_size(center, Vec2::new(base_w + 20.0, base_h + 10.0))
        } else {
            Rect::from_center_size(center, Vec2::new(base_w, base_h))
        };
        let fill = if hovering {
            Color32::from_rgba_unmultiplied(220, 38, 38, 240)
        } else {
            Color32::from_rgba_unmultiplied(24, 18, 24, 215)
        };
        let stroke = if hovering {
            Stroke::new(3.0_f32, Color32::WHITE)
        } else {
            Stroke::new(2.0_f32, Color32::from_rgba_unmultiplied(248, 113, 113, 220))
        };
        let is_doc = self
            .drag_active_key
            .as_deref()
            .is_some_and(|k| k.starts_with("doc_"));
        let label = match (hovering, is_doc) {
            (true, true) => "Release to delete",
            (false, true) => "Drop here to delete",
            (true, false) => "Release to disable",
            (false, false) => "Drop here to disable",
        };
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("widget_trash_drop_zone"),
        ));
        painter.rect(draw_rect, Rounding::same(20.0), fill, stroke);
        // Crisp custom vector trashcan icon on the left side of the drop zone.
        let icon_center = Pos2::new(draw_rect.left() + 34.0, draw_rect.center().y);
        let icon_color = if hovering {
            Color32::WHITE
        } else {
            Color32::from_rgb(248, 113, 113)
        };
        draw_vector_trash_icon(&painter, icon_center, 15.0, icon_color);
        painter.text(
            Pos2::new(draw_rect.center().x + 14.0, draw_rect.center().y),
            Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(if hovering { 19.0 } else { 17.0 }),
            Color32::WHITE,
        );
    }

    /// Renders the tiny expandable QR code for the LAN web portal in the lower-bottom-right corner.
    fn draw_corner_qr(&mut self, ctx: &egui::Context, url: &str) {
        let need_regen = self
            .qr_cache
            .as_ref()
            .is_none_or(|(cached_url, _, _)| cached_url != url);
        if need_regen
            && let Ok(code) = qrcode::QrCode::new(url.as_bytes()) {
                let w = code.width();
                let bits: Vec<bool> = code
                    .to_colors()
                    .into_iter()
                    .map(|c| c == qrcode::Color::Dark)
                    .collect();
                self.qr_cache = Some((url.to_owned(), w, bits));
            }
        let Some((_, mod_w, ref bits)) = self.qr_cache else {
            return;
        };
        let expanded = self.qr_expanded;
        let qr_px = if expanded { 228.0_f32 } else { 48.0_f32 };
        let pad = if expanded { 12.0_f32 } else { 5.0_f32 };
        // 40% faded out (60% opacity) when collapsed; full 100% opacity when tapped/expanded.
        let qr_alpha: u8 = if expanded { 255 } else { 153 };

        let mut toggled = false;
        egui::Area::new(egui::Id::new("w_corner_qr"))
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -16.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(if expanded {
                        Color32::from_rgba_unmultiplied(15, 23, 42, 235)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 130)
                    })
                    .rounding(Rounding::same(if expanded { 14.0 } else { 6.0 }))
                    .inner_margin(Margin::same(pad))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::splat(qr_px), Sense::click());
                            if resp.clicked() {
                                toggled = true;
                            }
                            let p = ui.painter();
                            p.rect_filled(
                                rect,
                                4.0,
                                Color32::from_rgba_unmultiplied(255, 255, 255, qr_alpha),
                            );
                            let quiet = if expanded { 8.0 } else { 2.0 };
                            let inner = rect.shrink(quiet);
                            let cell = inner.width() / (mod_w.max(1) as f32);
                            let mod_color = Color32::from_rgba_unmultiplied(0, 0, 0, qr_alpha);
                            for row in 0..mod_w {
                                for col in 0..mod_w {
                                    if bits[row * mod_w + col] {
                                        let m = Rect::from_min_size(
                                            Pos2::new(
                                                inner.left() + col as f32 * cell,
                                                inner.top() + row as f32 * cell,
                                            ),
                                            Vec2::splat(cell.ceil().max(1.0)),
                                        );
                                        p.rect_filled(m, 0.0, mod_color);
                                    }
                                }
                            }
                            if expanded {
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new("Scan to Upload Photo / Add Event")
                                        .size(13.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.label(
                                    RichText::new(url)
                                        .size(12.0)
                                        .color(Color32::from_rgb(125, 211, 252)),
                                );
                            }
                        });
                    });
            });
        if toggled {
            self.qr_expanded = !self.qr_expanded;
        }
    }

    /// Renders the fullscreen Text / PDF document viewer overlay (page swipe, zoom, pan, scroll).
    fn draw_doc_viewer(&mut self, ctx: &egui::Context, screen: Rect) {
        self.doc_viewer.poll_pdf(ctx);
        let Some(doc) = self.doc_viewer.open_doc.clone() else {
            return;
        };
        let mut close_now = false;

        // Dimmed backdrop; tapping outside dismisses.
        egui::Area::new(egui::Id::new("w_doc_viewer_scrim"))
            .fixed_pos(Pos2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(4, 6, 14, 210));
                if resp.clicked() {
                    close_now = true;
                }
            });

        let panel_w = (screen.width() * 0.88).clamp(480.0, 1680.0);
        let panel_h = (screen.height() * 0.88).clamp(380.0, 960.0);
        egui::Area::new(egui::Id::new("w_doc_viewer_card"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(15, 18, 28, 248))
                    .stroke(Stroke::new(
                        1.0_f32,
                        Color32::from_rgba_unmultiplied(148, 163, 184, 80),
                    ))
                    .rounding(Rounding::same(18.0))
                    .inner_margin(Margin::same(18.0))
                    .show(ui, |ui| {
                        ui.set_width(panel_w);
                        ui.set_height(panel_h);

                        // Top toolbar
                        ui.horizontal(|ui| {
                            let tag = if doc.kind == crate::docs::DocKind::Pdf {
                                "PDF"
                            } else {
                                "TEXT"
                            };
                            ui.label(
                                RichText::new(format!("[{tag}]  {}", doc.title))
                                    .size(20.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if glass_pill(ui, "Close", 15.0) {
                                        close_now = true;
                                    }
                                    ui.add_space(6.0);
                                    if doc.kind == crate::docs::DocKind::Pdf {
                                        if glass_pill(ui, "+", 16.0) {
                                            self.doc_viewer.pdf_zoom =
                                                (self.doc_viewer.pdf_zoom + 0.35).min(3.5);
                                        }
                                        if glass_pill(
                                            ui,
                                            &format!("{}%", (self.doc_viewer.pdf_zoom * 100.0).round() as i32),
                                            13.0,
                                        ) {
                                            self.doc_viewer.pdf_zoom = 1.0;
                                            self.doc_viewer.pdf_pan = Vec2::ZERO;
                                        }
                                        if glass_pill(ui, "−", 16.0) {
                                            self.doc_viewer.pdf_zoom =
                                                (self.doc_viewer.pdf_zoom - 0.35).max(1.0);
                                            if self.doc_viewer.pdf_zoom <= 1.02 {
                                                self.doc_viewer.pdf_pan = Vec2::ZERO;
                                            }
                                        }
                                        ui.add_space(10.0);
                                        if glass_pill(ui, "Next ▶", 14.0)
                                            && self.doc_viewer.pdf_page + 1
                                                < self.doc_viewer.pdf_page_count
                                        {
                                            let next = self.doc_viewer.pdf_page + 1;
                                            self.doc_viewer.pdf_zoom = 1.0;
                                            self.doc_viewer.pdf_pan = Vec2::ZERO;
                                            self.doc_viewer.request_pdf_page(&doc.path, next);
                                        }
                                        ui.label(
                                            RichText::new(format!(
                                                "Page {} / {}",
                                                self.doc_viewer.pdf_page + 1,
                                                self.doc_viewer.pdf_page_count
                                            ))
                                            .size(14.0)
                                            .color(Color32::from_rgb(203, 213, 225)),
                                        );
                                        if glass_pill(ui, "◀ Prev", 14.0)
                                            && self.doc_viewer.pdf_page > 0
                                        {
                                            let prev = self.doc_viewer.pdf_page - 1;
                                            self.doc_viewer.pdf_zoom = 1.0;
                                            self.doc_viewer.pdf_pan = Vec2::ZERO;
                                            self.doc_viewer.request_pdf_page(&doc.path, prev);
                                        }
                                    } else {
                                        if glass_pill(ui, "A+", 15.0) {
                                            self.doc_viewer.text_font_size =
                                                (self.doc_viewer.text_font_size + 3.0).min(44.0);
                                        }
                                        if glass_pill(ui, "A−", 15.0) {
                                            self.doc_viewer.text_font_size =
                                                (self.doc_viewer.text_font_size - 3.0).max(14.0);
                                        }
                                    }
                                },
                            );
                        });
                        ui.add_space(10.0);

                        let body_h = (panel_h - 68.0).max(200.0);
                        match doc.kind {
                            crate::docs::DocKind::Text => {
                                Frame::none()
                                    .fill(Color32::from_rgba_unmultiplied(10, 13, 22, 230))
                                    .rounding(Rounding::same(12.0))
                                    .inner_margin(Margin::same(18.0))
                                    .show(ui, |ui| {
                                        egui::ScrollArea::vertical()
                                            .max_height(body_h - 36.0)
                                            .auto_shrink([false, false])
                                            .show(ui, |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&self.doc_viewer.text_content)
                                                            .size(self.doc_viewer.text_font_size)
                                                            .color(Color32::from_rgb(241, 245, 249)),
                                                    )
                                                    .wrap(),
                                                );
                                            });
                                    });
                            }
                            crate::docs::DocKind::Pdf => {
                                let (view_rect, resp) = ui.allocate_exact_size(
                                    Vec2::new(panel_w - 36.0, body_h),
                                    Sense::click_and_drag(),
                                );
                                ui.painter().rect_filled(
                                    view_rect,
                                    Rounding::same(12.0),
                                    Color32::from_rgb(24, 27, 36),
                                );

                                // Swipe left/right to flip pages at 1x zoom; drag to pan when zoomed in.
                                if resp.dragged() {
                                    let delta = resp.drag_delta();
                                    if self.doc_viewer.pdf_zoom > 1.05 {
                                        self.doc_viewer.pdf_pan += delta;
                                    } else {
                                        self.doc_viewer.pdf_drag_accum_x += delta.x;
                                    }
                                }
                                if resp.drag_stopped() {
                                    let dx = self.doc_viewer.pdf_drag_accum_x;
                                    self.doc_viewer.pdf_drag_accum_x = 0.0;
                                    if self.doc_viewer.pdf_zoom <= 1.05 {
                                        if dx < -70.0
                                            && self.doc_viewer.pdf_page + 1
                                                < self.doc_viewer.pdf_page_count
                                        {
                                            let next = self.doc_viewer.pdf_page + 1;
                                            self.doc_viewer.request_pdf_page(&doc.path, next);
                                        } else if dx > 70.0 && self.doc_viewer.pdf_page > 0 {
                                            let prev = self.doc_viewer.pdf_page - 1;
                                            self.doc_viewer.request_pdf_page(&doc.path, prev);
                                        }
                                    }
                                }

                                if let Some(ref err) = self.doc_viewer.pdf_error {
                                    ui.painter().text(
                                        view_rect.center(),
                                        Align2::CENTER_CENTER,
                                        format!("PDF error: {err}"),
                                        egui::FontId::proportional(18.0),
                                        Color32::from_rgb(252, 165, 165),
                                    );
                                } else if let Some(tex) = self.doc_viewer.pdf_tex.as_ref() {
                                    let [tw, th] = tex.size();
                                    let aspect = (tw as f32 / th.max(1) as f32).max(0.1);
                                    let fit_h = view_rect.height().min(view_rect.width() / aspect);
                                    let fit_w = fit_h * aspect;
                                    let draw_size =
                                        Vec2::new(fit_w, fit_h) * self.doc_viewer.pdf_zoom;
                                    let max_pan_x =
                                        ((draw_size.x - view_rect.width()) * 0.5).max(0.0);
                                    let max_pan_y =
                                        ((draw_size.y - view_rect.height()) * 0.5).max(0.0);
                                    self.doc_viewer.pdf_pan.x =
                                        self.doc_viewer.pdf_pan.x.clamp(-max_pan_x, max_pan_x);
                                    self.doc_viewer.pdf_pan.y =
                                        self.doc_viewer.pdf_pan.y.clamp(-max_pan_y, max_pan_y);
                                    let img_rect = Rect::from_center_size(
                                        view_rect.center() + self.doc_viewer.pdf_pan,
                                        draw_size,
                                    );
                                    let clipped = ui.painter().with_clip_rect(view_rect);
                                    clipped.image(
                                        tex.id(),
                                        img_rect,
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                } else if self.doc_viewer.pdf_loading {
                                    ui.painter().text(
                                        view_rect.center(),
                                        Align2::CENTER_CENTER,
                                        "Rendering PDF page...",
                                        egui::FontId::proportional(20.0),
                                        Color32::from_rgb(148, 163, 184),
                                    );
                                }
                            }
                        }
                    });
            });

        if close_now {
            self.doc_viewer.close();
        }
    }

    /// Renders the scrollable internet radio station picker modal.
    fn draw_radio_picker(
        &mut self,
        ctx: &egui::Context,
        screen: Rect,
        radio: &RadioStatus,
    ) -> Option<usize> {
        let mut selected: Option<usize> = None;
        let mut close_now = false;

        // Dimmed scrim behind the picker; tapping outside dismisses.
        egui::Area::new(egui::Id::new("w_radio_picker_scrim"))
            .fixed_pos(Pos2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(4, 6, 14, 170));
                if resp.clicked() {
                    close_now = true;
                }
            });

        let panel_w = (screen.width() * 0.44).clamp(420.0, 620.0);
        let panel_h = (screen.height() * 0.72).clamp(360.0, 680.0);
        egui::Area::new(egui::Id::new("w_radio_picker_card"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(15, 18, 32, 245))
                    .stroke(Stroke::new(
                        1.0_f32,
                        Color32::from_rgba_unmultiplied(192, 132, 252, 90),
                    ))
                    .rounding(Rounding::same(18.0))
                    .inner_margin(Margin::same(20.0))
                    .show(ui, |ui| {
                        ui.set_width(panel_w);
                        ui.set_max_height(panel_h);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{}  Select Radio Station", icons::RADIO))
                                    .size(22.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if glass_pill(ui, "Close", 14.0) {
                                        close_now = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(10.0);
                        egui::ScrollArea::vertical()
                            .max_height(panel_h - 70.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for (idx, (name, desc, _url)) in
                                    crate::radio::DEFAULT_STATIONS.iter().enumerate()
                                {
                                    let is_cur = idx == radio.station_idx;
                                    let row_fill = if is_cur {
                                        Color32::from_rgba_unmultiplied(109, 40, 217, 175)
                                    } else {
                                        Color32::from_rgba_unmultiplied(30, 41, 59, 170)
                                    };
                                    let row_resp = Frame::none()
                                        .fill(row_fill)
                                        .stroke(Stroke::new(
                                            1.0_f32,
                                            if is_cur {
                                                Color32::from_rgb(216, 180, 254)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 24)
                                            },
                                        ))
                                        .rounding(Rounding::same(12.0))
                                        .inner_margin(Margin::symmetric(14.0, 10.0))
                                        .show(ui, |ui| {
                                            ui.set_width(panel_w - 36.0);
                                            ui.horizontal(|ui| {
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new(*name)
                                                            .size(18.0)
                                                            .strong()
                                                            .color(Color32::WHITE),
                                                    );
                                                    ui.label(
                                                        RichText::new(*desc)
                                                            .size(13.0)
                                                            .color(Color32::from_rgba_unmultiplied(
                                                                203, 213, 225, 220,
                                                            )),
                                                    );
                                                });
                                                if is_cur {
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            let badge = if radio.playing {
                                                                "PLAYING"
                                                            } else {
                                                                "SELECTED"
                                                            };
                                                            ui.label(
                                                                RichText::new(badge)
                                                                    .size(12.0)
                                                                    .strong()
                                                                    .color(Color32::from_rgb(
                                                                        233, 213, 255,
                                                                    )),
                                                            );
                                                        },
                                                    );
                                                }
                                            });
                                        })
                                        .response
                                        .interact(Sense::click());
                                    if row_resp.clicked() {
                                        selected = Some(idx);
                                        close_now = true;
                                    }
                                    ui.add_space(6.0);
                                }
                            });
                    });
            });

        if close_now {
            self.radio_picker_open = false;
        }
        selected
    }

    /// Renders the fullscreen high-res GOES-19 East pan/zoom satellite inspector with progress bar.
    fn draw_goes_inspector(&mut self, ctx: &egui::Context, screen: Rect) {
        let mut close_now = false;
        let mut refresh_now = false;

        // Fullscreen black canvas with pan/drag gesture.
        egui::Area::new(egui::Id::new("w_goes_hires_bg"))
            .fixed_pos(Pos2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click_and_drag());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_rgb(4, 7, 14));

                if resp.dragged() {
                    self.goes_inspector.pan += resp.drag_delta();
                }

                let base_dim = screen.width().min(screen.height());
                let img_dim = base_dim * self.goes_inspector.zoom;
                let max_pan_x = ((img_dim - screen.width()) * 0.5).max(0.0) + 120.0;
                let max_pan_y = ((img_dim - screen.height()) * 0.5).max(0.0) + 120.0;
                self.goes_inspector.pan.x = self.goes_inspector.pan.x.clamp(-max_pan_x, max_pan_x);
                self.goes_inspector.pan.y = self.goes_inspector.pan.y.clamp(-max_pan_y, max_pan_y);

                let tex_opt = self
                    .goes_inspector
                    .hires_tex
                    .as_ref()
                    .or(self.satellites.goes_tex.as_ref());
                if let Some(tex) = tex_opt {
                    let center = screen.center() + self.goes_inspector.pan;
                    let img_rect = Rect::from_center_size(center, Vec2::splat(img_dim));
                    ui.painter().image(
                        tex.id(),
                        img_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            });

        // Floating top toolbar (Zoom -, Zoom +, Reset, Refresh, Close).
        egui::Area::new(egui::Id::new("w_goes_hires_top"))
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 18.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(12, 18, 30, 225))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(51, 65, 85)))
                    .rounding(Rounding::same(14.0))
                    .inner_margin(Margin::symmetric(18.0, 10.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("GOES-19 EAST  •  HIGH-RES SATELLITE")
                                    .size(16.0)
                                    .strong()
                                    .color(Color32::from_rgb(125, 211, 252)),
                            );
                            ui.add_space(18.0);
                            if glass_pill(ui, " - ", 16.0) {
                                self.goes_inspector.zoom =
                                    (self.goes_inspector.zoom - 0.5).max(1.0);
                            }
                            ui.label(
                                RichText::new(format!("{:.1}x", self.goes_inspector.zoom))
                                    .size(15.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            if glass_pill(ui, " + ", 16.0) {
                                self.goes_inspector.zoom =
                                    (self.goes_inspector.zoom + 0.5).min(5.0);
                            }
                            if glass_pill(ui, "Reset", 14.0) {
                                self.goes_inspector.zoom = 1.6;
                                self.goes_inspector.pan = Vec2::ZERO;
                            }
                            if glass_pill(ui, "Reload", 14.0) {
                                refresh_now = true;
                            }
                            if glass_pill(ui, "Close", 14.0) {
                                close_now = true;
                            }
                        });
                    });
            });

        // Bottom live download progress bar (always visible while loading; compact status when done).
        egui::Area::new(egui::Id::new("w_goes_hires_status"))
            .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -24.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(12, 18, 30, 232))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(51, 65, 85)))
                    .rounding(Rounding::same(14.0))
                    .inner_margin(Margin::symmetric(20.0, 12.0))
                    .show(ui, |ui| {
                        ui.set_width(580.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&self.goes_inspector.status)
                                    .size(14.0)
                                    .color(Color32::WHITE),
                            );
                            if self.goes_inspector.loading {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let pct = (self.goes_inspector.progress * 100.0).round()
                                            as i32;
                                        ui.label(
                                            RichText::new(format!("{pct}%"))
                                                .size(14.0)
                                                .strong()
                                                .color(Color32::from_rgb(56, 189, 248)),
                                        );
                                    },
                                );
                            }
                        });
                        if self.goes_inspector.loading {
                            ui.add_space(8.0);
                            let (bar_rect, _) =
                                ui.allocate_exact_size(Vec2::new(580.0, 12.0), Sense::hover());
                            let p = ui.painter();
                            p.rect_filled(bar_rect, 6.0, Color32::from_rgb(30, 41, 59));
                            let fill_w =
                                (bar_rect.width() * self.goes_inspector.progress.clamp(0.0, 1.0))
                                    .max(8.0);
                            let fill_rect = Rect::from_min_size(
                                bar_rect.min,
                                Vec2::new(fill_w, bar_rect.height()),
                            );
                            p.rect_filled(fill_rect, 6.0, Color32::from_rgb(56, 189, 248));
                        }
                    });
            });

        if refresh_now {
            self.goes_inspector.open_and_fetch();
        }
        if close_now {
            self.goes_inspector.close();
        }
    }
}

/// One vertical Day/Night bar in the 7-day forecast popup.
struct ForecastBar<'a> {
    label: String,
    day: Option<&'a DayForecast>,
    night: Option<&'a DayForecast>,
}

/// Groups NWS half-day forecast periods into up to 7 vertical Day/Night bars.
fn group_forecast_7day(periods: &[DayForecast]) -> Vec<ForecastBar<'_>> {
    let mut bars = Vec::with_capacity(7);
    let mut i = 0;
    while i < periods.len() && bars.len() < 7 {
        let p = &periods[i];
        let lower = p.name.to_ascii_lowercase();
        let is_night = lower.contains("night") || lower == "overnight";
        if is_night {
            let label = if lower == "tonight" || lower == "overnight" {
                "TODAY".to_owned()
            } else {
                short_day_label(&p.name)
            };
            bars.push(ForecastBar {
                label,
                day: None,
                night: Some(p),
            });
            i += 1;
        } else {
            let next_is_night = periods.get(i + 1).is_some_and(|n| {
                let nl = n.name.to_ascii_lowercase();
                nl.contains("night") || nl == "overnight"
            });
            let night = if next_is_night {
                i += 1;
                Some(&periods[i])
            } else {
                None
            };
            bars.push(ForecastBar {
                label: short_day_label(&p.name),
                day: Some(p),
                night,
            });
            i += 1;
        }
    }
    bars
}

/// Formats an NWS period title into a compact uppercase day label (`TODAY`, `FRI`, `SAT`, ...).
fn short_day_label(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("today") || lower.starts_with("this ") {
        return "TODAY".to_owned();
    }
    let first = name.split_whitespace().next().unwrap_or(name);
    let prefix: String = first.chars().take(3).collect();
    prefix.to_ascii_uppercase()
}

/// Draws either the Day (top) or Night (bottom) half of a single 7-day vertical forecast bar.
fn draw_forecast_half(
    ui: &mut egui::Ui,
    col_w: f32,
    tag: &str,
    period: Option<&DayForecast>,
    is_day: bool,
) {
    let fill = if is_day {
        Color32::from_rgba_unmultiplied(32, 56, 92, 200)
    } else {
        Color32::from_rgba_unmultiplied(14, 22, 42, 230)
    };
    let rounding = if is_day {
        Rounding::ZERO
    } else {
        Rounding {
            nw: 0.0,
            ne: 0.0,
            sw: 12.0,
            se: 12.0,
        }
    };
    let tag_color = if is_day {
        Color32::from_rgb(253, 224, 71)
    } else {
        Color32::from_rgb(147, 197, 253)
    };
    let temp_color = if is_day {
        Color32::from_rgb(254, 240, 138)
    } else {
        Color32::from_rgb(125, 211, 252)
    };

    Frame::none()
        .fill(fill)
        .rounding(rounding)
        .inner_margin(Margin::symmetric(8.0, 10.0))
        .show(ui, |ui| {
            ui.set_width(col_w - 16.0);
            ui.set_min_height(185.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(tag).size(11.0).strong().color(tag_color));
                ui.add_space(4.0);
                if let Some(p) = period {
                    draw_weather_icon(ui, &p.short_forecast);
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!("{}°{}", p.temp, p.unit))
                            .size(26.0)
                            .strong()
                            .color(temp_color),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&p.short_forecast)
                            .size(12.0)
                            .color(Color32::from_rgb(226, 232, 240)),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(&p.wind)
                            .size(11.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                } else {
                    ui.add_space(56.0);
                    ui.label(
                        RichText::new("—")
                            .size(24.0)
                            .color(Color32::from_rgb(100, 116, 139)),
                    );
                }
            });
        });
}

/// Renders the centered one-time 7-digit pairing PIN overlay when a browser requests access.
/// Returns `true` if the user tapped Deny.
fn draw_pairing_pin_overlay(ctx: &egui::Context, pp: &PendingPair) -> bool {
    let mut denied = false;
    let secs_left = pp
        .expires_at
        .checked_duration_since(Instant::now())
        .map(|d| d.as_secs() + 1)
        .unwrap_or(0);
    let spaced_pin = if pp.pin.len() == 7 {
        format!("{}  {}", &pp.pin[..3], &pp.pin[3..])
    } else {
        pp.pin.clone()
    };

    egui::Area::new(egui::Id::new("w_pair_pin_overlay"))
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            Frame::none()
                .fill(Color32::from_rgba_unmultiplied(12, 18, 30, 248))
                .stroke(Stroke::new(2.0_f32, Color32::from_rgb(56, 189, 248)))
                .rounding(Rounding::same(20.0))
                .inner_margin(Margin::same(30.0))
                .show(ui, |ui| {
                    ui.set_width(520.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("WEB PORTAL ACCESS REQUEST")
                                .size(15.0)
                                .strong()
                                .color(Color32::from_rgb(125, 211, 252)),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("Alias: {}", pp.alias))
                                .size(24.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.add_space(16.0);
                        Frame::none()
                            .fill(Color32::from_rgb(22, 32, 50))
                            .rounding(Rounding::same(14.0))
                            .inner_margin(Margin::symmetric(28.0, 14.0))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(spaced_pin)
                                        .size(64.0)
                                        .strong()
                                        .color(Color32::from_rgb(186, 230, 253)),
                                );
                            });
                        ui.add_space(14.0);
                        ui.label(
                            RichText::new(format!(
                                "Enter this 7-digit PIN on your device ({secs_left}s)"
                            ))
                            .size(15.0)
                            .color(Color32::from_rgb(203, 213, 225)),
                        );
                        ui.add_space(16.0);
                        if glass_pill(ui, "Deny Request", 15.0) {
                            denied = true;
                        }
                    });
                });
        });
    denied
}

/// Formats a photo's EXIF capture date as `"X years ago (yy/mm/dd)"`,
/// `"X months ago (yy/mm/dd)"`, or `"X days ago (yy/mm/dd)"`.
fn format_relative_photo_date(taken: PhotoDate, today: NaiveDate) -> String {
    let yy = taken.year.rem_euclid(100);
    let date_tag = format!("({yy:02}/{:02}/{:02})", taken.month, taken.day);
    let Some(taken_nd) = NaiveDate::from_ymd_opt(taken.year, taken.month, taken.day) else {
        return format!("Taken {date_tag}");
    };
    let total_days = (today - taken_nd).num_days();
    if total_days <= 0 {
        return format!("Today {date_tag}");
    }

    // Compute exact elapsed full calendar years and months.
    let mut years = today.year() - taken.year;
    let mut months = today.month() as i32 - taken.month as i32;
    if today.day() < taken.day {
        months -= 1;
    }
    if months < 0 {
        years -= 1;
        months += 12;
    }

    if years >= 1 {
        let unit = if years == 1 { "year" } else { "years" };
        format!("{years} {unit} ago {date_tag}")
    } else if months >= 1 {
        let unit = if months == 1 { "month" } else { "months" };
        format!("{months} {unit} ago {date_tag}")
    } else {
        let unit = if total_days == 1 { "day" } else { "days" };
        format!("{total_days} {unit} ago {date_tag}")
    }
}

/// Computes Euclidean distance in pixels from `pos` to the nearest point on `rect`.
fn rect_distance(rect: Rect, pos: Pos2) -> f32 {
    let dx = (rect.min.x - pos.x).max(0.0).max(pos.x - rect.max.x);
    let dy = (rect.min.y - pos.y).max(0.0).max(pos.y - rect.max.y);
    (dx * dx + dy * dy).sqrt()
}

/// Builds a fill color whose alpha is scaled by the touch-proximity reveal factor `[0.0, 1.0]`.
fn scaled_fill(r: u8, g: u8, b: u8, max_a: u8, reveal: f32) -> Color32 {
    let a = (max_a as f32 * reveal.clamp(0.0, 1.0)).round() as u8;
    if a == 0 {
        Color32::TRANSPARENT
    } else {
        Color32::from_rgba_unmultiplied(r, g, b, a)
    }
}

/// Linux host CPU name: strips vendor/noise tokens so the System card stays
/// readable ("Intel(R) Xeon(R) W-11955M CPU @ 2.60GHz" -> "W-11955M").
/// Android never calls this (its label is the fixed "RK3326").
fn shorten_cpu_name(name: &str) -> String {
    let mut out = name.to_owned();
    for token in ["(R)", "(TM)", "(C)", "Intel", "Xeon", "CPU", "Processor"] {
        out = out.replace(token, " ");
    }
    // Drop a trailing "@ 2.60GHz" style clock spec.
    if let Some(at) = out.find('@') {
        out.truncate(at);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Width-aware truncation with an ellipsis; a no-op when `text` fits in
/// `avail` pixels (so short labels like "RK3326" render unchanged).
fn truncate_to_width(ui: &egui::Ui, text: &str, font: egui::FontId, avail: f32) -> String {
    let measure = |s: &str, font: &egui::FontId| {
        ui.fonts(|f| f.layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE))
            .size()
            .x
    };
    if measure(text, &font) <= avail {
        return text.to_owned();
    }
    let mut best = String::new();
    for (idx, _) in text.char_indices() {
        let candidate = format!("{}…", &text[..idx]);
        if measure(&candidate, &font) > avail {
            break;
        }
        best = candidate;
    }
    best
}

/// Borderless translucent dark-glass card frame (with crisp outline only while dragging).
fn glass_card_outlined(fill: Color32, dragging: bool) -> Frame {
    let stroke = if dragging {
        Stroke::new(2.0_f32, Color32::from_rgb(125, 211, 252))
    } else {
        Stroke::NONE
    };
    let effective_fill = if dragging && fill == Color32::TRANSPARENT {
        Color32::from_rgba_unmultiplied(15, 23, 42, 165)
    } else {
        fill
    };
    Frame::none()
        .fill(effective_fill)
        .stroke(stroke)
        .rounding(Rounding::same(14.0))
        .inner_margin(Margin::symmetric(14.0, 10.0))
}

/// Draws a crisp vector document icon (PDF or Text note) inside a collapsed widget badge.
fn draw_doc_badge_icon(p: &egui::Painter, rect: Rect, is_pdf: bool, accent: Color32) {
    let c = rect.center();
    let page = Rect::from_center_size(c, Vec2::new(30.0, 36.0));
    p.rect_filled(page, Rounding::same(4.0), Color32::from_rgb(241, 245, 249));
    let fold = [
        Pos2::new(page.right() - 9.0, page.top()),
        Pos2::new(page.right(), page.top() + 9.0),
        Pos2::new(page.right() - 9.0, page.top() + 9.0),
    ];
    p.add(egui::Shape::convex_polygon(
        fold.to_vec(),
        accent,
        Stroke::NONE,
    ));
    if is_pdf {
        let band = Rect::from_min_max(
            Pos2::new(page.left() + 2.0, c.y - 2.0),
            Pos2::new(page.right() - 2.0, c.y + 11.0),
        );
        p.rect_filled(band, Rounding::same(2.0), accent);
        p.text(
            band.center(),
            Align2::CENTER_CENTER,
            "PDF",
            egui::FontId::proportional(9.5),
            Color32::WHITE,
        );
    } else {
        for row in 0..4 {
            let y = page.top() + 12.0 + row as f32 * 5.5;
            let right = if row == 3 { page.right() - 10.0 } else { page.right() - 5.0 };
            p.line_segment(
                [Pos2::new(page.left() + 5.0, y), Pos2::new(right, y)],
                Stroke::new(2.0_f32, Color32::from_rgb(71, 85, 105)),
            );
        }
    }
}

/// Draws a crisp custom vector trashcan icon (handle, lid, bin body, and 3 vertical ribs).
fn draw_vector_trash_icon(p: &egui::Painter, center: Pos2, r: f32, color: Color32) {
    let st = Stroke::new(2.0_f32, color);
    p.rect_stroke(
        Rect::from_center_size(
            Pos2::new(center.x, center.y - r * 0.78),
            Vec2::new(r * 0.56, r * 0.28),
        ),
        Rounding::same(2.0),
        st,
    );
    p.line_segment(
        [
            Pos2::new(center.x - r * 0.78, center.y - r * 0.55),
            Pos2::new(center.x + r * 0.78, center.y - r * 0.55),
        ],
        Stroke::new(2.5_f32, color),
    );
    let body = Rect::from_min_max(
        Pos2::new(center.x - r * 0.58, center.y - r * 0.42),
        Pos2::new(center.x + r * 0.58, center.y + r * 0.78),
    );
    p.rect_stroke(body, Rounding::same(3.0), st);
    for dx in [-0.24_f32, 0.0, 0.24] {
        let x = center.x + r * dx;
        p.line_segment(
            [Pos2::new(x, body.top() + 3.5), Pos2::new(x, body.bottom() - 3.5)],
            Stroke::new(1.6_f32, color),
        );
    }
}

/// Compact pill button rendered in borderless translucent glass style.
fn glass_pill(ui: &mut egui::Ui, label: &str, size: f32) -> bool {
    let btn = egui::Button::new(RichText::new(label).size(size).color(Color32::WHITE))
        .fill(Color32::from_rgba_unmultiplied(20, 28, 42, 175))
        .stroke(Stroke::NONE)
        .rounding(Rounding::same(18.0))
        .min_size(Vec2::new(38.0, 34.0));
    ui.add(btn).clicked()
}

/// Small inline widget control button whose background illuminates with card touch proximity.
fn mini_btn(ui: &mut egui::Ui, label: &str, reveal: f32) -> bool {
    let fill = scaled_fill(255, 255, 255, 42, reveal);
    let btn = egui::Button::new(RichText::new(label).size(13.0).strong().color(Color32::WHITE))
        .fill(fill)
        .stroke(Stroke::NONE)
        .rounding(Rounding::same(8.0))
        .min_size(Vec2::new(48.0, 30.0));
    ui.add(btn).clicked()
}

/// Draws a crisp Nerd Font weather icon matching the NWS `short_forecast` text.
fn draw_weather_icon(ui: &mut egui::Ui, forecast: &str) {
    let f = forecast.to_ascii_lowercase();
    let (glyph, color) = if f.contains("thunder") || f.contains("storm") {
        (icons::WX_STORM, Color32::from_rgb(251, 191, 36))
    } else if f.contains("snow") || f.contains("flurr") || f.contains("sleet") {
        (icons::WX_SNOW, Color32::from_rgb(224, 242, 254))
    } else if f.contains("rain") || f.contains("shower") || f.contains("drizzle") {
        (icons::WX_RAIN, Color32::from_rgb(56, 189, 248))
    } else if f.contains("partly") || f.contains("mostly sunny") || f.contains("mostly clear") {
        (icons::WX_PARTLY, Color32::from_rgb(253, 224, 71))
    } else if f.contains("cloud") || f.contains("overcast") || f.contains("fog") {
        (icons::WX_CLOUD, Color32::from_rgb(203, 213, 225))
    } else {
        (icons::WX_SUN, Color32::from_rgb(251, 191, 36))
    };
    ui.label(RichText::new(glyph).size(40.0).color(color));
}

/// Computes lunar phase name, illumination percent, and normalized cycle `[0.0, 1.0)`.
fn lunar_phase_info(unix_secs: f64) -> (&'static str, f64, f64) {
    let days = (unix_secs - KNOWN_NEW_MOON_UNIX) / SECS_PER_DAY;
    let cycle = (days / SYNODIC_MONTH_DAYS).rem_euclid(1.0);
    let illum = (1.0 - (2.0 * std::f64::consts::PI * cycle).cos()) * 50.0;
    let name = match cycle {
        c if c < 0.03 || c >= 0.97 => "New moon",
        c if c < 0.22 => "Waxing crescent",
        c if c < 0.28 => "First quarter",
        c if c < 0.47 => "Waxing gibbous",
        c if c < 0.53 => "Full moon",
        c if c < 0.72 => "Waning gibbous",
        c if c < 0.78 => "Last quarter",
        _ => "Waning crescent",
    };
    (name, illum, cycle)
}

/// Paints a minimal vector moon disc representing the current lunar phase.
fn draw_moon_disc(ui: &mut egui::Ui, cycle: f64) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let r = 17.0_f32;
    p.circle_filled(c, r, Color32::from_rgb(20, 28, 42));
    let illum_color = Color32::from_rgb(226, 232, 240);
    if cycle > 0.03 && cycle < 0.97 {
        p.circle_filled(c, r, illum_color);
        let offset = ((cycle - 0.5) * 2.0) as f32 * (r * 1.9);
        p.circle_filled(
            Pos2::new(c.x + offset, c.y),
            r * 0.96,
            Color32::from_rgb(20, 28, 42),
        );
    }
    p.circle_stroke(
        c,
        r,
        Stroke::new(1.5_f32, Color32::from_rgba_unmultiplied(226, 232, 240, 160)),
    );
}

/// Renders a compact bottom-center progress bar while Quick Share converts/optimizes a photo.
fn draw_converting_banner(ctx: &egui::Context, conv: &ConversionStatus) {
    egui::Area::new(egui::Id::new("w_quickshare_converting"))
        .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -34.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::none()
                .fill(Color32::from_rgba_premultiplied(19, 21, 26, 246))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(54, 62, 76)))
                .rounding(Rounding::same(14.0))
                .inner_margin(Margin::symmetric(24.0, 14.0))
                .show(ui, |ui| {
                    ui.set_min_width(480.0);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            let title = if conv.total > 1 {
                                format!(
                                    "Quick Share ({}/{})  •  {}",
                                    conv.index, conv.total, conv.step_label
                                )
                            } else {
                                format!("Quick Share  •  {}", conv.step_label)
                            };
                            ui.label(
                                RichText::new(title)
                                    .size(15.0)
                                    .strong()
                                    .color(Color32::from_rgb(242, 244, 248)),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!("{:.0}%", conv.progress * 100.0))
                                            .size(14.0)
                                            .strong()
                                            .color(Color32::from_rgb(147, 197, 253)),
                                    );
                                },
                            );
                        });
                        ui.add_space(4.0);
                        let sub = if conv.sender_name.is_empty() {
                            conv.filename.clone()
                        } else {
                            format!("From {}  •  {}", conv.sender_name, conv.filename)
                        };
                        ui.label(
                            RichText::new(sub)
                                .size(13.0)
                                .color(Color32::from_rgb(154, 162, 176)),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            egui::ProgressBar::new(conv.progress.clamp(0.0, 1.0))
                                .fill(Color32::from_rgb(56, 116, 203))
                                .desired_width(460.0)
                                .desired_height(8.0),
                        );
                    });
                });
        });
}

/// Renders the centered Android Quick Share incoming transfer modal (consistent dark-glass
/// theme matching Settings and Quick Menu).
fn draw_quickshare_overlay(ctx: &egui::Context, qs: &PendingQuickShare) -> Option<WidgetAction> {
    let mut out = None;
    egui::Area::new(egui::Id::new("w_quickshare_overlay"))
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            Frame::none()
                .fill(Color32::from_rgba_premultiplied(19, 21, 26, 248))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(54, 62, 76)))
                .rounding(Rounding::same(16.0))
                .inner_margin(Margin::symmetric(34.0, 26.0))
                .show(ui, |ui| {
                    ui.set_min_width(520.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(format!("{}  QUICK SHARE", icons::PHOTO))
                                .size(13.0)
                                .strong()
                                .color(Color32::from_rgb(154, 162, 176)),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!("From {}", qs.sender_name))
                                .size(24.0)
                                .strong()
                                .color(Color32::from_rgb(242, 244, 248)),
                        );

                        if !qs.files.is_empty() {
                            ui.add_space(4.0);
                            let file_summary = if qs.files.len() == 1 {
                                qs.files[0].clone()
                            } else {
                                format!("{} (+{} more)", qs.files[0], qs.files.len() - 1)
                            };
                            let size_str = if qs.total_bytes >= 1_048_576 {
                                format!("{:.1} MB", qs.total_bytes as f64 / 1_048_576.0)
                            } else if qs.total_bytes >= 1024 {
                                format!("{:.0} KB", qs.total_bytes as f64 / 1024.0)
                            } else {
                                format!("{} B", qs.total_bytes)
                            };
                            ui.label(
                                RichText::new(format!("{file_summary}  •  {size_str}"))
                                    .size(15.0)
                                    .color(Color32::from_rgb(154, 162, 176)),
                            );
                        }

                        if !qs.pin_code.is_empty() {
                            ui.add_space(16.0);
                            Frame::none()
                                .fill(Color32::from_rgb(28, 32, 40))
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 49, 58)))
                                .rounding(Rounding::same(10.0))
                                .inner_margin(Margin::symmetric(28.0, 12.0))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("PIN  {}", qs.pin_code))
                                            .size(44.0)
                                            .strong()
                                            .color(Color32::from_rgb(242, 244, 248)),
                                    );
                                });
                        }

                        ui.add_space(18.0);
                        if qs.receiving {
                            let frac = if qs.total_bytes > 0 {
                                (qs.ack_bytes as f32 / qs.total_bytes as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            ui.label(
                                RichText::new(format!(
                                    "Receiving... {:.0}%",
                                    frac * 100.0
                                ))
                                .size(15.0)
                                .color(Color32::from_rgb(154, 162, 176)),
                            );
                            ui.add_space(8.0);
                            let bar = egui::ProgressBar::new(frac)
                                .fill(Color32::from_rgb(56, 116, 203))
                                .desired_width(420.0)
                                .desired_height(10.0);
                            ui.add(bar);
                        } else {
                            ui.horizontal(|ui| {
                                ui.add_space(90.0);
                                let accept_btn = egui::Button::new(
                                    RichText::new("Accept")
                                        .size(18.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(Color32::from_rgb(56, 116, 203))
                                .rounding(Rounding::same(10.0))
                                .min_size(Vec2::new(150.0, 46.0));
                                if ui.add(accept_btn).clicked() {
                                    out = Some(WidgetAction::AcceptQuickShare(qs.id.clone()));
                                }
                                ui.add_space(16.0);
                                let decline_btn = egui::Button::new(
                                    RichText::new("Decline")
                                        .size(18.0)
                                        .strong()
                                        .color(Color32::from_rgb(242, 244, 248)),
                                )
                                .fill(Color32::from_rgb(34, 38, 46))
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(54, 62, 76)))
                                .rounding(Rounding::same(10.0))
                                .min_size(Vec2::new(150.0, 46.0));
                                if ui.add(decline_btn).clicked() {
                                    out = Some(WidgetAction::RejectQuickShare(qs.id.clone()));
                                }
                            });
                        }
                    });
                });
        });
    out
}

/// Reads RAM availability, CPU model and SoC thermal zone temperature from
/// `/proc` and `/sys`. On wasm32 `std::fs` is a no-op, so the metrics stay
/// zeroed and the System widget is hidden (see draw code).
fn read_system_metrics() -> SystemMetrics {
    #[cfg(not(target_arch = "wasm32"))]
    let mut m = SystemMetrics::default();
    #[cfg(target_arch = "wasm32")]
    let m = SystemMetrics::default();
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
            let mut mem_avail_kb: Option<u64> = None;
            let mut mem_free_kb = 0u64;
            let mut buffers_kb = 0u64;
            let mut cached_kb = 0u64;
            for line in meminfo.lines() {
                let parse_kb = |val: &str| {
                    val.split_whitespace().next().and_then(|s| s.parse::<u64>().ok())
                };
                if let Some(val) = line.strip_prefix("MemTotal:") {
                    if let Some(kb) = parse_kb(val) {
                        m.mem_total_mb = kb / 1024;
                    }
                } else if let Some(val) = line.strip_prefix("MemAvailable:") {
                    mem_avail_kb = parse_kb(val);
                } else if let Some(val) = line.strip_prefix("MemFree:") {
                    mem_free_kb = parse_kb(val).unwrap_or(0);
                } else if let Some(val) = line.strip_prefix("Buffers:") {
                    buffers_kb = parse_kb(val).unwrap_or(0);
                } else if let Some(val) = line.strip_prefix("Cached:") {
                    cached_kb = parse_kb(val).unwrap_or(0);
                }
            }
            // Linux < 3.14 (e.g. Android 4.4's 3.4 kernel) lacks `MemAvailable:`;
            // sum `MemFree + Buffers + Cached` as the standard reclaimable fallback.
            let avail_kb = mem_avail_kb.unwrap_or(mem_free_kb + buffers_kb + cached_kb);
            m.mem_free_mb = avail_kb / 1024;
        }
        if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo")
            && let Some(model) = cpuinfo
                .lines()
                .find_map(|l| l.strip_prefix("model name"))
                .and_then(|v| v.split_once(':').map(|(_, r)| r.trim().to_owned()))
                .or_else(|| {
                    // Raspberry Pi / some ARM boards use `Hardware` instead.
                    cpuinfo.lines().find_map(|l| {
                        l.strip_prefix("Hardware")
                            .and_then(|v| v.split_once(':').map(|(_, r)| r.trim().to_owned()))
                    })
                })
        {
            m.cpu_model = Some(model);
        }
        if let Ok(raw) = fs::read_to_string("/sys/class/thermal/thermal_zone0/temp")
            && let Ok(milli_c) = raw.trim().parse::<f32>() {
                m.cpu_temp_c = Some(if milli_c > 200.0 {
                    milli_c / 1000.0
                } else {
                    milli_c
                });
            }
    }
    m
}

/// Clamps a widget rectangle inside `screen` with an edge margin so it stays visible.
fn clamp_rect_to_screen(r: Rect, screen: Rect, margin: f32) -> Rect {
    let min_x = screen.min.x + margin;
    let min_y = screen.min.y + margin;
    let max_x = (screen.max.x - margin - r.width()).max(min_x);
    let max_y = (screen.max.y - margin - r.height()).max(min_y);
    let x = r.min.x.clamp(min_x, max_x);
    let y = r.min.y.clamp(min_y, max_y);
    Rect::from_min_size(Pos2::new(x, y), r.size())
}

/// Computes total pairwise overlap area (including `gap` padding) across all widget rects.
fn total_overlap_area(items: &[(String, Rect, Pos2)], gap: f32) -> f32 {
    let mut sum = 0.0_f32;
    for i in 0..items.len() {
        for j in (i + 1)..items.len() {
            let a = items[i].1;
            let b = items[j].1;
            let ox = a.max.x.min(b.max.x) - a.min.x.max(b.min.x) + gap;
            let oy = a.max.y.min(b.max.y) - a.min.y.max(b.min.y) + gap;
            if ox > 0.5 && oy > 0.5 {
                sum += ox * oy;
            }
        }
    }
    sum
}

/// Attempts to separate an overlapping pair `(a, b)` along either the Y or X axis within `screen`.
fn try_separate_pair(
    a: Rect,
    b: Rect,
    ox: f32,
    oy: f32,
    vertical: bool,
    screen: Rect,
    margin: f32,
) -> (Rect, Rect, f32) {
    if vertical {
        let dir = if b.center().y >= a.center().y { 1.0 } else { -1.0 };
        let b_try = clamp_rect_to_screen(b.translate(Vec2::new(0.0, dir * oy)), screen, margin);
        let moved_b = (b_try.min.y - b.min.y).abs();
        let rem = (oy - moved_b).max(0.0);
        let a_try = if rem > 0.5 {
            clamp_rect_to_screen(a.translate(Vec2::new(0.0, -dir * rem)), screen, margin)
        } else {
            a
        };
        let left_y = (rem - (a_try.min.y - a.min.y).abs()).max(0.0);
        (a_try, b_try, left_y)
    } else {
        // When sliding horizontally out of a vertical stack, prefer moving inward toward screen center.
        let dir = if (b.center().x - a.center().x).abs() < 4.0 {
            if b.center().x > screen.center().x { -1.0 } else { 1.0 }
        } else if b.center().x >= a.center().x {
            1.0
        } else {
            -1.0
        };
        let b_try = clamp_rect_to_screen(b.translate(Vec2::new(dir * ox, 0.0)), screen, margin);
        let moved_b = (b_try.min.x - b.min.x).abs();
        let rem = (ox - moved_b).max(0.0);
        let a_try = if rem > 0.5 {
            clamp_rect_to_screen(a.translate(Vec2::new(-dir * rem, 0.0)), screen, margin)
        } else {
            a
        };
        let left_x = (rem - (a_try.min.x - a.min.x).abs()).max(0.0);
        (a_try, b_try, left_x)
    }
}

/// Automatically spaces out overlapping widget rectangles so every pair has at
/// least `gap` logical pixels between them while staying clamped inside `screen`.
///
/// Falls back to the orthogonal axis when a stack is clamped against screen edges (e.g., on
/// shorter `1366x768` displays), and only commits changes that strictly reduce total overlap
/// area so saturated layouts never oscillate frame-to-frame.
///
/// Returns only the widget keys whose top-left position changed by more than `1.0` px.
fn resolve_widget_overlaps(
    rects: &HashMap<String, Rect>,
    screen: Rect,
    gap: f32,
) -> HashMap<String, [f32; 2]> {
    if rects.len() < 2 || screen.width() <= 0.0 || screen.height() <= 0.0 {
        return HashMap::new();
    }
    let margin = 8.0_f32;
    let mut items: Vec<(String, Rect, Pos2)> = rects
        .iter()
        .map(|(k, &r)| (k.clone(), r, r.min))
        .collect();
    // Deterministic order: top-to-bottom, left-to-right, then key name.
    items.sort_by(|a, b| {
        a.1.min
            .y
            .total_cmp(&b.1.min.y)
            .then_with(|| a.1.min.x.total_cmp(&b.1.min.x))
            .then_with(|| a.0.cmp(&b.0))
    });

    let initial_overlap = total_overlap_area(&items, gap);
    if initial_overlap <= 0.5 {
        return HashMap::new();
    }
    let mut best_overlap = initial_overlap;
    let mut best_items = items.clone();

    // Pass 1: standard pairwise relaxation along the minimum-overlap axis.
    for _ in 0..8 {
        let mut moved_any = false;
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                let a = items[i].1;
                let b = items[j].1;
                let ox = a.max.x.min(b.max.x) - a.min.x.max(b.min.x) + gap;
                let oy = a.max.y.min(b.max.y) - a.min.y.max(b.min.y) + gap;
                if ox <= 0.5 || oy <= 0.5 {
                    continue;
                }
                moved_any = true;
                let prefer_vertical = oy <= ox;
                let (a1, b1, rem1) =
                    try_separate_pair(a, b, ox, oy, prefer_vertical, screen, margin);
                if rem1 <= 0.5 {
                    items[i].1 = a1;
                    items[j].1 = b1;
                } else {
                    let (a2, b2, rem2) =
                        try_separate_pair(a, b, ox, oy, !prefer_vertical, screen, margin);
                    if rem2 < rem1 {
                        items[i].1 = a2;
                        items[j].1 = b2;
                    } else {
                        items[i].1 = a1;
                        items[j].1 = b1;
                    }
                }
            }
        }
        let cur_overlap = total_overlap_area(&items, gap);
        if cur_overlap + 1.0 < best_overlap {
            best_overlap = cur_overlap;
            best_items = items.clone();
        }
        if !moved_any || cur_overlap <= 0.5 {
            break;
        }
    }

    // Pass 2: if a stacked column overflowed the screen height (e.g. 1366x768), greedily
    // spill remaining overlapping widgets onto the orthogonal axis whenever it strictly
    // reduces global overlap area.
    if best_overlap > 0.5 {
        let mut spill = best_items.clone();
        for _ in 0..8 {
            let mut improved = false;
            for i in 0..spill.len() {
                for j in (i + 1)..spill.len() {
                    let a = spill[i].1;
                    let b = spill[j].1;
                    let ox = a.max.x.min(b.max.x) - a.min.x.max(b.min.x) + gap;
                    let oy = a.max.y.min(b.max.y) - a.min.y.max(b.min.y) + gap;
                    if ox <= 0.5 || oy <= 0.5 {
                        continue;
                    }
                    let base_total = total_overlap_area(&spill, gap);
                    let mut best_pair = (a, b, base_total);
                    for vertical in [false, true] {
                        let (ta, tb, _) =
                            try_separate_pair(a, b, ox, oy, vertical, screen, margin);
                        spill[i].1 = ta;
                        spill[j].1 = tb;
                        let cand_total = total_overlap_area(&spill, gap);
                        if cand_total + 1.0 < best_pair.2 {
                            best_pair = (ta, tb, cand_total);
                        }
                    }
                    spill[i].1 = best_pair.0;
                    spill[j].1 = best_pair.1;
                    if best_pair.2 + 1.0 < best_overlap {
                        best_overlap = best_pair.2;
                        best_items = spill.clone();
                        improved = true;
                    }
                }
            }
            if !improved || best_overlap <= 0.5 {
                break;
            }
        }
    }

    // Never emit jittering moves if total overlap could not actually be improved.
    if best_overlap + 1.0 >= initial_overlap {
        return HashMap::new();
    }

    let mut out = HashMap::new();
    for (key, rect, orig_min) in best_items {
        if (rect.min.x - orig_min.x).abs() > 1.0 || (rect.min.y - orig_min.y).abs() > 1.0 {
            out.insert(key, [rect.min.x, rect.min.y]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_widget_overlaps_separates_overlapping_pair_with_gap() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        let mut rects = HashMap::new();
        rects.insert(
            "weather".to_owned(),
            Rect::from_min_size(Pos2::new(40.0, 200.0), Vec2::new(480.0, 150.0)),
        );
        rects.insert(
            "lens".to_owned(),
            Rect::from_min_size(Pos2::new(40.0, 310.0), Vec2::new(480.0, 120.0)),
        );
        let moved = resolve_widget_overlaps(&rects, screen, 12.0);
        assert!(moved.contains_key("lens"), "lower widget should shift down");
        let new_lens_y = moved["lens"][1];
        assert!(
            new_lens_y >= 200.0 + 150.0 + 11.5,
            "expected >= 362.0, got {new_lens_y}"
        );
    }

    #[test]
    fn resolve_widget_overlaps_leaves_non_overlapping_widgets_untouched() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        let mut rects = HashMap::new();
        rects.insert(
            "weather".to_owned(),
            Rect::from_min_size(Pos2::new(40.0, 200.0), Vec2::new(480.0, 140.0)),
        );
        rects.insert(
            "radio".to_owned(),
            Rect::from_min_size(Pos2::new(1400.0, 40.0), Vec2::new(420.0, 140.0)),
        );
        let moved = resolve_widget_overlaps(&rects, screen, 12.0);
        assert!(moved.is_empty());
    }

    #[test]
    fn resolve_widget_overlaps_clamps_both_widgets_inside_screen() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
        let mut rects = HashMap::new();
        rects.insert(
            "weather".to_owned(),
            Rect::from_min_size(Pos2::new(40.0, 520.0), Vec2::new(400.0, 140.0)),
        );
        rects.insert(
            "lens".to_owned(),
            Rect::from_min_size(Pos2::new(40.0, 570.0), Vec2::new(400.0, 140.0)),
        );
        let moved = resolve_widget_overlaps(&rects, screen, 12.0);
        let wy = moved.get("weather").map(|p| p[1]).unwrap_or(520.0);
        let ly = moved.get("lens").map(|p| p[1]).unwrap_or(570.0);
        assert!(wy >= 8.0 && ly + 140.0 <= 720.0 - 7.5);
        assert!(ly >= wy + 140.0 + 11.5, "wy={wy}, ly={ly}");
    }

    #[test]
    fn resolve_widget_overlaps_spills_horizontally_and_never_oscillates_on_768p() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1366.0, 768.0));
        let mut rects = HashMap::new();
        // Five tall widgets stacked in the right column exceeding 768px total height.
        rects.insert("radio".to_owned(), Rect::from_min_size(Pos2::new(986.0, 20.0), Vec2::new(350.0, 140.0)));
        rects.insert("timer".to_owned(), Rect::from_min_size(Pos2::new(986.0, 170.0), Vec2::new(350.0, 160.0)));
        rects.insert("moon".to_owned(), Rect::from_min_size(Pos2::new(986.0, 310.0), Vec2::new(350.0, 180.0)));
        rects.insert("alarm".to_owned(), Rect::from_min_size(Pos2::new(986.0, 440.0), Vec2::new(350.0, 180.0)));
        rects.insert("goes_east".to_owned(), Rect::from_min_size(Pos2::new(986.0, 560.0), Vec2::new(350.0, 200.0)));

        let mut stabilized = false;
        for _ in 0..8 {
            let moved = resolve_widget_overlaps(&rects, screen, 12.0);
            if moved.is_empty() {
                stabilized = true;
                break;
            }
            for (k, [x, y]) in moved {
                let sz = rects[&k].size();
                rects.insert(k, Rect::from_min_size(Pos2::new(x, y), sz));
            }
        }
        assert!(stabilized, "widgets must stabilize without frame-to-frame oscillation");
        assert!(
            rects.values().any(|r| r.min.x < 700.0),
            "expected overflowing right column to spill left into open space: {rects:?}"
        );
    }

    #[test]
    fn drag_drop_over_trash_sets_pending_disable_key() {
        let mut ws = WidgetState::new("/tmp");
        ws.drag_active_key = Some("moon".to_owned());
        ws.drag_over_trash = true;
        ws.on_touch_up();
        assert_eq!(ws.pending_disable_key.as_deref(), Some("moon"));
        assert!(!ws.drag_just_finished);
        assert!(!ws.drag_over_trash);
    }

    #[test]
    fn clock_alarm_triggers_once_snoozes_and_dismisses() {
        let mut alarm = ClockAlarm {
            hour: 7,
            minute: 30,
            enabled: true,
            repeat_daily: false,
            ringing: false,
            snooze_until: None,
            last_fired_key: None,
            save_path: PathBuf::from("/tmp/pf_test_alarm_nonexistent.json"),
        };
        let off = FixedOffset::west_opt(6 * 3600).unwrap();
        let t_before = DateTime::from_timestamp(1_765_718_940, 0)
            .unwrap()
            .with_timezone(&off);
        alarm.poll(&t_before);
        assert!(!alarm.is_ringing());

        let t_exact = t_before + chrono::Duration::minutes(1);
        alarm.hour = t_exact.hour() as u8;
        alarm.minute = t_exact.minute() as u8;
        alarm.poll(&t_exact);
        assert!(alarm.is_ringing());
        assert!(!alarm.enabled, "one-shot alarm should disarm after firing");

        // Snooze 5 minutes -> silences now, rings at +5m
        alarm.snooze(&t_exact, 5);
        assert!(!alarm.is_ringing());
        alarm.poll(&t_exact);
        assert!(!alarm.is_ringing(), "must not re-trigger in the same minute");

        let t_snooze = t_exact + chrono::Duration::minutes(5);
        alarm.poll(&t_snooze);
        assert!(alarm.is_ringing());

        alarm.dismiss();
        assert!(!alarm.is_ringing());
        let _ = fs::remove_file("/tmp/pf_test_alarm_nonexistent.json");
    }
}