// Rust guideline compliant 2026-02-21
//! Fullscreen Skylight-style 4x2 week calendar view with inline event editor,
//! touch on-screen keyboard, and event date/time proximity scoring.

use chrono::{DateTime, Datelike, Duration as ChronoDuration, FixedOffset, NaiveDate, NaiveTime, Timelike};
use egui::{
    Align, Align2, Color32, Frame, Layout, Margin, PointerButton, Pos2, Rect, RichText, Rounding,
    ScrollArea, Sense, Stroke, Vec2,
};

use crate::calendar_dates::{self as cal_dates, CalView};
use crate::widgets::UpcomingItem;

/// Pastel card palette `(fill, left_stripe)` matching the Skylight-style week view.
const EVENT_PALETTE: [(Color32, Color32); 5] = [
    (Color32::from_rgb(254, 243, 199), Color32::from_rgb(217, 119, 6)),   // Warm yellow
    (Color32::from_rgb(220, 237, 200), Color32::from_rgb(85, 139, 47)),   // Sage green
    (Color32::from_rgb(237, 213, 254), Color32::from_rgb(147, 51, 234)),  // Soft lavender
    (Color32::from_rgb(254, 205, 211), Color32::from_rgb(225, 29, 72)),   // Soft coral
    (Color32::from_rgb(219, 234, 254), Color32::from_rgb(37, 99, 235)),   // Sky blue
];

/// Active text field targeted by the built-in touch keyboard in the event editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EditorField {
    #[default]
    Title,
    When,
    Subtitle,
}

/// Inline Add/Edit event dialog state.
#[derive(Debug, Clone)]
struct EventEditor {
    /// `Some(idx)` when editing an existing event in `upcoming`, `None` when creating a new one.
    index: Option<usize>,
    when: String,
    title: String,
    subtitle: String,
    badge: String,
    active_field: EditorField,
    shift: bool,
}

/// Phase of the horizontal swipe/drag gesture (see `update_swipe`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DragPhase {
    #[default]
    Idle,
    /// Button is down but has not travelled far enough to be a swipe yet.
    Pending,
    /// The swipe is engaged; content follows the finger.
    Dragging,
    /// Button released; content animates from its released offset back to rest.
    Settling,
}

/// Horizontal swipe/drag gesture state.
#[derive(Debug, Clone, Copy, Default)]
struct SwipeDrag {
    phase: DragPhase,
    /// Where the primary press started (screen coordinates).
    origin: Pos2,
    /// Current horizontal offset; content follows this during a drag.
    offset: f32,
}

/// Horizontal distance (px) a drag must travel before it engages as a swipe.
const SWIPE_ENGAGE_PX: f32 = 12.0;
/// Clamp for how far the content may follow the finger.
const SWIPE_MAX_OFFSET_PX: f32 = 260.0;
/// Top of the swipeable body region (below the two-row header bar).
const SWIPE_BODY_TOP_PX: f32 = 130.0;
/// Per-frame easing factor for the settle animation on release.
const SETTLE_EASING: f32 = 0.82;
/// Offsets below this (px) are considered settled.
const SETTLE_EPSILON_PX: f32 = 0.5;

/// Persistent state for the fullscreen Skylight-style calendar view.
#[derive(Debug, Default)]
pub struct CalendarModalState {
    /// Horizontal swipe/drag gesture state; drives content offset + navigation.
    drag: SwipeDrag,
    /// Whether the fullscreen calendar is currently open.
    pub open: bool,
    /// Week offset relative to the current week (`0` = starting today, `+1` = next week, etc.).
    week_offset: i64,
    /// The date currently being looked at; preserved across view switches.
    focus: Option<NaiveDate>,
    /// Active view (defaults to Week).
    view: CalView,
    /// Optional event title highlighted after an `.ics` import.
    highlight_title: Option<String>,
    /// Optional inline Add/Edit dialog.
    editor: Option<EventEditor>,
}

impl CalendarModalState {
    /// Opens the fullscreen calendar view in Week mode anchored to the current week.
    pub fn open_view(&mut self) {
        self.open_view_with(CalView::Week);
    }

    /// Opens the fullscreen calendar view anchored to the current week, starting in `view`.
    /// Used by the automated screenshot test hook; behaves identically to `open_view`.
    pub fn open_view_with(&mut self, view: CalView) {
        self.open = true;
        self.week_offset = 0;
        self.focus = None;
        self.view = view;
        self.highlight_title = None;
        self.editor = None;
    }

    /// Opens the fullscreen calendar directly to the week containing `target_date`
    /// and highlights the newly imported event title (if provided).
    pub fn open_to_date(
        &mut self,
        target_date: NaiveDate,
        today: NaiveDate,
        highlight_title: Option<String>,
    ) {
        self.open = true;
        let delta_days = (target_date - today).num_days();
        self.week_offset = delta_days.div_euclid(7);
        self.focus = Some(target_date);
        self.view = CalView::Week;
        self.highlight_title = highlight_title;
        self.editor = None;
    }

    /// Closes the fullscreen calendar view.
    pub fn close(&mut self) {
        self.open = false;
        self.highlight_title = None;
        self.editor = None;
    }
}

/// Parses a human-friendly event date/time string (e.g. `"Tomorrow • 4 am"`, `"Dec 12 • 6:30 pm"`,
/// `"Wed, Dec 16"`, `"2026-12-12 18:30"`) into `(NaiveDate, Option<(hour24, minute)>)`.
pub fn parse_event_datetime(
    when: &str,
    now_local: DateTime<FixedOffset>,
) -> Option<(NaiveDate, Option<(u32, u32)>)> {
    let today = now_local.date_naive();
    let lower = when.to_ascii_lowercase();
    let time_opt = parse_time_of_day(&lower);

    if lower.contains("today") {
        return Some((today, time_opt));
    }
    if lower.contains("tomorrow") {
        return Some((today + ChronoDuration::days(1), time_opt));
    }
    if lower.contains("yesterday") {
        return Some((today - ChronoDuration::days(1), time_opt));
    }

    // ISO YYYY-MM-DD anywhere in string.
    for tok in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        if tok.len() == 10 && tok.as_bytes()[4] == b'-' && tok.as_bytes()[7] == b'-'
            && let Ok(d) = NaiveDate::parse_from_str(tok, "%Y-%m-%d") {
                return Some((d, time_opt));
            }
    }

    // Month name + day number (e.g., "Dec 12", "Oct 17", "August 23").
    let months: [(&str, u32); 12] = [
        ("jan", 1),
        ("feb", 2),
        ("mar", 3),
        ("apr", 4),
        ("may", 5),
        ("jun", 6),
        ("jul", 7),
        ("aug", 8),
        ("sep", 9),
        ("oct", 10),
        ("nov", 11),
        ("dec", 12),
    ];
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    for (i, tok) in tokens.iter().enumerate() {
        for &(m_prefix, m_num) in &months {
            if tok.starts_with(m_prefix) && i + 1 < tokens.len()
                && let Ok(day) = tokens[i + 1].parse::<u32>()
                    && (1..=31).contains(&day) {
                        // Optional explicit year right after day.
                        let year = tokens
                            .get(i + 2)
                            .and_then(|s| s.parse::<i32>().ok())
                            .filter(|&y| (2000..=2100).contains(&y))
                            .unwrap_or_else(|| {
                                let candidate = NaiveDate::from_ymd_opt(today.year(), m_num, day);
                                if let Some(d) = candidate {
                                    // If date is > 180 days in the past, assume next year.
                                    if (today - d).num_days() > 180 {
                                        today.year() + 1
                                    } else {
                                        today.year()
                                    }
                                } else {
                                    today.year()
                                }
                            });
                        if let Some(d) = NaiveDate::from_ymd_opt(year, m_num, day) {
                            return Some((d, time_opt));
                        }
                    }
        }
    }

    // Numeric MM/DD(/YYYY).
    for tok in lower.split_whitespace() {
        let parts: Vec<&str> = tok.split('/').collect();
        if parts.len() >= 2
            && let (Ok(m), Ok(d)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
                let y = parts
                    .get(2)
                    .and_then(|s| s.parse::<i32>().ok())
                    .map(|y| if y < 100 { 2000 + y } else { y })
                    .unwrap_or(today.year());
                if let Some(date) = NaiveDate::from_ymd_opt(y, m, d) {
                    return Some((date, time_opt));
                }
            }
    }

    None
}

/// Extracts an optional `(hour24, minute)` from strings like `"6:30 pm"`, `"4 am"`, `"18:30"`.
fn parse_time_of_day(lower: &str) -> Option<(u32, u32)> {
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != ':')
        .filter(|t| !t.is_empty())
        .collect();
    for (i, tok) in tokens.iter().enumerate() {
        let next = tokens.get(i + 1).copied().unwrap_or("");
        // Case 1: "6:30pm" or "6:30" followed by "pm"/"am" or 24h "18:30"
        if let Some((h_s, rest)) = tok.split_once(':') {
            let (m_s, inline_ampm) = if let Some(s) = rest.strip_suffix("am") {
                (s, Some(false))
            } else if let Some(s) = rest.strip_suffix("pm") {
                (s, Some(true))
            } else {
                (rest, None)
            };
            if let (Ok(mut h), Ok(m)) = (h_s.parse::<u32>(), m_s.parse::<u32>())
                && m < 60 && h <= 23 {
                    let ampm = inline_ampm.or(match next {
                        "am" => Some(false),
                        "pm" => Some(true),
                        _ => None,
                    });
                    if let Some(is_pm) = ampm {
                        if is_pm && h < 12 {
                            h += 12;
                        } else if !is_pm && h == 12 {
                            h = 0;
                        }
                    }
                    return Some((h, m));
                }
        }
        // Case 2: "4pm" / "4am" or "4" followed by "pm"/"am"
        if let Some(s) = tok.strip_suffix("am").or_else(|| tok.strip_suffix("pm")) {
            let is_pm = tok.ends_with("pm");
            if let Ok(mut h) = s.parse::<u32>()
                && (1..=12).contains(&h) {
                    if is_pm && h < 12 {
                        h += 12;
                    } else if !is_pm && h == 12 {
                        h = 0;
                    }
                    return Some((h, 0));
                }
        } else if matches!(next, "am" | "pm")
            && let Ok(mut h) = tok.parse::<u32>()
                && (1..=12).contains(&h) {
                    if next == "pm" && h < 12 {
                        h += 12;
                    } else if next == "am" && h == 12 {
                        h = 0;
                    }
                    return Some((h, 0));
                }
    }
    None
}

/// Computes how close an event's date/time is to `now_local` in `[0.0, 1.0]`, plus an optional
/// short urgency badge (`"NOW"`, `"IN 2H"`, `"TODAY"`, `"TOMORROW"`).
///
/// - `> 72 hours` away -> `0.0` (standard translucent ambient card)
/// - `72 hours -> 0 hours` -> ramps smoothly toward `1.0` (solid high-contrast background)
/// - Happening now (`-3h..=0h`) -> `1.0`
pub fn event_closeness(
    when: &str,
    now_local: DateTime<FixedOffset>,
) -> (f32, Option<String>) {
    let Some((date, time_opt)) = parse_event_datetime(when, now_local) else {
        return (0.0, None);
    };
    let naive_time = time_opt
        .and_then(|(h, m)| NaiveTime::from_hms_opt(h, m, 0))
        .unwrap_or_else(|| NaiveTime::from_hms_opt(9, 0, 0).unwrap_or_default());
    let naive_dt = date.and_time(naive_time);
    let now_naive = now_local.naive_local();
    let diff_mins = (naive_dt - now_naive).num_minutes() as f32;
    let hours = diff_mins / 60.0;

    if hours < -4.0 {
        return (0.0, None);
    }
    if hours <= 0.5 {
        return (1.0, Some("NOW".to_owned()));
    }
    if hours >= 72.0 {
        return (0.0, None);
    }

    // Smooth non-linear ramp: subtle at 72h, clearly solid inside 24h, max high-contrast near 0h.
    let t = (1.0 - (hours / 72.0)).clamp(0.0, 1.0);
    let closeness = t.powf(1.45);
    let badge = if hours < 1.0 {
        Some(format!("IN {}M", (diff_mins.max(1.0)) as i32))
    } else if hours < 12.0 {
        Some(format!("IN {}H", hours.round() as i32))
    } else if date == now_local.date_naive() {
        Some("TODAY".to_owned())
    } else if date == now_local.date_naive() + ChronoDuration::days(1) {
        Some("TOMORROW".to_owned())
    } else {
        None
    };
    (closeness, badge)
}

/// Moves the current view one period in `dir` (-1 = previous, +1 = next),
/// keeping the visible date stable across the shift.
fn step_view(state: &mut CalendarModalState, today: NaiveDate, dir: i32) {
    let view = state.view;
    if view == CalView::Week {
        state.week_offset += dir as i64;
        state.focus = None;
    } else {
        let d = state.focus.unwrap_or(today);
        state.focus = Some(match view {
            CalView::Day => d + ChronoDuration::days(dir as i64),
            CalView::Month => cal_dates::shift_months(d, dir),
            CalView::Year => cal_dates::shift_years(d, dir),
            CalView::Week => d,
        });
    }
}

/// Advances the horizontal swipe/drag gesture from this frame's pointer state.
///
/// Returns `Some(Swipe::Prev)` / `Some(Swipe::Next)` on the frame the primary
/// button is released after a committed drag, `None` otherwise (including a
/// short drag, which springs back).
fn update_swipe(ctx: &egui::Context, state: &mut CalendarModalState) -> Option<cal_dates::Swipe> {
    // Swiping is off while the event editor is open.
    if state.editor.is_some() {
        state.drag = SwipeDrag::default();
        return None;
    }

    let pressed = ctx.input(|i| i.pointer.button_down(PointerButton::Primary));
    let pos = ctx.input(|i| i.pointer.latest_pos());

    match state.drag.phase {
        DragPhase::Idle => {
            if pressed
                && let Some(p) = pos
            {
                // Only the body region swipes; the header keeps its buttons.
                if p.y >= SWIPE_BODY_TOP_PX {
                    state.drag.origin = p;
                    state.drag.phase = DragPhase::Pending;
                }
            }
        }
        DragPhase::Pending => {
            if !pressed {
                state.drag.phase = DragPhase::Idle;
            } else if let Some(p) = pos {
                let dx = p.x - state.drag.origin.x;
                let dy = p.y - state.drag.origin.y;
                // Horizontal-dominant drags engage as a swipe; mostly-vertical
                // drags stay with the list/scroll area and never navigate.
                if dx.abs() > SWIPE_ENGAGE_PX && dx.abs() > dy.abs() {
                    state.drag.phase = DragPhase::Dragging;
                    state.drag.offset = dx.clamp(-SWIPE_MAX_OFFSET_PX, SWIPE_MAX_OFFSET_PX);
                }
            }
        }
        DragPhase::Dragging => {
            if !pressed {
                let mut decision = None;
                if let Some(p) = pos {
                    let dx = p.x - state.drag.origin.x;
                    let dy = p.y - state.drag.origin.y;
                    decision = Some(cal_dates::swipe_decision(dx, dy));
                }
                // A committed swipe replaces the content with the new period;
                // flip the released offset so the new period slides in from the
                // side it travels from (left-swipe -> in from the right,
                // right-swipe -> in from the left). A short swipe keeps its
                // offset and springs back.
                if matches!(
                    decision,
                    Some(cal_dates::Swipe::Prev) | Some(cal_dates::Swipe::Next)
                ) {
                    state.drag.offset = -state.drag.offset;
                }
                // Settle: content animates from its released offset back to
                // rest; animation continues while frames are requested.
                state.drag.phase = DragPhase::Settling;
                return decision;
            } else if let Some(p) = pos {
                let dx = p.x - state.drag.origin.x;
                state.drag.offset = dx.clamp(-SWIPE_MAX_OFFSET_PX, SWIPE_MAX_OFFSET_PX);
            }
        }
        DragPhase::Settling => {
            if pressed && pos.is_some_and(|p| p.y >= SWIPE_BODY_TOP_PX) {
                // A new press interrupts the settle and starts a fresh gesture.
                state.drag.origin = pos.unwrap();
                state.drag.phase = DragPhase::Pending;
                state.drag.offset = 0.0;
            } else if state.drag.offset.abs() <= SETTLE_EPSILON_PX {
                state.drag.phase = DragPhase::Idle;
                state.drag.offset = 0.0;
            } else {
                state.drag.offset *= SETTLE_EASING;
                ctx.request_repaint();
            }
        }
    }
    None
}

/// Renders the fullscreen Skylight-style 4x2 week calendar view and inline event editor.
///
/// Returns `true` if the user added, edited, or deleted an event (caller should persist
/// `widgets.json`).
pub fn draw_calendar_fullscreen(
    ctx: &egui::Context,
    state: &mut CalendarModalState,
    events: &mut Vec<UpcomingItem>,
    now_local: DateTime<FixedOffset>,
) -> bool {
    if !state.open {
        return false;
    }

    let mut changed = false;
    let screen = ctx.screen_rect();
    let today = now_local.date_naive();

    // Horizontal swipe/drag gesture: on release, move prev/next period.
    if let Some(decision) = update_swipe(ctx, state) {
        match decision {
            cal_dates::Swipe::Prev => step_view(state, today, -1),
            cal_dates::Swipe::Next => step_view(state, today, 1),
            cal_dates::Swipe::None => {}
        }
    }

    let view = state.view;
    let week_start = today + ChronoDuration::days(state.week_offset * 7);
    let week_end = week_start + ChronoDuration::days(6);
    let next_week_start = week_start + ChronoDuration::days(7);
    let next_week_end = next_week_start + ChronoDuration::days(6);
    // Date currently in view; preserved across view switches.
    let focus = state.focus.unwrap_or(week_start);
    // Show the "Today" pill whenever we are not looking at today.
    let off_today = if view == CalView::Week {
        state.week_offset != 0
    } else {
        focus != today
    };
    // Per-view navigation label in the < > pill.
    let range_lbl = match view {
        CalView::Day => focus.format("%a, %b %d").to_string(),
        CalView::Week => format!(
            "{} {} - {} {}",
            week_start.format("%b"),
            week_start.day(),
            week_end.format("%b"),
            week_end.day()
        ),
        CalView::Month => focus.format("%B %Y").to_string(),
        CalView::Year => focus.year().to_string(),
    };

    egui::Area::new(egui::Id::new("w_calendar_fullscreen"))
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let bg_rect = Rect::from_min_size(Pos2::ZERO, screen.size());
            ui.painter()
                .rect_filled(bg_rect, Rounding::ZERO, Color32::from_rgb(245, 247, 250));

            Frame::none()
                .fill(Color32::from_rgb(245, 247, 250))
                .inner_margin(Margin::symmetric(28.0, 20.0))
                .show(ui, |ui| {
                    ui.set_min_size(screen.size() - Vec2::new(56.0, 40.0));
                    ui.set_max_size(screen.size() - Vec2::new(56.0, 40.0));

                    // --- Top Header Bar (row 1: date/time + Close/Today) ---
                    ui.horizontal(|ui| {
                        let date_hdr = now_local.format("%B %d").to_string();
                        let hour12 = now_local.hour12().1;
                        let ampm = if now_local.hour12().0 { "PM" } else { "AM" };
                        let time_hdr = format!("{hour12:02}:{:02} {ampm}", now_local.minute());

                        ui.label(
                            RichText::new(date_hdr)
                                .size(34.0)
                                .strong()
                                .color(Color32::from_rgb(17, 24, 39)),
                        );
                        ui.label(
                            RichText::new("  |  ")
                                .size(30.0)
                                .color(Color32::from_rgb(156, 163, 175)),
                        );
                        ui.label(
                            RichText::new(time_hdr)
                                .size(34.0)
                                .color(Color32::from_rgb(31, 41, 55)),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            // Close button
                            if light_pill_btn(
                                ui,
                                "Close",
                                Color32::from_rgb(30, 41, 59),
                                Color32::WHITE,
                                96.0,
                                42.0,
                            ) {
                                state.close();
                            }
                            ui.add_space(10.0);

                            // Today jump pill (when browsing another date)
                            if off_today
                                && light_pill_btn(
                                    ui,
                                    "Today",
                                    Color32::from_rgb(219, 234, 254),
                                    Color32::from_rgb(29, 78, 216),
                                    88.0,
                                    42.0,
                                )
                            {
                                state.focus = Some(today);
                                state.week_offset = 0;
                            }
                        });
                    });

                    // Explicit breathing room between header rows 1 and 2 so
                    // the gap is intentional, not incidental layout spacing.
                    ui.add_space(8.0);

                    // --- Header row 2: view switcher + period navigation ---
                    ui.horizontal(|ui| {
                        // View switcher: Day / Week / Month / Year pills
                        Frame::none()
                            .fill(Color32::WHITE)
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(209, 213, 219)))
                            .rounding(Rounding::same(21.0))
                            .inner_margin(Margin::symmetric(6.0, 4.0))
                            .show(ui, |ui| {
                                ui.with_layout(
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        for v in CalView::ALL {
                                            let active = v == view;
                                            let btn = egui::Button::new(
                                                RichText::new(v.label())
                                                    .size(15.0)
                                                    .strong()
                                                    .color(if active {
                                                        Color32::WHITE
                                                    } else {
                                                        Color32::from_rgb(55, 65, 81)
                                                    }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgb(59, 130, 246)
                                            } else {
                                                Color32::TRANSPARENT
                                            })
                                            .rounding(Rounding::same(15.0))
                                            .min_size(Vec2::new(72.0, 34.0));
                                            if ui.add(btn).clicked() && !active {
                                                state.view = v;
                                                match v {
                                                    // Honour the date being looked at.
                                                    CalView::Week => {
                                                        let f = state.focus.unwrap_or(week_start);
                                                        state.week_offset = cal_dates::week_offset_for(today, f);
                                                        state.focus = None;
                                                    }
                                                    _ => {
                                                        if state.focus.is_none() {
                                                            state.focus = Some(week_start);
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    },
                                );
                            });

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            // Period navigation pill: < range >
                            // The frame's content ui inherits this right-to-left
                            // layout; a left-to-right child inside it would make
                            // the frame's min_rect span the whole row (egui unions
                            // the RTL seed at the right edge with the child packed
                            // from the left). Adding the widgets directly in
                            // right-to-left order (">", label, "<") keeps the pill
                            // content-width while it reads "< range >".
                            Frame::none()
                                .fill(Color32::WHITE)
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(209, 213, 219)))
                                .rounding(Rounding::same(21.0))
                                .inner_margin(Margin::symmetric(10.0, 4.0))
                                .show(ui, |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("  >  ")
                                                    .size(18.0)
                                                    .strong()
                                                    .color(Color32::from_rgb(55, 65, 81)),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        step_view(state, today, 1);
                                    }
                                    ui.label(
                                        RichText::new(&range_lbl)
                                            .size(17.0)
                                            .strong()
                                            .color(Color32::from_rgb(31, 41, 55)),
                                    );
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("  <  ")
                                                    .size(18.0)
                                                    .strong()
                                                    .color(Color32::from_rgb(55, 65, 81)),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        step_view(state, today, -1);
                                    }
                                });
                        });
                    });

                    ui.add_space(12.0);

                    // Body region; follows the finger horizontally during a swipe drag.
                    let mut body_rect = ui.available_rect_before_wrap();
                    body_rect = body_rect.translate(Vec2::new(state.drag.offset, 0.0));
                    let body_builder = egui::UiBuilder::new().max_rect(body_rect);
                    ui.allocate_new_ui(body_builder, |ui| {

                    if view == CalView::Day {
                        // --- Day view: list of the focused day's events ---
                        let mut open_editor_for: Option<EventEditor> = None;
                        let mut day_indices: Vec<usize> = Vec::new();
                        for (idx, ev) in events.iter().enumerate() {
                            if let Some((d, _)) = parse_event_datetime(&ev.when, now_local)
                                && d == focus
                            {
                                day_indices.push(idx);
                            }
                        }

                        let avail = ui.available_size();
                        let card_w = avail.x;
                        let card_h = avail.y;
                        let inner_w = card_w - 32.0;

                        Frame::none()
                            .fill(Color32::WHITE)
                            .stroke(Stroke::new(
                                1.0_f32,
                                Color32::from_rgb(226, 232, 240),
                            ))
                            .rounding(Rounding::same(14.0))
                            .inner_margin(Margin::symmetric(16.0, 14.0))
                            .show(ui, |ui| {
                                ui.set_min_size(Vec2::new(card_w - 32.0, card_h - 28.0));
                                ui.set_max_size(Vec2::new(card_w - 32.0, card_h - 28.0));
                                ui.vertical(|ui| {
                                    ui.set_width(inner_w);
                                    // Header: weekday + date + "+" add button
                                    ui.horizontal(|ui| {
                                        let is_today = focus == today;
                                        if is_today {
                                            Frame::none()
                                                .fill(Color32::from_rgb(59, 130, 246))
                                                .rounding(Rounding::same(16.0))
                                                .inner_margin(Margin::symmetric(10.0, 2.0))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(focus.format("%a").to_string())
                                                            .size(22.0)
                                                            .strong()
                                                            .color(Color32::WHITE),
                                                    );
                                                });
                                        } else {
                                            ui.label(
                                                RichText::new(focus.format("%a").to_string())
                                                    .size(22.0)
                                                    .strong()
                                                    .color(Color32::from_rgb(55, 65, 81)),
                                            );
                                        }
                                        ui.add_space(10.0);
                                        ui.label(
                                            RichText::new(focus.format("%b %d, %Y").to_string())
                                                .size(24.0)
                                                .strong()
                                                .color(Color32::from_rgb(17, 24, 39)),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                let cnt_lbl = if day_indices.len() == 1 {
                                                    "1 event".to_owned()
                                                } else {
                                                    format!("{} events", day_indices.len())
                                                };
                                                ui.label(
                                                    RichText::new(cnt_lbl)
                                                        .size(13.0)
                                                        .color(Color32::from_rgb(107, 114, 128)),
                                                );
                                                ui.add_space(6.0);
                                                let add_btn = egui::Button::new(
                                                    RichText::new("+")
                                                        .size(18.0)
                                                        .strong()
                                                        .color(Color32::from_rgb(75, 85, 99)),
                                                )
                                                .fill(Color32::from_rgb(243, 244, 246))
                                                .rounding(Rounding::same(14.0))
                                                .min_size(Vec2::splat(28.0));
                                                if ui.add(add_btn).clicked() {
                                                    open_editor_for = Some(EventEditor {
                                                        index: None,
                                                        when: focus
                                                            .format("%a, %b %d")
                                                            .to_string(),
                                                        title: String::new(),
                                                        subtitle: String::new(),
                                                        badge: "calendar".to_owned(),
                                                        active_field: EditorField::Title,
                                                        shift: false,
                                                    });
                                                }
                                            },
                                        );
                                    });

                                    ui.add_space(12.0);

                                    // Event list
                                    ScrollArea::vertical()
                                        .id_salt("cal_day_view_scroll")
                                        .max_height(card_h - 96.0)
                                        .show(ui, |ui| {
                                            ui.set_width(inner_w);
                                            if day_indices.is_empty() {
                                                ui.add_space(36.0);
                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        RichText::new("No events on this day")
                                                            .size(15.0)
                                                            .color(Color32::from_rgb(
                                                                156, 163, 175,
                                                            )),
                                                    );
                                                });
                                            } else {
                                                for &ev_idx in &day_indices {
                                                    let ev = &events[ev_idx];
                                                    let (fill, stripe) = EVENT_PALETTE
                                                        [ev_idx % EVENT_PALETTE.len()];
                                                    let highlighted = state
                                                        .highlight_title
                                                        .as_deref()
                                                        .is_some_and(|h| h == ev.title);
                                                    if draw_event_pill(
                                                        ui,
                                                        ev,
                                                        fill,
                                                        stripe,
                                                        inner_w,
                                                        highlighted,
                                                    ) {
                                                        open_editor_for = Some(EventEditor {
                                                            index: Some(ev_idx),
                                                            when: ev.when.clone(),
                                                            title: ev.title.clone(),
                                                            subtitle: ev.subtitle.clone(),
                                                            badge: ev.badge.clone(),
                                                            active_field: EditorField::Title,
                                                            shift: false,
                                                        });
                                                    }
                                                    ui.add_space(8.0);
                                                }
                                            }
                                        });
                                });
                            });

                        if let Some(ed) = open_editor_for {
                            state.editor = Some(ed);
                        }
                    } else if view == CalView::Month {
                        // --- Month view: 7x6 grid of the focused month ---
                        let month_start_date = cal_dates::month_start(focus);
                        let leading = cal_dates::weekday_mon0(month_start_date) as usize;
                        let n_days =
                            cal_dates::days_in_month(focus.year(), focus.month()) as usize;

                        // Bucket event indices by day-of-month within the focused month.
                        let mut day_events: Vec<Vec<usize>> = vec![Vec::new(); 31];
                        for (idx, ev) in events.iter().enumerate() {
                            if let Some((d, _)) = parse_event_datetime(&ev.when, now_local)
                                && d.year() == focus.year()
                                && d.month() == focus.month()
                            {
                                day_events[(d.day() - 1) as usize].push(idx);
                            }
                        }

                        let avail = ui.available_size();
                        let gap = 10.0_f32;
                        let cell_w = ((avail.x - gap * 6.0) / 7.0).max(120.0);
                        let cell_h = ((avail.y - 34.0 - gap * 5.0) / 6.0).max(64.0);

                        // Weekday header (Monday first).
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for col in 0..7 {
                                ui.allocate_ui(Vec2::new(cell_w, 30.0), |ui| {
                                    ui.set_width(cell_w);
                                    ui.centered_and_justified(|ui| {
                                        ui.label(
                                            RichText::new(
                                                ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
                                                    [col],
                                            )
                                            .size(14.0)
                                            .strong()
                                            .color(Color32::from_rgb(107, 114, 128)),
                                        );
                                    });
                                });
                            }
                        });

                        // Pending day tapped inside a cell (applied after the grid draws).
                        let mut pending_day: Option<NaiveDate> = None;

                        for row in 0..6 {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for col in 0..7 {
                                    let offset = row * 7 + col;
                                    let day_num = offset + 1 - leading as i32;
                                    if day_num < 1 || day_num > n_days as i32 {
                                        // Out-of-month padding cell.
                                        Frame::none()
                                            .fill(Color32::from_rgb(240, 243, 247))
                                            .rounding(Rounding::same(14.0))
                                            .show(ui, |ui| {
                                                ui.set_min_size(Vec2::new(cell_w, cell_h));
                                                ui.set_max_size(Vec2::new(cell_w, cell_h));
                                            });
                                        continue;
                                    }
                                    let day = day_num as usize;
                                    let day_date =
                                        month_start_date + ChronoDuration::days(day as i64 - 1);
                                    let is_today = day_date == today;
                                    let ev_indices = day_events[day - 1].clone();

                                    Frame::none()
                                        .fill(Color32::WHITE)
                                        .stroke(Stroke::new(
                                            if is_today { 2.0_f32 } else { 1.0_f32 },
                                            if is_today {
                                                Color32::from_rgb(59, 130, 246)
                                            } else {
                                                Color32::from_rgb(226, 232, 240)
                                            },
                                        ))
                                        .rounding(Rounding::same(14.0))
                                        .inner_margin(Margin::symmetric(10.0, 8.0))
                                        .show(ui, |ui| {
                                            let (cell_rect, resp) = ui.allocate_at_least(
                                                Vec2::new(cell_w - 20.0, cell_h - 16.0),
                                                Sense::click(),
                                            );
                                            ui.allocate_new_ui(
                                                egui::UiBuilder::new().max_rect(cell_rect),
                                                |ui| {
                                                ui.vertical(|ui| {
                                                    // Day number (today gets the blue pill).
                                                    ui.horizontal(|ui| {
                                                        if is_today {
                                                            Frame::none()
                                                                .fill(Color32::from_rgb(
                                                                    59, 130, 246,
                                                                ))
                                                                .rounding(Rounding::same(13.0))
                                                                .inner_margin(Margin::symmetric(
                                                                    7.0, 1.0,
                                                                ))
                                                                .show(ui, |ui| {
                                                                    ui.label(
                                                                        RichText::new(format!(
                                                                            "{}",
                                                                            day
                                                                        ))
                                                                        .size(15.0)
                                                                        .strong()
                                                                        .color(Color32::WHITE),
                                                                    );
                                                                });
                                                        } else {
                                                            ui.label(
                                                                RichText::new(format!("{}", day))
                                                                    .size(16.0)
                                                                    .strong()
                                                                    .color(Color32::from_rgb(
                                                                        55, 65, 81,
                                                                    )),
                                                            );
                                                        }
                                                    });
                                                    ui.add_space(4.0);
                                                    // Up to 3 event dots + titles.
                                                    for &ev_idx in ev_indices.iter().take(3) {
                                                        let ev = &events[ev_idx];
                                                        let (fill, _) = EVENT_PALETTE
                                                            [ev_idx % EVENT_PALETTE.len()];
                                                        ui.horizontal(|ui| {
                                                            let (dot_rect, _) = ui
                                                                .allocate_exact_size(
                                                                    Vec2::splat(9.0),
                                                                    Sense::hover(),
                                                                );
                                                            ui.painter().circle_filled(
                                                                dot_rect.center(),
                                                                4.5,
                                                                fill,
                                                            );
                                                            ui.add_space(4.0);
                                                            let title = ev.title.trim();
                                                            let shown = if title.chars().count()
                                                                > 14
                                                            {
                                                                format!(
                                                                    "{}…",
                                                                    title.chars().take(13).collect::<String>()
                                                                )
                                                            } else {
                                                                title.to_owned()
                                                            };
                                                            ui.label(
                                                                RichText::new(shown)
                                                                    .size(10.0)
                                                                    .color(Color32::from_rgb(
                                                                        75, 85, 99,
                                                                    )),
                                                            );
                                                        });
                                                    }
                                                    if ev_indices.len() > 3 {
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "+{} more",
                                                                ev_indices.len() - 3
                                                            ))
                                                            .size(9.0)
                                                            .color(Color32::from_rgb(
                                                                156, 163, 175,
                                                            )),
                                                        );
                                                    }
                                                });
                                            });
                                            if resp.clicked() {
                                                pending_day = Some(day_date);
                                            }
                                        });
                                }
                            });
                        }

                        if let Some(d) = pending_day {
                            state.focus = Some(d);
                            state.view = CalView::Day;
                        }
                    } else if view == CalView::Year {
                        // --- Year view: 4x3 grid of month cards; each card shows the
                        // month name on its own line at the top and the day grid below,
                        // using the full card width. Today gets a light-blue highlight
                        // (numbers stay readable); days with events get a coloured dot
                        // under the number; the current month gets a blue border and a
                        // blue name. ---
                        let year = focus.year();

                        // Bucket event indices per (month, day) within the focused year.
                        let mut month_day_events: [[Vec<usize>; 31]; 12] = Default::default();
                        for (idx, ev) in events.iter().enumerate() {
                            if let Some((d, _)) = parse_event_datetime(&ev.when, now_local)
                                && d.year() == year
                            {
                                let m = (d.month() as usize) - 1;
                                let day = (d.day() as usize).min(31);
                                month_day_events[m][day - 1].push(idx);
                            }
                        }

                        let avail = ui.available_size();
                        let gap = 12.0_f32;
                        let cell_w = ((avail.x - gap * 3.0) / 4.0).max(180.0);
                        let cell_h = ((avail.y - gap * 2.0) / 3.0).max(150.0);

                        // Pending month tapped inside a cell (applied after the grid draws).
                        let mut pending_month: Option<u32> = None;

                        for row in 0..3 {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for col in 0..4 {
                                    let month = (row * 4 + col + 1) as u32;
                                    let month_start =
                                        cal_dates::month_start(NaiveDate::from_ymd_opt(
                                            year, month, 1,
                                        ).expect("valid date"));
                                    let is_current_month = year == today.year()
                                        && month == today.month();

                                    Frame::none()
                                        .fill(Color32::WHITE)
                                        .stroke(Stroke::new(
                                            if is_current_month { 2.0_f32 } else { 1.0_f32 },
                                            if is_current_month {
                                                Color32::from_rgb(59, 130, 246)
                                            } else {
                                                Color32::from_rgb(226, 232, 240)
                                            },
                                        ))
                                        .rounding(Rounding::same(14.0))
                                        .inner_margin(Margin::symmetric(12.0, 10.0))
                                        .show(ui, |ui| {
                                            let (cell_rect, resp) = ui.allocate_at_least(
                                                Vec2::new(cell_w - 24.0, cell_h - 20.0),
                                                Sense::click(),
                                            );
                                            // Month name at the top of the card, centred,
                                            // on its own line above the day grid. Drawn
                                            // with the painter at an explicit position so
                                            // it cannot drift into the grid.
                                            let inner_w = cell_rect.width();
                                            ui.painter().text(
                                                Pos2::new(
                                                    cell_rect.min.x + inner_w / 2.0,
                                                    cell_rect.min.y + 13.0,
                                                ),
                                                Align2::CENTER_CENTER,
                                                month_start.format("%B").to_string(),
                                                egui::FontId::new(
                                                    15.0,
                                                    egui::FontFamily::Proportional,
                                                ),
                                                if is_current_month {
                                                    Color32::from_rgb(37, 99, 235)
                                                } else {
                                                    Color32::from_rgb(55, 65, 81)
                                                },
                                            );
                                            // Day grid below the name, spanning the full
                                            // card width. The bottom-right (December) card
                                            // keeps its grid clear of the round "+" FAB in
                                            // the screen corner.
                                            let grid_top = cell_rect.min.y + 28.0;
                                            let mut grid_right = cell_rect.max.x;
                                            let mut grid_bottom = cell_rect.max.y;
                                            if row == 2 && col == 3 {
                                                grid_right -= 64.0;
                                                grid_bottom -= 48.0;
                                            }
                                            let grid_w =
                                                (grid_right - cell_rect.min.x).max(0.0);
                                            let grid_h =
                                                (grid_bottom - grid_top).max(0.0);
                                            let n_days = cal_dates::days_in_month(
                                                year, month,
                                            ) as usize;
                                            let leading = cal_dates::weekday_mon0(
                                                month_start,
                                            ) as usize;
                                            let n_rows =
                                                (leading + n_days).div_ceil(7).max(4);
                                            let cell_wd = grid_w / 7.0;
                                            let cell_ht =
                                                (grid_h / n_rows as f32).clamp(12.0, 30.0);
                                            let day_font = egui::FontId::new(
                                                (cell_ht * 0.5).clamp(10.0, 14.0),
                                                egui::FontFamily::Proportional,
                                            );
                                            let start_y = grid_top
                                                + ((grid_h - cell_ht * n_rows as f32)
                                                    / 2.0)
                                                .max(0.0);
                                            for r in 0..n_rows {
                                                for c in 0..7 {
                                                    let day_num = r as i32 * 7
                                                        + c
                                                        + 1
                                                        - leading as i32;
                                                    if day_num < 1
                                                        || day_num > n_days as i32
                                                    {
                                                        continue;
                                                    }
                                                    let d = day_num as usize;
                                                    let day_date = month_start
                                                        + ChronoDuration::days(
                                                            d as i64 - 1,
                                                        );
                                                    let is_today = day_date == today;
                                                    let ev_stripe = month_day_events
                                                        [month as usize - 1]
                                                        [d - 1]
                                                        .first()
                                                        .map(|&idx| {
                                                            let (_, stripe) = EVENT_PALETTE
                                                                [idx
                                                                    % EVENT_PALETTE
                                                                        .len()];
                                                            stripe
                                                        });
                                                    let x = cell_rect.min.x
                                                        + c as f32 * cell_wd;
                                                    let y =
                                                        start_y + r as f32 * cell_ht;
                                                    let center = Pos2::new(
                                                        x + cell_wd / 2.0,
                                                        y + cell_ht / 2.0,
                                                    );
                                                    let cell = Rect::from_center_size(
                                                        center,
                                                        Vec2::new(
                                                            cell_wd - 2.0,
                                                            cell_ht - 1.0,
                                                        ),
                                                    );
                                                    if is_today {
                                                        // Light-blue highlight; the number
                                                        // stays readable.
                                                        ui.painter().rect_filled(
                                                            cell,
                                                            Rounding::same(4.0),
                                                            Color32::from_rgb(
                                                                219, 234, 254,
                                                            ),
                                                        );
                                                    }
                                                    let num_y = if ev_stripe.is_some() {
                                                        center.y - 2.0
                                                    } else {
                                                        center.y
                                                    };
                                                    ui.painter().text(
                                                        Pos2::new(center.x, num_y),
                                                        Align2::CENTER_CENTER,
                                                        d.to_string(),
                                                        day_font.clone(),
                                                        if is_today {
                                                            Color32::from_rgb(
                                                                30, 64, 175,
                                                            )
                                                        } else {
                                                            Color32::from_rgb(
                                                                75, 85, 99,
                                                            )
                                                        },
                                                    );
                                                    if let Some(stripe) = ev_stripe {
                                                        // Coloured dot under the number
                                                        // marks event days.
                                                        ui.painter().circle_filled(
                                                            Pos2::new(
                                                                center.x,
                                                                center.y
                                                                    + cell_ht
                                                                        / 2.0
                                                                    - 3.0,
                                                            ),
                                                            2.0,
                                                            stripe,
                                                        );
                                                    }
                                                }
                                            }
                                            if resp.clicked() {
                                                pending_month = Some(month);
                                            }
                                        });
                                }
                            });
                        }

                        if let Some(m) = pending_month {
                            state.focus = Some(NaiveDate::from_ymd_opt(year, m, 1)
                                .expect("valid date"));
                            state.view = CalView::Month;
                        }
                    } else {

                    // --- 4x2 Week Grid ---
                    let avail = ui.available_size();
                    let col_gap = 14.0_f32;
                    let row_gap = 14.0_f32;
                    let cell_w = ((avail.x - col_gap * 3.0) / 4.0).max(200.0);
                    let cell_h = ((avail.y - row_gap) / 2.0).max(200.0);

                    // Pre-bucket events into the 7 visible days + next week count.
                    let mut day_buckets: [Vec<usize>; 7] = Default::default();
                    let mut unscheduled: Vec<usize> = Vec::new();
                    let mut next_week_count: usize = 0;

                    for (idx, ev) in events.iter().enumerate() {
                        if let Some((d, _)) = parse_event_datetime(&ev.when, now_local) {
                            let delta = (d - week_start).num_days();
                            if (0..7).contains(&delta) {
                                day_buckets[delta as usize].push(idx);
                            } else if (7..14).contains(&delta) {
                                next_week_count += 1;
                            }
                        } else if state.week_offset == 0 {
                            unscheduled.push(idx);
                        }
                    }
                    // Show undated events on today's card so nothing is ever hidden.
                    day_buckets[0].extend(unscheduled);

                    let mut open_editor_for: Option<EventEditor> = None;

                    for row in 0..2 {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            for col in 0..4 {
                                let cell_idx = row * 4 + col;
                                if cell_idx < 7 {
                                    let day_date = week_start + ChronoDuration::days(cell_idx as i64);
                                    let is_today = day_date == today;
                                    let indices = &day_buckets[cell_idx];

                                    Frame::none()
                                        .fill(Color32::WHITE)
                                        .stroke(Stroke::new(
                                            if is_today { 2.0_f32 } else { 1.0_f32 },
                                            if is_today {
                                                Color32::from_rgb(59, 130, 246)
                                            } else {
                                                Color32::from_rgb(226, 232, 240)
                                            },
                                        ))
                                        .rounding(Rounding::same(14.0))
                                        .inner_margin(Margin::symmetric(14.0, 12.0))
                                        .show(ui, |ui| {
                                            ui.set_min_size(Vec2::new(cell_w - 28.0, cell_h - 24.0));
                                            ui.set_max_size(Vec2::new(cell_w - 28.0, cell_h - 24.0));
                                            ui.vertical(|ui| {
                                                ui.set_width(cell_w - 28.0);
                                                // Day card header: "Sat (23)   2 events  +"
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(day_date.format("%a").to_string())
                                                            .size(22.0)
                                                            .strong()
                                                            .color(Color32::from_rgb(17, 24, 39)),
                                                    );
                                                    if is_today {
                                                        Frame::none()
                                                            .fill(Color32::from_rgb(59, 130, 246))
                                                            .rounding(Rounding::same(16.0))
                                                            .inner_margin(Margin::symmetric(9.0, 2.0))
                                                            .show(ui, |ui| {
                                                                ui.label(
                                                                    RichText::new(format!(
                                                                        "{}",
                                                                        day_date.day()
                                                                    ))
                                                                    .size(20.0)
                                                                    .strong()
                                                                    .color(Color32::WHITE),
                                                                );
                                                            });
                                                    } else {
                                                        ui.label(
                                                            RichText::new(format!("{}", day_date.day()))
                                                                .size(22.0)
                                                                .strong()
                                                                .color(Color32::from_rgb(55, 65, 81)),
                                                        );
                                                    }

                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            // Per-day "+" button
                                                            let add_btn = egui::Button::new(
                                                                RichText::new("+")
                                                                    .size(18.0)
                                                                    .strong()
                                                                    .color(Color32::from_rgb(
                                                                        75, 85, 99,
                                                                    )),
                                                            )
                                                            .fill(Color32::from_rgb(243, 244, 246))
                                                            .rounding(Rounding::same(14.0))
                                                            .min_size(Vec2::splat(28.0));
                                                            if ui.add(add_btn).clicked() {
                                                                open_editor_for = Some(EventEditor {
                                                                    index: None,
                                                                    when: day_date
                                                                        .format("%a, %b %d")
                                                                        .to_string(),
                                                                    title: String::new(),
                                                                    subtitle: String::new(),
                                                                    badge: "calendar".to_owned(),
                                                                    active_field: EditorField::Title,
                                                                    shift: false,
                                                                });
                                                            }
                                                            ui.add_space(6.0);
                                                            let cnt_lbl = if indices.len() == 1 {
                                                                "1 event".to_owned()
                                                            } else {
                                                                format!("{} events", indices.len())
                                                            };
                                                            ui.label(
                                                                RichText::new(cnt_lbl)
                                                                    .size(13.0)
                                                                    .color(Color32::from_rgb(
                                                                        107, 114, 128,
                                                                    )),
                                                            );
                                                        },
                                                    );
                                                });

                                                ui.add_space(10.0);

                                                // Scrollable event pills inside the day card
                                                ScrollArea::vertical()
                                                    .id_salt(("cal_day_scroll", cell_idx))
                                                    .max_height(cell_h - 80.0)
                                                    .show(ui, |ui| {
                                                        ui.set_width(cell_w - 30.0);
                                                        if indices.is_empty() {
                                                            ui.add_space(36.0);
                                                            ui.vertical_centered(|ui| {
                                                                ui.label(
                                                                    RichText::new("No events")
                                                                        .size(14.0)
                                                                        .color(Color32::from_rgb(
                                                                            156, 163, 175,
                                                                        )),
                                                                );
                                                            });
                                                        } else {
                                                            for &ev_idx in indices {
                                                                let ev = &events[ev_idx];
                                                                let (fill, stripe) = EVENT_PALETTE
                                                                    [ev_idx % EVENT_PALETTE.len()];
                                                                let highlighted = state
                                                                    .highlight_title
                                                                    .as_deref()
                                                                    .is_some_and(|h| h == ev.title);
                                                                if draw_event_pill(
                                                                    ui,
                                                                    ev,
                                                                    fill,
                                                                    stripe,
                                                                    cell_w - 32.0,
                                                                    highlighted,
                                                                ) {
                                                                    open_editor_for =
                                                                        Some(EventEditor {
                                                                            index: Some(ev_idx),
                                                                            when: ev.when.clone(),
                                                                            title: ev.title.clone(),
                                                                            subtitle: ev
                                                                                .subtitle
                                                                                .clone(),
                                                                            badge: ev.badge.clone(),
                                                                            active_field:
                                                                                EditorField::Title,
                                                                            shift: false,
                                                                        });
                                                                }
                                                                ui.add_space(7.0);
                                                            }
                                                        }
                                                    });
                                            });
                                        });
                                } else {
                                    // Cell 7: "Next Week" summary & quick jump card
                                    Frame::none()
                                        .fill(Color32::WHITE)
                                        .stroke(Stroke::new(
                                            1.0_f32,
                                            Color32::from_rgb(226, 232, 240),
                                        ))
                                        .rounding(Rounding::same(14.0))
                                        .inner_margin(Margin::symmetric(14.0, 12.0))
                                        .show(ui, |ui| {
                                            ui.set_min_size(Vec2::new(cell_w - 28.0, cell_h - 24.0));
                                            ui.set_max_size(Vec2::new(cell_w - 28.0, cell_h - 24.0));
                                            ui.vertical(|ui| {
                                                ui.set_width(cell_w - 28.0);
                                                ui.label(
                                                    RichText::new("Next Week")
                                                        .size(22.0)
                                                        .strong()
                                                        .color(Color32::from_rgb(17, 24, 39)),
                                                );
                                                ui.add_space(70.0);
                                                ui.vertical_centered(|ui| {
                                                    let nw_lbl = format!(
                                                        "{} {} - {} {}",
                                                        next_week_start.format("%b"),
                                                        next_week_start.day(),
                                                        next_week_end.format("%b"),
                                                        next_week_end.day()
                                                    );
                                                    ui.label(
                                                        RichText::new(nw_lbl)
                                                            .size(20.0)
                                                            .color(Color32::from_rgb(75, 85, 99)),
                                                    );
                                                    ui.add_space(6.0);
                                                    let cnt = if next_week_count == 1 {
                                                        "1 scheduled event".to_owned()
                                                    } else {
                                                        format!("{next_week_count} scheduled events")
                                                    };
                                                    ui.label(
                                                        RichText::new(cnt)
                                                            .size(15.0)
                                                            .color(Color32::from_rgb(107, 114, 128)),
                                                    );
                                                    ui.add_space(18.0);
                                                    if light_pill_btn(
                                                        ui,
                                                        "View Next Week  >",
                                                        Color32::from_rgb(239, 246, 255),
                                                        Color32::from_rgb(37, 99, 235),
                                                        180.0,
                                                        42.0,
                                                    ) {
                                                        state.week_offset += 1;
                                                    }
                                                });
                                            });
                                        });
                                }

                                if col < 3 {
                                    ui.add_space(col_gap);
                                }
                            }
                        });
                        if row == 0 {
                            ui.add_space(row_gap);
                        }
                    }

                    if let Some(ed) = open_editor_for {
                        state.editor = Some(ed);
                    }

                    }
                    }); // end finger-following body wrapper
                });

            // Floating blue "+" FAB in bottom-right corner (when editor is closed).
            // Drawn inside the main fullscreen area on purpose: a separate
            // Area can be reordered behind the background after interactions
            // (egui moves interacted layers to the top), which made the FAB
            // disappear after the first click.
            if state.editor.is_none() {
                let fab_center = Pos2::new(screen.width() - 68.0, screen.height() - 68.0);
                let fab_rect = Rect::from_center_size(fab_center, Vec2::splat(68.0));
                let fab_btn = egui::Button::new(
                    RichText::new("+")
                        .size(36.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(Color32::from_rgb(59, 130, 246))
                .rounding(Rounding::same(34.0));
                if ui.put(fab_rect, fab_btn).clicked() {
                    // Add on the day currently being looked at (Day/Month/Year
                    // views carry a focus date; Week falls back to today).
                    let add_date = state.focus.unwrap_or(today);
                    state.editor = Some(EventEditor {
                        index: None,
                        when: add_date.format("%a, %b %d").to_string(),
                        title: String::new(),
                        subtitle: String::new(),
                        badge: "calendar".to_owned(),
                        active_field: EditorField::Title,
                        shift: false,
                    });
                }
            }
        });

    // Inline Add/Edit Event dialog + Touch OSK
    if let Some(mut ed) = state.editor.take() {
        let mut keep_open = true;
        egui::Area::new(egui::Id::new("w_calendar_editor"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(Color32::WHITE)
                    .stroke(Stroke::new(2.0_f32, Color32::from_rgb(59, 130, 246)))
                    .rounding(Rounding::same(18.0))
                    .inner_margin(Margin::symmetric(28.0, 22.0))
                    .show(ui, |ui| {
                        ui.set_min_width(860.0);
                        ui.horizontal(|ui| {
                            let hdr = if ed.index.is_some() {
                                "Edit Calendar Event"
                            } else {
                                "New Calendar Event"
                            };
                            ui.label(
                                RichText::new(hdr)
                                    .size(24.0)
                                    .strong()
                                    .color(Color32::from_rgb(17, 24, 39)),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if light_pill_btn(
                                    ui,
                                    "Cancel",
                                    Color32::from_rgb(243, 244, 246),
                                    Color32::from_rgb(55, 65, 81),
                                    96.0,
                                    38.0,
                                ) {
                                    keep_open = false;
                                }
                                ui.add_space(8.0);
                                if light_pill_btn(
                                    ui,
                                    "Save",
                                    Color32::from_rgb(37, 99, 235),
                                    Color32::WHITE,
                                    96.0,
                                    38.0,
                                ) && !ed.title.trim().is_empty()
                                {
                                    let item = UpcomingItem {
                                        when: if ed.when.trim().is_empty() {
                                            today.format("%a, %b %d").to_string()
                                        } else {
                                            ed.when.trim().to_owned()
                                        },
                                        title: ed.title.trim().to_owned(),
                                        subtitle: ed.subtitle.trim().to_owned(),
                                        badge: if ed.badge.is_empty() {
                                            "calendar".to_owned()
                                        } else {
                                            ed.badge.clone()
                                        },
                                    };
                                    if let Some(idx) = ed.index {
                                        if idx < events.len() {
                                            events[idx] = item;
                                        }
                                    } else {
                                        events.insert(0, item);
                                    }
                                    changed = true;
                                    keep_open = false;
                                }
                                if let Some(idx) = ed.index {
                                    ui.add_space(8.0);
                                    if light_pill_btn(
                                        ui,
                                        "Delete",
                                        Color32::from_rgb(220, 38, 38),
                                        Color32::WHITE,
                                        96.0,
                                        38.0,
                                    ) {
                                        if idx < events.len() {
                                            events.remove(idx);
                                            changed = true;
                                        }
                                        keep_open = false;
                                    }
                                }
                            });
                        });

                        ui.add_space(14.0);

                        // Selectable input fields
                        draw_editor_field(
                            ui,
                            "Event Title",
                            &ed.title,
                            ed.active_field == EditorField::Title,
                            || ed.active_field = EditorField::Title,
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(410.0);
                                draw_editor_field(
                                    ui,
                                    "Date & Time (e.g. Fri, Dec 11 • 6:30 pm)",
                                    &ed.when,
                                    ed.active_field == EditorField::When,
                                    || ed.active_field = EditorField::When,
                                );
                            });
                            ui.add_space(14.0);
                            ui.vertical(|ui| {
                                ui.set_width(410.0);
                                draw_editor_field(
                                    ui,
                                    "Location / Note",
                                    &ed.subtitle,
                                    ed.active_field == EditorField::Subtitle,
                                    || ed.active_field = EditorField::Subtitle,
                                );
                            });
                        });

                        ui.add_space(14.0);

                        // Built-in touchscreen QWERTY keyboard
                        let target_str = match ed.active_field {
                            EditorField::Title => &mut ed.title,
                            EditorField::When => &mut ed.when,
                            EditorField::Subtitle => &mut ed.subtitle,
                        };
                        draw_touch_keyboard(ui, target_str, &mut ed.shift);
                    });
            });

        if keep_open {
            state.editor = Some(ed);
        }
    }

    changed
}

/// Approximate per-character advance (fraction of font size) used to wrap
/// event text without font metrics.
const WRAP_ADVANCE_EM: f32 = 0.58;

/// Greedy word wrap: returns `text` with newlines inserted so that no line
/// exceeds `max_width` pixels at `font_size` pixels. Words longer than the
/// line are hard-split. Pure function; unit-tested below.
fn wrap_to_width(text: &str, max_width: f32, font_size: f32) -> String {
    let advance = font_size.max(1.0) * WRAP_ADVANCE_EM;
    let per_line = (max_width / advance).floor().max(1.0) as usize;
    let mut lines: Vec<String> = Vec::new();
    let mut cur: Vec<char> = Vec::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        let mut rest: Vec<char> = word.chars().collect();
        while rest.len() > per_line {
            if !cur.is_empty() {
                lines.push(cur.iter().collect());
                cur.clear();
            }
            cur.extend_from_slice(&rest[..per_line]);
            rest = rest[per_line..].to_vec();
        }
        if cur.is_empty() {
            cur = rest;
        } else if cur.len() + 1 + rest.len() <= per_line {
            cur.push(' ');
            cur.extend(rest);
        } else {
            lines.push(cur.iter().collect());
            cur = rest;
        }
    }
    if !cur.is_empty() {
        lines.push(cur.iter().collect());
    }
    lines.join("\n")
}

/// Renders one pastel Skylight-style event pill with a bold left accent stripe.
/// Returns `true` if tapped.
fn draw_event_pill(
    ui: &mut egui::Ui,
    ev: &UpcomingItem,
    fill: Color32,
    stripe: Color32,
    width: f32,
    highlighted: bool,
) -> bool {
    let resp = Frame::none()
        .fill(fill)
        .stroke(if highlighted {
            Stroke::new(2.5_f32, Color32::from_rgb(37, 99, 235))
        } else {
            Stroke::NONE
        })
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin {
            left: 14.0,
            right: 10.0,
            top: 9.0,
            bottom: 9.0,
        })
        .show(ui, |ui| {
            let inner_w = (width - 24.0).max(120.0);
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    // Wrap so a long title can never widen the pill beyond
                    // the card and push neighbouring days off screen.
                    let title_w = if highlighted { inner_w - 60.0 } else { inner_w - 8.0 };
                    ui.label(
                        RichText::new(wrap_to_width(&ev.title, title_w, 16.0))
                            .size(16.0)
                            .strong()
                            .color(Color32::from_rgb(17, 24, 39)),
                    );
                    if highlighted {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            Frame::none()
                                .fill(Color32::from_rgb(37, 99, 235))
                                .rounding(Rounding::same(6.0))
                                .inner_margin(Margin::symmetric(6.0, 1.0))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("NEW")
                                            .size(10.5)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                });
                        });
                    }
                });
                let sub = if ev.subtitle.is_empty() {
                    ev.when.clone()
                } else {
                    format!("{}  •  {}", ev.when, ev.subtitle)
                };
                ui.label(
                    RichText::new(wrap_to_width(&sub, inner_w - 8.0, 12.5))
                        .size(12.5)
                        .color(Color32::from_rgb(75, 85, 99)),
                );
            });
        });

    let r = resp.response.rect;
    let stripe_rect = Rect::from_min_max(
        Pos2::new(r.left() + 4.0, r.top() + 8.0),
        Pos2::new(r.left() + 8.0, r.bottom() - 8.0),
    );
    ui.painter()
        .rect_filled(stripe_rect, Rounding::same(2.0), stripe);

    ui.interact(r, ui.id().with((&ev.title, &ev.when)), Sense::click())
        .clicked()
}

fn light_pill_btn(
    ui: &mut egui::Ui,
    label: &str,
    fill: Color32,
    fg: Color32,
    w: f32,
    h: f32,
) -> bool {
    let btn = egui::Button::new(RichText::new(label).size(16.0).strong().color(fg))
        .fill(fill)
        .rounding(Rounding::same(12.0))
        .min_size(Vec2::new(w, h));
    ui.add(btn).clicked()
}

fn draw_editor_field(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    active: bool,
    on_select: impl FnOnce(),
) {
    ui.label(
        RichText::new(label)
            .size(13.0)
            .strong()
            .color(if active {
                Color32::from_rgb(37, 99, 235)
            } else {
                Color32::from_rgb(107, 114, 128)
            }),
    );
    ui.add_space(3.0);
    let resp = Frame::none()
        .fill(if active {
            Color32::from_rgb(239, 246, 255)
        } else {
            Color32::from_rgb(249, 250, 251)
        })
        .stroke(Stroke::new(
            if active { 2.0_f32 } else { 1.0_f32 },
            if active {
                Color32::from_rgb(59, 130, 246)
            } else {
                Color32::from_rgb(209, 213, 219)
            },
        ))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::symmetric(12.0, 9.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(360.0));
            let display = if active {
                format!("{value}|")
            } else if value.is_empty() {
                "Tap to type...".to_owned()
            } else {
                value.to_owned()
            };
            ui.label(
                RichText::new(display)
                    .size(18.0)
                    .color(if value.is_empty() && !active {
                        Color32::from_rgb(156, 163, 175)
                    } else {
                        Color32::from_rgb(17, 24, 39)
                    }),
            );
        });
    if ui
        .interact(resp.response.rect, ui.id().with(label), Sense::click())
        .clicked()
    {
        on_select();
    }
}

/// Compact touchscreen QWERTY keyboard for editing calendar events directly on the frame.
fn draw_touch_keyboard(ui: &mut egui::Ui, target: &mut String, shift: &mut bool) {
    let rows: [&[&str]; 4] = [
        &["1", "2", "3", "4", "5", "6", "7", "8", "9", "0", ":", "-"],
        &["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"],
        &["a", "s", "d", "f", "g", "h", "j", "k", "l", ","],
        &["z", "x", "c", "v", "b", "n", "m", ".", "/"],
    ];

    Frame::none()
        .fill(Color32::from_rgb(241, 245, 249))
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::symmetric(10.0, 10.0))
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                for (r_idx, row) in rows.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if r_idx == 3 {
                            let sh_fill = if *shift {
                                Color32::from_rgb(59, 130, 246)
                            } else {
                                Color32::from_rgb(203, 213, 225)
                            };
                            let sh_fg = if *shift {
                                Color32::WHITE
                            } else {
                                Color32::from_rgb(15, 23, 42)
                            };
                            let btn = egui::Button::new(
                                RichText::new("Shift").size(16.0).strong().color(sh_fg),
                            )
                            .fill(sh_fill)
                            .rounding(Rounding::same(8.0))
                            .min_size(Vec2::new(82.0, 44.0));
                            if ui.add(btn).clicked() {
                                *shift = !*shift;
                            }
                        }

                        for &k in *row {
                            let ch = if *shift {
                                k.to_ascii_uppercase()
                            } else {
                                k.to_owned()
                            };
                            let btn = egui::Button::new(
                                RichText::new(&ch)
                                    .size(18.0)
                                    .strong()
                                    .color(Color32::from_rgb(15, 23, 42)),
                            )
                            .fill(Color32::WHITE)
                            .rounding(Rounding::same(8.0))
                            .min_size(Vec2::new(62.0, 44.0));
                            if ui.add(btn).clicked() {
                                target.push_str(&ch);
                                if *shift {
                                    *shift = false;
                                }
                            }
                        }

                        if r_idx == 3 {
                            let bk = egui::Button::new(
                                RichText::new("⌫")
                                    .size(20.0)
                                    .strong()
                                    .color(Color32::from_rgb(15, 23, 42)),
                            )
                            .fill(Color32::from_rgb(203, 213, 225))
                            .rounding(Rounding::same(8.0))
                            .min_size(Vec2::new(82.0, 44.0));
                            if ui.add(bk).clicked() {
                                target.pop();
                            }
                        }
                    });
                    ui.add_space(6.0);
                }

                // Bottom row: Space + Clear
                ui.horizontal(|ui| {
                    let sp = egui::Button::new(
                        RichText::new("Space")
                            .size(16.0)
                            .strong()
                            .color(Color32::from_rgb(15, 23, 42)),
                    )
                    .fill(Color32::WHITE)
                    .rounding(Rounding::same(8.0))
                    .min_size(Vec2::new(380.0, 42.0));
                    if ui.add(sp).clicked() {
                        target.push(' ');
                    }
                    ui.add_space(10.0);
                    let clr = egui::Button::new(
                        RichText::new("Clear")
                            .size(15.0)
                            .strong()
                            .color(Color32::from_rgb(185, 28, 28)),
                    )
                    .fill(Color32::from_rgb(254, 226, 226))
                    .rounding(Rounding::same(8.0))
                    .min_size(Vec2::new(90.0, 42.0));
                    if ui.add(clr).clicked() {
                        target.clear();
                    }
                });
            });
        });
}

#[cfg(test)]
mod tests {
    use super::wrap_to_width;

    #[test]
    fn short_text_untouched() {
        assert_eq!(wrap_to_width("Dentist", 260.0, 16.0), "Dentist");
    }

    #[test]
    fn wraps_words_to_fit_width() {
        let wrapped = wrap_to_width(
            "Very long event title that keeps going and going",
            100.0,
            16.0,
        );
        for line in wrapped.lines() {
            // per_line = floor(100 / (16 * 0.58)) = floor(10.77) = 10 chars
            assert!(line.chars().count() <= 10, "line too long: {line:?}");
        }
        // Content is preserved (spaces between words replaced by newlines).
        let joined: String = wrapped.lines().map(|l| l.to_owned()).collect::<Vec<_>>().join(" ");
        assert_eq!(joined, "Very long event title that keeps going and going");
    }

    #[test]
    fn hard_splits_overlong_word() {
        let wrapped = wrap_to_width("Supercalifragilistic", 60.0, 16.0);
        for line in wrapped.lines() {
            assert!(line.chars().count() <= 6, "line too long: {line:?}");
        }
        assert_eq!(wrapped.replace('\n', ""), "Supercalifragilistic");
    }

    #[test]
    fn newline_not_in_middle_of_short_text() {
        assert!(!wrap_to_width("Team sync", 400.0, 12.5).contains('\n'));
    }
}
