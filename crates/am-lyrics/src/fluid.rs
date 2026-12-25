//! CPU Mesh 封面背景与四色 Isolation 渐变，共用帧时钟和纹理缓存。

use std::f32::consts::{PI, TAU};

#[cfg(test)]
use am_core::FluidFrameRate;
use am_core::{DynamicPalette, FluidEngine, FluidSettings, RgbaColor};
use gtk4::{gdk, glib};

use crate::mesh::{self, Mesh};

/// 离屏流体纹理尺寸（128×128 RGBA8 = 64 KiB，较 64×64 提升 4× 像素密度消除放大阶梯）。
pub const FLUID_TEXTURE_SIZE: usize = 128;

/// 将目标帧率（`None` 表示原生每帧无节流）换算为微秒间隔。
#[cfg(test)]
#[inline]
#[must_use]
pub(crate) fn target_interval_us(fps: Option<u32>) -> i64 {
    match fps {
        None => 0,
        Some(rate) => 1_000_000 / i64::from(rate.max(1)),
    }
}

/// Mesh 使用 SPlayer-Next `dev/src/stores/setting.ts:541` 的 `playerBackgroundFlowSpeed: 4`
///（`u_time = frame_time_ms / 10_000`，角速度 `0.8 rad/s`）。
pub(crate) const MESH_FLOW_SPEED: f64 = 4.0;

/// Isolation 使用上游 AMLL `BaseRenderer.flowSpeed = 1.0` 默认值（`base.ts:73`）。
/// 因 `isolation/index.ts:353` 使用 `u_time = frame_time_ms / 1_000`（比 Mesh 快 10×），
/// 若沿用 Mesh 的 `4.0` 会导致波纹速度飙升至 `3.0 rad/s`（过快 4×）。
pub(crate) const ISOLATION_FLOW_SPEED: f64 = 1.0;

/// 单帧最大 delta 上限（对齐 AMLL `isolation/index.ts:393` `Math.min(delta, 250ms)`）。
const MAX_FRAME_DELTA_SECS: f64 = 0.25;

/// Isolation 高光肩部压缩拐点（OkLab `L`）。暗/中调 (`L <= 0.42`) 保持原样不变。
const ISOLATION_TONE_KNEE_L: f32 = 0.42;

/// Isolation OkLab `L` 渐近上限：使纯白封面映射到 `L ≈ 0.533` (sRGB `≈ 0.44`)，
/// 在不叠加任何暗色遮罩的前提下，确保白字 GSK `Screen` 混合仍具备充足对比度。
const ISOLATION_TONE_MAX_L: f32 = 0.56;

const DAMPING_TIME_SECS: f64 = 0.35;

/// 换封面时 OkLab 调色板过渡时长（`isolation/index.ts:39`）。
const PALETTE_TRANSITION_SECS: f64 = 1.0;

/// 仅作用于 Isolation 停靠点的 C¹ OkLab 高光滚降（不触碰 Mesh 或全局层）。
///
/// 上游 AMLL `isolation.frag.glsl:118-120` 刻意不压暗纯白封面（`L = 1.0`），
/// 依赖外层 `#00000060` 容器或常规混合；而 GSK `Screen(white, white) = 1.0` 会完全
/// 淹没歌词。本函数在 `L <= 0.42` 保持恒等，在 `L > 0.42` 以切线连续的双曲肩部平滑
/// 压至 `< 0.56`，同时保留高光色相层次并适度收敛色度防止出界削顶。
#[inline]
#[must_use]
pub(crate) fn tone_map_isolation_oklab(ok: [f32; 3]) -> [f32; 3] {
    let l = ok[0].clamp(0.0, 1.0);
    if l <= ISOLATION_TONE_KNEE_L {
        return [l, ok[1], ok[2]];
    }
    let excess = l - ISOLATION_TONE_KNEE_L;
    let span = ISOLATION_TONE_MAX_L - ISOLATION_TONE_KNEE_L;
    let mapped_l = ISOLATION_TONE_KNEE_L + span * (excess / (excess + span));
    let ratio = (mapped_l / l).clamp(0.0, 1.0);
    let chroma_scale = lerp(1.0, ratio, 0.5);
    [mapped_l, ok[1] * chroma_scale, ok[2] * chroma_scale]
}

#[inline]
fn channel_to_linear(v: f32) -> f64 {
    let v = f64::from(v.clamp(0.0, 1.0));
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(v: f64) -> f32 {
    let v = v.max(0.0);
    let s = if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    s as f32
}

/// sRGB `[0..1]` → Björn Ottosson OkLab（`color-utilities.ts:137-162`）。
#[inline]
#[must_use]
pub fn srgb_to_oklab(c: RgbaColor) -> [f32; 3] {
    let r = channel_to_linear(c.r);
    let g = channel_to_linear(c.g);
    let b = channel_to_linear(c.b);

    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();

    [
        (0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s) as f32,
        (1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s) as f32,
        (0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s) as f32,
    ]
}

/// OkLab → sRGB `[0..1]`（`isolation.frag.glsl:76-93`）。
#[inline]
#[must_use]
pub fn oklab_to_srgb(ok: [f32; 3]) -> [f32; 3] {
    let ok0 = f64::from(ok[0]);
    let ok1 = f64::from(ok[1]);
    let ok2 = f64::from(ok[2]);

    let l_root = ok0 + 0.3963377774 * ok1 + 0.2158037573 * ok2;
    let m_root = ok0 - 0.1055613458 * ok1 - 0.0638541728 * ok2;
    let s_root = ok0 - 0.0894841775 * ok1 - 1.2914855480 * ok2;

    let l = l_root * l_root * l_root;
    let m = m_root * m_root * m_root;
    let s = s_root * s_root * s_root;

    let lr = 4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s;
    let lg = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s;
    let lb = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s;

    [linear_to_srgb(lr), linear_to_srgb(lg), linear_to_srgb(lb)]
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SplitMix64(pub(crate) u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub(crate) fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u64 << 24) as f32)
    }
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn fract_f32(x: f32) -> f32 {
    x - x.floor()
}

#[inline]
fn rotate_point(px: f32, py: f32, angle: f32) -> (f32, f32) {
    let (s, c) = angle.sin_cos();
    (px * c - py * s, px * s + py * c)
}

#[inline]
fn gradient_hash(x: f32, y: f32) -> (f32, f32) {
    let d0 = x * 127.1 + y * 311.7;
    let d1 = x * 269.5 + y * 183.3;
    (
        fract_f32(d0.sin() * 43_758.547),
        fract_f32(d1.sin() * 43_758.547),
    )
}

#[inline]
fn gradient_noise(x: f32, y: f32) -> f32 {
    let cx = x.floor();
    let cy = y.floor();
    let ox = x - cx;
    let oy = y - cy;
    let ex = ox * ox * (3.0 - 2.0 * ox);
    let ey = oy * oy * (3.0 - 2.0 * oy);

    let (h00x, h00y) = gradient_hash(cx, cy);
    let (h10x, h10y) = gradient_hash(cx + 1.0, cy);
    let (h01x, h01y) = gradient_hash(cx, cy + 1.0);
    let (h11x, h11y) = gradient_hash(cx + 1.0, cy + 1.0);

    let d00 = (-1.0 + 2.0 * h00x) * ox + (-1.0 + 2.0 * h00y) * oy;
    let d10 = (-1.0 + 2.0 * h10x) * (ox - 1.0) + (-1.0 + 2.0 * h10y) * oy;
    let d01 = (-1.0 + 2.0 * h01x) * ox + (-1.0 + 2.0 * h01y) * (oy - 1.0);
    let d11 = (-1.0 + 2.0 * h11x) * (ox - 1.0) + (-1.0 + 2.0 * h11y) * (oy - 1.0);

    let lower = lerp(d00, d10, ex);
    let upper = lerp(d01, d11, ex);
    0.5 + 0.5 * lerp(lower, upper, ey)
}

#[inline]
pub(crate) fn interleaved_gradient_noise(x: f32, y: f32) -> f32 {
    fract_f32(52.982_918 * fract_f32(x * 0.06711056 + y * 0.00583715))
}

#[derive(Debug, Clone, Copy)]
struct FlowParams {
    random: [f32; 3],
    freq: f32,
    amp: f32,
    speed: f32,
    tilt: f32,
    angle_jitter: f32,
    order: [usize; 4],
}

impl FlowParams {
    fn from_seed(seed_argb: u32) -> Self {
        let mut rng = SplitMix64(u64::from(seed_argb) ^ 0xA5A5_5A5A_1357_2468);
        let random = [
            rng.next_f32() * TAU,
            rng.next_f32() * TAU,
            rng.next_f32() * TAU,
        ];
        let dir = if rng.next_f32() < 0.5 { -1.0 } else { 1.0 };
        let freq = lerp(4.5, 5.5, rng.next_f32());
        let amp = lerp(22.0, 29.0, rng.next_f32());
        let speed = lerp(0.65, 0.85, rng.next_f32()) * dir;
        let tilt = (-5.0 + (rng.next_f32() - 0.5) * 12.0).to_radians();
        let angle_jitter = (rng.next_f32() - 0.5) * 0.3;

        let mut order = [0usize, 1, 2, 3];
        for i in (1..4).rev() {
            let swap = (rng.next_u64() as usize) % (i + 1);
            order.swap(i, swap);
        }

        Self {
            random,
            freq,
            amp,
            speed,
            tilt,
            angle_jitter,
            order,
        }
    }
}

/// Mesh keeps only a snapshot of the last frame during a cover change.
const MESH_FADE_SECS: f64 = 0.5;

pub struct FluidBackground {
    mesh: Option<Mesh>,
    settings: FluidSettings,
    velocity: f64,
    previous_frame: Option<Vec<u8>>,
    mesh_fade_secs: f64,
    from_oklab: [[f32; 3]; 4],
    to_oklab: [[f32; 3]; 4],
    cur_oklab: [[f32; 3]; 4],
    has_initialized_stops: bool,
    transition_elapsed_secs: f64,
    last_seed: u32,
    flow: FlowParams,
    light_wave: bool,
    dithering: bool,
    mesh_time_ms: f64,
    isolation_time_ms: f64,
    last_regen_us: Option<i64>,
    pixel_buf: Vec<u8>,
    buffer_dirty: bool,
    cached_texture: Option<gdk::MemoryTexture>,
    generation: u64,
}

impl Default for FluidBackground {
    fn default() -> Self {
        let initial_palette = DynamicPalette::default_dark();
        let initial_oklab = initial_palette
            .fluid_stops
            .map(|c| tone_map_isolation_oklab(srgb_to_oklab(c)));
        Self {
            mesh: None,
            settings: FluidSettings::default(),
            velocity: 1.0,
            previous_frame: None,
            mesh_fade_secs: MESH_FADE_SECS,
            from_oklab: initial_oklab,
            to_oklab: initial_oklab,
            cur_oklab: initial_oklab,
            has_initialized_stops: false,
            transition_elapsed_secs: PALETTE_TRANSITION_SECS,
            last_seed: initial_palette.seed_argb,
            flow: FlowParams::from_seed(initial_palette.seed_argb),
            light_wave: false,
            dithering: true,
            mesh_time_ms: 0.0,
            isolation_time_ms: 0.0,
            last_regen_us: None,
            pixel_buf: vec![0u8; FLUID_TEXTURE_SIZE * FLUID_TEXTURE_SIZE * 4],
            buffer_dirty: true,
            cached_texture: None,
            generation: 0,
        }
    }
}

impl FluidBackground {
    pub(crate) fn engine(&self) -> FluidEngine {
        self.settings.engine
    }

    pub(crate) fn active_mesh(&self) -> Option<&Mesh> {
        self.mesh.as_ref()
    }

    pub(crate) fn mesh_time_ms(&self) -> f64 {
        self.mesh_time_ms
    }

    #[cfg(test)]
    pub(crate) fn isolation_time_ms(&self) -> f64 {
        self.isolation_time_ms
    }

    /// 返回 500ms Mesh 封面交叉淡入的 `easeInOutSine` 权重；过渡结束返回 `None`。
    pub(crate) fn mesh_fade_weight(&self) -> Option<f32> {
        if self.mesh_fade_secs >= MESH_FADE_SECS {
            None
        } else {
            let progress = (self.mesh_fade_secs / MESH_FADE_SECS).clamp(0.0, 1.0) as f32;
            Some(crate::fluid_gl::ease_in_out_sine(progress))
        }
    }

    pub(crate) fn render_scale(&self) -> am_core::FluidRenderScale {
        self.settings.render_scale
    }

    fn dimensions(&self) -> (usize, usize) {
        let scale = self.render_scale().factor();
        let scaled = |n: usize| (n as f32 * scale) as usize;
        if self.mesh.is_some() && self.settings.engine == FluidEngine::Mesh {
            (scaled(mesh::WIDTH), scaled(mesh::HEIGHT))
        } else {
            (scaled(FLUID_TEXTURE_SIZE), scaled(FLUID_TEXTURE_SIZE))
        }
    }

    fn invalidate(&mut self) {
        self.cached_texture = None;
        self.buffer_dirty = true;
        self.last_regen_us = None;
    }

    pub(crate) fn set_mesh(&mut self, mesh: Option<Mesh>, animate: bool) {
        let can_fade = animate
            && mesh.is_some()
            && self.mesh.is_some()
            && self.settings.engine == FluidEngine::Mesh;
        self.previous_frame = (can_fade && !self.buffer_dirty).then(|| self.pixel_buf.clone());
        self.mesh_fade_secs = if can_fade { 0.0 } else { MESH_FADE_SECS };
        self.mesh = mesh;
        self.invalidate();
    }

    pub fn set_settings(&mut self, settings: FluidSettings) {
        if self.settings.engine != settings.engine {
            self.previous_frame = None;
            self.mesh_fade_secs = MESH_FADE_SECS;
            self.invalidate();
        } else if self.settings.render_scale != settings.render_scale {
            // The old CPU frame has a different stride. GL crossfades keep
            // their mesh slots and continue at the same animation phase.
            self.previous_frame = None;
            self.invalidate();
        } else if self.settings.frame_rate != settings.frame_rate {
            self.last_regen_us = None;
        }
        self.settings = settings;
    }

    pub(crate) fn needs_tick(&self, playing: bool) -> bool {
        playing
            || !self.settings.freeze_on_pause
            || self.velocity > 0.0
            || !self.is_palette_settled()
            || self.mesh_fade_secs < MESH_FADE_SECS
    }

    /// 最近一次生成离屏纹理的递增版本号（供共享该纹理的 `LyricsView` 同步重绘）。
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 设定目标色板：首次立即贴合，后续切换在 OkLab 空间执行 1000ms smoothstep 交叉缓动。
    pub fn set_palette(&mut self, palette: &DynamicPalette) {
        if self.last_seed != palette.seed_argb {
            self.last_seed = palette.seed_argb;
            self.flow = FlowParams::from_seed(palette.seed_argb);
        }

        let mut ordered = [[0.0f32; 3]; 4];
        for (i, &src_idx) in self.flow.order.iter().enumerate() {
            ordered[i] = tone_map_isolation_oklab(srgb_to_oklab(palette.fluid_stops[src_idx]));
        }

        if !self.has_initialized_stops {
            self.from_oklab = ordered;
            self.to_oklab = ordered;
            self.cur_oklab = ordered;
            self.has_initialized_stops = true;
            self.transition_elapsed_secs = PALETTE_TRANSITION_SECS;
            self.last_regen_us = None;
            self.buffer_dirty = true;
            self.cached_texture = None;
            return;
        }

        if self.to_oklab == ordered {
            return;
        }

        self.update_color_buffer();
        self.from_oklab = self.cur_oklab;
        self.to_oklab = ordered;
        self.transition_elapsed_secs = 0.0;
    }

    /// 色板是否已完成向目标曲目颜色的 1000ms OkLab 收敛。
    #[must_use]
    pub fn is_palette_settled(&self) -> bool {
        self.transition_elapsed_secs >= PALETTE_TRANSITION_SECS
            && self.previous_frame.is_none()
            && self.mesh_fade_secs >= MESH_FADE_SECS
    }

    /// 按帧时钟推进，采样频率与歌词动画解耦。
    pub fn step(&mut self, dt_secs: f64, now_us: i64, playing: bool) -> bool {
        self.step_inner(dt_secs, now_us, playing, false)
    }

    /// GPU Mesh 路径：推进时钟、阻尼与 5 档节流，跳过 CPU 像素光栅化。
    pub(crate) fn step_no_cpu_mesh(&mut self, dt_secs: f64, now_us: i64, playing: bool) -> bool {
        self.step_inner(dt_secs, now_us, playing, true)
    }

    fn step_inner(
        &mut self,
        dt_secs: f64,
        now_us: i64,
        playing: bool,
        skip_cpu_render: bool,
    ) -> bool {
        // 隐藏时由控件重置时间戳；单帧 delta 封顶 250ms（对齐 AMLL `isolation/index.ts:393`）。
        let dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, MAX_FRAME_DELTA_SECS)
        } else {
            0.0
        };
        let goal = if playing || !self.settings.freeze_on_pause {
            1.0
        } else {
            0.0
        };
        let was_moving = self.velocity > 0.0;
        let was_fading = self.mesh_fade_secs < MESH_FADE_SECS;
        // 一阶阻尼的解析积分，暂停/恢复中途反向时速度连续。
        let diff = self.velocity - goal;
        let decay = (-dt / DAMPING_TIME_SECS).exp();
        let motion_secs = goal * dt + diff * DAMPING_TIME_SECS * (1.0 - decay);
        self.velocity = if (diff * decay).abs() < 0.001 {
            goal
        } else {
            goal + diff * decay
        };
        self.mesh_time_ms += motion_secs * 1000.0 * MESH_FLOW_SPEED;
        self.isolation_time_ms += motion_secs * 1000.0 * ISOLATION_FLOW_SPEED;

        let transitioning = self.transition_elapsed_secs < PALETTE_TRANSITION_SECS;
        if transitioning {
            self.transition_elapsed_secs =
                (self.transition_elapsed_secs + dt).min(PALETTE_TRANSITION_SECS);
            self.update_color_buffer();
        }

        if self.previous_frame.is_some() || self.mesh_fade_secs < MESH_FADE_SECS {
            self.mesh_fade_secs = (self.mesh_fade_secs + dt).min(MESH_FADE_SECS);
            if self.mesh_fade_secs >= MESH_FADE_SECS {
                self.previous_frame = None;
            }
        }
        let interval = self.settings.frame_rate.frame_interval_us();
        let final_frame = (transitioning || was_moving || was_fading) && !self.needs_tick(playing);
        // 选离目标时刻最近的显示帧，保留余数，避免 60/120/240 Hz 下因微秒取整跳帧。
        // interval == 0 表示原生刷新率，不节流。
        let should_render = if interval <= 0 {
            if self.needs_tick(playing) || self.buffer_dirty || final_frame {
                self.last_regen_us = Some(now_us);
                true
            } else {
                false
            }
        } else {
            let elapsed = self.last_regen_us.map_or(interval, |prev| now_us - prev);
            let tolerance = ((dt * 500_000.0) as i64).min(interval / 2);
            let periods = (elapsed + tolerance) / interval;
            if periods > 0 && (self.needs_tick(playing) || self.buffer_dirty) {
                self.last_regen_us = Some(now_us - elapsed + periods * interval);
                true
            } else {
                final_frame
            }
        };
        if should_render {
            if skip_cpu_render {
                self.generation = self.generation.wrapping_add(1);
                self.buffer_dirty = true;
            } else {
                self.render_rgba_buffer();
                self.buffer_dirty = false;
                self.cached_texture = None;
            }
            true
        } else {
            false
        }
    }

    /// 获取当前模式的共享纹理。
    pub fn ensure_texture(&mut self) -> &gdk::MemoryTexture {
        if self.cached_texture.is_none() {
            if !self.has_initialized_stops {
                self.has_initialized_stops = true;
            }
            if self.buffer_dirty {
                self.render_rgba_buffer();
                self.buffer_dirty = false;
            }
            let (width, height) = self.dimensions();
            let bytes = glib::Bytes::from(&self.pixel_buf);
            let tex = gdk::MemoryTexture::new(
                width as i32,
                height as i32,
                gdk::MemoryFormat::R8g8b8a8Premultiplied,
                &bytes,
                width * 4,
            );
            self.cached_texture = Some(tex);
        }
        self.cached_texture.as_ref().expect("just created")
    }

    /// 直接推进给定相位并渲染 RGBA8 像素切片（供纯单元测试无显示服务器校验）。
    pub fn advance_and_render_rgba(&mut self, phase_secs: f64) -> &[u8] {
        self.mesh_time_ms = phase_secs * 1000.0 * MESH_FLOW_SPEED;
        self.isolation_time_ms = phase_secs * 1000.0 * ISOLATION_FLOW_SPEED;
        self.render_rgba_buffer();
        &self.pixel_buf
    }

    fn update_color_buffer(&mut self) {
        if self.transition_elapsed_secs >= PALETTE_TRANSITION_SECS {
            self.cur_oklab = self.to_oklab;
            return;
        }
        let p = (self.transition_elapsed_secs / PALETTE_TRANSITION_SECS).clamp(0.0, 1.0) as f32;
        let eased = p * p * (3.0 - 2.0 * p);
        for k in 0..4 {
            for c in 0..3 {
                self.cur_oklab[k][c] = lerp(self.from_oklab[k][c], self.to_oklab[k][c], eased);
            }
        }
    }

    fn render_rgba_buffer(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        let (width, height) = self.dimensions();
        self.pixel_buf.resize(width * height * 4, 0);
        if self.settings.engine == FluidEngine::Mesh
            && let Some(mesh) = &self.mesh
        {
            mesh.render(self.mesh_time_ms, width, height, &mut self.pixel_buf);
            // AMLL composites the FBO using SRC_ALPHA. Flatten once over black
            // so the lyrics Screen pass cannot double-compose the 0.95 alpha
            // over the underlying fullscreen copy and leave a visible seam.
            for pixel in self.pixel_buf.as_chunks_mut::<4>().0 {
                let alpha = u16::from(pixel[3]);
                for value in &mut pixel[..3] {
                    *value = ((u16::from(*value) * alpha + 127) / 255) as u8;
                }
                pixel[3] = 255;
            }
            if self.mesh_fade_secs >= MESH_FADE_SECS {
                self.previous_frame = None;
            } else if let Some(previous) = &self.previous_frame
                && previous.len() == self.pixel_buf.len()
            {
                let progress = (self.mesh_fade_secs / MESH_FADE_SECS) as f32;
                let weight = crate::fluid_gl::ease_in_out_sine(progress);
                for (new, old) in self.pixel_buf.iter_mut().zip(previous) {
                    *new = lerp(f32::from(*old), f32::from(*new), weight).round() as u8;
                }
            }
            return;
        }
        let t = (self.isolation_time_ms / 1000.0) as f32;
        let rnd = self.flow.random;
        let freq = self.flow.freq;
        let amp = self.flow.amp;
        let speed = t * self.flow.speed;
        let tilt = self.flow.tilt;
        let angle_jitter = self.flow.angle_jitter;
        let colors = self.cur_oklab;
        let inv_n = 1.0f32 / width as f32;

        for y in 0..height {
            let uv_y = ((y as f32) + 0.5) * inv_n;
            let row_offset = y * width * 4;
            for x in 0..width {
                let uv_x = ((x as f32) + 0.5) * inv_n;
                let gx0 = uv_x - 0.5;
                let gy0 = uv_y - 0.5;

                let degree = gradient_noise(t * 0.1 + rnd[0] * 0.07, gx0 * gy0 + rnd[1] * 0.07);
                let noise_angle = ((degree - 0.5) * 720.0 + 180.0) * PI / 180.0;
                let (mut px, mut py) = rotate_point(gx0, gy0, noise_angle + angle_jitter);

                px += (py * freq + speed).sin() / amp;
                py += (px * freq * 1.5 + speed).sin() / (amp * 0.5);

                let (rotated_x, _) = rotate_point(px, py, tilt);
                let horizontal = smoothstep(-0.3, 0.2, rotated_x);
                let vertical = 1.0 - smoothstep(-0.3, 0.5, py);

                let mut oklab = [0.0f32; 3];
                for c in 0..3 {
                    let top = lerp(colors[0][c], colors[1][c], horizontal);
                    let bot = lerp(colors[2][c], colors[3][c], horizontal);
                    oklab[c] = lerp(top, bot, vertical);
                }

                if self.light_wave {
                    let lpx = -1.0 + 1.5 * uv_x;
                    let lpy = -1.0 + 1.5 * uv_y;
                    let lt = t * 0.2;
                    let y_phase = lpy / 0.3;
                    let x_phase = lpx / 0.2;
                    let time_warp = (lt.sin() * 2.0).cos() * 0.1;
                    let movement = (lpx + lpy) * 0.001 + time_warp + (lpx * 0.01).sin();
                    let wave1 = (y_phase + 2.0 * lt + rnd[0]).sin() * 0.5 - y_phase - x_phase * 0.5;
                    let wave2 = (wave1
                        + (movement + lt).sin()
                        + (lpy * 0.025 + lt).sin()
                        + ((lpx + lpy) * 0.01).sin() * 3.0
                        + rnd[1])
                        .cos();
                    let wave3 = (wave2
                        + (y_phase + lt + x_phase + wave2).cos()
                        + x_phase.cos()
                        + (lpx * 0.001).sin()
                        + rnd[2])
                        .sin()
                        .abs();
                    oklab[0] = (oklab[0] * (1.1 - 0.1 * wave3)).clamp(0.0, 1.0);
                }

                let mut srgb = oklab_to_srgb(oklab);

                if self.dithering {
                    let sx = (x as f32) + 0.5 + rnd[0] * 97.0;
                    let sy = (y as f32) + 0.5 + rnd[1] * 97.0;
                    let d0 = (interleaved_gradient_noise(sx, sy) - 0.5) / 255.0;
                    let d1 = (interleaved_gradient_noise(sx + 17.0, sy + 59.0) - 0.5) / 255.0;
                    let d2 = (interleaved_gradient_noise(sx + 71.0, sy + 23.0) - 0.5) / 255.0;
                    srgb[0] += d0;
                    srgb[1] += d1;
                    srgb[2] += d2;
                }

                let idx = row_offset + x * 4;
                self.pixel_buf[idx] = (srgb[0].clamp(0.0, 1.0) * 255.0).round() as u8;
                self.pixel_buf[idx + 1] = (srgb[1].clamp(0.0, 1.0) * 255.0).round() as u8;
                self.pixel_buf[idx + 2] = (srgb[2].clamp(0.0, 1.0) * 255.0).round() as u8;
                self.pixel_buf[idx + 3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_scale_rebuilds_cached_cpu_textures_without_advancing_time() {
        use am_core::FluidRenderScale::{Full, Half, ThreeQuarters};
        use gtk4::prelude::TextureExt;
        crate::run_gtk_test(|| {
            let mut bg = FluidBackground::default();
            bg.set_mesh(Some(Mesh::from_cover(&[175; 4096], 4)), true);
            for (engine, width, height) in [
                (FluidEngine::Mesh, mesh::WIDTH, mesh::HEIGHT),
                (
                    FluidEngine::Isolation,
                    FLUID_TEXTURE_SIZE,
                    FLUID_TEXTURE_SIZE,
                ),
            ] {
                for (render_scale, quarters) in
                    [(Full, 4), (Half, 2), (ThreeQuarters, 3), (Full, 4)]
                {
                    bg.set_settings(FluidSettings {
                        engine,
                        render_scale,
                        ..Default::default()
                    });
                    let texture = bg.ensure_texture();
                    assert_eq!(texture.width() as usize, width * quarters / 4);
                    assert_eq!(texture.height() as usize, height * quarters / 4);
                    assert_eq!(bg.pixel_buf.len(), width * height * quarters * quarters / 4);
                    assert_eq!(bg.mesh_time_ms(), 0.);
                    assert_eq!(bg.isolation_time_ms(), 0.);
                }
            }
        });
    }

    #[test]
    fn mesh_frame_clock_fade_and_manual_engine_selection() {
        use gtk4::prelude::TextureExt;
        crate::run_gtk_test(|| {
            let mut bg = FluidBackground::default();
            bg.set_palette(&DynamicPalette::default_dark());
            bg.set_mesh(Some(Mesh::from_cover(&[255; 4096], 1)), true);
            let size = |bg: &mut FluidBackground| {
                let texture = bg.ensure_texture();
                (texture.width(), texture.height())
            };
            let frames = (0..240)
                .filter(|i| bg.step(1.0 / 240.0, i * 1_000_000 / 240, true))
                .count();
            assert_eq!(frames, 60);
            assert_eq!(size(&mut bg), (mesh::WIDTH as i32, mesh::HEIGHT as i32));
            assert!(bg.step(0.01, 1_000_000, false));
            let previous = bg.pixel_buf.clone();
            bg.set_mesh(Some(Mesh::from_cover(&[0; 4096], 2)), true);
            assert!(bg.step(0.0, 1_000_000, false));
            assert_eq!(bg.pixel_buf, previous);
            for i in 1..=60 {
                bg.step(0.01, 1_000_000 + i * 10_000, false);
            }
            assert!(bg.is_palette_settled());
            assert_ne!(bg.pixel_buf, previous);
            bg.set_settings(FluidSettings {
                engine: FluidEngine::Isolation,
                frame_rate: FluidFrameRate::Fps30,
                render_scale: am_core::FluidRenderScale::Full,
                freeze_on_pause: false,
            });
            let frames = (0..240)
                .filter(|i| bg.step(1.0 / 240.0, 2_000_000 + i * 1_000_000 / 240, false))
                .count();
            assert_eq!(frames, 30);
            assert_eq!(
                size(&mut bg),
                (FLUID_TEXTURE_SIZE as i32, FLUID_TEXTURE_SIZE as i32)
            );
            bg.set_settings(FluidSettings::default());
            assert_eq!(size(&mut bg), (mesh::WIDTH as i32, mesh::HEIGHT as i32));
            bg.set_mesh(None, true);
            assert_eq!(
                size(&mut bg),
                (FLUID_TEXTURE_SIZE as i32, FLUID_TEXTURE_SIZE as i32)
            );
        });
    }

    #[test]
    fn freeze_damps_and_resumes_independently_of_frame_rate() {
        for hz in [30, 60, 144, 240] {
            let mut bg = FluidBackground::default();
            bg.set_settings(FluidSettings {
                freeze_on_pause: true,
                ..Default::default()
            });
            for i in 1..=hz * 4 {
                bg.step(1.0 / hz as f64, i * 1_000_000 / hz, i <= hz);
                if i == hz {
                    assert!((bg.mesh_time_ms() - 4_000.0).abs() < 0.01);
                    assert!((bg.isolation_time_ms() - 1_000.0).abs() < 0.01);
                }
            }
            assert!(!bg.needs_tick(false));
            assert!((bg.mesh_time_ms() - 5_400.0).abs() < 2.0);
            assert!((bg.isolation_time_ms() - 1_350.0).abs() < 0.5);
            let stopped_mesh = bg.mesh_time_ms();
            let stopped_iso = bg.isolation_time_ms();
            bg.step(0.01, 4_010_000, false);
            assert_eq!(bg.mesh_time_ms(), stopped_mesh);
            assert_eq!(bg.isolation_time_ms(), stopped_iso);
            bg.step(0.01, 4_020_000, true);
            assert!((0.0..0.1).contains(&bg.velocity));
            assert!(bg.mesh_time_ms() > stopped_mesh && bg.mesh_time_ms() < stopped_mesh + 1.0);
            assert!(
                bg.isolation_time_ms() > stopped_iso && bg.isolation_time_ms() < stopped_iso + 0.25
            );
        }
    }

    #[test]
    fn oklab_roundtrip_preserves_srgb_colors() {
        let samples = [
            RgbaColor::rgb(0.9, 0.2, 0.35),
            RgbaColor::rgb(0.1, 0.5, 0.85),
            RgbaColor::rgb(0.25, 0.75, 0.4),
            RgbaColor::rgb(0.12, 0.12, 0.14),
        ];
        for c in samples {
            let ok = srgb_to_oklab(c);
            let back = oklab_to_srgb(ok);
            assert!((c.r - back[0]).abs() < 1e-3);
            assert!((c.g - back[1]).abs() < 1e-3);
            assert!((c.b - back[2]).abs() < 1e-3);
        }
    }

    #[test]
    fn target_interval_us_covers_all_five_frame_rate_tiers() {
        assert_eq!(target_interval_us(Some(30)), 33_333);
        assert_eq!(target_interval_us(Some(60)), 16_666);
        assert_eq!(target_interval_us(Some(90)), 11_111);
        assert_eq!(target_interval_us(Some(120)), 8_333);
        assert_eq!(target_interval_us(None), 0);
        // 防御 0 FPS 输入，避免除零 panic
        assert_eq!(target_interval_us(Some(0)), 1_000_000);
        // 集成校验：五档 FluidFrameRate 直接接入 step()，Native (0) 不节流且不除零
        let mut bg = FluidBackground::default();
        bg.set_settings(FluidSettings {
            frame_rate: FluidFrameRate::Native,
            ..Default::default()
        });
        assert_eq!(FluidFrameRate::Native.frame_interval_us(), 0);
        assert!(bg.step(0.004, 4_000, true));
        assert!(bg.step(0.004, 8_000, true));
    }

    #[test]
    fn engine_switching_and_isolation_gradients_are_smooth_headless() {
        let mut bg = FluidBackground::default();
        let mut palette = DynamicPalette::default_dark();
        palette.seed_argb = 0x55AA_11CC;
        palette.fluid_stops = [
            RgbaColor::rgb(0.95, 0.25, 0.10),
            RgbaColor::rgb(0.10, 0.35, 0.95),
            RgbaColor::rgb(0.15, 0.85, 0.45),
            RgbaColor::rgb(0.85, 0.20, 0.75),
        ];
        bg.set_palette(&palette);
        bg.set_settings(FluidSettings {
            engine: FluidEngine::Isolation,
            frame_rate: FluidFrameRate::Fps60,
            render_scale: am_core::FluidRenderScale::Full,
            freeze_on_pause: true,
        });
        let iso = bg.advance_and_render_rgba(1.25).to_vec();
        assert_eq!(iso.len(), FLUID_TEXTURE_SIZE * FLUID_TEXTURE_SIZE * 4);
        let mut max_delta = 0i32;
        for y in 0..FLUID_TEXTURE_SIZE {
            for x in 0..FLUID_TEXTURE_SIZE {
                let i0 = (y * FLUID_TEXTURE_SIZE + x) * 4;
                if x + 1 < FLUID_TEXTURE_SIZE {
                    let i1 = i0 + 4;
                    for c in 0..3 {
                        max_delta =
                            max_delta.max((i32::from(iso[i1 + c]) - i32::from(iso[i0 + c])).abs());
                    }
                }
                if y + 1 < FLUID_TEXTURE_SIZE {
                    let i1 = i0 + FLUID_TEXTURE_SIZE * 4;
                    for c in 0..3 {
                        max_delta =
                            max_delta.max((i32::from(iso[i1 + c]) - i32::from(iso[i0 + c])).abs());
                    }
                }
            }
        }
        assert!(
            max_delta <= 16,
            "Isolation gradient jump too sharp: Δ={max_delta}"
        );

        // 在无 GL/显示环境下安全切换 Mesh 与 Isolation，无 panic
        let mut cover = [0u8; 32 * 32 * 4];
        for (i, px) in cover.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [
                (i * 7) as u8,
                (i * 3) as u8,
                255u8.wrapping_sub(i as u8),
                255,
            ];
        }
        bg.set_mesh(Some(Mesh::from_cover(&cover, 42)), true);
        bg.set_settings(FluidSettings {
            engine: FluidEngine::Mesh,
            frame_rate: FluidFrameRate::Fps30,
            render_scale: am_core::FluidRenderScale::Full,
            freeze_on_pause: false,
        });
        let mesh_frame = bg.advance_and_render_rgba(2.5).to_vec();
        assert_eq!(mesh_frame.len(), mesh::WIDTH * mesh::HEIGHT * 4);
        assert!(mesh_frame.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
    }

    #[test]
    fn renders_opaque_oklab_fluid_and_converges_in_1000ms() {
        let mut bg = FluidBackground::default();
        assert!(!bg.light_wave);
        assert!(bg.dithering);

        let mut p1 = DynamicPalette::default_dark();
        p1.seed_argb = 0x1122_3344;
        p1.fluid_stops = [
            RgbaColor::rgb(0.8, 0.1, 0.2),
            RgbaColor::rgb(0.1, 0.4, 0.9),
            RgbaColor::rgb(0.2, 0.7, 0.4),
            RgbaColor::rgb(0.5, 0.2, 0.7),
        ];
        bg.set_palette(&p1);
        assert!(bg.is_palette_settled());

        let frame_a = bg.advance_and_render_rgba(0.0).to_vec();
        assert_eq!(frame_a.len(), FLUID_TEXTURE_SIZE * FLUID_TEXTURE_SIZE * 4);
        assert!(frame_a.as_chunks::<4>().0.iter().all(|px| px[3] == 255));

        let frame_b = bg.advance_and_render_rgba(4.5).to_vec();
        assert_ne!(frame_a, frame_b);

        let mut p2 = DynamicPalette::default_dark();
        p2.seed_argb = 0xAABB_CCDD;
        p2.fluid_stops = [RgbaColor::rgb(0.05, 0.06, 0.09); 4];
        bg.set_palette(&p2);
        assert!(!bg.is_palette_settled());

        // 32 steps @ 33ms (> 1000ms) -> settled
        for i in 1..=34 {
            bg.step(0.033, i * 33_333, true);
        }
        assert!(bg.is_palette_settled());
    }

    #[test]
    fn isolation_speed_matches_upstream_and_clamps_frame_delta() {
        let mut bg = FluidBackground::default();
        bg.set_settings(FluidSettings {
            engine: FluidEngine::Isolation,
            frame_rate: FluidFrameRate::Native,
            render_scale: am_core::FluidRenderScale::Full,
            freeze_on_pause: true,
        });
        bg.step(1.0 / 60.0, 16_667, true);
        // Upstream AMLL IsolationRenderer: flowSpeed = 1.0 -> u_time += dt (16.667ms per 60Hz frame).
        assert!((bg.isolation_time_ms() - (1000.0 / 60.0)).abs() < 0.05);
        // Upstream AMLL clamps large tab-switch deltas to 250ms.
        let before = bg.isolation_time_ms();
        bg.step(5.0, 5_016_667, true);
        assert!((bg.isolation_time_ms() - (before + 250.0)).abs() < 0.5);
        // Verify ratio: Mesh runs at 4x (SPlayer flowSpeed=4), Isolation at 1x (AMLL default=1).
        assert!((bg.mesh_time_ms() / bg.isolation_time_ms() - 4.0).abs() < 1e-6);
    }

    #[test]
    fn isolation_bright_white_cover_stays_readable_for_screen_blend() {
        // Dark stops remain untouched below the highlight knee (0.42).
        let dark = srgb_to_oklab(RgbaColor::rgb(0.08, 0.10, 0.14));
        assert!(dark[0] < ISOLATION_TONE_KNEE_L);
        assert_eq!(tone_map_isolation_oklab(dark), dark);

        // Pure white album cover must be smoothly rolled off below 0.56 OkLab L
        // so white Screen-blended lyrics maintain strong contrast without any scrim.
        let white_mapped = tone_map_isolation_oklab(srgb_to_oklab(RgbaColor::rgb(1.0, 1.0, 1.0)));
        assert!(white_mapped[0] <= ISOLATION_TONE_MAX_L);
        assert!(white_mapped[0] >= 0.50);

        // Full rendered Isolation frame for a pure white cover stays strictly readable.
        let mut bg = FluidBackground::default();
        bg.set_settings(FluidSettings {
            engine: FluidEngine::Isolation,
            frame_rate: FluidFrameRate::Fps60,
            render_scale: am_core::FluidRenderScale::Full,
            freeze_on_pause: true,
        });
        let mut white_palette = DynamicPalette::default_dark();
        white_palette.seed_argb = 0xFFFF_FFFF;
        white_palette.fluid_stops = [RgbaColor::rgb(1.0, 1.0, 1.0); 4];
        bg.set_palette(&white_palette);
        let frame = bg.advance_and_render_rgba(0.5);
        let max_ch = frame
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|px| px[..3].iter().copied())
            .max()
            .unwrap_or(255);
        let mean_luma: f64 = frame
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| {
                0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2])
            })
            .sum::<f64>()
            / ((FLUID_TEXTURE_SIZE * FLUID_TEXTURE_SIZE) as f64 * 255.0);
        assert!(max_ch <= 135, "white cover too bright: max_ch={max_ch}");
        assert!(
            mean_luma <= 0.50,
            "white cover mean luma too high for Screen lyrics: {mean_luma:.3}"
        );
        // Screen(0.92, mean_luma) vs mean_luma keeps clear separation (>= 0.45 sRGB delta).
        let screen_fg = 0.92 + mean_luma - 0.92 * mean_luma;
        assert!(
            screen_fg - mean_luma >= 0.45,
            "Screen lyric contrast delta too low: {:.3}",
            screen_fg - mean_luma
        );

        // Two distinct bright pastel stops remain strictly distinct and monotonic.
        let p_a = tone_map_isolation_oklab(srgb_to_oklab(RgbaColor::rgb(0.98, 0.85, 0.80)));
        let p_b = tone_map_isolation_oklab(srgb_to_oklab(RgbaColor::rgb(0.75, 0.90, 0.98)));
        assert_ne!(p_a, p_b);
        assert!(p_a[0] <= ISOLATION_TONE_MAX_L && p_b[0] <= ISOLATION_TONE_MAX_L);
    }

    #[test]
    fn all_five_frame_rate_tiers_throttle_step_and_gl_step() {
        for (rate, expected_frames) in [
            (FluidFrameRate::Fps30, 30),
            (FluidFrameRate::Fps60, 60),
            (FluidFrameRate::Fps90, 90),
            (FluidFrameRate::Fps120, 120),
            (FluidFrameRate::Native, 240),
        ] {
            let mut bg = FluidBackground::default();
            bg.set_settings(FluidSettings {
                engine: FluidEngine::Mesh,
                frame_rate: rate,
                render_scale: am_core::FluidRenderScale::Full,
                freeze_on_pause: true,
            });
            bg.set_mesh(Some(Mesh::from_cover(&[180; 4096], 7)), true);
            let frames = (0..240)
                .filter(|i| bg.step_no_cpu_mesh(1.0 / 240.0, i * 1_000_000 / 240, true))
                .count();
            assert!(
                (frames as i32 - expected_frames).abs() <= 1,
                "rate {rate:?}: expected ~{expected_frames} frames at 240Hz, got {frames}"
            );
        }
    }
}
