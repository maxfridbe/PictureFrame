//! Minimal Linux desktop entry point (step 3a): opens a 1280x720 window with
//! an OpenGL context and clears it to a solid dark blue. No PictureFrame UI
//! yet — that arrives in step 3b.
//!
//! Targets winit 0.30, glutin 0.32, glutin-winit 0.5, glow 0.14 APIs.

#![cfg(feature = "linux")]

use std::num::NonZeroU32;

use glutin::config::{ConfigTemplateBuilder, GlConfig};
use glutin::context::{ContextAttributesBuilder, NotCurrentGlContext, PossiblyCurrentContext};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{GlSurface, Surface, SurfaceAttributesBuilder, WindowSurface};
use glutin_winit::DisplayBuilder;
use raw_window_handle::HasWindowHandle;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopBuilder};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowAttributes, WindowId};

struct App {
    window: Option<Window>,
    surface: Option<Surface<WindowSurface>>,
    gl_context: Option<PossiblyCurrentContext>,
    glow_ctx: Option<glow::Context>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let window_attributes = WindowAttributes::default()
            .with_title("PictureFrame")
            .with_inner_size(winit::dpi::PhysicalSize::new(1280, 720));

        let display_builder =
            DisplayBuilder::new().with_window_attributes(Some(window_attributes));

        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .with_transparency(false);

        let (window, gl_config) = display_builder
            .build(event_loop, template, |mut configs| {
                configs.next().expect("no suitable GL config found")
            })
            .expect("no suitable GL config found");

        let window = window.expect("window creation failed");

        let gl_display = gl_config.display();
        let raw_handle = window.window_handle().expect("no window handle").as_raw();
        let context_attributes = ContextAttributesBuilder::new().build(Some(raw_handle));
        let not_current = unsafe {
            gl_display
                .create_context(&gl_config, &context_attributes)
                .expect("failed to create GL context")
        };

        let surface_attributes = unsafe {
            SurfaceAttributesBuilder::<WindowSurface>::new().build(
                raw_handle,
                NonZeroU32::new(1280).unwrap(),
                NonZeroU32::new(720).unwrap(),
            )
        };
        let surface: Surface<WindowSurface> = unsafe {
            gl_display
                .create_window_surface(&gl_config, &surface_attributes)
                .expect("failed to create window surface")
        };
        let gl_context = unsafe { not_current.make_current(&surface) }
            .expect("make_current failed");

        let glow_ctx = unsafe {
            glow::Context::from_loader_function_cstr(|name| {
                gl_display.get_proc_address(name) as *const _
            })
        };
        let version = unsafe { glow::HasContext::get_parameter_string(&glow_ctx, glow::VERSION) };
        println!("picture-frame: GL {version}");

        self.window = Some(window);
        self.surface = Some(surface);
        self.gl_context = Some(gl_context);
        self.glow_ctx = Some(glow_ctx);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::KeyboardInput {
                event: key_event,
                ..
            } => {
                if key_event.state == ElementState::Pressed
                    && key_event.logical_key == Key::Named(NamedKey::Escape)
                {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let (Some(glow_ctx), Some(gl_context), Some(surface), Some(window)) = (
            &self.glow_ctx,
            &self.gl_context,
            &self.surface,
            &self.window,
        ) {
            unsafe {
                glow::HasContext::clear_color(glow_ctx, 0.05, 0.1, 0.3, 1.0);
                glow::HasContext::clear(glow_ctx, glow::COLOR_BUFFER_BIT);
            }
            let _ = surface.swap_buffers(gl_context);
            window.request_redraw();
        }
    }
}

fn main() {
    let event_loop = EventLoopBuilder::new().build().expect("event loop build failed");
    event_loop.set_control_flow(ControlFlow::Poll);
    event_loop
        .run_app(&mut App {
            window: None,
            surface: None,
            gl_context: None,
            glow_ctx: None,
        })
        .expect("event loop error");
}