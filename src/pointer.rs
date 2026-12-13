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
                    let gesture = if !was_widget_drag {
                        self.hold.on_up(x, y, screen_width.max(1) as f32)
                    } else {
                        self.hold.cancel();
                        None
                    };
                    if self.cfg.display_mode == crate::config::DisplayMode::Widgets {
                        self.raw_input.events.push(egui::Event::PointerMoved(pos));
                        self.raw_input.events.push(egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                    return gesture;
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::config::DisplayMode;
    use crate::ui::OverlayMode;

    fn test_state(mode: DisplayMode) -> FrameState {
        let dir = std::env::temp_dir().join(format!(
            "pf_pointer_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut st = FrameState::new(&dir);
        st.cfg.display_mode = mode;
        st.overlay_mode = OverlayMode::Hidden;
        st.raw_input.events.clear();
        st
    }

    fn count_button_events(events: &[egui::Event], pressed_val: bool) -> usize {
        events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    egui::Event::PointerButton {
                        button: egui::PointerButton::Primary,
                        pressed,
                        ..
                    } if *pressed == pressed_val
                )
            })
            .count()
    }

    #[test]
    fn tap_in_widgets_mode_emits_egui_release_and_returns_tap_gesture() {
        let mut st = test_state(DisplayMode::Widgets);
        let down = st.on_pointer(PointerPhase::Down, 400.0, 300.0, false, 1920);
        assert!(down.is_none());
        let up = st.on_pointer(PointerPhase::Up, 402.0, 301.0, false, 1920);
        assert_eq!(up, Some(GestureEvent::Tap));
        assert_eq!(
            count_button_events(&st.raw_input.events, true),
            1,
            "expected primary press event for egui"
        );
        assert_eq!(
            count_button_events(&st.raw_input.events, false),
            1,
            "tap must NOT early-return before emitting primary release to egui"
        );
    }

    #[test]
    fn swipe_left_and_right_in_widgets_mode_emit_egui_release_and_swipe_gesture() {
        let mut st = test_state(DisplayMode::Widgets);
        st.on_pointer(PointerPhase::Down, 900.0, 400.0, false, 1920);
        st.on_pointer(PointerPhase::Move, 500.0, 405.0, false, 1920);
        let up = st.on_pointer(PointerPhase::Up, 450.0, 405.0, false, 1920);
        assert!(
            matches!(up, Some(GestureEvent::SwipeLeft(dx)) if dx < 0.0),
            "expected SwipeLeft, got {up:?}"
        );
        assert_eq!(count_button_events(&st.raw_input.events, true), 1);
        assert_eq!(count_button_events(&st.raw_input.events, false), 1);

        st.raw_input.events.clear();
        st.on_pointer(PointerPhase::Down, 450.0, 400.0, false, 1920);
        st.on_pointer(PointerPhase::Move, 900.0, 402.0, false, 1920);
        let up = st.on_pointer(PointerPhase::Up, 950.0, 402.0, false, 1920);
        assert!(
            matches!(up, Some(GestureEvent::SwipeRight(dx)) if dx > 0.0),
            "expected SwipeRight, got {up:?}"
        );
        assert_eq!(count_button_events(&st.raw_input.events, true), 1);
        assert_eq!(count_button_events(&st.raw_input.events, false), 1);
    }

    #[test]
    fn cancel_in_widgets_mode_emits_egui_release_and_cancels_hold() {
        let mut st = test_state(DisplayMode::Widgets);
        st.on_pointer(PointerPhase::Down, 500.0, 500.0, false, 1920);
        let cancel = st.on_pointer(PointerPhase::Cancel, 500.0, 500.0, false, 1920);
        assert!(cancel.is_none());
        assert_eq!(count_button_events(&st.raw_input.events, false), 1);
        assert_eq!(st.hold.progress(), 0.0);
    }

    #[test]
    fn modal_open_routes_pointer_to_egui_without_photo_gestures() {
        let mut st = test_state(DisplayMode::PhotoOnly);
        assert!(st.on_pointer(PointerPhase::Down, 300.0, 300.0, true, 1920).is_none());
        assert!(st.on_pointer(PointerPhase::Up, 300.0, 300.0, true, 1920).is_none());
        assert_eq!(count_button_events(&st.raw_input.events, true), 1);
        assert_eq!(count_button_events(&st.raw_input.events, false), 1);
    }

    #[test]
    fn photo_only_mode_does_not_push_egui_events_when_hidden() {
        let mut st = test_state(DisplayMode::PhotoOnly);
        st.on_pointer(PointerPhase::Down, 300.0, 300.0, false, 1920);
        let up = st.on_pointer(PointerPhase::Up, 300.0, 300.0, false, 1920);
        assert_eq!(up, Some(GestureEvent::Tap));
        assert!(st.raw_input.events.is_empty());
    }

    #[test]
    fn scroll_event_pushes_egui_mouse_wheel() {
        let mut st = test_state(DisplayMode::Widgets);
        st.on_scroll(48.0);
        assert!(matches!(
            st.raw_input.events.as_slice(),
            [egui::Event::MouseWheel { delta, .. }] if (delta.y + 48.0).abs() < 0.01
        ));
    }
}