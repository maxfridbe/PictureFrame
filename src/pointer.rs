//! Shared single-pointer input logic (mouse / touch), split from the
//! `android_main` touch drain so Linux and web can reuse it.
//!
//! Contains EXACTLY the existing single-pointer behaviour for both
//! situations:
//!
//! (a) menu hidden and no modal — widget touch + hold detector +
//!     conditional egui events in Widgets display mode;
//! (b) the egui-only branch (hold cancelled, egui pointer events).
//!
//! Multi-touch GOES pinch stays in `android_main`. Mentions no
//! egl/AndroidApp/MotionAction/InputEvent.

use crate::ui::GestureEvent;

/// Web-only UI scale factor. On wasm the layout is a fixed-pixel design built
/// for 1280x720; on smaller canvases the whole egui UI is scaled down via
/// `pixels_per_point` (`min(1, h/720, w/1280)`) and pointer coordinates must
/// be divided by the same factor so hit-testing lines up. Always 1.0 on
/// Android and Linux (their paths never call this).
#[cfg(target_arch = "wasm32")]
pub fn web_ui_scale(canvas_w: i32, canvas_h: i32) -> f32 {
    if canvas_w <= 0 || canvas_h <= 0 {
        return 1.0;
    }
    (canvas_h as f32 / 720.0)
        .min(canvas_w as f32 / 1280.0)
        .clamp(0.1, 1.0)
}

/// Web-only pointer coordinate scaling (see `web_ui_scale`). Native callers
/// never scale; only the web event handlers call this.
#[cfg(target_arch = "wasm32")]
pub fn web_scale_pointer(x: f32, y: f32, canvas_w: i32, canvas_h: i32) -> (f32, f32) {
    let scale = web_ui_scale(canvas_w, canvas_h);
    (x / scale, y / scale)
}

/// Single-pointer event phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerPhase {
    Down,
    Move,
    Up,
    /// Only constructed by the Android touch drain (`MotionAction::Cancel`).
    #[allow(dead_code)]
    Cancel,
}

use crate::frame_state::FrameState;

impl FrameState {
    /// Routes a single pointer event.
    ///
    /// Returns the gesture detected on `Up` (only in the hidden-menu
    /// branch), mirroring the old `pending_gesture` yield.
    pub fn on_pointer(
        &mut self,
        phase: PointerPhase,
        x: f32,
        y: f32,
        modal_open: bool,
        screen_width: i32,
    ) -> Option<GestureEvent> {
        let pos = egui::pos2(x, y);

        if self.overlay_mode == crate::ui::OverlayMode::Hidden && !modal_open {
            match phase {
                PointerPhase::Down => {
                    self.widget_state.on_touch_down(x, y);
                    if !self.widget_state.is_holding_or_dragging() {
                        self.hold.on_down(x, y);
                    }
                    if self.cfg.display_mode == crate::config::DisplayMode::Widgets {
                        self.raw_input.events.push(egui::Event::PointerMoved(pos));
                        self.raw_input.events.push(egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                }
                PointerPhase::Move => {
                    self.widget_state.on_touch_move(x, y);
                    if !self.widget_state.is_holding_or_dragging() {
                        self.hold.on_move(x, y);
                    } else {
                        self.hold.cancel();
                    }
                    if self.cfg.display_mode == crate::config::DisplayMode::Widgets {
                        self.raw_input.events.push(egui::Event::PointerMoved(pos));
                    }
                }
                PointerPhase::Up => {
                    let was_widget_drag = self.widget_state.is_holding_or_dragging();
                    self.widget_state.on_touch_up();
                    if !was_widget_drag {
                        if let Some(gev) = self.hold.on_up(x, y, screen_width.max(1) as f32) {
                            return Some(gev);
                        }
                    } else {
                        self.hold.cancel();
                    }
                    if self.cfg.display_mode == crate::config::DisplayMode::Widgets {
                        self.raw_input.events.push(egui::Event::PointerMoved(pos));
                        self.raw_input.events.push(egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                }
                PointerPhase::Cancel => {
                    self.widget_state.on_touch_up();
                    self.hold.cancel();
                    if self.cfg.display_mode == crate::config::DisplayMode::Widgets {
                        self.raw_input.events.push(egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                }
            }
            None
        } else {
            self.hold.cancel();
            match phase {
                PointerPhase::Down => {
                    self.raw_input.events.push(egui::Event::PointerMoved(pos));
                    self.raw_input.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                PointerPhase::Move => {
                    self.raw_input.events.push(egui::Event::PointerMoved(pos));
                }
                PointerPhase::Up | PointerPhase::Cancel => {
                    self.raw_input.events.push(egui::Event::PointerMoved(pos));
                    self.raw_input.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
            }
            None
        }
    }

    /// Routes a mouse-wheel scroll delta (pixels) to egui.
    ///
    /// egui turns this into `Event::MouseWheel`, which its `ScrollArea`s
    /// consume (settings screen, calendar editor).
    pub fn on_scroll(&mut self, dy: f32) {
        self.raw_input
            .events
            .push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -dy), modifiers: egui::Modifiers::NONE });
    }
}