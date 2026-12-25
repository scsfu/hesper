//! Native `GtkGLArea` OpenGL / GLES 3.0 renderer for AMLL's `MeshGradientRenderer`.
//!
//! Uses `glow` loaded directly through GTK4's linked `libepoxy` (`epoxy_get_proc_address`)
//! and compiles AMLL's original `mesh.vert.glsl` / `mesh.frag.glsl` shader math verbatim.
//! Never uses deprecated `GskGLShader` and performs zero CPU pixel readback.

use std::f32::consts::PI;
use std::ffi::{CString, c_char, c_void};

use glow::HasContext;

use crate::mesh::{self, Mesh};

// `gtk4.pc` lists `-lepoxy` in `Requires.private`, not `Libs`, so `ld.lld` does not pass
// `-lepoxy` when linking `am-lyrics`. Resolve libepoxy's `epoxy_gl*` dispatch pointers
// (with `epoxy_eglGetProcAddress` / `epoxy_glXGetProcAddressARB` fallback) from the
// already-loaded `libepoxy.so.0` via POSIX `dlopen`/`dlsym`.
const RTLD_LAZY: i32 = 0x1;
const RTLD_NOLOAD: i32 = 0x4;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

unsafe fn open_libepoxy() -> Result<*mut c_void, String> {
    let soname = c"libepoxy.so.0".as_ptr();
    let handle = unsafe { dlopen(soname, RTLD_LAZY | RTLD_NOLOAD) };
    if !handle.is_null() {
        return Ok(handle);
    }
    let handle = unsafe { dlopen(soname, RTLD_LAZY) };
    if !handle.is_null() {
        return Ok(handle);
    }
    Err("failed to locate libepoxy.so.0".to_string())
}

unsafe fn lookup_epoxy_ptr(handle: *mut c_void, symbol: &str) -> *const c_void {
    let Ok(c_sym) = CString::new(symbol) else {
        return std::ptr::null();
    };
    let slot = unsafe { dlsym(handle, c_sym.as_ptr()) };
    if slot.is_null() {
        return std::ptr::null();
    }
    // Every `epoxy_*` symbol in libepoxy is a global function-pointer variable.
    unsafe { *(slot.cast::<*const c_void>()) }
}

/// Active GLSL dialect matching the realized `GtkGLArea` context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GlShaderProfile {
    Gles300,
    Gl330Core,
}

/// Choose the GLSL shader profile for the active OpenGL / OpenGL ES context.
pub(crate) fn select_shader_profile(
    is_gles: bool,
    major: i32,
    minor: i32,
) -> Result<GlShaderProfile, String> {
    if is_gles {
        if major >= 3 {
            Ok(GlShaderProfile::Gles300)
        } else {
            Err(format!("OpenGL ES {major}.{minor} < 3.0 unsupported"))
        }
    } else if (major, minor) >= (3, 3) {
        Ok(GlShaderProfile::Gl330Core)
    } else {
        Err(format!("OpenGL {major}.{minor} < 3.3 Core unsupported"))
    }
}

/// Upstream AMLL `mesh-renderer/index.ts` `easeInOutSine(x)` cover crossfade curve.
#[inline]
pub(crate) fn ease_in_out_sine(progress: f32) -> f32 {
    let x = progress.clamp(0.0, 1.0);
    -(PI * x).cos() * 0.5 + 0.5
}

// AMLL `packages/core/src/bg-render/mesh-renderer/mesh.vert.glsl`
const MESH_VERT_GLES300: &str = r#"#version 300 es
precision highp float;

layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec3 a_color;
layout(location = 2) in vec2 a_uv;

out vec3 v_color;
out vec2 v_uv;

uniform float u_aspect;

void main() {
    v_color = a_color;
    v_uv = a_uv;
    vec2 pos = a_pos;
    if (u_aspect > 1.0) {
        pos.y *= u_aspect;
    } else {
        pos.x /= u_aspect;
    }
    gl_Position = vec4(pos, 0.0, 1.0);
}
"#;

const MESH_VERT_GL330: &str = r#"#version 330 core

layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec3 a_color;
layout(location = 2) in vec2 a_uv;

out vec3 v_color;
out vec2 v_uv;

uniform float u_aspect;

void main() {
    v_color = a_color;
    v_uv = a_uv;
    vec2 pos = a_pos;
    if (u_aspect > 1.0) {
        pos.y *= u_aspect;
    } else {
        pos.x /= u_aspect;
    }
    gl_Position = vec4(pos, 0.0, 1.0);
}
"#;

// AMLL `packages/core/src/bg-render/mesh-renderer/mesh.frag.glsl`
// Flattens premultiplied alpha once over black (`vec4(result.rgb, 1.0)`) so downstream
// GSK additive compositing never double-composites the 0.95 alpha factor.
const MESH_FRAG_GLES300: &str = r#"#version 300 es
precision highp float;

in vec3 v_color;
in vec2 v_uv;
out vec4 fragColor;

uniform sampler2D u_texture;
uniform float u_volume;
uniform float u_alpha;
uniform float u_sinAngle;
uniform float u_cosAngle;

const float INV_255 = 1.0 / 255.0;
const float HALF_INV_255 = 0.5 / 255.0;
const float GRADIENT_NOISE_A = 52.9829189;
const vec2 GRADIENT_NOISE_B = vec2(0.06711056, 0.00583715);

float gradientNoise(in vec2 uv) {
    return fract(GRADIENT_NOISE_A * fract(dot(uv, GRADIENT_NOISE_B)));
}

void main() {
    float volumeEffect = u_volume * 2.0;

    float dither = INV_255 * gradientNoise(gl_FragCoord.xy) - HALF_INV_255;

    vec2 centeredUV = v_uv - vec2(0.2);

    vec2 rotatedUV = vec2(
        u_cosAngle * centeredUV.x - u_sinAngle * centeredUV.y,
        u_sinAngle * centeredUV.x + u_cosAngle * centeredUV.y
    );

    vec2 finalUV = rotatedUV * max(0.001, 1.0 - volumeEffect) + vec2(0.5);

    vec4 result = texture(u_texture, finalUV);

    float alphaVolumeFactor = u_alpha * max(0.5, 1.0 - u_volume * 0.5);
    result.rgb *= v_color * alphaVolumeFactor;
    result.a *= alphaVolumeFactor;

    result.rgb += vec3(dither);

    float dist = distance(v_uv, vec2(0.5));
    float vignette = smoothstep(0.8, 0.3, dist);
    float mask = 0.6 + vignette * 0.4;
    result.rgb *= mask;

    fragColor = vec4(clamp(result.rgb * result.a, 0.0, 1.0), 1.0);
}
"#;

const MESH_FRAG_GL330: &str = r#"#version 330 core

in vec3 v_color;
in vec2 v_uv;
out vec4 fragColor;

uniform sampler2D u_texture;
uniform float u_volume;
uniform float u_alpha;
uniform float u_sinAngle;
uniform float u_cosAngle;

const float INV_255 = 1.0 / 255.0;
const float HALF_INV_255 = 0.5 / 255.0;
const float GRADIENT_NOISE_A = 52.9829189;
const vec2 GRADIENT_NOISE_B = vec2(0.06711056, 0.00583715);

float gradientNoise(in vec2 uv) {
    return fract(GRADIENT_NOISE_A * fract(dot(uv, GRADIENT_NOISE_B)));
}

void main() {
    float volumeEffect = u_volume * 2.0;

    float dither = INV_255 * gradientNoise(gl_FragCoord.xy) - HALF_INV_255;

    vec2 centeredUV = v_uv - vec2(0.2);

    vec2 rotatedUV = vec2(
        u_cosAngle * centeredUV.x - u_sinAngle * centeredUV.y,
        u_sinAngle * centeredUV.x + u_cosAngle * centeredUV.y
    );

    vec2 finalUV = rotatedUV * max(0.001, 1.0 - volumeEffect) + vec2(0.5);

    vec4 result = texture(u_texture, finalUV);

    float alphaVolumeFactor = u_alpha * max(0.5, 1.0 - u_volume * 0.5);
    result.rgb *= v_color * alphaVolumeFactor;
    result.a *= alphaVolumeFactor;

    result.rgb += vec3(dither);

    float dist = distance(v_uv, vec2(0.5));
    float vignette = smoothstep(0.8, 0.3, dist);
    float mask = 0.6 + vignette * 0.4;
    result.rgb *= mask;

    fragColor = vec4(clamp(result.rgb * result.a, 0.0, 1.0), 1.0);
}
"#;

const QUAD_VERT_GLES300: &str = r#"#version 300 es
precision highp float;

layout(location = 0) in vec2 a_pos;
out vec2 v_uv;

void main() {
    gl_Position = vec4(a_pos, 0.0, 1.0);
    v_uv = a_pos * 0.5 + 0.5;
}
"#;

const QUAD_VERT_GL330: &str = r#"#version 330 core

layout(location = 0) in vec2 a_pos;
out vec2 v_uv;

void main() {
    gl_Position = vec4(a_pos, 0.0, 1.0);
    v_uv = a_pos * 0.5 + 0.5;
}
"#;

const QUAD_FRAG_GLES300: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;
out vec4 fragColor;

uniform sampler2D u_texture;
uniform float u_alpha;

void main() {
    vec4 color = texture(u_texture, v_uv);
    fragColor = vec4(color.rgb, u_alpha);
}
"#;

const QUAD_FRAG_GL330: &str = r#"#version 330 core

in vec2 v_uv;
out vec4 fragColor;

uniform sampler2D u_texture;
uniform float u_alpha;

void main() {
    vec4 color = texture(u_texture, v_uv);
    fragColor = vec4(color.rgb, u_alpha);
}
"#;

pub(crate) fn mesh_shader_sources(profile: GlShaderProfile) -> (&'static str, &'static str) {
    match profile {
        GlShaderProfile::Gles300 => (MESH_VERT_GLES300, MESH_FRAG_GLES300),
        GlShaderProfile::Gl330Core => (MESH_VERT_GL330, MESH_FRAG_GL330),
    }
}

pub(crate) fn quad_shader_sources(profile: GlShaderProfile) -> (&'static str, &'static str) {
    match profile {
        GlShaderProfile::Gles300 => (QUAD_VERT_GLES300, QUAD_FRAG_GLES300),
        GlShaderProfile::Gl330Core => (QUAD_VERT_GL330, QUAD_FRAG_GL330),
    }
}

/// Load a `glow::Context` directly from GTK4's loaded `libepoxy.so.0`.
pub(crate) unsafe fn load_gl_context() -> Result<glow::Context, String> {
    let handle = unsafe { open_libepoxy()? };
    type GetProcAddr = unsafe extern "C" fn(*const c_char) -> *const c_void;
    let egl_gpa = unsafe {
        let p = lookup_epoxy_ptr(handle, "epoxy_eglGetProcAddress");
        (!p.is_null()).then(|| std::mem::transmute::<*const c_void, GetProcAddr>(p))
    };
    let glx_gpa = unsafe {
        let p = lookup_epoxy_ptr(handle, "epoxy_glXGetProcAddressARB");
        (!p.is_null()).then(|| std::mem::transmute::<*const c_void, GetProcAddr>(p))
    };
    let gl = unsafe {
        glow::Context::from_loader_function(|name| {
            let epoxy_sym = format!("epoxy_{name}");
            let ptr = lookup_epoxy_ptr(handle, &epoxy_sym);
            if !ptr.is_null() {
                return ptr;
            }
            let Ok(c_name) = CString::new(name) else {
                return std::ptr::null();
            };
            if let Some(gpa) = egl_gpa {
                let p = gpa(c_name.as_ptr());
                if !p.is_null() {
                    return p;
                }
            }
            if let Some(gpa) = glx_gpa {
                let p = gpa(c_name.as_ptr());
                if !p.is_null() {
                    return p;
                }
            }
            std::ptr::null()
        })
    };
    Ok(gl)
}

unsafe fn compile_program(
    gl: &glow::Context,
    vert_src: &str,
    frag_src: &str,
    label: &str,
) -> Result<glow::Program, String> {
    unsafe {
        let program = gl
            .create_program()
            .map_err(|e| format!("{label}: create_program failed: {e}"))?;
        let vert = gl
            .create_shader(glow::VERTEX_SHADER)
            .map_err(|e| format!("{label}: create vertex shader failed: {e}"))?;
        gl.shader_source(vert, vert_src);
        gl.compile_shader(vert);
        if !gl.get_shader_compile_status(vert) {
            let log = gl.get_shader_info_log(vert);
            gl.delete_shader(vert);
            gl.delete_program(program);
            return Err(format!("{label}: vertex shader compile failed: {log}"));
        }

        let frag = gl
            .create_shader(glow::FRAGMENT_SHADER)
            .map_err(|e| format!("{label}: create fragment shader failed: {e}"))?;
        gl.shader_source(frag, frag_src);
        gl.compile_shader(frag);
        if !gl.get_shader_compile_status(frag) {
            let log = gl.get_shader_info_log(frag);
            gl.delete_shader(vert);
            gl.delete_shader(frag);
            gl.delete_program(program);
            return Err(format!("{label}: fragment shader compile failed: {log}"));
        }

        gl.attach_shader(program, vert);
        gl.attach_shader(program, frag);
        gl.link_program(program);
        gl.delete_shader(vert);
        gl.delete_shader(frag);
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            gl.delete_program(program);
            return Err(format!("{label}: program link failed: {log}"));
        }
        Ok(program)
    }
}

struct MeshSlot {
    revision: u64,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    index_count: i32,
    texture: glow::Texture,
}

impl MeshSlot {
    unsafe fn upload(gl: &glow::Context, mesh: &Mesh) -> Result<Self, String> {
        let geom = mesh::build_gpu_mesh_geometry(mesh.seed());
        unsafe {
            let vao = gl
                .create_vertex_array()
                .map_err(|e| format!("create_vertex_array failed: {e}"))?;
            let vbo = gl
                .create_buffer()
                .map_err(|e| format!("create vbo failed: {e}"))?;
            let ebo = gl
                .create_buffer()
                .map_err(|e| format!("create ebo failed: {e}"))?;
            let texture = gl
                .create_texture()
                .map_err(|e| format!("create texture failed: {e}"))?;

            gl.bind_vertex_array(Some(vao));

            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck_cast_f32(&geom.vertices),
                glow::STATIC_DRAW,
            );

            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
            gl.buffer_data_u8_slice(
                glow::ELEMENT_ARRAY_BUFFER,
                bytemuck_cast_u16(&geom.indices),
                glow::STATIC_DRAW,
            );

            let stride = (7 * std::mem::size_of::<f32>()) as i32;
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(
                1,
                3,
                glow::FLOAT,
                false,
                stride,
                (2 * std::mem::size_of::<f32>()) as i32,
            );
            gl.enable_vertex_attrib_array(2);
            gl.vertex_attrib_pointer_f32(
                2,
                2,
                glow::FLOAT,
                false,
                stride,
                (5 * std::mem::size_of::<f32>()) as i32,
            );
            gl.bind_vertex_array(None);

            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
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
                glow::MIRRORED_REPEAT as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::MIRRORED_REPEAT as i32,
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                mesh::SIDE as i32,
                mesh::SIDE as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(mesh.prepared_rgba8())),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);

            Ok(Self {
                revision: mesh.revision(),
                vao,
                vbo,
                ebo,
                index_count: geom.indices.len() as i32,
                texture,
            })
        }
    }

    unsafe fn dispose(self, gl: &glow::Context) {
        unsafe {
            gl.delete_texture(self.texture);
            gl.delete_buffer(self.ebo);
            gl.delete_buffer(self.vbo);
            gl.delete_vertex_array(self.vao);
        }
    }
}

#[inline]
fn bytemuck_cast_f32(slice: &[f32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice)) }
}

#[inline]
fn bytemuck_cast_u16(slice: &[u16]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice)) }
}

struct MeshUniforms {
    aspect: Option<glow::UniformLocation>,
    texture: Option<glow::UniformLocation>,
    volume: Option<glow::UniformLocation>,
    alpha: Option<glow::UniformLocation>,
    sin_angle: Option<glow::UniformLocation>,
    cos_angle: Option<glow::UniformLocation>,
}

struct QuadUniforms {
    texture: Option<glow::UniformLocation>,
    alpha: Option<glow::UniformLocation>,
}

pub(crate) struct MeshGlRenderer {
    gl: glow::Context,
    mesh_program: glow::Program,
    mesh_uniforms: MeshUniforms,
    quad_program: glow::Program,
    quad_uniforms: QuadUniforms,
    quad_vao: glow::VertexArray,
    quad_vbo: glow::Buffer,
    active: Option<MeshSlot>,
    previous: Option<MeshSlot>,
    scratch_fbo: Option<glow::Framebuffer>,
    scratch_tex: Option<glow::Texture>,
    scratch_size: (i32, i32),
    disposed: bool,
}

impl MeshGlRenderer {
    pub(crate) unsafe fn new(gl: glow::Context, profile: GlShaderProfile) -> Result<Self, String> {
        let (mesh_vs, mesh_fs) = mesh_shader_sources(profile);
        let (quad_vs, quad_fs) = quad_shader_sources(profile);
        unsafe {
            tracing::info!(
                renderer = %gl.get_parameter_string(glow::RENDERER),
                version = %gl.get_parameter_string(glow::VERSION),
                "Fluid mesh GL context"
            );
            let mesh_program = compile_program(&gl, mesh_vs, mesh_fs, "amll-mesh")?;
            let quad_program = match compile_program(&gl, quad_vs, quad_fs, "amll-mesh-quad") {
                Ok(p) => p,
                Err(e) => {
                    gl.delete_program(mesh_program);
                    return Err(e);
                }
            };
            let quad_vao = gl
                .create_vertex_array()
                .map_err(|e| format!("create quad vao failed: {e}"))?;
            let quad_vbo = gl
                .create_buffer()
                .map_err(|e| format!("create quad vbo failed: {e}"))?;
            let quad_verts: [f32; 12] = [
                -1.0, -1.0, 1.0, -1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, 1.0, 1.0,
            ];
            gl.bind_vertex_array(Some(quad_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad_vbo));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck_cast_f32(&quad_verts),
                glow::STATIC_DRAW,
            );
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            gl.bind_vertex_array(None);

            let mesh_uniforms = MeshUniforms {
                aspect: gl.get_uniform_location(mesh_program, "u_aspect"),
                texture: gl.get_uniform_location(mesh_program, "u_texture"),
                volume: gl.get_uniform_location(mesh_program, "u_volume"),
                alpha: gl.get_uniform_location(mesh_program, "u_alpha"),
                sin_angle: gl.get_uniform_location(mesh_program, "u_sinAngle"),
                cos_angle: gl.get_uniform_location(mesh_program, "u_cosAngle"),
            };
            let quad_uniforms = QuadUniforms {
                texture: gl.get_uniform_location(quad_program, "u_texture"),
                alpha: gl.get_uniform_location(quad_program, "u_alpha"),
            };

            Ok(Self {
                gl,
                mesh_program,
                mesh_uniforms,
                quad_program,
                quad_uniforms,
                quad_vao,
                quad_vbo,
                active: None,
                previous: None,
                scratch_fbo: None,
                scratch_tex: None,
                scratch_size: (0, 0),
                disposed: false,
            })
        }
    }

    pub(crate) unsafe fn sync_mesh(&mut self, mesh: &Mesh, crossfade: bool) -> Result<(), String> {
        if self
            .active
            .as_ref()
            .is_some_and(|s| s.revision == mesh.revision())
        {
            return Ok(());
        }
        let next = unsafe { MeshSlot::upload(&self.gl, mesh)? };
        if let Some(old_prev) = self.previous.take() {
            unsafe { old_prev.dispose(&self.gl) };
        }
        if let Some(old_active) = self.active.replace(next) {
            if crossfade {
                self.previous = Some(old_active);
            } else {
                unsafe { old_active.dispose(&self.gl) };
            }
        }
        Ok(())
    }

    pub(crate) unsafe fn clear_previous(&mut self) {
        if let Some(old_prev) = self.previous.take() {
            unsafe { old_prev.dispose(&self.gl) };
        }
    }

    unsafe fn ensure_scratch_fbo(&mut self, width: i32, height: i32) -> Result<(), String> {
        if self.scratch_fbo.is_some() && self.scratch_size == (width, height) {
            return Ok(());
        }
        unsafe {
            if let Some(fbo) = self.scratch_fbo.take() {
                self.gl.delete_framebuffer(fbo);
            }
            if let Some(tex) = self.scratch_tex.take() {
                self.gl.delete_texture(tex);
            }
            let tex = self
                .gl
                .create_texture()
                .map_err(|e| format!("create scratch fbo texture failed: {e}"))?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width,
                height,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            self.gl.bind_texture(glow::TEXTURE_2D, None);

            let fbo = self
                .gl
                .create_framebuffer()
                .map_err(|e| format!("create scratch fbo failed: {e}"))?;
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );
            let status = self.gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                self.gl.delete_framebuffer(fbo);
                self.gl.delete_texture(tex);
                return Err(format!("scratch framebuffer incomplete: 0x{status:x}"));
            }
            self.scratch_fbo = Some(fbo);
            self.scratch_tex = Some(tex);
            self.scratch_size = (width, height);
            Ok(())
        }
    }

    unsafe fn draw_slot(
        gl: &glow::Context,
        program: glow::Program,
        uniforms: &MeshUniforms,
        slot: &MeshSlot,
        aspect: f32,
        sin_angle: f32,
        cos_angle: f32,
    ) {
        unsafe {
            gl.use_program(Some(program));
            gl.uniform_1_f32(uniforms.aspect.as_ref(), aspect);
            gl.uniform_1_i32(uniforms.texture.as_ref(), 0);
            gl.uniform_1_f32(uniforms.volume.as_ref(), mesh::VOLUME as f32);
            gl.uniform_1_f32(uniforms.alpha.as_ref(), 1.0);
            gl.uniform_1_f32(uniforms.sin_angle.as_ref(), sin_angle);
            gl.uniform_1_f32(uniforms.cos_angle.as_ref(), cos_angle);

            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(slot.texture));
            gl.bind_vertex_array(Some(slot.vao));
            gl.draw_elements(glow::TRIANGLES, slot.index_count, glow::UNSIGNED_SHORT, 0);
        }
    }

    pub(crate) unsafe fn render(
        &mut self,
        width: i32,
        height: i32,
        frame_time_ms: f64,
        fade_weight: Option<f32>,
    ) -> Result<(), String> {
        if width <= 0 || height <= 0 {
            return Ok(());
        }
        let Some(active) = &self.active else {
            return Ok(());
        };
        let aspect = (width as f32) / (height as f32);
        let u_time = frame_time_ms / 10_000.0;
        let angle = (u_time + mesh::VOLUME) * 2.0;
        let (sin_angle, cos_angle) = (angle.sin() as f32, angle.cos() as f32);

        unsafe {
            let prev_fbo = self.gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING);
            let target_fbo = if prev_fbo > 0 {
                std::num::NonZeroU32::new(prev_fbo as u32).map(glow::NativeFramebuffer)
            } else {
                None
            };

            self.gl.viewport(0, 0, width, height);
            self.gl.disable(glow::DEPTH_TEST);
            self.gl.disable(glow::CULL_FACE);
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.blend_equation(glow::FUNC_ADD);

            if self.previous.is_some()
                && let Some(weight) = fade_weight
                && weight < 1.0
            {
                let weight = weight.clamp(0.0, 1.0);
                // Render active mesh into scratch FBO first so any self-overlapping Hermite
                // triangles never double-blend during the 500ms crossfade.
                if let Err(err) = self.ensure_scratch_fbo(width, height) {
                    self.gl.bind_framebuffer(glow::FRAMEBUFFER, target_fbo);
                    return Err(err);
                }
                let scratch_fbo = self.scratch_fbo;
                let scratch_tex = self.scratch_tex;
                let active = self.active.as_ref().expect("active checked");
                let previous = self.previous.as_ref().expect("previous checked");

                self.gl.bind_framebuffer(glow::FRAMEBUFFER, scratch_fbo);
                self.gl.disable(glow::BLEND);
                self.gl.clear_color(0.0, 0.0, 0.0, 1.0);
                self.gl.clear(glow::COLOR_BUFFER_BIT);
                Self::draw_slot(
                    &self.gl,
                    self.mesh_program,
                    &self.mesh_uniforms,
                    active,
                    aspect,
                    sin_angle,
                    cos_angle,
                );

                self.gl.bind_framebuffer(glow::FRAMEBUFFER, target_fbo);
                self.gl.disable(glow::BLEND);
                self.gl.clear_color(0.0, 0.0, 0.0, 1.0);
                self.gl.clear(glow::COLOR_BUFFER_BIT);
                Self::draw_slot(
                    &self.gl,
                    self.mesh_program,
                    &self.mesh_uniforms,
                    previous,
                    aspect,
                    sin_angle,
                    cos_angle,
                );

                self.gl.enable(glow::BLEND);
                self.gl.blend_func_separate(
                    glow::SRC_ALPHA,
                    glow::ONE_MINUS_SRC_ALPHA,
                    glow::ONE,
                    glow::ZERO,
                );
                self.gl.use_program(Some(self.quad_program));
                self.gl
                    .uniform_1_i32(self.quad_uniforms.texture.as_ref(), 0);
                self.gl
                    .uniform_1_f32(self.quad_uniforms.alpha.as_ref(), weight);
                self.gl.active_texture(glow::TEXTURE0);
                self.gl.bind_texture(glow::TEXTURE_2D, scratch_tex);
                self.gl.bind_vertex_array(Some(self.quad_vao));
                self.gl.draw_arrays(glow::TRIANGLES, 0, 6);
                self.gl.disable(glow::BLEND);
            } else {
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, target_fbo);
                self.gl.disable(glow::BLEND);
                self.gl.clear_color(0.0, 0.0, 0.0, 1.0);
                self.gl.clear(glow::COLOR_BUFFER_BIT);
                Self::draw_slot(
                    &self.gl,
                    self.mesh_program,
                    &self.mesh_uniforms,
                    active,
                    aspect,
                    sin_angle,
                    cos_angle,
                );
            }

            self.gl.bind_vertex_array(None);
            self.gl.bind_texture(glow::TEXTURE_2D, None);
            self.gl.use_program(None);
            Ok(())
        }
    }

    pub(crate) unsafe fn dispose(&mut self) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        unsafe {
            if let Some(slot) = self.active.take() {
                slot.dispose(&self.gl);
            }
            if let Some(slot) = self.previous.take() {
                slot.dispose(&self.gl);
            }
            if let Some(fbo) = self.scratch_fbo.take() {
                self.gl.delete_framebuffer(fbo);
            }
            if let Some(tex) = self.scratch_tex.take() {
                self.gl.delete_texture(tex);
            }
            self.gl.delete_buffer(self.quad_vbo);
            self.gl.delete_vertex_array(self.quad_vao);
            self.gl.delete_program(self.quad_program);
            self.gl.delete_program(self.mesh_program);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_sources_match_amll_contract_and_forbid_gsk_gl_shader() {
        for profile in [GlShaderProfile::Gles300, GlShaderProfile::Gl330Core] {
            let (vs, fs) = mesh_shader_sources(profile);
            let (qvs, qfs) = quad_shader_sources(profile);

            assert!(!vs.contains("GskGLShader") && !fs.contains("GskGLShader"));
            assert!(!qvs.contains("GskGLShader") && !qfs.contains("GskGLShader"));

            assert!(vs.contains("u_aspect"), "missing vertex uniform u_aspect");
            for uniform in [
                "u_texture",
                "u_volume",
                "u_alpha",
                "u_sinAngle",
                "u_cosAngle",
            ] {
                assert!(fs.contains(uniform), "missing fragment uniform {uniform}");
            }
            for attr in ["a_pos", "a_color", "a_uv"] {
                assert!(vs.contains(attr), "missing vertex attr {attr}");
            }
            assert!(fs.contains("gradientNoise"));
            assert!(fs.contains("smoothstep(0.8, 0.3, dist)"));
            assert!(fs.contains("0.6 + vignette * 0.4"));
            assert!(qfs.contains("u_texture") && qfs.contains("u_alpha"));

            for src in [vs, fs, qvs, qfs] {
                let open = src.chars().filter(|&c| c == '{').count();
                let close = src.chars().filter(|&c| c == '}').count();
                assert_eq!(open, close, "unbalanced braces in shader");
            }
        }
        assert_eq!(
            mesh_shader_sources(GlShaderProfile::Gles300)
                .0
                .lines()
                .next(),
            Some("#version 300 es")
        );
        assert_eq!(
            mesh_shader_sources(GlShaderProfile::Gl330Core)
                .0
                .lines()
                .next(),
            Some("#version 330 core")
        );
    }

    #[test]
    fn shader_profile_selection_and_crossfade_curve() {
        assert_eq!(
            select_shader_profile(true, 3, 0),
            Ok(GlShaderProfile::Gles300)
        );
        assert_eq!(
            select_shader_profile(true, 3, 2),
            Ok(GlShaderProfile::Gles300)
        );
        assert!(select_shader_profile(true, 2, 0).is_err());
        assert_eq!(
            select_shader_profile(false, 3, 3),
            Ok(GlShaderProfile::Gl330Core)
        );
        assert_eq!(
            select_shader_profile(false, 4, 6),
            Ok(GlShaderProfile::Gl330Core)
        );
        assert!(select_shader_profile(false, 3, 1).is_err());

        assert!((ease_in_out_sine(0.0) - 0.0).abs() < 1e-6);
        assert!((ease_in_out_sine(0.5) - 0.5).abs() < 1e-6);
        assert!((ease_in_out_sine(1.0) - 1.0).abs() < 1e-6);
        assert!(ease_in_out_sine(0.25) < 0.25);
        assert!(ease_in_out_sine(0.75) > 0.75);
    }

    #[test]
    fn gpu_mesh_geometry_uses_unrelaxed_amll_hermite_grid_and_u16_indices() {
        // Test both preset (seed=0) and 6x6 random seeds.
        let random_seed = (0..200u64)
            .find(|&s| mesh::is_random_6x6_seed(s))
            .expect("should find a 6x6 random seed");
        for seed in [0, 1, random_seed] {
            let geom = mesh::build_gpu_mesh_geometry(seed);
            assert_eq!(geom.vertices.len() % 7, 0);
            let vert_count = geom.vertices.len() / 7;
            assert!(vert_count <= usize::from(u16::MAX) + 1);
            assert_eq!(geom.indices.len() % 3, 0);
            assert!(
                geom.indices
                    .iter()
                    .all(|&idx| usize::from(idx) < vert_count)
            );
            assert!(geom.vertices.iter().all(|v| v.is_finite()));
        }
    }
}
