//! Platform-side GL objects shared by the frame loop.
//!
//! The EGL context/display/surface stay Android-side (they are created and
//! torn down by `android_main`); this struct groups only the objects the
//! shared draw code needs.

use std::sync::Arc;

use crate::renderer::SlideRenderer;

/// GL-side render state, created once the EGL surface exists.
pub(crate) struct Gfx {
    pub gl: Option<Arc<glow::Context>>,
    pub slide_renderer: Option<SlideRenderer>,
    pub egui_painter: Option<egui_glow::Painter>,
    pub clock_painter: Option<egui_glow::Painter>,
    pub width: i32,
    pub height: i32,
}

impl Gfx {
    pub fn new() -> Self {
        Self {
            gl: None,
            slide_renderer: None,
            egui_painter: None,
            clock_painter: None,
            width: 1920,
            height: 1080,
        }
    }
}