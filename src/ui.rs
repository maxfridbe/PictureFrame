// Rust guideline compliant 2026-02-21

//! Gesture detector (press-and-hold, swipe, tap) and minimalist settings/menu UI.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use crate::time::Instant;

use egui::{Align2, Color32, Frame, Margin, RichText, Rounding, ScrollArea, Stroke, Vec2};

use crate::config::{
    BootTheme, ClockStyle, DisplayMode, FitMode, FrameConfig, MAX_SLIDE_SECS, MAX_TRANSITION_SECS,
    MIN_SLIDE_SECS, MIN_TRANSITION_SECS, MotionLevel, OrderMode,
};
use crate::icons;

/// Hold duration required anywhere on screen to summon the overlay menu.
const LONG_PRESS_DURATION: Duration = Duration::from_millis(550);

/// Maximum finger movement in pixels while holding before cancelling long-press.
const LONG_PRESS_MAX_DRAG_PX: f32 = 42.0;

/// Minimum horizontal drag distance in pixels before locking into interactive card-swipe mode.
const DRAG_LOCK_PX: f32 = 12.0;

/// Minimum horizontal drag distance in pixels to commit a fast flick swipe.
const SWIPE_MIN_DIST_PX: f32 = 60.0;

/// Horizontal drag fraction of screen width (when released slowly) required to commit a swipe.
const SWIPE_COMMIT_FRACTION: f32 = 0.12;

/// Recent horizontal velocity threshold (logical px/s) that commits a flick even on short drags.
const SWIPE_FLICK_VEL_PX_S: f32 = 320.0;

/// Maximum tap duration for quick tap-to-pause.
const TAP_MAX_DURATION: Duration = Duration::from_millis(420);

/// Calm neutral surface palette (no neon borders or rainbow buttons).
const BG_PANEL: Color32 = Color32::from_rgba_premultiplied(19, 21, 26, 246);
const BG_SIDEBAR: Color32 = Color32::from_rgba_premultiplied(14, 16, 20, 246);
const BG_CONTROL: Color32 = Color32::from_rgb(34, 38, 46);
const BG_SELECTED: Color32 = Color32::from_rgb(56, 116, 203);
const BG_DANGER: Color32 = Color32::from_rgb(138, 40, 40);
const DIVIDER: Color32 = Color32::from_rgb(44, 49, 58);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(242, 244, 248);
const TEXT_MUTED: Color32 = Color32::from_rgb(154, 162, 176);

/// Active overlay screen state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMode {
    /// Fullscreen slideshow with no modal open.
    Hidden,
    /// Quick action menu summoned by press-and-hold.
    Menu,
    /// Full 2-column settings screen.
    Config,
}

/// Active sidebar tab inside the Settings screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Slideshow,
    Display,
    Location,
    Drive,
    Device,
}

/// Gesture emitted on pointer release when the overlay menu is hidden.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GestureEvent {
    /// Quick tap on the photo canvas (toggle pause).
    Tap,
    /// Committed left swipe from horizontal offset `dx` (advance to next photo).
    SwipeLeft(f32),
    /// Committed right swipe from horizontal offset `dx` (go back to previous photo).
    SwipeRight(f32),
    /// Released a horizontal card drag below threshold (spring back from `dx` to 0).
    SwipeSpringBack(f32),
}

/// User actions emitted by the menu or settings UI.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    /// No action requested this frame.
    None,
    /// Close overlay and resume slideshow.
    Resume,
    /// Toggle paused state.
    TogglePause,
    /// Switch top-level display mode (Widgets, Photo + Time, or Photo Only).
    SetDisplayMode(DisplayMode),
    /// Set backlight brightness (`25..=255`) live.
    SetBrightness(u8),
    /// Set UI scale multiplier (`0.5..=3.0`) live.
    SetUiScale(f32),
    /// Resolve a 5-digit US ZIP code for `api.weather.gov`.
    LookupZip(String),
    /// Flash and activate the selected boot screen + launcher theme.
    ApplyBootTheme(BootTheme),
    /// Enable or disable ADB TCP debug port (`:5555`) and mDNS (`pictureframe.local`) broadcast.
    SetAdbDebug(bool),
    /// Enable/disable the LAN Web Portal and update its optional password.
    SetWebServer(bool, String),
    /// Revoke an authorized web portal user by their secret token.
    RevokeUser(String),
    /// Enable/disable Android Quick Share LAN receiver and auto-accept mode.
    SetQuickShare(bool, bool),
    /// Add a public Google Drive folder URL and immediately sync it.
    AddGDriveUrl(String),
    /// Remove a configured Google Drive folder URL by index.
    RemoveGDriveUrl(usize),
    /// Trigger an immediate test & sync across all configured Google Drive folders.
    TestGDriveSync,
    /// Reset all dragged widget positions back to default layout.
    ResetWidgetLayout,
    /// Advance immediately to the next photo.
    NextPhoto,
    /// Go back to the previous photo.
    PrevPhoto,
    /// Hide the currently displayed photo from rotation and advance.
    HideCurrentPhoto,
    /// Permanently delete the currently displayed photo file from storage and advance.
    DeleteCurrentPhoto,
    /// Restore all hidden photos back into rotation.
    RestoreHidden,
    /// Save updated config and rescan if folder/order changed.
    ApplyConfig(FrameConfig),
    /// Rescan the current photo directory.
    Rescan,
    /// Exit the application cleanly.
    Quit,
}

/// Persistent UI sub-state for Settings tabs, folder picker, and ZIP lookup status.
pub struct SettingsUiState {
    /// Currently selected sidebar tab.
    pub tab: SettingsTab,
    /// Whether the inline folder browser is open.
    pub browsing_folder: bool,
    /// Current directory being browsed in the folder picker.
    pub browse_dir: PathBuf,
    /// Cached subdirectories `(name, path, image_count)` in `browse_dir`.
    pub browse_entries: Vec<(String, PathBuf, usize)>,
    /// Status message from the last ZIP lookup.
    pub zip_status: String,
    /// Last applied brightness value to avoid redundant shell calls.
    pub last_brightness_sent: u8,
    /// Whether the Quick Menu inline Delete Confirmation row is active.
    pub confirm_delete: bool,
    /// Inline touch keyboard open for renaming this frame (`Device` tab).
    pub editing_frame_name: bool,
    /// Shift key state for the inline frame name keyboard.
    pub name_shift: bool,
    /// Inline touch keyboard open for typing a Google Drive URL/ID (`Drive` tab).
    pub editing_gdrive_url: bool,
    /// Draft text for adding a new Google Drive folder URL/ID (`Drive` tab).
    pub gdrive_input: String,
}

impl SettingsUiState {
    /// Creates initial settings UI state starting at `photo_dir`.
    pub fn new(photo_dir: &str, brightness: u8) -> Self {
        let dir = PathBuf::from(photo_dir);
        let mut st = Self {
            tab: SettingsTab::Slideshow,
            browsing_folder: false,
            browse_dir: dir,
            browse_entries: Vec::new(),
            zip_status: String::new(),
            last_brightness_sent: brightness,
            confirm_delete: false,
            editing_frame_name: false,
            name_shift: false,
            editing_gdrive_url: false,
            gdrive_input: String::new(),
        };
        st.refresh_dir();
        st
    }

    /// Scans `self.browse_dir` for child folders and counts direct images inside each.
    pub fn refresh_dir(&mut self) {
        self.browse_entries.clear();
        let Ok(rd) = fs::read_dir(&self.browse_dir) else {
            return;
        };
        let mut dirs: Vec<(String, PathBuf, usize)> = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let count = count_images_shallow(&p);
            dirs.push((name.to_owned(), p, count));
        }
        dirs.sort_by_key(|a| a.0.to_lowercase());
        self.browse_entries = dirs;
    }
}

/// Counts image files directly inside `dir` (non-recursive) for folder picker badges.
fn count_images_shallow(dir: &Path) -> usize {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| {
            let p = e.path();
            p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .map(|ext| {
                        matches!(
                            ext.to_ascii_lowercase().as_str(),
                            "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tiff" | "tif"
                        )
                    })
                    .unwrap_or(false)
        })
        .count()
}

/// Tracks single-finger press-and-hold, live horizontal card drag, and tap gestures.
#[derive(Default)]
pub struct HoldDetector {
    down_at: Option<Instant>,
    last_move_at: Option<Instant>,
    down_pos: [f32; 2],
    last_pos: [f32; 2],
    /// Exponentially smoothed horizontal velocity (logical px/s) for crisp flick detection.
    vel_x: f32,
    dragged: bool,
    dragging_horiz: bool,
    triggered: bool,
}

impl HoldDetector {
    /// Records pointer down coordinates.
    pub fn on_down(&mut self, x: f32, y: f32) {
        let now = Instant::now();
        self.down_at = Some(now);
        self.last_move_at = Some(now);
        self.down_pos = [x, y];
        self.last_pos = [x, y];
        self.vel_x = 0.0;
        self.dragged = false;
        self.dragging_horiz = false;
        self.triggered = false;
    }

    /// Updates pointer coordinates, locking horizontal card drag or cancelling long-press.
    pub fn on_move(&mut self, x: f32, y: f32) {
        if self.down_at.is_some() {
            let now = Instant::now();
            if let Some(prev_t) = self.last_move_at {
                let dt = (now - prev_t).as_secs_f32();
                if dt >= 0.002 && dt <= 0.25 {
                    let inst_vel = (x - self.last_pos[0]) / dt;
                    self.vel_x = self.vel_x * 0.45 + inst_vel * 0.55;
                }
            }
            self.last_move_at = Some(now);
            self.last_pos = [x, y];
            let dx = x - self.down_pos[0];
            let dy = y - self.down_pos[1];
            if !self.dragging_horiz && dx.abs() >= DRAG_LOCK_PX && dx.abs() > dy.abs() * 1.05 {
                self.dragging_horiz = true;
                self.dragged = true;
            }
            if dx * dx + dy * dy > LONG_PRESS_MAX_DRAG_PX * LONG_PRESS_MAX_DRAG_PX {
                self.dragged = true;
            }
        }
    }

    /// Evaluates whether the release completed a card swipe, spring-back, or quick tap.
    pub fn on_up(&mut self, x: f32, y: f32, screen_w: f32) -> Option<GestureEvent> {
        let ev = if let Some(start) = self.down_at {
            if self.triggered {
                None
            } else {
                let dx = x - self.down_pos[0];
                let dy = y - self.down_pos[1];
                let elapsed_ms = start.elapsed().as_millis();
                let commit_px = (screen_w * SWIPE_COMMIT_FRACTION).max(SWIPE_MIN_DIST_PX);
                let fast_flick = (elapsed_ms <= 450 && dx.abs() >= SWIPE_MIN_DIST_PX)
                    || (self.vel_x.abs() >= SWIPE_FLICK_VEL_PX_S && dx.abs() >= 45.0);
                if self.dragging_horiz || (dx.abs() >= SWIPE_MIN_DIST_PX && dx.abs() > dy.abs() * 1.1)
                {
                    if dx <= -commit_px || (fast_flick && (dx < 0.0 || self.vel_x < -SWIPE_FLICK_VEL_PX_S)) {
                        Some(GestureEvent::SwipeLeft(dx))
                    } else if dx >= commit_px || (fast_flick && (dx > 0.0 || self.vel_x > SWIPE_FLICK_VEL_PX_S)) {
                        Some(GestureEvent::SwipeRight(dx))
                    } else {
                        Some(GestureEvent::SwipeSpringBack(dx))
                    }
                } else if !self.dragged && start.elapsed() <= TAP_MAX_DURATION {
                    Some(GestureEvent::Tap)
                } else {
                    None
                }
            }
        } else {
            None
        };
        self.down_at = None;
        self.last_move_at = None;
        self.vel_x = 0.0;
        self.dragged = false;
        self.dragging_horiz = false;
        self.triggered = false;
        ev
    }

    /// Clears gesture state without emitting an event.
    pub fn cancel(&mut self) {
        self.down_at = None;
        self.last_move_at = None;
        self.vel_x = 0.0;
        self.dragged = false;
        self.dragging_horiz = false;
        self.triggered = false;
    }

    /// Returns the live horizontal drag offset in pixels while dragging a photo card.
    pub fn live_drag_dx(&self) -> Option<f32> {
        if self.down_at.is_some() && self.dragging_horiz && !self.triggered {
            Some(self.last_pos[0] - self.down_pos[0])
        } else {
            None
        }
    }

    /// Returns `true` once when the press duration crosses [`LONG_PRESS_DURATION`] without dragging.
    pub fn poll_triggered(&mut self) -> bool {
        if let Some(start) = self.down_at
            && !self.triggered && !self.dragged && start.elapsed() >= LONG_PRESS_DURATION {
                self.triggered = true;
                return true;
            }
        false
    }

    /// Returns hold progress in `[0.0, 1.0]` for subtle visual feedback while holding.
    pub fn progress(&self) -> f32 {
        if self.dragged {
            return 0.0;
        }
        let Some(start) = self.down_at else {
            return 0.0;
        };
        let elapsed = start.elapsed().as_secs_f32();
        if elapsed < 0.12 {
            return 0.0;
        }
        ((elapsed - 0.12) / (LONG_PRESS_DURATION.as_secs_f32() - 0.12)).clamp(0.0, 1.0)
    }

    /// Returns the pointer position where the hold started.
    pub fn pos(&self) -> [f32; 2] {
        self.down_pos
    }
}

/// Snapshot of playback status displayed inside the overlay.
pub struct StatusSnapshot<'a> {
    /// Current photo filename if loaded.
    pub current_name: &'a str,
    /// Number of photos discovered in the folder.
    pub photo_count: usize,
    /// Whether playback is currently paused.
    pub paused: bool,
    /// Current resolved weather location name, if available.
    pub weather_location: &'a str,
    /// Current Wi-Fi IPv4 address for display in Settings -> Device.
    pub local_ip: &'a str,
    /// Last decode error message if any.
    pub last_error: Option<&'a str>,
    /// Live Google Drive public folder sync status.
    pub gdrive_status: &'a crate::gdrive::GDriveStatus,
}

/// Draws the hold-progress ring, empty-folder notice, quick menu, or minimalist settings screen.
pub fn draw_overlay(
    ctx: &egui::Context,
    mode: &mut OverlayMode,
    draft_cfg: &mut FrameConfig,
    live_cfg: &FrameConfig,
    ui_state: &mut SettingsUiState,
    hold: &HoldDetector,
    status: &StatusSnapshot<'_>,
) -> UiAction {
    let mut action = UiAction::None;

    if *mode == OverlayMode::Hidden {
        let prog = hold.progress();
        if prog > 0.0 {
            let [x, y] = hold.pos();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("hold_ring"),
            ));
            let center = egui::pos2(x, y);
            painter.circle_stroke(
                center,
                38.0,
                Stroke::new(3.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 90)),
            );
            painter.circle_filled(
                center,
                30.0 * prog,
                Color32::from_rgba_unmultiplied(255, 255, 255, 130),
            );
        }

        if status.photo_count == 0 {
            egui::Area::new(egui::Id::new("empty_notice"))
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    modal_frame().show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("No Photos Found")
                                    .size(26.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(crate::config::photo_dir_label(&live_cfg.photo_dir))
                                    .size(16.0)
                                    .color(TEXT_MUTED),
                            );
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new("Press and hold anywhere to open Settings")
                                    .size(15.0)
                                    .color(TEXT_MUTED),
                            );
                        });
                    });
                });
        }
        return action;
    }

    // Calm dark backdrop scrim while menu or settings is open.
    let screen = ctx.screen_rect();
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("overlay_scrim"),
    ))
    .rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 150));

    match *mode {
        OverlayMode::Menu => {
            action = draw_quick_menu(ctx, mode, draft_cfg, live_cfg, ui_state, status);
        }
        OverlayMode::Config => {
            action = draw_settings_screen(ctx, mode, draft_cfg, live_cfg, ui_state, status);
        }
        OverlayMode::Hidden => {}
    }

    action
}

/// Draws the press-and-hold quick menu with calm neutral styling.
fn draw_quick_menu(
    ctx: &egui::Context,
    mode: &mut OverlayMode,
    draft_cfg: &mut FrameConfig,
    live_cfg: &FrameConfig,
    ui_state: &mut SettingsUiState,
    status: &StatusSnapshot<'_>,
) -> UiAction {
    let mut action = UiAction::None;
    egui::Area::new(egui::Id::new("quick_menu"))
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            modal_frame().show(ui, |ui| {
                ui.set_width(460.0);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(status.current_name)
                                .size(20.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let state = if status.paused { "Paused" } else { "Playing" };
                            ui.label(
                                RichText::new(format!("{} photos • {state}", status.photo_count))
                                    .size(14.0)
                                    .color(TEXT_MUTED),
                            );
                        });
                    });
                    if let Some(err) = status.last_error {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(err)
                                .size(13.0)
                                .color(Color32::from_rgb(248, 113, 113)),
                        );
                    }
                    ui.add_space(16.0);

                    // Transport row
                    ui.horizontal(|ui| {
                        let w = 148.0;
                        if flat_btn(ui, &format!("{}  Previous", icons::PREV), BG_CONTROL, w, 48.0) {
                            action = UiAction::PrevPhoto;
                            *mode = OverlayMode::Hidden;
                        }
                        let pause_lbl = if status.paused {
                            format!("{}  Play", icons::PLAY)
                        } else {
                            format!("{}  Pause", icons::PAUSE)
                        };
                        if flat_btn(ui, &pause_lbl, BG_CONTROL, w, 48.0) {
                            action = UiAction::TogglePause;
                        }
                        if flat_btn(ui, &format!("Next  {}", icons::NEXT), BG_CONTROL, w, 48.0) {
                            action = UiAction::NextPhoto;
                            *mode = OverlayMode::Hidden;
                        }
                    });
                    ui.add_space(12.0);

                    // Display mode segmented row
                    ui.horizontal(|ui| {
                        let w = 148.0;
                        for (lbl, dm) in [
                            (format!("{} Widgets", icons::WIDGETS), DisplayMode::Widgets),
                            (
                                format!("{} Photo+Time", icons::CLOCK),
                                DisplayMode::PhotoAndTime,
                            ),
                            (format!("{} Photo Only", icons::PHOTO), DisplayMode::PhotoOnly),
                        ] {
                            let fill = if live_cfg.display_mode == dm {
                                BG_SELECTED
                            } else {
                                BG_CONTROL
                            };
                            if flat_btn(ui, &lbl, fill, w, 44.0) {
                                action = UiAction::SetDisplayMode(dm);
                                *mode = OverlayMode::Hidden;
                            }
                        }
                    });
                    ui.add_space(14.0);

                    if ui_state.confirm_delete {
                        ui.horizontal(|ui| {
                            if flat_btn(
                                ui,
                                &format!("{}  Confirm Delete Photo", icons::TRASH),
                                BG_DANGER,
                                302.0,
                                46.0,
                            ) {
                                ui_state.confirm_delete = false;
                                action = UiAction::DeleteCurrentPhoto;
                                *mode = OverlayMode::Hidden;
                            }
                            if flat_btn(ui, "Cancel", BG_CONTROL, 150.0, 46.0) {
                                ui_state.confirm_delete = false;
                            }
                        });
                    } else {
                        ui.horizontal(|ui| {
                            if flat_btn(
                                ui,
                                &format!("{}  Hide This Photo", icons::HIDE),
                                BG_CONTROL,
                                386.0,
                                46.0,
                            ) {
                                action = UiAction::HideCurrentPhoto;
                                *mode = OverlayMode::Hidden;
                            }
                            if flat_btn(ui, icons::TRASH, BG_DANGER, 66.0, 46.0) {
                                ui_state.confirm_delete = true;
                            }
                        });
                    }
                    if !live_cfg.hidden_photos.is_empty() {
                        ui.add_space(8.0);
                        if flat_btn(
                            ui,
                            &format!(
                                "{}  Restore Hidden ({})",
                                icons::REFRESH,
                                live_cfg.hidden_photos.len()
                            ),
                            BG_CONTROL,
                            460.0,
                            42.0,
                        ) {
                            action = UiAction::RestoreHidden;
                            *mode = OverlayMode::Hidden;
                        }
                    }
                    ui.add_space(8.0);
                    if flat_btn(
                        ui,
                        &format!("{}  Settings", icons::SETTINGS),
                        BG_CONTROL,
                        460.0,
                        46.0,
                    ) {
                        *draft_cfg = live_cfg.clone();
                        ui_state.browse_dir = PathBuf::from(&draft_cfg.photo_dir);
                        ui_state.browsing_folder = false;
                        ui_state.refresh_dir();
                        *mode = OverlayMode::Config;
                    }
                    ui.add_space(14.0);

                    ui.horizontal(|ui| {
                        if flat_btn(
                            ui,
                            &format!("{}  Resume", icons::PLAY),
                            BG_SELECTED,
                            290.0,
                            48.0,
                        ) {
                            action = UiAction::Resume;
                            *mode = OverlayMode::Hidden;
                        }
                        if flat_btn(
                            ui,
                            &format!("{}  Quit", icons::POWER),
                            BG_DANGER,
                            162.0,
                            48.0,
                        ) {
                            action = UiAction::Quit;
                        }
                    });
                });
            });
        });
    action
}

/// Draws the clean 2-column Settings screen with sidebar navigation.
fn draw_settings_screen(
    ctx: &egui::Context,
    mode: &mut OverlayMode,
    draft_cfg: &mut FrameConfig,
    live_cfg: &FrameConfig,
    ui_state: &mut SettingsUiState,
    status: &StatusSnapshot<'_>,
) -> UiAction {
    let mut action = UiAction::None;

    egui::Area::new(egui::Id::new("settings_window"))
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            Frame::none()
                .fill(BG_PANEL)
                .stroke(Stroke::new(1.0_f32, DIVIDER))
                .rounding(Rounding::same(14.0))
                .inner_margin(Margin::same(0.0))
                .show(ui, |ui| {
                    ui.set_width(820.0);
                    ui.set_min_height(540.0);

                    ui.horizontal(|ui| {
                        // Left sidebar
                        Frame::none()
                            .fill(BG_SIDEBAR)
                            .rounding(Rounding {
                                nw: 14.0,
                                sw: 14.0,
                                ne: 0.0,
                                se: 0.0,
                            })
                            .inner_margin(Margin::same(16.0))
                            .show(ui, |ui| {
                                ui.set_width(184.0);
                                ui.set_min_height(540.0);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new("Settings")
                                            .size(22.0)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.add_space(18.0);

                                    for (tab, icon, label) in [
                                        (SettingsTab::Slideshow, icons::PHOTO, "Slideshow"),
                                        (SettingsTab::Display, icons::WIDGETS, "Display"),
                                        (SettingsTab::Location, icons::WX_PARTLY, "Weather & Time"),
                                        (SettingsTab::Drive, icons::WX_CLOUD, "Google Drive"),
                                        (SettingsTab::Device, icons::SETTINGS, "Device"),
                                    ] {
                                        let active = ui_state.tab == tab;
                                        let fill = if active {
                                            BG_SELECTED
                                        } else {
                                            Color32::TRANSPARENT
                                        };
                                        if flat_btn(
                                            ui,
                                            &format!("{icon}  {label}"),
                                            fill,
                                            176.0,
                                            44.0,
                                        ) {
                                            ui_state.tab = tab;
                                            ui_state.browsing_folder = false;
                                        }
                                        ui.add_space(6.0);
                                    }

                                    ui.add_space(110.0);

                                    if flat_btn(
                                        ui,
                                        &format!("{}  Save & Close", icons::CHECK),
                                        BG_SELECTED,
                                        176.0,
                                        44.0,
                                    ) {
                                        draft_cfg.clamp();
                                        action = UiAction::ApplyConfig(draft_cfg.clone());
                                        *mode = OverlayMode::Hidden;
                                    }
                                    ui.add_space(8.0);
                                    if flat_btn(
                                        ui,
                                        &format!("{}  Cancel", icons::BACK),
                                        BG_CONTROL,
                                        176.0,
                                        40.0,
                                    ) {
                                        *mode = OverlayMode::Hidden;
                                    }
                                });
                            });

                        // Right content pane
                        Frame::none()
                            .fill(Color32::TRANSPARENT)
                            .inner_margin(Margin::symmetric(28.0, 22.0))
                            .show(ui, |ui| {
                                ui.set_width(576.0);
                                ui.set_min_height(500.0);
                                ui.vertical(|ui| match ui_state.tab {
                                    SettingsTab::Slideshow => {
                                        if let Some(a) = draw_tab_slideshow(
                                            ui, draft_cfg, ui_state, status,
                                        ) {
                                            action = a;
                                        }
                                    }
                                    SettingsTab::Display => {
                                        if let Some(a) =
                                            draw_tab_display(ui, draft_cfg, ui_state)
                                        {
                                            action = a;
                                        }
                                    }
                                    SettingsTab::Location => {
                                        if let Some(a) = draw_tab_location(
                                            ui, draft_cfg, ui_state, status,
                                        ) {
                                            action = a;
                                        }
                                    }
                                    SettingsTab::Drive => {
                                        if let Some(a) =
                                            draw_tab_drive(ui, draft_cfg, ui_state, status)
                                        {
                                            action = a;
                                        }
                                    }
                                    SettingsTab::Device => {
                                        if let Some(a) = draw_tab_device(
                                            ui, draft_cfg, live_cfg, ui_state, status, mode,
                                        ) {
                                            action = a;
                                        }
                                    }
                                });
                            });
                    });
                });
        });

    action
}

/// Slideshow settings tab with interactive folder picker.
fn draw_tab_slideshow(
    ui: &mut egui::Ui,
    draft_cfg: &mut FrameConfig,
    ui_state: &mut SettingsUiState,
    status: &StatusSnapshot<'_>,
) -> Option<UiAction> {
    if ui_state.browsing_folder {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Select Photo Folder")
                    .size(20.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if flat_btn(ui, "Done", BG_CONTROL, 84.0, 34.0) {
                    ui_state.browsing_folder = false;
                }
            });
        });
        ui.add_space(6.0);
        ui.label(
            RichText::new(ui_state.browse_dir.display().to_string())
                .size(14.0)
                .color(TEXT_MUTED),
        );
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            if let Some(parent) = ui_state.browse_dir.parent().map(Path::to_path_buf)
                && flat_btn(ui, &format!("{}  Up", icons::BACK), BG_CONTROL, 100.0, 38.0) {
                    ui_state.browse_dir = parent;
                    ui_state.refresh_dir();
                }
            if flat_btn(
                ui,
                &format!("{}  Use This Folder", icons::CHECK),
                BG_SELECTED,
                180.0,
                38.0,
            ) {
                draft_cfg.photo_dir = ui_state.browse_dir.display().to_string();
                ui_state.browsing_folder = false;
            }
        });
        ui.add_space(10.0);

        ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
            let entries = ui_state.browse_entries.clone();
            if entries.is_empty() {
                ui.label(
                    RichText::new("No subfolders here.")
                        .size(15.0)
                        .color(TEXT_MUTED),
                );
            }
            for (name, path, count) in entries {
                let lbl = if count > 0 {
                    format!("{}  {name}  ({count})", icons::PHOTO)
                } else {
                    format!("{}  {name}", icons::PHOTO)
                };
                if flat_btn(ui, &lbl, BG_CONTROL, 540.0, 40.0) {
                    ui_state.browse_dir = path;
                    ui_state.refresh_dir();
                }
                ui.add_space(4.0);
            }
        });
        return None;
    }

    section_heading(ui, "Slideshow");

    // Folder row with picker trigger
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new("Photo Folder").size(16.0).color(TEXT_PRIMARY));
            ui.label(
                RichText::new(format!("{}  ({} photos)", draft_cfg.photo_dir, status.photo_count))
                    .size(13.0)
                    .color(TEXT_MUTED),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if flat_btn(ui, "Choose Folder...", BG_CONTROL, 150.0, 38.0) {
                ui_state.browse_dir = PathBuf::from(&draft_cfg.photo_dir);
                if !ui_state.browse_dir.exists() {
                    ui_state.browse_dir = PathBuf::from("/sdcard");
                }
                ui_state.refresh_dir();
                ui_state.browsing_folder = true;
            }
        });
    });
    divider(ui);

    // Slide duration
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Slide Duration  ({:.0}s)", draft_cfg.slide_secs))
                .size(16.0)
                .color(TEXT_PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(
                egui::Slider::new(&mut draft_cfg.slide_secs, MIN_SLIDE_SECS..=MAX_SLIDE_SECS)
                    .step_by(1.0)
                    .show_value(false),
            );
        });
    });
    ui.add_space(10.0);

    // Transition duration
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Fade Duration  ({:.1}s)", draft_cfg.transition_secs))
                .size(16.0)
                .color(TEXT_PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(
                egui::Slider::new(
                    &mut draft_cfg.transition_secs,
                    MIN_TRANSITION_SECS..=MAX_TRANSITION_SECS,
                )
                .step_by(0.5)
                .show_value(false),
            );
        });
    });
    divider(ui);

    // Fit mode
    ui.horizontal(|ui| {
        ui.label(RichText::new("Scaling").size(16.0).color(TEXT_PRIMARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill_toggle(ui, "Fit", draft_cfg.fit_mode == FitMode::Contain, || {
                draft_cfg.fit_mode = FitMode::Contain;
            });
            pill_toggle(ui, "Fill", draft_cfg.fit_mode == FitMode::Cover, || {
                draft_cfg.fit_mode = FitMode::Cover;
            });
        });
    });
    ui.add_space(10.0);

    // Blurred ambient reflection fill for mismatched portrait/landscape photos
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new("Blurred Fill").size(16.0).color(TEXT_PRIMARY));
            ui.label(
                RichText::new("Soft blurred reflection behind portrait or wide photos")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill_toggle(ui, "Off", !draft_cfg.blurred_fill, || {
                draft_cfg.blurred_fill = false;
            });
            pill_toggle(ui, "On", draft_cfg.blurred_fill, || {
                draft_cfg.blurred_fill = true;
            });
        });
    });
    ui.add_space(10.0);

    // Screen Orientation (Auto accelerometer or fixed rotation lock)
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new("Screen Rotation")
                    .size(16.0)
                    .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new("Auto uses accelerometer; or lock to a fixed angle")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for rot in [
                crate::config::ScreenRotation::Deg270,
                crate::config::ScreenRotation::Deg180,
                crate::config::ScreenRotation::Deg90,
                crate::config::ScreenRotation::Deg0,
                crate::config::ScreenRotation::Auto,
            ] {
                pill_toggle(ui, rot.label(), draft_cfg.screen_rotation == rot, || {
                    draft_cfg.screen_rotation = rot;
                });
            }
        });
    });
    ui.add_space(10.0);

    // Motion
    ui.horizontal(|ui| {
        ui.label(RichText::new("Motion").size(16.0).color(TEXT_PRIMARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for (lbl, lvl) in [
                ("Dramatic", MotionLevel::Dramatic),
                ("Normal", MotionLevel::Normal),
                ("Subtle", MotionLevel::Subtle),
                ("Off", MotionLevel::Off),
            ] {
                pill_toggle(ui, lbl, draft_cfg.motion == lvl, || {
                    draft_cfg.motion = lvl;
                });
            }
        });
    });
    ui.add_space(10.0);

    // Motion Photos (Samsung / Google Pixel embedded video clip)
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Motion Photos")
                .size(16.0)
                .color(TEXT_PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill_toggle(ui, "Off", !draft_cfg.motion_photos_enabled, || {
                draft_cfg.motion_photos_enabled = false;
            });
            pill_toggle(ui, "On", draft_cfg.motion_photos_enabled, || {
                draft_cfg.motion_photos_enabled = true;
            });
        });
    });
    ui.add_space(10.0);

    // Order (6 playback modes, preserving card-view swiping)
    ui.label(RichText::new("Photo Order").size(16.0).color(TEXT_PRIMARY));
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        for (lbl, mode) in [
            ("Daily Random", OrderMode::DailyRandom),
            ("Hourly Random", OrderMode::HourlyRandom),
            ("Constantly Random", OrderMode::ConstantlyRandom),
            ("Date Taken", OrderMode::DateTaken),
            ("Year by Year", OrderMode::YearByYearRandom),
            ("Sequential", OrderMode::Sequential),
        ] {
            pill_toggle(ui, lbl, draft_cfg.order == mode, || {
                draft_cfg.order = mode;
            });
        }
    });

    None
}

/// Display settings tab: Brightness slider, Display Mode, and Widget toggles.
fn draw_tab_display(
    ui: &mut egui::Ui,
    draft_cfg: &mut FrameConfig,
    ui_state: &mut SettingsUiState,
) -> Option<UiAction> {
    let mut action = None;
    section_heading(ui, "Display");

    // Live Brightness slider
    let mut pct = ((draft_cfg.brightness as f32 / 255.0) * 100.0).round() as u32;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{}  Brightness  ({pct}%)", icons::WX_SUN))
                .size(16.0)
                .color(TEXT_PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(egui::Slider::new(&mut pct, 10..=100).show_value(false))
                .changed()
            {
                let val = ((pct as f32 / 100.0) * 255.0).round().clamp(25.0, 255.0) as u8;
                draft_cfg.brightness = val;
                if val.abs_diff(ui_state.last_brightness_sent) >= 4 {
                    ui_state.last_brightness_sent = val;
                    action = Some(UiAction::SetBrightness(val));
                }
            }
        });
    });

    ui.add_space(10.0);

    // Night Mode (warm ~2700K color gamut shift / blue-light filter)
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new("Night Mode (Warm Gamut)")
                    .size(16.0)
                    .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new("Shifts screen to warm ~2700K amber colors at night")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for mode in [
                crate::config::NightMode::AlwaysOn,
                crate::config::NightMode::Auto,
                crate::config::NightMode::Off,
            ] {
                pill_toggle(ui, mode.label(), draft_cfg.night_mode == mode, || {
                    draft_cfg.night_mode = mode;
                });
            }
        });
    });

    ui.add_space(8.0);

    // Auto-Dim at Night toggle + schedule & night brightness
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new("Dim at Night")
                    .size(16.0)
                    .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new("Automatically lower backlight during night hours")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill_toggle(ui, "Off", !draft_cfg.night_dim_enabled, || {
                draft_cfg.night_dim_enabled = false;
            });
            pill_toggle(ui, "On", draft_cfg.night_dim_enabled, || {
                draft_cfg.night_dim_enabled = true;
            });
        });
    });

    if draft_cfg.night_dim_enabled || draft_cfg.night_mode == crate::config::NightMode::Auto {
        let fmt_hr = |h: u8| -> String {
            let h12 = match h % 12 {
                0 => 12,
                n => n,
            };
            let ap = if h < 12 { "AM" } else { "PM" };
            format!("{h12} {ap}")
        };
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Night hours:").size(14.0).color(TEXT_MUTED));
            if ui.small_button(" - ").clicked() {
                draft_cfg.night_start_hour = (draft_cfg.night_start_hour + 23) % 24;
            }
            ui.label(
                RichText::new(fmt_hr(draft_cfg.night_start_hour))
                    .size(14.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            if ui.small_button(" + ").clicked() {
                draft_cfg.night_start_hour = (draft_cfg.night_start_hour + 1) % 24;
            }
            ui.label(RichText::new("to").size(14.0).color(TEXT_MUTED));
            if ui.small_button("  -  ").clicked() {
                draft_cfg.night_end_hour = (draft_cfg.night_end_hour + 23) % 24;
            }
            ui.label(
                RichText::new(fmt_hr(draft_cfg.night_end_hour))
                    .size(14.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            if ui.small_button("  +  ").clicked() {
                draft_cfg.night_end_hour = (draft_cfg.night_end_hour + 1) % 24;
            }
        });
    }

    if draft_cfg.night_dim_enabled {
        let mut nb_pct = ((draft_cfg.night_brightness as f32 / 255.0) * 100.0).round() as u32;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Night Brightness  ({nb_pct}%)"))
                    .size(14.0)
                    .color(TEXT_MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(egui::Slider::new(&mut nb_pct, 4..=60).show_value(false))
                    .changed()
                {
                    let val = ((nb_pct as f32 / 100.0) * 255.0).round().clamp(10.0, 155.0) as u8;
                    draft_cfg.night_brightness = val;
                    if val.abs_diff(ui_state.last_brightness_sent) >= 3 {
                        ui_state.last_brightness_sent = val;
                        action = Some(UiAction::SetBrightness(val));
                    }
                }
            });
        });
    }

    ui.add_space(10.0);

    // Live Interface Scale slider + presets (helpful on 4K/HiDPI screens)
    let mut scale_pct = (draft_cfg.ui_scale * 100.0).round() as u32;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{}  Interface Scale  ({scale_pct}%)", icons::WIDGETS))
                .size(16.0)
                .color(TEXT_PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(egui::Slider::new(&mut scale_pct, 50..=300).show_value(false))
                .changed()
            {
                let val = (scale_pct as f32 / 100.0)
                    .clamp(crate::config::MIN_UI_SCALE, crate::config::MAX_UI_SCALE);
                draft_cfg.ui_scale = val;
                action = Some(UiAction::SetUiScale(val));
            }
        });
    });
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        for (label, mult) in [
            ("0.75x", 0.75_f32),
            ("1.0x", 1.0),
            ("1.25x", 1.25),
            ("1.5x", 1.5),
            ("2.0x", 2.0),
            ("2.5x", 2.5),
        ] {
            let active = (draft_cfg.ui_scale - mult).abs() < 0.03;
            pill_toggle(ui, label, active, || {
                draft_cfg.ui_scale = mult;
                action = Some(UiAction::SetUiScale(mult));
            });
        }
    });
    divider(ui);

    // Display Mode
    ui.label(RichText::new("Overlay Mode").size(16.0).color(TEXT_PRIMARY));
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        for (lbl, dm) in [
            (format!("{}  Widgets", icons::WIDGETS), DisplayMode::Widgets),
            (
                format!("{}  Photo + Time", icons::CLOCK),
                DisplayMode::PhotoAndTime,
            ),
            (
                format!("{}  Photo Only", icons::PHOTO),
                DisplayMode::PhotoOnly,
            ),
        ] {
            pill_toggle(ui, &lbl, draft_cfg.display_mode == dm, || {
                draft_cfg.display_mode = dm;
            });
        }
    });
    divider(ui);

    // Clock Format, Drop Shadow & Contrast Style
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{}  Clock Format", icons::CLOCK))
                .size(16.0)
                .color(TEXT_PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill_toggle(ui, "24-Hour", draft_cfg.clock_24h, || {
                draft_cfg.clock_24h = true;
            });
            pill_toggle(ui, "12-Hour", !draft_cfg.clock_24h, || {
                draft_cfg.clock_24h = false;
            });
        });
    });
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Clock Drop Shadow")
                .size(15.0)
                .color(TEXT_MUTED),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill_toggle(ui, "Off", !draft_cfg.clock_shadow, || {
                draft_cfg.clock_shadow = false;
            });
            pill_toggle(ui, "On", draft_cfg.clock_shadow, || {
                draft_cfg.clock_shadow = true;
            });
        });
    });
    ui.add_space(10.0);
    ui.label(
        RichText::new("Clock Style & Contrast")
            .size(15.0)
            .color(TEXT_MUTED),
    );
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        for style in [
            ClockStyle::ShadowWhite,
            ClockStyle::FrostedPill,
            ClockStyle::Invert,
            ClockStyle::WarmGold,
            ClockStyle::DarkInk,
        ] {
            pill_toggle(ui, style.label(), draft_cfg.clock_style == style, || {
                draft_cfg.clock_style = style;
            });
        }
    });
    divider(ui);

    // Individual widgets
    ui.label(RichText::new("Widgets").size(16.0).color(TEXT_PRIMARY));
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        let w = &mut draft_cfg.widgets;
        pill_toggle(ui, "Clock", w.clock, || w.clock = !w.clock);
        pill_toggle(ui, "Photo Info", w.photo_card, || {
            w.photo_card = !w.photo_card
        });
        pill_toggle(ui, "Weather", w.weather_widget, || {
            w.weather_widget = !w.weather_widget
        });
        pill_toggle(ui, "Radio", w.radio_widget, || {
            w.radio_widget = !w.radio_widget
        });
        pill_toggle(ui, "Timer", w.timer_widget, || {
            w.timer_widget = !w.timer_widget
        });
        pill_toggle(ui, "Alarm", w.alarm_widget, || {
            w.alarm_widget = !w.alarm_widget
        });
        pill_toggle(ui, "Upcoming", w.upcoming, || w.upcoming = !w.upcoming);
        pill_toggle(ui, "System", w.system_widget, || {
            w.system_widget = !w.system_widget
        });
        pill_toggle(ui, "Moon", w.moon_widget, || {
            w.moon_widget = !w.moon_widget
        });
        pill_toggle(ui, "GOES East", w.goes_east, || {
            w.goes_east = !w.goes_east
        });
        pill_toggle(ui, "Himawari-8", w.himawari8, || {
            w.himawari8 = !w.himawari8
        });
        pill_toggle(ui, "Calculator", w.calculator, || {
            w.calculator = !w.calculator
        });
        pill_toggle(ui, "TV Remote", w.tv_remote, || {
            w.tv_remote = !w.tv_remote
        });
        pill_toggle(ui, "Top Bar", w.top_bar, || w.top_bar = !w.top_bar);
        pill_toggle(ui, "Bottom Bar", w.bottom_bar, || {
            w.bottom_bar = !w.bottom_bar
        });
    });
    if !draft_cfg.widget_positions.is_empty() {
        ui.add_space(10.0);
        if flat_btn(ui, "Reset Dragged Widget Positions", BG_CONTROL, 260.0, 36.0) {
            draft_cfg.widget_positions.clear();
            action = Some(UiAction::ResetWidgetLayout);
        }
    }

    action
}

/// Weather & Time tab with a touch-friendly 5-digit US ZIP code keypad.
fn draw_tab_location(
    ui: &mut egui::Ui,
    draft_cfg: &mut FrameConfig,
    ui_state: &mut SettingsUiState,
    status: &StatusSnapshot<'_>,
) -> Option<UiAction> {
    let mut action = None;
    section_heading(ui, "Weather & Time");

    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new("US ZIP Code (weather.gov)")
                    .size(16.0)
                    .color(TEXT_PRIMARY),
            );
            let sub = if !ui_state.zip_status.is_empty() {
                ui_state.zip_status.clone()
            } else if !status.weather_location.is_empty() {
                format!("Current: {}", status.weather_location)
            } else {
                format!(
                    "Coords: {:.3}, {:.3}",
                    draft_cfg.weather_lat, draft_cfg.weather_lon
                )
            };
            ui.label(RichText::new(sub).size(13.0).color(TEXT_MUTED));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let shown = if draft_cfg.weather_zip.is_empty() {
                "-----".to_owned()
            } else {
                draft_cfg.weather_zip.clone()
            };
            Frame::none()
                .fill(BG_CONTROL)
                .rounding(Rounding::same(8.0))
                .inner_margin(Margin::symmetric(18.0, 8.0))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(shown)
                            .size(22.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                });
        });
    });
    ui.add_space(12.0);

    // Compact 2-row touch keypad (0-9 + Backspace + Apply)
    ui.horizontal(|ui| {
        for d in ['1', '2', '3', '4', '5', '6'] {
            if flat_btn(ui, &d.to_string(), BG_CONTROL, 62.0, 44.0)
                && draft_cfg.weather_zip.len() < 5
            {
                draft_cfg.weather_zip.push(d);
            }
        }
        if flat_btn(ui, icons::BACK, BG_CONTROL, 84.0, 44.0) {
            draft_cfg.weather_zip.pop();
        }
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        for d in ['7', '8', '9', '0'] {
            if flat_btn(ui, &d.to_string(), BG_CONTROL, 62.0, 44.0)
                && draft_cfg.weather_zip.len() < 5
            {
                draft_cfg.weather_zip.push(d);
            }
        }
        if flat_btn(ui, "Clear", BG_CONTROL, 84.0, 44.0) {
            draft_cfg.weather_zip.clear();
        }
        let can_apply = draft_cfg.weather_zip.len() == 5;
        let fill = if can_apply { BG_SELECTED } else { BG_CONTROL };
        if flat_btn(ui, "Apply ZIP", fill, 130.0, 44.0) && can_apply {
            ui_state.zip_status = format!("Looking up {}...", draft_cfg.weather_zip);
            action = Some(UiAction::LookupZip(draft_cfg.weather_zip.clone()));
        }
    });
    divider(ui);

    // Timezone slider
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Timezone  (UTC{:+})", draft_cfg.tz_offset_hours))
                .size(16.0)
                .color(TEXT_PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(
                egui::Slider::new(&mut draft_cfg.tz_offset_hours, -12..=14)
                    .step_by(1.0)
                    .show_value(false),
            );
        });
    });

    action
}

/// Google Drive public folder sync settings tab (supports multiple links + delete).
fn draw_tab_drive(
    ui: &mut egui::Ui,
    draft_cfg: &mut FrameConfig,
    ui_state: &mut SettingsUiState,
    status: &StatusSnapshot<'_>,
) -> Option<UiAction> {
    let mut action = None;
    section_heading(ui, "Google Drive Photo Sync");

    ui.label(
        RichText::new(
            "Add one or more public Google Drive folder links (or IDs). Images are auto-resized and deduplicated; deleting a photo from Drive keeps the local copy without re-importing.",
        )
        .size(13.0)
        .color(TEXT_MUTED),
    );
    ui.add_space(8.0);

    // Add new link input + Keyboard toggle
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Add Public Folder Link / ID")
                .size(14.0)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let lbl = if ui_state.editing_gdrive_url {
                "Done"
            } else {
                "Keyboard"
            };
            if flat_btn(
                ui,
                lbl,
                if ui_state.editing_gdrive_url {
                    BG_SELECTED
                } else {
                    BG_CONTROL
                },
                96.0,
                32.0,
            ) {
                ui_state.editing_gdrive_url = !ui_state.editing_gdrive_url;
            }
        });
    });
    ui.add_space(4.0);

    Frame::none()
        .fill(Color32::from_rgb(20, 23, 30))
        .stroke(Stroke::new(1.0_f32, DIVIDER))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::symmetric(10.0, 7.0))
        .show(ui, |ui| {
            ui.set_width(544.0);
            let shown = if ui_state.gdrive_input.trim().is_empty() {
                "Tap Keyboard to enter a link/ID, or paste via the QR-code website"
            } else {
                ui_state.gdrive_input.as_str()
            };
            ui.add(
                egui::Label::new(
                    RichText::new(shown)
                        .size(13.0)
                        .color(if ui_state.gdrive_input.trim().is_empty() {
                            TEXT_MUTED
                        } else {
                            Color32::from_rgb(125, 211, 252)
                        }),
                )
                .wrap(),
            );
        });

    if ui_state.editing_gdrive_url {
        ui.add_space(6.0);
        draw_url_keyboard(ui, &mut ui_state.gdrive_input, &mut ui_state.name_shift);
    }

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if flat_btn(ui, "Add & Sync", BG_SELECTED, 130.0, 36.0)
            && !ui_state.gdrive_input.trim().is_empty()
        {
            let url = ui_state.gdrive_input.trim().to_owned();
            ui_state.gdrive_input.clear();
            ui_state.editing_gdrive_url = false;
            action = Some(UiAction::AddGDriveUrl(url));
        }
        ui.add_space(8.0);
        let test_lbl = if status.gdrive_status.syncing {
            "Syncing..."
        } else {
            "Sync All Now"
        };
        if flat_btn(ui, test_lbl, BG_CONTROL, 130.0, 36.0) && !status.gdrive_status.syncing {
            action = Some(UiAction::TestGDriveSync);
        }
    });

    divider(ui);

    // Overall status summary + backoff schedule
    let gs = status.gdrive_status;
    let next_lbl = crate::gdrive::format_interval(gs.next_interval_secs.max(60));
    ui.label(
        RichText::new(format!(
            "{}  •  Imported total: {}  •  Interval: {} (max 3d)",
            gs.status_text, gs.total_imported_ever, next_lbl
        ))
        .size(12.0)
        .color(if !gs.last_error.is_empty() {
            Color32::from_rgb(254, 202, 202)
        } else {
            Color32::from_rgb(134, 239, 172)
        }),
    );
    ui.add_space(8.0);

    // Scrollable list of configured Google Drive links with Delete buttons
    if draft_cfg.gdrive_urls.is_empty() {
        ui.label(
            RichText::new(format!(
                "No folders configured yet. You can also add folders from your phone at http://{}:{}",
                status.local_ip, draft_cfg.web_port
            ))
            .size(13.0)
            .color(TEXT_MUTED),
        );
    } else {
        egui::ScrollArea::vertical()
            .max_height(if ui_state.editing_gdrive_url { 110.0 } else { 220.0 })
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let mut remove_idx: Option<usize> = None;
                for (idx, url) in draft_cfg.gdrive_urls.iter().enumerate() {
                    let link_st = gs.links.iter().find(|l| l.url == *url);
                    let has_err = link_st.is_some_and(|l| !l.last_error.is_empty());
                    Frame::none()
                        .fill(if has_err {
                            Color32::from_rgba_unmultiplied(127, 29, 29, 120)
                        } else {
                            Color32::from_rgb(24, 28, 36)
                        })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if has_err {
                                Color32::from_rgb(248, 113, 113)
                            } else {
                                DIVIDER
                            },
                        ))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(10.0, 8.0))
                        .show(ui, |ui| {
                            ui.set_width(536.0);
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    let title = link_st
                                        .filter(|l| !l.folder_name.is_empty())
                                        .map(|l| l.folder_name.as_str())
                                        .unwrap_or("Google Drive Folder");
                                    ui.label(
                                        RichText::new(title)
                                            .size(14.0)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    let short_url: String = url.chars().take(54).collect();
                                    ui.label(
                                        RichText::new(short_url).size(11.0).color(TEXT_MUTED),
                                    );
                                    if let Some(ls) = link_st
                                        && !ls.status_text.is_empty()
                                    {
                                        ui.label(
                                            RichText::new(&ls.status_text).size(12.0).color(
                                                if has_err {
                                                    Color32::from_rgb(254, 202, 202)
                                                } else {
                                                    Color32::from_rgb(134, 239, 172)
                                                },
                                            ),
                                        );
                                    }
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if flat_btn(
                                            ui,
                                            "Delete",
                                            Color32::from_rgb(153, 27, 27),
                                            74.0,
                                            32.0,
                                        ) {
                                            remove_idx = Some(idx);
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(6.0);
                }
                if let Some(idx) = remove_idx {
                    action = Some(UiAction::RemoveGDriveUrl(idx));
                }
            });
    }

    action
}

/// Compact touch keyboard with URL symbols for entering a Google Drive link or folder ID.
fn draw_url_keyboard(ui: &mut egui::Ui, target: &mut String, shift: &mut bool) {
    let rows: [&[&str]; 4] = [
        &["1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "-", "_"],
        &["q", "w", "e", "r", "t", "y", "u", "i", "o", "p", "/"],
        &["a", "s", "d", "f", "g", "h", "j", "k", "l", ".", ":"],
        &["z", "x", "c", "v", "b", "n", "m", "?", "="],
    ];
    Frame::none()
        .fill(Color32::from_rgb(24, 27, 34))
        .stroke(Stroke::new(1.0_f32, DIVIDER))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(8.0, 8.0))
        .show(ui, |ui| {
            for (r_idx, row) in rows.iter().enumerate() {
                ui.horizontal(|ui| {
                    if r_idx == 3
                        && flat_btn(
                            ui,
                            if *shift { "SHIFT" } else { "Shift" },
                            if *shift { BG_SELECTED } else { BG_CONTROL },
                            54.0,
                            32.0,
                        )
                    {
                        *shift = !*shift;
                    }
                    for &k in *row {
                        let ch = if *shift && k.chars().all(|c| c.is_ascii_alphabetic()) {
                            k.to_ascii_uppercase()
                        } else {
                            k.to_owned()
                        };
                        if flat_btn(ui, &ch, BG_CONTROL, 36.0, 32.0) && target.len() < 160 {
                            target.push_str(&ch);
                        }
                    }
                    if r_idx == 3 && flat_btn(ui, "Bksp", BG_CONTROL, 56.0, 32.0) {
                        target.pop();
                    }
                });
                ui.add_space(4.0);
            }
        });
}

/// Device tab: Boot Screen theme, Network IP & ADB Debug toggle, Hidden Photos, Rescan, Quit.
fn draw_tab_device(
    ui: &mut egui::Ui,
    draft_cfg: &mut FrameConfig,
    live_cfg: &FrameConfig,
    ui_state: &mut SettingsUiState,
    status: &StatusSnapshot<'_>,
    mode: &mut OverlayMode,
) -> Option<UiAction> {
    let mut action = None;
    section_heading(ui, "Device");

    // Frame Name (for multiple frames on the same network -> mDNS <slug>.local & Quick Share)
    let slug = draft_cfg.mdns_slug();
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new(format!("Frame Name:  {}", draft_cfg.quickshare_name))
                    .size(16.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(format!("mDNS: {slug}.local  •  Quick Share name"))
                    .size(13.0)
                    .color(TEXT_MUTED),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let lbl = if ui_state.editing_frame_name {
                "Done"
            } else {
                "Rename"
            };
            if flat_btn(
                ui,
                lbl,
                if ui_state.editing_frame_name {
                    BG_SELECTED
                } else {
                    BG_CONTROL
                },
                96.0,
                34.0,
            ) {
                ui_state.editing_frame_name = !ui_state.editing_frame_name;
            }
        });
    });
    ui.add_space(6.0);
    // Build version (yy.mmdd.## for releases, yy.mmdd.00-dev for local builds).
    ui.label(
        RichText::new(format!("PictureFrame v{}", crate::APP_VERSION))
            .size(13.0)
            .color(TEXT_MUTED),
    );
    #[cfg(all(target_os = "android", feature = "kitkat"))]
    {
        ui.add_space(6.0);
        let (busy, upd_msg) = crate::kitkat_updater::status_snapshot();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(upd_msg)
                    .size(12.5)
                    .color(TEXT_MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if flat_btn(
                    ui,
                    if busy { "Updating..." } else { "Check Updates" },
                    if busy { BG_CONTROL } else { BG_SELECTED },
                    136.0,
                    32.0,
                ) && !busy
                {
                    crate::kitkat_updater::trigger_manual_check();
                }
            });
        });
    }
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        for preset in [
            "Picture Frame",
            "Living Room",
            "Kitchen Frame",
            "Bedroom Frame",
            "Office Frame",
        ] {
            pill_toggle(
                ui,
                preset,
                draft_cfg.quickshare_name == preset,
                || {
                    draft_cfg.quickshare_name = preset.to_owned();
                },
            );
        }
    });
    if ui_state.editing_frame_name {
        ui.add_space(8.0);
        draw_mini_name_keyboard(ui, &mut draft_cfg.quickshare_name, &mut ui_state.name_shift);
    }
    divider(ui);

    // Network IP + ADB Debug (:5555) & mDNS (`<slug>.local`) toggle
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new(format!("IP Address:  {}", status.local_ip))
                    .size(16.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            let mdns_sub = if draft_cfg.adb_debug_enabled {
                format!("Debug :5555 ON  •  mDNS: {slug}.local")
            } else {
                "Debug :5555 OFF  •  mDNS hidden".to_owned()
            };
            ui.label(RichText::new(mdns_sub).size(13.0).color(TEXT_MUTED));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill_toggle(
                ui,
                "Off",
                !draft_cfg.adb_debug_enabled,
                || {
                    draft_cfg.adb_debug_enabled = false;
                    action = Some(UiAction::SetAdbDebug(false));
                },
            );
            pill_toggle(
                ui,
                "Debug On",
                draft_cfg.adb_debug_enabled,
                || {
                    draft_cfg.adb_debug_enabled = true;
                    action = Some(UiAction::SetAdbDebug(true));
                },
            );
        });
    });
    divider(ui);

    // Web Portal (Host a Site) + optional Password/PIN
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new(format!(
                    "Web Portal  (http://{}:{})",
                    status.local_ip, draft_cfg.web_port
                ))
                .size(15.0)
                .strong()
                .color(TEXT_PRIMARY),
            );
            let pw_lbl = if draft_cfg.web_password.is_empty() {
                "Password: None (open on local Wi-Fi)".to_owned()
            } else {
                format!("Password: {}", draft_cfg.web_password)
            };
            ui.label(RichText::new(pw_lbl).size(12.0).color(TEXT_MUTED));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill_toggle(ui, "Off", !draft_cfg.web_server_enabled, || {
                draft_cfg.web_server_enabled = false;
                action = Some(UiAction::SetWebServer(
                    false,
                    draft_cfg.web_password.clone(),
                ));
            });
            pill_toggle(ui, "Host Site", draft_cfg.web_server_enabled, || {
                draft_cfg.web_server_enabled = true;
                action = Some(UiAction::SetWebServer(
                    true,
                    draft_cfg.web_password.clone(),
                ));
            });
        });
    });
    if draft_cfg.web_server_enabled {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("PIN:").size(13.0).color(TEXT_MUTED));
            for d in ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'] {
                if flat_btn(ui, &d.to_string(), BG_CONTROL, 34.0, 32.0)
                    && draft_cfg.web_password.len() < 8
                {
                    draft_cfg.web_password.push(d);
                    action = Some(UiAction::SetWebServer(
                        true,
                        draft_cfg.web_password.clone(),
                    ));
                }
            }
            if flat_btn(ui, "Clear", BG_CONTROL, 56.0, 32.0) {
                draft_cfg.web_password.clear();
                action = Some(UiAction::SetWebServer(true, String::new()));
            }
        });
        ui.add_space(10.0);
        ui.label(
            RichText::new(format!(
                "Allowed Users ({})",
                live_cfg.authorized_users.len()
            ))
            .size(14.0)
            .strong()
            .color(TEXT_PRIMARY),
        );
        if live_cfg.authorized_users.is_empty() {
            ui.label(
                RichText::new("No paired devices yet. Tap Request Access on the web portal.")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
        } else {
            for user in &live_cfg.authorized_users {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("•  {}", user.alias))
                            .size(14.0)
                            .color(TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if flat_btn(ui, "Revoke", BG_DANGER, 86.0, 30.0) {
                            action = Some(UiAction::RevokeUser(user.token.clone()));
                        }
                    });
                });
            }
        }
    }
    divider(ui);

    // Android Quick Share (rquickshare LAN receiver)
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new(format!(
                    "Android Quick Share  (\"{}\")",
                    draft_cfg.quickshare_name
                ))
                .size(15.0)
                .strong()
                .color(TEXT_PRIMARY),
            );
            let sub = if draft_cfg.quickshare_enabled {
                if draft_cfg.quickshare_auto_accept {
                    "Visible on Wi-Fi • Auto-accepting incoming photos"
                } else {
                    "Visible on Wi-Fi • Prompts for 4-digit PIN & Accept"
                }
            } else {
                "Hidden from Android Quick Share"
            };
            ui.label(RichText::new(sub).size(12.0).color(TEXT_MUTED));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill_toggle(ui, "Off", !draft_cfg.quickshare_enabled, || {
                draft_cfg.quickshare_enabled = false;
                action = Some(UiAction::SetQuickShare(
                    false,
                    draft_cfg.quickshare_auto_accept,
                ));
            });
            pill_toggle(ui, "Quick Share On", draft_cfg.quickshare_enabled, || {
                draft_cfg.quickshare_enabled = true;
                action = Some(UiAction::SetQuickShare(
                    true,
                    draft_cfg.quickshare_auto_accept,
                ));
            });
        });
    });
    if draft_cfg.quickshare_enabled {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Incoming:").size(13.0).color(TEXT_MUTED));
            pill_toggle(ui, "Ask + PIN", !draft_cfg.quickshare_auto_accept, || {
                draft_cfg.quickshare_auto_accept = false;
                action = Some(UiAction::SetQuickShare(true, false));
            });
            pill_toggle(ui, "Auto-Accept", draft_cfg.quickshare_auto_accept, || {
                draft_cfg.quickshare_auto_accept = true;
                action = Some(UiAction::SetQuickShare(true, true));
            });
        });
    }
    divider(ui);

    ui.label(
        RichText::new(format!("{}  Boot Screen & Launcher Theme", icons::THEME))
            .size(16.0)
            .color(TEXT_PRIMARY),
    );
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        pill_toggle(
            ui,
            "Goldberg",
            draft_cfg.boot_theme == BootTheme::Goldberg,
            || draft_cfg.boot_theme = BootTheme::Goldberg,
        );
        pill_toggle(
            ui,
            "Fridberg",
            draft_cfg.boot_theme == BootTheme::Fridberg,
            || draft_cfg.boot_theme = BootTheme::Fridberg,
        );
        ui.add_space(12.0);
        if flat_btn(
            ui,
            &format!("{}  Apply Theme", icons::CHECK),
            BG_SELECTED,
            160.0,
            38.0,
        ) {
            action = Some(UiAction::ApplyBootTheme(draft_cfg.boot_theme));
        }
    });
    divider(ui);

    // Hidden photos
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Hidden Photos: {}", live_cfg.hidden_photos.len()))
                .size(16.0)
                .color(TEXT_PRIMARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if !live_cfg.hidden_photos.is_empty()
                && flat_btn(ui, "Restore All", BG_CONTROL, 130.0, 38.0)
            {
                action = Some(UiAction::RestoreHidden);
            }
        });
    });
    divider(ui);

    ui.horizontal(|ui| {
        if flat_btn(
            ui,
            &format!("{}  Rescan Photos", icons::REFRESH),
            BG_CONTROL,
            170.0,
            42.0,
        ) {
            action = Some(UiAction::Rescan);
            *mode = OverlayMode::Hidden;
        }
        if flat_btn(
            ui,
            &format!("{}  Quit App", icons::POWER),
            BG_DANGER,
            150.0,
            42.0,
        ) {
            action = Some(UiAction::Quit);
        }
    });

    action
}

/// Clean section heading inside a settings tab.
fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .size(20.0)
            .strong()
            .color(TEXT_PRIMARY),
    );
    ui.add_space(14.0);
}

/// Subtle horizontal hairline divider.
fn divider(ui: &mut egui::Ui) {
    ui.add_space(10.0);
    let rect = ui.allocate_space(Vec2::new(ui.available_width(), 1.0)).1;
    ui.painter()
        .line_segment([rect.left_center(), rect.right_center()], Stroke::new(1.0_f32, DIVIDER));
    ui.add_space(10.0);
}

/// Clean neutral modal frame without loud borders.
fn modal_frame() -> Frame {
    Frame::none()
        .fill(BG_PANEL)
        .stroke(Stroke::new(1.0_f32, DIVIDER))
        .rounding(Rounding::same(14.0))
        .inner_margin(Margin::same(22.0))
}

/// Flat neutral button with subtle rounding.
fn flat_btn(ui: &mut egui::Ui, label: &str, fill: Color32, min_w: f32, min_h: f32) -> bool {
    let btn = egui::Button::new(RichText::new(label).size(15.0).color(TEXT_PRIMARY))
        .fill(fill)
        .stroke(Stroke::NONE)
        .rounding(Rounding::same(8.0))
        .min_size(Vec2::new(min_w, min_h));
    ui.add(btn).clicked()
}

/// Compact pill toggle for settings options.
fn pill_toggle(ui: &mut egui::Ui, label: &str, selected: bool, on_click: impl FnOnce()) {
    let fill = if selected { BG_SELECTED } else { BG_CONTROL };
    let btn = egui::Button::new(RichText::new(label).size(14.0).color(TEXT_PRIMARY))
        .fill(fill)
        .stroke(Stroke::NONE)
        .rounding(Rounding::same(8.0))
        .min_size(Vec2::new(76.0, 36.0));
    if ui.add(btn).clicked() {
        on_click();
    }
}

/// Compact dark-theme touch keyboard for typing a custom Frame Name inside Settings -> Device.
fn draw_mini_name_keyboard(ui: &mut egui::Ui, target: &mut String, shift: &mut bool) {
    let rows: [&[&str]; 4] = [
        &["1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "-"],
        &["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"],
        &["a", "s", "d", "f", "g", "h", "j", "k", "l"],
        &["z", "x", "c", "v", "b", "n", "m"],
    ];
    Frame::none()
        .fill(Color32::from_rgb(24, 27, 34))
        .stroke(Stroke::new(1.0_f32, DIVIDER))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(10.0, 8.0))
        .show(ui, |ui| {
            for (r_idx, row) in rows.iter().enumerate() {
                ui.horizontal(|ui| {
                    if r_idx == 3 && flat_btn(ui, if *shift { "SHIFT" } else { "Shift" }, if *shift { BG_SELECTED } else { BG_CONTROL }, 60.0, 34.0) {
                        *shift = !*shift;
                    }
                    for &k in *row {
                        let ch = if *shift {
                            k.to_ascii_uppercase()
                        } else {
                            k.to_owned()
                        };
                        if flat_btn(ui, &ch, BG_CONTROL, 42.0, 34.0) && target.len() < 32 {
                            target.push_str(&ch);
                            if *shift {
                                *shift = false;
                            }
                        }
                    }
                    if r_idx == 3 && flat_btn(ui, "⌫", BG_CONTROL, 56.0, 34.0) {
                        target.pop();
                    }
                });
                ui.add_space(4.0);
            }
            ui.horizontal(|ui| {
                if flat_btn(ui, "Space", BG_CONTROL, 220.0, 32.0) && target.len() < 32 {
                    target.push(' ');
                }
                if flat_btn(ui, "Clear", BG_DANGER, 72.0, 32.0) {
                    target.clear();
                }
            });
        });
}
