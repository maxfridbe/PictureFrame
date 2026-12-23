// Rust guideline compliant 2026-02-21

//! OpenGL ES 2.0 renderer for Ken Burns move-fade slides, card-view horizontal swiping,
//! and pixel-level background-inverting clock compositing.

use std::sync::Arc;

use anyhow::{Result, bail};
use glow::HasContext;
use rand::Rng;

use crate::config::{FitMode, MotionLevel};
use crate::photos::{DecodedPhoto, PhotoDate};

/// Width of the offscreen FBO used to render the background-inverting clock overlay.
pub const CLOCK_FBO_W: u32 = 900;

/// Height of the offscreen FBO used to render the background-inverting clock overlay.
pub const CLOCK_FBO_H: u32 = 340;

/// Power-of-two edge length for the offscreen ping-pong FBOs used to build a true
/// separable Gaussian backdrop without sparse-tap ripples or high-frequency moire.
const BLUR_FBO_SIZE: i32 = 128;

/// Dark gutter width in pixels separating adjacent photo cards during horizontal swipe.
pub const CARD_GAP_PX: f32 = 24.0;

/// Fullscreen quad vertex shader (GLES 2.0 / GLSL ES 1.00).
const VERT_SRC: &str = r#"
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
uniform vec2 u_scale;
uniform vec2 u_offset;

void main() {
    vec2 pos = a_pos * u_scale + u_offset;
    gl_Position = vec4(pos, 0.0, 1.0);
    v_uv = a_uv;
}
"#;

/// Textured quad fragment shader with uniform alpha, dimming, and optional
/// Interleaved Gradient Noise dithering to prevent 8-bit tonal banding on dark blurred backdrops.
const FRAG_SRC: &str = r#"
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
varying vec2 v_uv;
uniform sampler2D u_tex;
uniform float u_alpha;
uniform float u_dither;
uniform float u_dim;

void main() {
    vec4 color = texture2D(u_tex, v_uv);
    vec3 rgb = color.rgb * u_dim;
    if (u_dither > 0.5) {
        vec2 p = mod(gl_FragCoord.xy, 64.0);
        float ign = fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715))));
        rgb = clamp(rgb + (ign - 0.5) / 255.0, 0.0, 1.0);
    }
    gl_FragColor = vec4(rgb, color.a * u_alpha);
}
"#;

/// Identity-UV fullscreen vertex shader for offscreen FBO blur passes (preserves texture orientation
/// with zero vertical flips across arbitrary pass counts).
const BLUR_VERT_SRC: &str = r#"
attribute vec2 a_pos;
varying vec2 v_uv;

void main() {
    gl_Position = vec4(a_pos, 0.0, 1.0);
    v_uv = a_pos * 0.5 + 0.5;
}
"#;

/// Offscreen GLES 2.0 downsample + 9-tap separable Gaussian blur fragment shader.
///
/// - When both `u_dir.x > 0.0` and `u_dir.y > 0.0`, performs a 4x4 anti-aliased box downsample
///   across one destination texel cell to eliminate checkerboard / fine-edge aliasing.
/// - Otherwise performs a continuous 9-tap separable Gaussian blur (`sigma = 2.0`) along `u_dir`.
const BLUR_FRAG_SRC: &str = r#"
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
varying vec2 v_uv;
uniform sampler2D u_tex;
uniform vec2 u_dir;

void main() {
    if (u_dir.x > 0.0 && u_dir.y > 0.0) {
        vec2 o1 = u_dir * 0.125;
        vec2 o3 = u_dir * 0.375;
        vec4 acc = vec4(0.0);
        acc += texture2D(u_tex, clamp(v_uv + vec2(-o3.x, -o3.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2(-o1.x, -o3.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2( o1.x, -o3.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2( o3.x, -o3.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2(-o3.x, -o1.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2(-o1.x, -o1.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2( o1.x, -o1.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2( o3.x, -o1.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2(-o3.x,  o1.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2(-o1.x,  o1.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2( o1.x,  o1.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2( o3.x,  o1.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2(-o3.x,  o3.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2(-o1.x,  o3.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2( o1.x,  o3.y), 0.0, 1.0));
        acc += texture2D(u_tex, clamp(v_uv + vec2( o3.x,  o3.y), 0.0, 1.0));
        gl_FragColor = acc * 0.0625;
        return;
    }

    vec4 acc = texture2D(u_tex, v_uv) * 0.20236;
    acc += texture2D(u_tex, clamp(v_uv + u_dir * 1.0, 0.0, 1.0)) * 0.17904;
    acc += texture2D(u_tex, clamp(v_uv - u_dir * 1.0, 0.0, 1.0)) * 0.17904;
    acc += texture2D(u_tex, clamp(v_uv + u_dir * 2.0, 0.0, 1.0)) * 0.12401;
    acc += texture2D(u_tex, clamp(v_uv - u_dir * 2.0, 0.0, 1.0)) * 0.12401;
    acc += texture2D(u_tex, clamp(v_uv + u_dir * 3.0, 0.0, 1.0)) * 0.06723;
    acc += texture2D(u_tex, clamp(v_uv - u_dir * 3.0, 0.0, 1.0)) * 0.06723;
    acc += texture2D(u_tex, clamp(v_uv + u_dir * 4.0, 0.0, 1.0)) * 0.02854;
    acc += texture2D(u_tex, clamp(v_uv - u_dir * 4.0, 0.0, 1.0)) * 0.02854;
    gl_FragColor = acc;
}
"#;

/// Multiplicative warm color-gamut shift shader for Night Mode (GLES 2.0 / GLSL ES 1.00).
/// Rendered over the final framebuffer with `GL_DST_COLOR, GL_ZERO` so pure blacks stay pure
/// black while whites and photos shift smoothly to a ~2700K eye-friendly warm amber gamut.
const NIGHT_FRAG_SRC: &str = r#"
precision mediump float;
uniform vec3 u_tint;

void main() {
    gl_FragColor = vec4(u_tint, 1.0);
}
"#;

/// Aspect-ratio mismatch above which `FitMode::Cover` switches to blurred reflection fill.
const BLURRED_FILL_COVER_THRESHOLD: f32 = 1.35;

/// Aspect-ratio mismatch above which `FitMode::Contain` / pinch-fit draws a blurred backdrop.
const BLURRED_FILL_CONTAIN_THRESHOLD: f32 = 1.04;

/// Returns `true` when the slide should render a blurred reflection backdrop behind a
/// `Contain`-fitted foreground instead of cropping heavily or showing black bars.
pub fn should_use_blurred_fill(
    img_aspect: f32,
    scr_aspect: f32,
    fit_mode: FitMode,
    blurred_fill: bool,
    exact_fit: bool,
) -> bool {
    if !blurred_fill || img_aspect <= 0.0 || scr_aspect <= 0.0 {
        return false;
    }
    let mismatch = (img_aspect / scr_aspect).max(scr_aspect / img_aspect);
    if exact_fit || fit_mode == FitMode::Contain {
        mismatch > BLURRED_FILL_CONTAIN_THRESHOLD
    } else {
        mismatch > BLURRED_FILL_COVER_THRESHOLD
    }
}

/// Vertex data for a unit fullscreen quad: (x, y, u, v) as a 4-vertex triangle strip.
const QUAD_VERTS: [f32; 16] = [
    -1.0, -1.0, 0.0, 1.0, // bottom-left
    1.0, -1.0, 1.0, 1.0, // bottom-right
    -1.0, 1.0, 0.0, 0.0, // top-left
    1.0, 1.0, 1.0, 0.0, // top-right
];

/// Stride in bytes between consecutive vertices (4 floats).
const VERT_STRIDE: i32 = 4 * std::mem::size_of::<f32>() as i32;

/// Byte offset of UV coordinates within each vertex (after 2 floats).
const UV_OFFSET: i32 = 2 * std::mem::size_of::<f32>() as i32;

/// Randomized Ken Burns motion trajectory for a single slide.
#[derive(Debug, Clone, Copy)]
pub struct SlideMotion {
    /// Starting zoom multiplier (>= 1.0).
    pub zoom_start: f32,
    /// Ending zoom multiplier (>= 1.0).
    pub zoom_end: f32,
    /// Starting normalized pan offset (x, y) in NDC-like units.
    pub pan_start: [f32; 2],
    /// Ending normalized pan offset (x, y).
    pub pan_end: [f32; 2],
}

impl SlideMotion {
    /// Generates a smooth randomized pan-and-zoom trajectory for the given motion level.
    pub fn random(level: MotionLevel) -> Self {
        let zoom_delta = level.zoom_delta();
        let pan = level.pan_amount();
        if zoom_delta == 0.0 {
            return Self {
                zoom_start: 1.0,
                zoom_end: 1.0,
                pan_start: [0.0, 0.0],
                pan_end: [0.0, 0.0],
            };
        }
        let mut rng = rand::thread_rng();
        let zoom_in: bool = rng.r#gen();
        let base_zoom = 1.0 + pan * 1.4;
        let (zoom_start, zoom_end) = if zoom_in {
            (base_zoom, base_zoom + zoom_delta)
        } else {
            (base_zoom + zoom_delta, base_zoom)
        };
        let dx = rng.gen_range(-pan..=pan);
        let dy = rng.gen_range(-pan..=pan);
        Self {
            zoom_start,
            zoom_end,
            pan_start: [-dx, -dy],
            pan_end: [dx, dy],
        }
    }
}

/// GPU-resident photo texture and EXIF metadata for an active slide.
pub struct Slide {
    /// OpenGL texture handle.
    pub texture: glow::Texture,
    /// Source image display name.
    pub name: String,
    /// Texture width in pixels.
    pub width: u32,
    /// Texture height in pixels.
    pub height: u32,
    /// Capture date from EXIF (or filename/mtime fallback).
    pub taken_date: Option<PhotoDate>,
    /// Optional camera model from EXIF.
    pub camera_model: Option<String>,
    /// Ken Burns motion parameters.
    pub motion: SlideMotion,
    /// Elapsed playback seconds since this slide became visible.
    pub elapsed: f32,
}

impl Slide {
    /// Uploads a decoded RGBA photo to an OpenGL ES 2.0 texture.
    pub fn from_decoded(
        gl: &glow::Context,
        photo: DecodedPhoto,
        motion_level: MotionLevel,
    ) -> Result<Self> {
        // SAFETY: `gl` is bound to a current EGL/GLES2 context on this thread, and
        // `photo.rgba` contains `photo.width * photo.height * 4` RGBA8 bytes.
        let texture = unsafe {
            let tex = gl
                .create_texture()
                .map_err(|e| anyhow::anyhow!("glCreateTexture failed: {e}"))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                photo.width as i32,
                photo.height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                Some(&photo.rgba),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
            tex
        };

        Ok(Self {
            texture,
            name: photo.name,
            width: photo.width,
            height: photo.height,
            taken_date: photo.taken_date,
            camera_model: photo.camera_model,
            motion: SlideMotion::random(motion_level),
            elapsed: 0.0,
        })
    }

    /// Creates a zero-motion GPU slide texture from a decoded Motion Photo RGBA video frame.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn from_rgba(
        gl: &glow::Context,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Self> {
        let texture = unsafe {
            let tex = gl
                .create_texture()
                .map_err(|e| anyhow::anyhow!("glCreateTexture failed: {e}"))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                Some(rgba),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
            tex
        };
        Ok(Self {
            texture,
            name: String::new(),
            width,
            height,
            taken_date: None,
            camera_model: None,
            motion: SlideMotion::random(MotionLevel::Off),
            elapsed: 0.0,
        })
    }

    /// Updates an existing Motion Photo slide texture in-place (reusing allocation when dimensions match).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn update_rgba(&mut self, gl: &glow::Context, width: u32, height: u32, rgba: &[u8]) {
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            if self.width == width && self.height == height {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(rgba),
                );
            } else {
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA as i32,
                    width as i32,
                    height as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    Some(rgba),
                );
                self.width = width;
                self.height = height;
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }

    /// Releases the underlying OpenGL texture handle.
    pub fn destroy(self, gl: &glow::Context) {
        // SAFETY: `gl` is the current context that owns `self.texture`.
        unsafe {
            gl.delete_texture(self.texture);
        }
    }
}

/// GLES 2.0 renderer for fullscreen photo slides, card-view swiping, and inverted clock FBO.
pub struct SlideRenderer {
    gl: Arc<glow::Context>,
    program: glow::Program,
    vbo: glow::Buffer,
    a_pos: u32,
    a_uv: u32,
    u_scale: Option<glow::UniformLocation>,
    u_offset: Option<glow::UniformLocation>,
    u_tex: Option<glow::UniformLocation>,
    u_alpha: Option<glow::UniformLocation>,
    u_dither: Option<glow::UniformLocation>,
    u_dim: Option<glow::UniformLocation>,
    clock_fbo: glow::Framebuffer,
    clock_tex: glow::Texture,
    blur_program: glow::Program,
    blur_a_pos: u32,
    blur_u_tex: Option<glow::UniformLocation>,
    blur_u_dir: Option<glow::UniformLocation>,
    blur_fbo_a: glow::Framebuffer,
    blur_tex_a: glow::Texture,
    blur_fbo_b: glow::Framebuffer,
    blur_tex_b: glow::Texture,
    night_program: glow::Program,
    night_a_pos: u32,
    night_u_scale: Option<glow::UniformLocation>,
    night_u_offset: Option<glow::UniformLocation>,
    night_u_tint: Option<glow::UniformLocation>,
}

impl SlideRenderer {
    /// Compiles shaders, allocates the static fullscreen quad VBO, and creates the clock FBO.
    pub fn new(gl: Arc<glow::Context>) -> Result<Self> {
        // SAFETY: `gl` is bound to a current GLES 2.0 context on this thread.
        unsafe {
            let program = compile_program(&gl, VERT_SRC, FRAG_SRC)?;
            let blur_program = compile_program(&gl, BLUR_VERT_SRC, BLUR_FRAG_SRC)?;
            let blur_a_pos = gl
                .get_attrib_location(blur_program, "a_pos")
                .ok_or_else(|| anyhow::anyhow!("missing blur shader attribute a_pos"))?;
            let blur_u_tex = gl.get_uniform_location(blur_program, "u_tex");
            let blur_u_dir = gl.get_uniform_location(blur_program, "u_dir");
            let night_program = compile_program(&gl, VERT_SRC, NIGHT_FRAG_SRC)?;
            let night_a_pos = gl
                .get_attrib_location(night_program, "a_pos")
                .ok_or_else(|| anyhow::anyhow!("missing night shader attribute a_pos"))?;
            let night_u_scale = gl.get_uniform_location(night_program, "u_scale");
            let night_u_offset = gl.get_uniform_location(night_program, "u_offset");
            let night_u_tint = gl.get_uniform_location(night_program, "u_tint");
            let vbo = gl
                .create_buffer()
                .map_err(|e| anyhow::anyhow!("glCreateBuffer failed: {e}"))?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let bytes: &[u8] = std::slice::from_raw_parts(
                QUAD_VERTS.as_ptr().cast::<u8>(),
                std::mem::size_of_val(&QUAD_VERTS),
            );
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);

            let a_pos = gl
                .get_attrib_location(program, "a_pos")
                .ok_or_else(|| anyhow::anyhow!("missing shader attribute a_pos"))?;
            let a_uv = gl
                .get_attrib_location(program, "a_uv")
                .ok_or_else(|| anyhow::anyhow!("missing shader attribute a_uv"))?;
            let u_scale = gl.get_uniform_location(program, "u_scale");
            let u_offset = gl.get_uniform_location(program, "u_offset");
            let u_tex = gl.get_uniform_location(program, "u_tex");
            let u_alpha = gl.get_uniform_location(program, "u_alpha");
            let u_dither = gl.get_uniform_location(program, "u_dither");
            let u_dim = gl.get_uniform_location(program, "u_dim");

            // Create offscreen FBOs for pixel-inverting clock text and separable backdrop blur.
            let (clock_fbo, clock_tex) =
                create_fbo_target(&gl, CLOCK_FBO_W as i32, CLOCK_FBO_H as i32, "clock")?;
            let (blur_fbo_a, blur_tex_a) =
                create_fbo_target(&gl, BLUR_FBO_SIZE, BLUR_FBO_SIZE, "blur_a")?;
            let (blur_fbo_b, blur_tex_b) =
                create_fbo_target(&gl, BLUR_FBO_SIZE, BLUR_FBO_SIZE, "blur_b")?;

            Ok(Self {
                gl,
                program,
                vbo,
                a_pos,
                a_uv,
                u_scale,
                u_offset,
                u_tex,
                u_alpha,
                u_dither,
                u_dim,
                clock_fbo,
                clock_tex,
                blur_program,
                blur_a_pos,
                blur_u_tex,
                blur_u_dir,
                blur_fbo_a,
                blur_tex_a,
                blur_fbo_b,
                blur_tex_b,
                night_program,
                night_a_pos,
                night_u_scale,
                night_u_offset,
                night_u_tint,
            })
        }
    }

    /// Clears the screen to black and draws the outgoing/current slides with alpha blending.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        screen_w: i32,
        screen_h: i32,
        outgoing: Option<&Slide>,
        current: Option<&Slide>,
        fade_alpha: f32,
        total_slide_secs: f32,
        fit_mode: FitMode,
        blurred_fill: bool,
        exact_fit: bool,
    ) {
        // SAFETY: `self.gl` is bound to a current GLES 2.0 context on this thread.
        unsafe {
            self.begin_slide_pass(screen_w, screen_h);

            if let Some(prev) = outgoing {
                let out_alpha = 1.0 - smoothstep(fade_alpha);
                if out_alpha > 0.001 {
                    self.draw_slide(
                        prev,
                        screen_w,
                        screen_h,
                        out_alpha,
                        0.0,
                        total_slide_secs,
                        fit_mode,
                        blurred_fill,
                        exact_fit,
                        false,
                    );
                }
            }
            if let Some(curr) = current {
                let in_alpha = if outgoing.is_some() {
                    smoothstep(fade_alpha)
                } else {
                    1.0
                };
                self.draw_slide(
                    curr,
                    screen_w,
                    screen_h,
                    in_alpha,
                    0.0,
                    total_slide_secs,
                    fit_mode,
                    blurred_fill,
                    exact_fit,
                    false,
                );
            }

            self.end_slide_pass();
        }
    }

    /// Draws the current slide and adjacent prev/next slides side by side like a card carousel.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_carousel(
        &self,
        screen_w: i32,
        screen_h: i32,
        prev: Option<&Slide>,
        current: Option<&Slide>,
        next: Option<&Slide>,
        offset_px: f32,
        total_slide_secs: f32,
        fit_mode: FitMode,
        blurred_fill: bool,
        exact_fit: bool,
    ) {
        let gl = &self.gl;
        let sw = screen_w.max(1) as f32;
        let stride_px = sw + CARD_GAP_PX;

        // SAFETY: `gl` is bound to a current GLES 2.0 context on this thread.
        unsafe {
            self.begin_slide_pass(screen_w, screen_h);
            gl.enable(glow::SCISSOR_TEST);

            let slots: [(Option<&Slide>, f32); 3] = [
                (prev, offset_px - stride_px),
                (current, offset_px),
                (next, offset_px + stride_px),
            ];

            for (maybe_slide, card_x_px) in slots {
                let Some(slide) = maybe_slide else {
                    continue;
                };
                let left = card_x_px.round() as i32;
                let right = (card_x_px + sw).round() as i32;
                let clip_l = left.clamp(0, screen_w);
                let clip_r = right.clamp(0, screen_w);
                if clip_r <= clip_l {
                    continue;
                }
                gl.scissor(clip_l, 0, clip_r - clip_l, screen_h);
                let shift_ndc = (card_x_px / sw) * 2.0;
                self.draw_slide(
                    slide,
                    screen_w,
                    screen_h,
                    1.0,
                    shift_ndc,
                    total_slide_secs,
                    fit_mode,
                    blurred_fill,
                    exact_fit,
                    true,
                );
            }

            gl.disable(glow::SCISSOR_TEST);
            self.end_slide_pass();
        }
    }

    /// Binds the offscreen clock FBO and clears it to transparent black.
    pub fn begin_clock_fbo(&self) {
        let gl = &self.gl;
        // SAFETY: `gl` is current and `self.clock_fbo` is a valid FBO.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.clock_fbo));
            gl.disable(glow::SCISSOR_TEST);
            gl.viewport(0, 0, CLOCK_FBO_W as i32, CLOCK_FBO_H as i32);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }

    /// Unbinds the clock FBO and composites it onto the screen with background-inverting blend.
    pub fn composite_clock_inverted(
        &self,
        screen_w: i32,
        screen_h: i32,
        origin_x: f32,
        origin_y: f32,
    ) {
        let gl = &self.gl;
        let sw = screen_w.max(1) as f32;
        let sh = screen_h.max(1) as f32;
        let fw = CLOCK_FBO_W as f32;
        let fh = CLOCK_FBO_H as f32;

        // Convert screen-pixel rect [origin_x..origin_x+fw, origin_y..origin_y+fh] to NDC.
        let x0 = (origin_x / sw) * 2.0 - 1.0;
        let x1 = ((origin_x + fw) / sw) * 2.0 - 1.0;
        let y_top = 1.0 - (origin_y / sh) * 2.0;
        let y_bot = 1.0 - ((origin_y + fh) / sh) * 2.0;

        let cx = (x0 + x1) * 0.5;
        let cy = (y_top + y_bot) * 0.5;
        let hx = (x1 - x0) * 0.5;
        let hy = (y_top - y_bot) * 0.5;

        // SAFETY: `gl` is current and `self.clock_tex` / `self.program` / `self.vbo` are valid.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(0, 0, screen_w, screen_h);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::SCISSOR_TEST);
            gl.enable(glow::BLEND);
            // Pixel-level background inversion: white FBO glyphs invert dst RGB (`1 - dst`).
            gl.blend_func(glow::ONE_MINUS_DST_COLOR, glow::ONE_MINUS_SRC_ALPHA);

            gl.use_program(Some(self.program));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.enable_vertex_attrib_array(self.a_pos);
            gl.vertex_attrib_pointer_f32(self.a_pos, 2, glow::FLOAT, false, VERT_STRIDE, 0);
            gl.enable_vertex_attrib_array(self.a_uv);
            gl.vertex_attrib_pointer_f32(self.a_uv, 2, glow::FLOAT, false, VERT_STRIDE, UV_OFFSET);
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(self.u_tex.as_ref(), 0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.clock_tex));
            // Negative `sy` maps FBO top (v=1) to screen rect top (`y_top`).
            gl.uniform_2_f32(self.u_scale.as_ref(), hx, -hy);
            gl.uniform_2_f32(self.u_offset.as_ref(), cx, cy);
            gl.uniform_1_f32(self.u_alpha.as_ref(), 1.0);
            gl.uniform_1_f32(self.u_dither.as_ref(), 0.0);
            gl.uniform_1_f32(self.u_dim.as_ref(), 1.0);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            gl.disable_vertex_attrib_array(self.a_pos);
            gl.disable_vertex_attrib_array(self.a_uv);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.use_program(None);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
        }
    }

    /// Applies a hardware-accelerated multiplicative warm color gamut shift (~2700K Night Mode)
    /// over the entire framebuffer after slides and UI widgets have been rendered.
    pub fn apply_night_filter(&self, screen_w: i32, screen_h: i32, strength: f32) {
        let s = strength.clamp(0.0, 1.0);
        if s <= 0.001 {
            return;
        }
        // Multiplicative RGB scale: red stays 1.0, green gently softens -18%, blue drops -56%
        // for a warm ~2700K night-light gamut that preserves black levels and contrast.
        let r = 1.0_f32;
        let g = 1.0 - 0.18 * s;
        let b = 1.0 - 0.56 * s;
        let gl = &self.gl;
        // SAFETY: `gl` is bound to the current GLES 2.0 context with valid `night_program` and `vbo`.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(0, 0, screen_w, screen_h);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::SCISSOR_TEST);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::DST_COLOR, glow::ZERO);

            gl.use_program(Some(self.night_program));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.enable_vertex_attrib_array(self.night_a_pos);
            gl.vertex_attrib_pointer_f32(self.night_a_pos, 2, glow::FLOAT, false, VERT_STRIDE, 0);
            gl.uniform_2_f32(self.night_u_scale.as_ref(), 1.0, 1.0);
            gl.uniform_2_f32(self.night_u_offset.as_ref(), 0.0, 0.0);
            gl.uniform_3_f32(self.night_u_tint.as_ref(), r, g, b);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            gl.disable_vertex_attrib_array(self.night_a_pos);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.use_program(None);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
        }
    }

    /// Sets common GL state and binds shader/VBO for drawing slide quads.
    ///
    /// # Safety
    /// Must be called with a current GLES 2.0 context.
    unsafe fn begin_slide_pass(&self, screen_w: i32, screen_h: i32) {
        let gl = &self.gl;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(0, 0, screen_w, screen_h);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);

            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);

            gl.use_program(Some(self.program));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.enable_vertex_attrib_array(self.a_pos);
            gl.vertex_attrib_pointer_f32(self.a_pos, 2, glow::FLOAT, false, VERT_STRIDE, 0);
            gl.enable_vertex_attrib_array(self.a_uv);
            gl.vertex_attrib_pointer_f32(self.a_uv, 2, glow::FLOAT, false, VERT_STRIDE, UV_OFFSET);
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(self.u_tex.as_ref(), 0);
        }
    }

    /// Unbinds slide shader/VBO state after drawing quads.
    ///
    /// # Safety
    /// Must be called with a current GLES 2.0 context.
    unsafe fn end_slide_pass(&self) {
        let gl = &self.gl;
        unsafe {
            gl.disable_vertex_attrib_array(self.a_pos);
            gl.disable_vertex_attrib_array(self.a_uv);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.use_program(None);
        }
    }

    /// Downsamples `slide.texture` into `blur_fbo_a` (4x4 anti-aliased box) and runs two
    /// iterations of 9-tap separable Gaussian H+V blur into `blur_tex_a`, then restores the
    /// caller's main framebuffer, viewport, blend, scissor, and slide program state.
    ///
    /// # Safety
    /// Must be called with a current GLES 2.0 context and `self.vbo` valid.
    unsafe fn render_blurred_backdrop(
        &self,
        slide: &Slide,
        img_aspect: f32,
        screen_w: i32,
        screen_h: i32,
        restore_scissor: bool,
    ) {
        let gl = &self.gl;
        let inv = 1.0 / BLUR_FBO_SIZE as f32;
        let (step_x, step_y) = isotropic_blur_step(img_aspect);

        // SAFETY: Caller guarantees current GLES 2.0 context and valid FBO/program/VBO handles.
        unsafe {
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.viewport(0, 0, BLUR_FBO_SIZE, BLUR_FBO_SIZE);

            gl.disable_vertex_attrib_array(self.a_pos);
            gl.disable_vertex_attrib_array(self.a_uv);
            gl.use_program(Some(self.blur_program));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.enable_vertex_attrib_array(self.blur_a_pos);
            gl.vertex_attrib_pointer_f32(self.blur_a_pos, 2, glow::FLOAT, false, VERT_STRIDE, 0);
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(self.blur_u_tex.as_ref(), 0);

            // Pass 0: 4x4 anti-aliased downsample into blur_fbo_a.
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.blur_fbo_a));
            gl.bind_texture(glow::TEXTURE_2D, Some(slide.texture));
            gl.uniform_2_f32(self.blur_u_dir.as_ref(), inv, inv);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            // Pass 1 & 2: separable Gaussian H + V (iteration 1).
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.blur_fbo_b));
            gl.bind_texture(glow::TEXTURE_2D, Some(self.blur_tex_a));
            gl.uniform_2_f32(self.blur_u_dir.as_ref(), step_x, 0.0);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.blur_fbo_a));
            gl.bind_texture(glow::TEXTURE_2D, Some(self.blur_tex_b));
            gl.uniform_2_f32(self.blur_u_dir.as_ref(), 0.0, step_y);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            // Pass 3 & 4: wider separable Gaussian H + V (iteration 2) for smooth frosted fill.
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.blur_fbo_b));
            gl.bind_texture(glow::TEXTURE_2D, Some(self.blur_tex_a));
            gl.uniform_2_f32(self.blur_u_dir.as_ref(), step_x * 1.35, 0.0);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.blur_fbo_a));
            gl.bind_texture(glow::TEXTURE_2D, Some(self.blur_tex_b));
            gl.uniform_2_f32(self.blur_u_dir.as_ref(), 0.0, step_y * 1.35);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            // Restore main screen framebuffer, slide shader, and blend/scissor state.
            gl.disable_vertex_attrib_array(self.blur_a_pos);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(0, 0, screen_w, screen_h);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            if restore_scissor {
                gl.enable(glow::SCISSOR_TEST);
            }

            gl.use_program(Some(self.program));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.enable_vertex_attrib_array(self.a_pos);
            gl.vertex_attrib_pointer_f32(self.a_pos, 2, glow::FLOAT, false, VERT_STRIDE, 0);
            gl.enable_vertex_attrib_array(self.a_uv);
            gl.vertex_attrib_pointer_f32(self.a_uv, 2, glow::FLOAT, false, VERT_STRIDE, UV_OFFSET);
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(self.u_tex.as_ref(), 0);
        }
    }

    /// Renders a single slide quad with aspect-preserving scaling, Ken Burns motion, and optional X shift.
    ///
    /// # Safety
    /// Caller must have `self.program` and `self.vbo` bound on the current GLES 2.0 context.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_slide(
        &self,
        slide: &Slide,
        screen_w: i32,
        screen_h: i32,
        alpha: f32,
        shift_ndc_x: f32,
        total_slide_secs: f32,
        fit_mode: FitMode,
        blurred_fill: bool,
        exact_fit: bool,
        restore_scissor: bool,
    ) {
        let gl = &self.gl;
        let img_aspect = slide.width as f32 / slide.height.max(1) as f32;
        let scr_aspect = screen_w.max(1) as f32 / screen_h.max(1) as f32;

        let use_blur_bg =
            should_use_blurred_fill(img_aspect, scr_aspect, fit_mode, blurred_fill, exact_fit);

        let (zoom, pan_x, pan_y, eff_fit) = if exact_fit {
            (1.0, 0.0, 0.0, FitMode::Contain)
        } else {
            let t = (slide.elapsed / total_slide_secs.max(1.0)).clamp(0.0, 1.0);
            (
                lerp(slide.motion.zoom_start, slide.motion.zoom_end, t),
                lerp(slide.motion.pan_start[0], slide.motion.pan_end[0], t),
                lerp(slide.motion.pan_start[1], slide.motion.pan_end[1], t),
                if use_blur_bg {
                    FitMode::Contain
                } else {
                    fit_mode
                },
            )
        };

        // SAFETY: Program and VBO are guaranteed bound by caller precondition.
        unsafe {
            // Pass 1: smooth multi-pass Gaussian blurred backdrop behind mismatched photos.
            if use_blur_bg {
                self.render_blurred_backdrop(
                    slide,
                    img_aspect,
                    screen_w,
                    screen_h,
                    restore_scissor,
                );
                let (cov_sx, cov_sy) = if img_aspect > scr_aspect {
                    (img_aspect / scr_aspect, 1.0)
                } else {
                    (1.0, scr_aspect / img_aspect)
                };
                let bg_zoom = 1.08 + (zoom - 1.0) * 0.45;
                let bg_sx = cov_sx * bg_zoom;
                let bg_sy = cov_sy * bg_zoom;
                let bg_max_x = (bg_sx - 1.0).max(0.0);
                let bg_max_y = (bg_sy - 1.0).max(0.0);
                let bg_ox = (pan_x * 0.5).clamp(-bg_max_x, bg_max_x) + shift_ndc_x;
                let bg_oy = (pan_y * 0.5).clamp(-bg_max_y, bg_max_y);

                gl.bind_texture(glow::TEXTURE_2D, Some(self.blur_tex_a));
                gl.uniform_2_f32(self.u_scale.as_ref(), bg_sx, bg_sy);
                gl.uniform_2_f32(self.u_offset.as_ref(), bg_ox, bg_oy);
                gl.uniform_1_f32(self.u_alpha.as_ref(), alpha);
                gl.uniform_1_f32(self.u_dither.as_ref(), 1.0);
                gl.uniform_1_f32(self.u_dim.as_ref(), 0.56);
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }

            gl.bind_texture(glow::TEXTURE_2D, Some(slide.texture));

            // Pass 2: crisp foreground slide with Ken Burns motion.
            let (base_sx, base_sy) = match eff_fit {
                FitMode::Cover => {
                    if img_aspect > scr_aspect {
                        (img_aspect / scr_aspect, 1.0)
                    } else {
                        (1.0, scr_aspect / img_aspect)
                    }
                }
                FitMode::Contain => {
                    if img_aspect > scr_aspect {
                        (1.0, scr_aspect / img_aspect)
                    } else {
                        (img_aspect / scr_aspect, 1.0)
                    }
                }
            };

            let sx = base_sx * zoom;
            let sy = base_sy * zoom;
            // Clamp pan so cover mode never reveals black edges.
            let max_pan_x = (sx - 1.0).max(0.0);
            let max_pan_y = (sy - 1.0).max(0.0);
            let ox = pan_x.clamp(-max_pan_x, max_pan_x) + shift_ndc_x;
            let oy = pan_y.clamp(-max_pan_y, max_pan_y);

            gl.uniform_2_f32(self.u_scale.as_ref(), sx, sy);
            gl.uniform_2_f32(self.u_offset.as_ref(), ox, oy);
            gl.uniform_1_f32(self.u_alpha.as_ref(), alpha);
            gl.uniform_1_f32(self.u_dither.as_ref(), 0.0);
            gl.uniform_1_f32(self.u_dim.as_ref(), 1.0);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }
}

impl Drop for SlideRenderer {
    fn drop(&mut self) {
        // SAFETY: `self.gl` owns these GPU resources.
        unsafe {
            self.gl.delete_framebuffer(self.clock_fbo);
            self.gl.delete_texture(self.clock_tex);
            self.gl.delete_framebuffer(self.blur_fbo_a);
            self.gl.delete_texture(self.blur_tex_a);
            self.gl.delete_framebuffer(self.blur_fbo_b);
            self.gl.delete_texture(self.blur_tex_b);
            self.gl.delete_buffer(self.vbo);
            self.gl.delete_program(self.blur_program);
            self.gl.delete_program(self.night_program);
            self.gl.delete_program(self.program);
        }
    }
}

/// Allocates an RGBA8 `GL_LINEAR` `CLAMP_TO_EDGE` texture and attaches it to a new FBO.
///
/// # Safety
/// Must be called with a current GLES 2.0 context.
unsafe fn create_fbo_target(
    gl: &glow::Context,
    width: i32,
    height: i32,
    label: &str,
) -> Result<(glow::Framebuffer, glow::Texture)> {
    // SAFETY: Caller guarantees a current GLES 2.0 context.
    unsafe {
        let tex = gl
            .create_texture()
            .map_err(|e| anyhow::anyhow!("glCreateTexture({label}) failed: {e}"))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA as i32,
            width,
            height,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            None,
        );
        gl.bind_texture(glow::TEXTURE_2D, None);

        let fbo = gl
            .create_framebuffer()
            .map_err(|e| anyhow::anyhow!("glCreateFramebuffer({label}) failed: {e}"))?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(tex),
            0,
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        Ok((fbo, tex))
    }
}

/// Computes aspect-corrected UV texel steps for the square blur FBO so the Gaussian blur
/// kernel stays circular in display pixels regardless of photo aspect ratio.
fn isotropic_blur_step(img_aspect: f32) -> (f32, f32) {
    let aspect = img_aspect.clamp(0.35, 3.0);
    let root = aspect.sqrt();
    let inv = 1.0 / BLUR_FBO_SIZE as f32;
    (inv / root, inv * root)
}

/// Compiles and links a GLES 2.0 vertex + fragment shader program.
///
/// # Safety
/// Must be called with a current GLES 2.0 context.
unsafe fn compile_program(
    gl: &glow::Context,
    vert_src: &str,
    frag_src: &str,
) -> Result<glow::Program> {
    unsafe {
        let vs = compile_shader(gl, glow::VERTEX_SHADER, vert_src)?;
        let fs = compile_shader(gl, glow::FRAGMENT_SHADER, frag_src)?;
        let program = gl
            .create_program()
            .map_err(|e| anyhow::anyhow!("glCreateProgram failed: {e}"))?;
        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            gl.delete_program(program);
            bail!("shader link error: {log}");
        }
        Ok(program)
    }
}

/// Compiles a single GLES 2.0 shader stage.
///
/// # Safety
/// Must be called with a current GLES 2.0 context.
unsafe fn compile_shader(gl: &glow::Context, kind: u32, src: &str) -> Result<glow::Shader> {
    unsafe {
        let shader = gl
            .create_shader(kind)
            .map_err(|e| anyhow::anyhow!("glCreateShader failed: {e}"))?;
        gl.shader_source(shader, src);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            bail!("shader compile error: {log}");
        }
        Ok(shader)
    }
}

/// Linear interpolation between `a` and `b`.
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Cubic Hermite smoothstep easing over `[0.0, 1.0]`.
fn smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blurred_fill_triggers_only_when_enabled_and_mismatched() {
        let scr_16_9 = 1920.0 / 1080.0;
        let landscape_4_3 = 4.0 / 3.0; // mismatch 1.33 <= 1.35
        let portrait_3_4 = 3.0 / 4.0; // mismatch 2.37 > 1.35
        let panorama_21_9 = 2.6; // mismatch 1.46 > 1.35

        // Disabled -> never triggers
        assert!(!should_use_blurred_fill(
            portrait_3_4,
            scr_16_9,
            FitMode::Cover,
            false,
            false
        ));

        // Cover mode: 4:3 stays full-bleed; portrait & wide panorama get blurred fill
        assert!(!should_use_blurred_fill(
            landscape_4_3,
            scr_16_9,
            FitMode::Cover,
            true,
            false
        ));
        assert!(should_use_blurred_fill(
            portrait_3_4,
            scr_16_9,
            FitMode::Cover,
            true,
            false
        ));
        assert!(should_use_blurred_fill(
            panorama_21_9,
            scr_16_9,
            FitMode::Cover,
            true,
            false
        ));

        // Contain / exact_fit: any visible letterbox (> 1.04) gets blurred fill, exact 16:9 does not
        assert!(should_use_blurred_fill(
            landscape_4_3,
            scr_16_9,
            FitMode::Contain,
            true,
            false
        ));
        assert!(!should_use_blurred_fill(
            scr_16_9,
            scr_16_9,
            FitMode::Contain,
            true,
            true
        ));
    }

    #[test]
    fn isotropic_blur_step_preserves_circular_footprint() {
        let (sx, sy) = isotropic_blur_step(16.0 / 9.0);
        // Physical pixel footprint in a 1920x1080 image should match horizontally and vertically.
        assert!((sx * 1920.0 - sy * 1080.0).abs() < 1e-3);
        let (sq_x, sq_y) = isotropic_blur_step(1.0);
        assert!((sq_x - sq_y).abs() < 1e-6);
    }

    #[test]
    fn gaussian_kernel_weights_sum_to_one() {
        let sum: f64 = 0.20236 + 2.0 * (0.17904 + 0.12401 + 0.06723 + 0.02854);
        assert!((sum - 1.0).abs() < 1e-4, "sum={sum}");
    }
}
