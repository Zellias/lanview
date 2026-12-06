//! Draws decoded H.264 frames straight from their Y/U/V planes on the GPU.
//!
//! Converting 1080p YUV to RGBA on the CPU and uploading 8 MB of RGBA per frame costs a laptop
//! 10-20 ms, which is what kept the viewer below 60 fps. Here the decoder thread only hands over
//! the planes (3 MB), they go to the GPU as three one-channel textures and a tiny shader does the
//! colour conversion while drawing.
use eframe::egui_glow::{self, ShaderVersion};
use eframe::glow::{self, HasContext as _};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

pub struct Planes {
    pub w: usize,
    pub h: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl Planes {
    /// CPU conversion, only used if the GPU path cannot be set up.
    pub fn to_rgba(&self) -> Vec<eframe::egui::Color32> {
        let cw = self.w.div_ceil(2);
        let mut out = Vec::with_capacity(self.w * self.h);
        let k = 255.0 / 224.0;
        for row in 0..self.h {
            for col in 0..self.w {
                let y = (self.y[row * self.w + col] as f32 - 16.0) * (255.0 / 219.0);
                let c = (row / 2) * cw + col / 2;
                let (u, v) = (self.u[c] as f32 - 128.0, self.v[c] as f32 - 128.0);
                let r = y + k * 1.402 * v;
                let g = y - k * 1.402 * 0.299 / 0.587 * v - k * 1.772 * 0.114 / 0.587 * u;
                let b = y + k * 1.772 * u;
                out.push(eframe::egui::Color32::from_rgb(r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, b.clamp(0.0, 255.0) as u8));
            }
        }
        out
    }
}

#[derive(Default)]
pub struct YuvGpu {
    inner: Mutex<Inner>,
    /// Total microseconds spent uploading planes (read by the stats line).
    pub upload_us: AtomicU64,
}

#[derive(Default)]
struct Inner {
    pending: Option<Planes>,
    gl: Option<Gl>,
    failed: bool,
}

struct Gl {
    program: glow::Program,
    vbo: glow::Buffer,
    vao: Option<glow::VertexArray>,
    tex: [glow::Texture; 3],
    size: (usize, usize),
    new_iface: bool,
}

impl YuvGpu {
    /// Queue a frame for upload at the next paint (replaces one not drawn yet).
    pub fn set(&self, p: Planes) {
        self.inner.lock().unwrap().pending = Some(p);
    }

    pub fn failed(&self) -> bool {
        self.inner.lock().unwrap().failed
    }

    /// A paint callback that draws the current frame into the callback's rect.
    pub fn callback(self: &Arc<Self>, rect: eframe::egui::Rect) -> eframe::egui::PaintCallback {
        let me = self.clone();
        eframe::egui::PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |_info, painter| {
                let gl = painter.gl();
                let mut inner = me.inner.lock().unwrap();
                if inner.failed {
                    return;
                }
                if inner.gl.is_none() {
                    match unsafe { Gl::new(gl) } {
                        Ok(g) => inner.gl = Some(g),
                        Err(e) => {
                            eprintln!("GPU video path unavailable, falling back to CPU: {e}");
                            inner.failed = true;
                            return;
                        }
                    }
                }
                let pending = inner.pending.take();
                let g = inner.gl.as_mut().unwrap();
                if let Some(p) = pending {
                    let t = std::time::Instant::now();
                    unsafe { g.upload(gl, &p) };
                    me.upload_us.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
                }
                if g.size.0 > 0 {
                    unsafe { g.draw(gl) };
                }
            })),
        }
    }
}

const VERT_NEW: &str = "in vec2 pos; out vec2 uv;
void main() { uv = vec2(pos.x * 0.5 + 0.5, 0.5 - pos.y * 0.5); gl_Position = vec4(pos, 0.0, 1.0); }";
const VERT_OLD: &str = "attribute vec2 pos; varying vec2 uv;
void main() { uv = vec2(pos.x * 0.5 + 0.5, 0.5 - pos.y * 0.5); gl_Position = vec4(pos, 0.0, 1.0); }";

// BT.601 limited range, the same maths openh264 uses for its RGB conversion.
const FRAG_BODY: &str = "
uniform sampler2D ty; uniform sampler2D tu; uniform sampler2D tv;
vec3 yuv2rgb(float y, float u, float v) {
    y = (y * 255.0 - 16.0) * (255.0 / 219.0);
    u = u * 255.0 - 128.0; v = v * 255.0 - 128.0;
    float k = 255.0 / 224.0;
    return clamp(vec3(y + k * 1.402 * v,
                      y - k * 1.402 * 0.299 / 0.587 * v - k * 1.772 * 0.114 / 0.587 * u,
                      y + k * 1.772 * u) / 255.0, 0.0, 1.0);
}";
const FRAG_NEW: &str = "in vec2 uv; out vec4 color;
void main() { color = vec4(yuv2rgb(texture(ty, uv).r, texture(tu, uv).r, texture(tv, uv).r), 1.0); }";
const FRAG_OLD: &str = "varying vec2 uv;
void main() { gl_FragColor = vec4(yuv2rgb(texture2D(ty, uv).r, texture2D(tu, uv).r, texture2D(tv, uv).r), 1.0); }";

impl Gl {
    unsafe fn new(gl: &glow::Context) -> Result<Self, String> {
        unsafe {
            let sv = ShaderVersion::get(gl);
            let new_iface = sv.is_new_shader_interface();
            let precision = if sv.is_embedded() { "precision mediump float;\n" } else { "" };
            let (vs, fs) = if new_iface { (VERT_NEW, FRAG_NEW) } else { (VERT_OLD, FRAG_OLD) };
            let vs = format!("{}{precision}{vs}", sv.version_declaration());
            let fs = format!("{}{precision}{FRAG_BODY}\n{fs}", sv.version_declaration());

            let program = gl.create_program()?;
            let mut shaders = vec![];
            for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
                let s = gl.create_shader(kind)?;
                gl.shader_source(s, &src);
                gl.compile_shader(s);
                if !gl.get_shader_compile_status(s) {
                    return Err(gl.get_shader_info_log(s));
                }
                gl.attach_shader(program, s);
                shaders.push(s);
            }
            gl.bind_attrib_location(program, 0, "pos");
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            for s in shaders {
                gl.detach_shader(program, s);
                gl.delete_shader(s);
            }

            let vbo = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let quad: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
            let bytes: &[u8] = std::slice::from_raw_parts(quad.as_ptr() as *const u8, 32);
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);
            let vao = if new_iface { gl.create_vertex_array().ok() } else { None };

            let tex = [gl.create_texture()?, gl.create_texture()?, gl.create_texture()?];
            for t in &tex {
                gl.bind_texture(glow::TEXTURE_2D, Some(*t));
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            }
            gl.use_program(Some(program));
            for (i, name) in ["ty", "tu", "tv"].iter().enumerate() {
                let loc = gl.get_uniform_location(program, name);
                gl.uniform_1_i32(loc.as_ref(), i as i32);
            }
            Ok(Self { program, vbo, vao, tex, size: (0, 0), new_iface })
        }
    }

    unsafe fn upload(&mut self, gl: &glow::Context, p: &Planes) {
        unsafe {
            let (fmt_int, fmt) =
                if self.new_iface { (glow::R8 as i32, glow::RED) } else { (glow::LUMINANCE as i32, glow::LUMINANCE) };
            let (cw, ch) = (p.w.div_ceil(2), p.h.div_ceil(2));
            let resize = self.size != (p.w, p.h);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            for (i, (data, w, h)) in [(&p.y, p.w, p.h), (&p.u, cw, ch), (&p.v, cw, ch)].into_iter().enumerate() {
                gl.bind_texture(glow::TEXTURE_2D, Some(self.tex[i]));
                let px = glow::PixelUnpackData::Slice(Some(data.as_slice()));
                if resize {
                    gl.tex_image_2d(glow::TEXTURE_2D, 0, fmt_int, w as i32, h as i32, 0, fmt, glow::UNSIGNED_BYTE, px);
                } else {
                    gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w as i32, h as i32, fmt, glow::UNSIGNED_BYTE, px);
                }
            }
            self.size = (p.w, p.h);
        }
    }

    unsafe fn draw(&self, gl: &glow::Context) {
        unsafe {
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.program));
            if let Some(vao) = self.vao {
                gl.bind_vertex_array(Some(vao));
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            for (i, t) in self.tex.iter().enumerate() {
                gl.active_texture(glow::TEXTURE0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(*t));
            }
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.disable_vertex_attrib_array(0);
            if self.vao.is_some() {
                gl.bind_vertex_array(None);
            }
            gl.active_texture(glow::TEXTURE0);
        }
    }
}
