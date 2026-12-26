//! AMLL 4d8e027 MeshGradientRenderer 的高精度无折叠 CPU 路径。
//!
//! 封面切换时对控制网格执行 Jacobian 保持的平滑松弛（消除 Hermite 曲面自折叠与
//! 剧烈挤压接缝），在 256×160 网格上光栅化连续 UV 表；帧循环用 f32 四遍盒式模糊
//! 后的 32×32 封面纹理配合镜像对称的三次 B 样条（C² 连续、零过冲）采样并写入 RGBA8。

use std::sync::atomic::{AtomicU64, Ordering};

use crate::fluid::{SplitMix64, interleaved_gradient_noise};

pub(crate) const WIDTH: usize = 256;
pub(crate) const HEIGHT: usize = 160;
pub(crate) const SIDE: usize = 32;
pub(crate) const TEXELS: usize = SIDE * SIDE;
/// 上游 AMLL `BHPMesh.resetSubdivition(50)` 的每片曲面细分密度。
pub(crate) const SUBDIVISIONS: usize = 50;
// SPlayer-Next ff20e83 关闭节拍时的 u_volume。
pub(crate) const VOLUME: f64 = 0.1;
const UV_SCALE: f32 = (1.0 - VOLUME * 2.0) as f32;
const LEVEL: f32 = (1.0 - VOLUME * 0.5) as f32;
/// 最小有向面积 / 名义面积比，确保所有 Hermite 曲面片严格保向、无折叠、无剧烈挤压接缝。
const MIN_JACOBIAN_RATIO: f32 = 0.30;

static NEXT_MESH_REVISION: AtomicU64 = AtomicU64::new(1);

/// GPU `BHPMesh` 顶点与索引数据（交错 `[px, py, r, g, b, u, v]`，严格匹配 AMLL 原始未松弛曲面）。
#[derive(Debug)]
pub(crate) struct GpuMeshGeometry {
    pub vertices: Vec<f32>,
    pub indices: Vec<u16>,
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    u: f32,
    v: f32,
    vignette: f32,
    dither: f32,
}

#[derive(Debug)]
pub struct Mesh {
    revision: u64,
    seed: u64,
    cover: Box<[[f32; 4]]>,
    prepared_rgba8: Box<[u8; TEXELS * 4]>,
    samples: Box<[Sample]>,
}

impl Mesh {
    /// Build the sampling map off the GTK thread from a 32×32 RGBA8 cover.
    pub fn from_cover(rgba: &[u8; SIDE * SIDE * 4], seed: u64) -> Self {
        let cover = prepare_cover(rgba);
        let mut prepared_rgba8 = Box::new([0u8; TEXELS * 4]);
        for (src, dst) in cover.iter().zip(prepared_rgba8.as_chunks_mut::<4>().0) {
            for k in 0..4 {
                dst[k] = (src[k].clamp(0.0, 255.0) + 0.5) as u8;
            }
        }
        let (side, points) = control_grid(seed);
        let samples = rasterize(side, &points)
            .into_iter()
            .enumerate()
            .map(|(i, [u, v])| {
                let x = (i % WIDTH) as f32 + 0.5;
                let y = HEIGHT as f32 - (i / WIDTH) as f32 - 0.5;
                let distance = (u - 0.5).hypot(v - 0.5);
                Sample {
                    u: (u - 0.2) * UV_SCALE,
                    v: (v - 0.2) * UV_SCALE,
                    vignette: 0.6 + 0.4 * smooth(((0.8 - distance) / 0.5).clamp(0.0, 1.0)),
                    dither: interleaved_gradient_noise(x, y) - 0.5,
                }
            })
            .collect();
        Self {
            revision: NEXT_MESH_REVISION.fetch_add(1, Ordering::Relaxed),
            seed,
            cover,
            prepared_rgba8,
            samples,
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn seed(&self) -> u64 {
        self.seed
    }

    pub(crate) fn prepared_rgba8(&self) -> &[u8; TEXELS * 4] {
        &self.prepared_rgba8
    }

    pub(crate) fn render(&self, frame_time_ms: f64, width: usize, height: usize, out: &mut [u8]) {
        debug_assert_eq!(out.len(), width * height * 4);
        let u_time = frame_time_ms / 10_000.0;
        let (sin, cos) = ((u_time + VOLUME) * 2.0).sin_cos();
        let (sin, cos) = (sin as f32, cos as f32);
        // Reuse the precomputed full-size UV map, sampling pixel centres
        // across the whole image even when the fallback texture is smaller.
        let shade = |sample: &Sample, pixel: &mut [u8; 4]| {
            let su = 0.5 + cos * sample.u - sin * sample.v;
            let sv = 0.5 + sin * sample.u + cos * sample.v;
            let sampled = sample_bspline(&self.cover, su, sv);
            for k in 0..4 {
                let color = sampled[k] * LEVEL;
                let value = if k == 3 {
                    color
                } else {
                    (color + sample.dither) * sample.vignette
                };
                pixel[k] = (value + 0.5) as u8;
            }
        };
        for (y, row) in out.chunks_exact_mut(width * 4).enumerate() {
            let src_y = (2 * y + 1) * HEIGHT / (2 * height);
            let samples = &self.samples[src_y * WIDTH..][..WIDTH];
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let src_x = (2 * x + 1) * WIDTH / (2 * width);
                shade(&samples[src_x], pixel);
            }
        }
    }
}

/// 镜像平铺整数索引（等价 `GL_MIRRORED_REPEAT`：`0..31, 31..0, 0..31, ...`）。
/// 直接对展开后的采样坐标做三次 B 样条并镜像索引，可在镜像边界处保持 C² 连续。
#[inline]
fn mirror_texel(idx: i32) -> usize {
    const PERIOD: i32 = (SIDE * 2) as i32;
    let m = idx.rem_euclid(PERIOD) as usize;
    if m < SIDE { m } else { SIDE * 2 - 1 - m }
}

/// 均匀三次 B 样条基函数权重（权重非负且和恒为 1，C² 连续且零振铃过冲）。
#[inline]
fn bspline_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    let inv = 1.0 - t;
    [
        (inv * inv * inv) / 6.0,
        (3.0 * t3 - 6.0 * t2 + 4.0) / 6.0,
        (-3.0 * t3 + 3.0 * t2 + 3.0 * t + 1.0) / 6.0,
        t3 / 6.0,
    ]
}

#[inline]
fn sample_bspline(tex: &[[f32; 4]], u: f32, v: f32) -> [f32; 4] {
    let x = u * SIDE as f32 - 0.5;
    let y = v * SIDE as f32 - 0.5;
    let fx = x.floor();
    let fy = y.floor();
    let ix = fx as i32;
    let iy = fy as i32;
    let wx = bspline_weights(x - fx);
    let wy = bspline_weights(y - fy);
    let cols = [
        mirror_texel(ix - 1),
        mirror_texel(ix),
        mirror_texel(ix + 1),
        mirror_texel(ix + 2),
    ];
    let mut out = [0.0f32; 4];
    for (dy, &w_y) in wy.iter().enumerate() {
        let row = mirror_texel(iy - 1 + dy as i32) * SIDE;
        let mut r = 0.0f32;
        let mut g = 0.0f32;
        let mut b = 0.0f32;
        let mut a = 0.0f32;
        for (dx, &w_x) in wx.iter().enumerate() {
            let p = tex[row + cols[dx]];
            r += p[0] * w_x;
            g += p[1] * w_x;
            b += p[2] * w_x;
            a += p[3] * w_x;
        }
        out[0] += r * w_y;
        out[1] += g * w_y;
        out[2] += b * w_y;
        out[3] += a * w_y;
    }
    out
}

fn prepare_cover(rgba: &[u8]) -> Box<[[f32; 4]]> {
    assert_eq!(rgba.len(), TEXELS * 4);
    let mut pixels = [[0.0f32; 4]; TEXELS];
    for (&[r, g, b, a], pixel) in rgba.as_chunks::<4>().0.iter().zip(&mut pixels) {
        // 与 ImageData 相同的配色变换，但在 f32 域保持连续精度，避免预模糊 8-bit 截断色阶。
        let [r, g, b] = [r, g, b].map(|c| (f64::from(c) - 128.0) * 0.4 + 128.0);
        let gray = 0.30 * r + 0.59 * g + 0.11 * b;
        let [r, g, b] = [r, g, b].map(|c| {
            let vivid = c * 3.0 - gray * 2.0;
            (((vivid - 128.0) * 1.7 + 128.0) * 0.75).clamp(0.0, 255.0) as f32
        });
        *pixel = [r, g, b, f32::from(a)];
    }

    // 半径 2 的四遍可分离盒式卷积（f32 无中间舍入，复制边缘）。
    let mut rows = [[0.0f32; 4]; TEXELS];
    for _ in 0..4 {
        for (i, sum) in rows.iter_mut().enumerate() {
            *sum = box_avg_f32(&pixels, i, 1);
        }
        for (i, pixel) in pixels.iter_mut().enumerate() {
            *pixel = box_avg_f32(&rows, i, SIDE);
        }
    }
    pixels.into_iter().collect()
}

fn box_avg_f32(src: &[[f32; 4]], i: usize, stride: usize) -> [f32; 4] {
    let pos = i / stride % SIDE;
    let mut sum = [0.0f32; 4];
    for delta in -2..=2 {
        let offset = pos.saturating_add_signed(delta).min(SIDE - 1);
        let pixel = src[i - pos * stride + offset * stride];
        for (total, c) in sum.iter_mut().zip(pixel) {
            *total += c;
        }
    }
    sum.map(|v| v * 0.2)
}

// x, y，水平与垂直切线的旋转角（度），水平与垂直切线的长度倍率。
type Knot = [f32; 6];
type Preset = (usize, &'static [(usize, Knot)]);

fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn regular_grid(side: usize) -> Vec<Knot> {
    let step = 2.0 / (side - 1) as f32;
    (0..side * side)
        .map(|i| {
            let x = (i % side) as f32 * step - 1.0;
            let y = (i / side) as f32 * step - 1.0;
            [x, y, 0.0, 0.0, 1.0, 1.0]
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn is_random_6x6_seed(seed: u64) -> bool {
    raw_control_grid(seed).0 == 6
}

fn control_grid(seed: u64) -> (usize, Vec<Knot>) {
    let (side, mut grid) = raw_control_grid(seed);
    relax_grid_for_smoothness(side, &mut grid);
    (side, grid)
}

fn raw_control_grid(seed: u64) -> (usize, Vec<Knot>) {
    let mut rng = SplitMix64(seed);
    if rng.next_f32() < 0.8 {
        let (side, changes) = PRESETS[(rng.next_f32() * PRESETS.len() as f32) as usize];
        let mut grid = regular_grid(side);
        for &(i, point) in changes {
            grid[i] = point;
        }
        return (side, grid);
    }

    // 6×6 随机方案。保持边界不变，用平滑值噪声的单位梯度偏移内部点。
    let mut grid = regular_grid(6);
    let jitter = 0.4 * (0.4 + 0.2 * rng.next_f32());
    let offset = 0.8 * (0.3 + 0.3 * rng.next_f32());
    let iterations = if rng.next_f32() < 0.5 { 3 } else { 4 };
    let mut blend = 0.2 + 0.1 * rng.next_f32();
    let decay = 0.05 + 0.05 * rng.next_f32();
    let mut signed = || 2.0 * rng.next_f32() - 1.0;
    for y in 1..5 {
        for x in 1..5 {
            let [px, py, ..] = grid[y * 6 + x];
            let u = (px + 1.0) * 0.5;
            let v = (py + 1.0) * 0.5;
            let weight = smooth(u.min(1.0 - u).min(v).min(1.0 - v));
            let (nx, ny) = noise_direction(u, v);
            grid[y * 6 + x] = [
                px + jitter * signed() + offset * weight * nx,
                py + jitter * signed() + offset * weight * ny,
                60.0 * signed(),
                60.0 * signed(),
                1.0 + 0.2 * signed(),
                1.0 + 0.2 * signed(),
            ];
        }
    }

    // 对全部六个参数施加 [1 2 1]² / 16 平滑，逐轮降低权重。
    for _ in 0..iterations {
        let old = grid.clone();
        for y in 1..5 {
            for x in 1..5 {
                let i = y * 6 + x;
                for (k, value) in grid[i].iter_mut().enumerate() {
                    let row = |j: usize| old[j - 1][k] + 2.0 * old[j][k] + old[j + 1][k];
                    let mean = (row(i - 6) + 2.0 * row(i) + row(i + 6)) / 16.0;
                    *value += (mean - *value) * blend;
                }
            }
        }
        blend = (blend - decay).max(0.0);
    }
    (6, grid)
}

fn noise_direction(u: f32, v: f32) -> (f32, f32) {
    // 所有内部点都在同一单位格内，直接求双线性平滑噪声的解析梯度。
    let noise = |angle: f64| (angle.sin() * 43_758.545_3).rem_euclid(1.0) as f32;
    let x = noise(12.9898);
    let y = noise(78.233);
    let xy = noise(12.9898 + 78.233) - x - y;
    let dx = u * (1.0 - u) * (x + smooth(v) * xy);
    let dy = v * (1.0 - v) * (y + smooth(u) * xy);
    let length = dx.hypot(dy).max(f32::EPSILON);
    (dx / length, dy / length)
}

// AMLL 4d8e027 mesh-renderer/cp-presets.ts 的六组控制点。
// 仅存偏离规则网格的项，索引自左下按行递增，坐标与切线保留 f32 精度。
#[expect(clippy::approx_constant, reason = "measured preset rotation in degrees")]
#[rustfmt::skip]
const PRESETS: [Preset; 6] = [
    (5, &[
        (7, [-0.0052029684, -0.6131421, 0.0, 0.0, 1.0, 1.0]),
        (8, [0.5884227, -0.39908051, 0.0, 0.0, 1.0, 1.0]),
        (11, [-0.42100247, -0.11895058, 0.0, 0.0, 1.0, 1.0]),
        (12, [-0.101961342, -0.023812118, 0.0, -47.0, 0.629, 0.849]),
        (13, [0.40275126, -0.063453145, 0.0, 0.0, 1.0, 1.0]),
        (16, [0.068019585, 0.5205913, -31.0, -45.0, 1.0, 1.0]),
        (17, [0.2144647, 0.2933161, 6.0, -56.0, 0.566, 1.321]),
        (21, [-0.31378373, 1.0, 0.0, 0.0, 1.0, 1.0]),
        (22, [0.26153633, 1.0, 0.0, 0.0, 1.0, 1.0]),
    ]),
    (4, &[
        (4, [-1.0, -0.044954, 0.0, 0.0, 1.0, 1.0]),
        (5, [-0.240_561_17, -0.22466, 0.0, 0.0, 1.0, 1.0]),
        (6, [0.33475889, -0.005312972, 0.0, 0.0, 1.0, 1.0]),
        (7, [0.998992, -0.3382976, 8.0, 0.0, 0.566, 1.792]),
        (9, [-0.34254973, -0.000027501608, 0.0, 0.0, 1.0, 1.0]),
        (10, [0.33214379, 0.19817764, 0.0, 0.0, 1.0, 1.0]),
        (11, [1.0, 0.07661182, 0.0, 0.0, 1.0, 1.0]),
    ]),
    (4, &[
        (0, [-1.0, -1.0, 0.0, 0.0, 1.0, 2.075]),
        (4, [-1.0, -0.45457795, 0.0, 0.0, 1.0, 1.0]),
        (6, [0.088940314, -0.6025711, -32.0, 45.0, 1.0, 1.0]),
        (8, [-1.0, -0.07402409, 1.0, 0.0, 1.0, 0.094]),
        (9, [-0.27194227, 0.097753699, 25.0, -18.0, 1.321, 0.0]),
        (10, [0.19877414, 0.43073833, 48.0, -40.0, 0.755, 0.975]),
        (11, [1.0, 0.33333333, -37.0, 0.0, 1.0, 1.0]),
        (14, [0.5125851, 1.0, -20.0, -18.0, 0.0, 1.604]),
    ]),
    (5, &[
        (1, [-0.4501953, -1.0, 0.0, 55.0, 1.0, 2.075]),
        (2, [0.1953125, -1.0, 0.0, 0.0, 1.0, 1.0]),
        (3, [0.4580078, -1.0, 0.0, -25.0, 1.0, 1.0]),
        (5, [-1.0, -0.25144754, -16.0, 0.0, 2.327, 0.943]),
        (6, [-0.55859375, -0.6609326, 47.0, 0.0, 2.358, 0.377]),
        (7, [0.23242188, -0.524_437_55, -66.0, -25.0, 1.855, 1.164]),
        (8, [0.6855469, -0.37537065, 0.0, 0.0, 1.0, 1.0]),
        (9, [1.0, -0.6699125, 0.0, 0.0, 1.0, 1.0]),
        (10, [-1.0, 0.035910397, 0.0, 0.0, 1.0, 1.0]),
        (11, [-0.4921875, 0.0053786163, 90.0, 23.0, 1.0, 1.981]),
        (12, [0.021484375, -0.13650436, 0.0, 42.0, 1.0, 1.0]),
        (13, [0.4765625, 0.05925823, -30.0, 0.0, 1.95, 0.44]),
        (14, [1.0, 0.25142885, 0.0, 0.0, 1.0, 1.0]),
        (15, [-1.0, 0.69683365, -68.0, 0.0, 1.0, 0.786]),
        (16, [-0.6904297, 0.58907442, -68.0, 0.0, 1.0, 1.0]),
        (17, [0.18457031, 0.38792387, 61.0, 0.0, 1.0, 1.0]),
        (18, [0.60546875, 0.46335532, -47.0, -59.0, 0.849, 1.73]),
        (19, [1.0, 0.6214022, -33.0, 0.0, 0.377, 1.604]),
        (21, [-0.5, 1.0, 0.0, -73.0, 1.0, 1.0]),
        (22, [-0.32714844, 1.0, 0.0, -24.0, 0.314, 2.704]),
    ]),
    (5, &[
        (1, [-0.6393, -1.0, 0.0, 0.0, 1.0, 2.3884]),
        (5, [-1.0, -0.2301, 0.0, 0.0, 1.0, 1.0]),
        (6, [-0.6934, -0.331, 0.0, -0.7188, 1.0, 1.063]),
        (7, [-0.0082, -0.6814, -0.2583, 0.0, 1.0964, 1.0]),
        (8, [0.5836, -0.531, 0.7029, 0.0, 1.5466, 1.0]),
        (9, [1.0, -0.6407, 0.0, 0.0, 1.0, 1.0]),
        (10, [-1.0, 0.2973, 0.0, 0.0, 1.8352, 1.0]),
        (11, [-0.4082, 0.0602, 0.0, 0.0, 1.0, 1.0]),
        (12, [-0.1803, -0.3646, -0.2998, 0.0, 1.1513, 1.0]),
        (13, [0.477, -0.1027, 0.8903, -0.1882, 1.0807, 0.8551]),
        (14, [1.0, -0.2973, 0.0, 0.0, 1.0, 1.0]),
        (15, [-1.0, 0.7628, 0.0, 0.0, 2.3868, 1.0]),
        (16, [-0.2525, 0.4814, -0.8406, -1.6199, 1.4093, 1.2215]),
        (17, [0.3607, 0.2814, -1.0713, -0.0529, 1.0025, 0.7611]),
        (18, [0.4885, 0.623, 0.0, 0.8184, 1.0, 1.2876]),
        (21, [-0.4033, 1.0, 0.0, 0.0, 1.0, 1.0]),
        (22, [0.2672, 1.0, 0.0, 0.0, 1.0, 1.0]),
        (23, [0.5967, 1.0, 0.0, 0.0, 1.0, 1.0]),
    ]),
    (5, &[
        (1, [-0.2197, -1.0, 0.0, 0.0, 1.0, 1.0]),
        (2, [0.0197, -1.0, 0.0, 0.0, 1.0, 1.0]),
        (3, [0.8033, -1.0, 0.0, 0.0, 1.0, 1.0]),
        (5, [-1.0, -0.5451, 0.0, 0.0, 1.0, 1.0]),
        (6, [-0.4885, -0.4035, -1.0246, -0.2268, 1.1936, 0.8005]),
        (7, [-0.1213, -0.2867, 0.0, -0.6981, 1.0, 0.809]),
        (8, [0.3246, -0.5628, 0.0, -1.2188, 1.0, 1.044]),
        (9, [1.0, -0.3292, 0.0, 0.0, 1.0, 1.0]),
        (10, [-1.0, 0.1416, 0.0, 0.0, 1.0, 1.0]),
        (11, [-0.341, -0.0142, 0.0, -0.4004, 1.0, 1.1293]),
        (12, [-0.0393, -0.023, 0.2915, -0.373, 1.044, 0.9879]),
        (13, [0.3148, -0.0673, -0.7853, -0.8962, 1.4709, 1.0247]),
        (14, [1.0, 0.1912, 0.0, 0.0, 1.0, 1.0]),
        (16, [-0.2689, 0.2743, 0.3404, -0.5248, 1.0184, 0.4391]),
        (17, [0.0721, 0.269, 0.5302, 0.1244, 0.6723, 0.3225]),
        (18, [0.4148, 0.3894, -0.6977, -0.6783, 0.8094, 0.9247]),
        (19, [1.0, 0.446, 0.0, 0.0, 1.0, 1.0]),
        (21, [-0.7311, 1.0, 0.0, 0.0, 1.0, 1.0]),
        (22, [0.323, 1.0, 0.0, 0.0, 1.0, 1.0]),
        (23, [0.6393, 1.0, 0.0, 0.0, 1.0, 1.0]),
    ]),
];

#[derive(Clone, Copy, Default)]
struct Vertex {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
}

fn hermite(t: f32) -> [f32; 4] {
    [
        1.0 - smooth(t),
        smooth(t),
        t * (1.0 - t).powi(2),
        t * t * (t - 1.0),
    ]
}

// 张量积三次 Hermite 曲面，四角分别提供位置和两条切线，混合偏导为零。
fn patch(corners: [Knot; 4], u: [f32; 4], v: [f32; 4]) -> [f32; 2] {
    let mut pos = [0.0; 2];
    for (i, p) in corners.iter().enumerate() {
        let x = i % 2;
        let y = i / 2;
        for k in 0..2 {
            pos[k] += p[k] * u[x] * v[y] + p[k + 2] * u[x + 2] * v[y] + p[k + 4] * u[x] * v[y + 2];
        }
    }
    pos
}

fn patch_points(side: usize, grid: &[Knot]) -> Vec<[f32; 6]> {
    let scale = 2.0 / (side - 1) as f32;
    grid.iter()
        .map(|&[x, y, ur, vr, us, vs]| {
            let (su, cu) = ur.to_radians().sin_cos();
            let (sv, cv) = vr.to_radians().sin_cos();
            [
                x,
                y,
                cu * us * scale,
                su * us * scale,
                -sv * vs * scale,
                cv * vs * scale,
            ]
        })
        .collect()
}

/// 评估控制网格所有三次 Hermite 曲面片的最小 Jacobian 面积比。
/// 大于 0 表示曲面严格保向（无自折叠），越大表示 UV 分布越均匀、越不易产生接缝。
fn min_jacobian_ratio(side: usize, grid: &[Knot]) -> f32 {
    const SAMPLES: usize = 12;
    let span = side - 1;
    let points = patch_points(side, grid);
    let step = 2.0 / (span * (SAMPLES - 1)) as f32;
    let nom_det = step * step;
    let hs: [_; SAMPLES] = std::array::from_fn(|i| hermite(i as f32 / (SAMPLES - 1) as f32));
    let mut min_ratio = f32::INFINITY;
    let mut verts = [[[0.0f32; 2]; SAMPLES]; SAMPLES];
    for gx in 0..span {
        for gy in 0..span {
            let i = gy * side + gx;
            let corners = [
                points[i],
                points[i + 1],
                points[i + side],
                points[i + side + 1],
            ];
            for (ci, &bu) in hs.iter().enumerate() {
                for (ri, &bv) in hs.iter().enumerate() {
                    verts[ci][ri] = patch(corners, bu, bv);
                }
            }
            for ci in 0..SAMPLES - 1 {
                for ri in 0..SAMPLES - 1 {
                    let p00 = verts[ci][ri];
                    let p10 = verts[ci + 1][ri];
                    let p01 = verts[ci][ri + 1];
                    let p11 = verts[ci + 1][ri + 1];
                    let d0 = (p10[0] - p00[0]) * (p01[1] - p00[1])
                        - (p10[1] - p00[1]) * (p01[0] - p00[0]);
                    let d1 = (p11[0] - p10[0]) * (p01[1] - p10[1])
                        - (p11[1] - p10[1]) * (p01[0] - p10[0]);
                    min_ratio = min_ratio.min(d0 / nom_det).min(d1 / nom_det);
                }
            }
        }
    }
    min_ratio
}

/// 若控制网格存在自折叠或局部过度挤压，向规则网格做最小幅度的线性松弛，
/// 在保留 AMLL 有机曲线造型的前提下保证全局微分同胚（零折叠、零锯齿接缝）。
fn relax_grid_for_smoothness(side: usize, grid: &mut [Knot]) {
    if min_jacobian_ratio(side, grid) >= MIN_JACOBIAN_RATIO {
        return;
    }
    let original = grid.to_vec();
    let regular = regular_grid(side);
    for step in 1..=20 {
        let t = (step as f32) * 0.05;
        for (dst, (orig, reg)) in grid.iter_mut().zip(original.iter().zip(&regular)) {
            for k in 0..6 {
                dst[k] = orig[k] + (reg[k] - orig[k]) * t;
            }
        }
        if min_jacobian_ratio(side, grid) >= MIN_JACOBIAN_RATIO {
            return;
        }
    }
    grid.copy_from_slice(&regular);
}

/// 构建 GPU 端 AMLL 原始 `BHPMesh` 顶点与索引缓冲（50×50 细分，无人工 Jacobian 松弛）。
///
/// 共享曲面片边界顶点以避免接缝裂纹与退化三角形：最大 6×6 控制网格产生
/// `(5 * 49 + 1)^2 = 246^2 = 60_516` 顶点，严格落在 `u16` 索引范围内。
pub(crate) fn build_gpu_mesh_geometry(seed: u64) -> GpuMeshGeometry {
    let (side, raw_grid) = raw_control_grid(seed);
    let patch_count = side - 1;
    let span = patch_count as f32;
    let sub_m1 = SUBDIVISIONS - 1;
    let vert_side = patch_count * sub_m1 + 1;
    let points = patch_points(side, &raw_grid);
    let basis: [(f32, [f32; 4]); SUBDIVISIONS] = std::array::from_fn(|i| {
        let t = i as f32 / sub_m1 as f32;
        (t, hermite(t))
    });

    let mut vertices = vec![0.0f32; vert_side * vert_side * 7];
    for py_idx in 0..patch_count {
        for px_idx in 0..patch_count {
            let i = py_idx * side + px_idx;
            let corners = [
                points[i],
                points[i + 1],
                points[i + side],
                points[i + side + 1],
            ];
            let u_start = if px_idx == 0 { 0 } else { 1 };
            let v_start = if py_idx == 0 { 0 } else { 1 };
            for (vi, &(v_norm, bv)) in basis.iter().enumerate().skip(v_start) {
                let vy = py_idx * sub_m1 + vi;
                let v_uv = 1.0 - (py_idx as f32 + v_norm) / span;
                for (ui, &(u_norm, bu)) in basis.iter().enumerate().skip(u_start) {
                    let vx = px_idx * sub_m1 + ui;
                    let [px, py] = patch(corners, bu, bv);
                    let u_uv = (px_idx as f32 + u_norm) / span;
                    let dst = (vy * vert_side + vx) * 7;
                    vertices[dst] = px;
                    vertices[dst + 1] = py;
                    vertices[dst + 2] = 1.0;
                    vertices[dst + 3] = 1.0;
                    vertices[dst + 4] = 1.0;
                    vertices[dst + 5] = u_uv;
                    vertices[dst + 6] = v_uv;
                }
            }
        }
    }

    let mut indices = Vec::with_capacity((vert_side - 1) * (vert_side - 1) * 6);
    for y in 0..vert_side - 1 {
        for x in 0..vert_side - 1 {
            let i00 = (y * vert_side + x) as u16;
            let i10 = i00 + 1;
            let i01 = i00 + vert_side as u16;
            let i11 = i01 + 1;
            indices.extend_from_slice(&[i00, i10, i01, i10, i11, i01]);
        }
    }

    GpuMeshGeometry { vertices, indices }
}

fn rasterize(side: usize, grid: &[Knot]) -> Vec<[f32; 2]> {
    const N: usize = 50;
    let span = (side - 1) as f32;
    let points = patch_points(side, grid);
    let steps: [_; N] = std::array::from_fn(|i| {
        let t = i as f32 / (N - 1) as f32;
        (t, hermite(t))
    });
    let mut uv = vec![[f32::NAN; 2]; WIDTH * HEIGHT];
    for x in 0..side - 1 {
        for y in 0..side - 1 {
            let i = y * side + x;
            let corners = [
                points[i],
                points[i + 1],
                points[i + side],
                points[i + side + 1],
            ];
            let mut prev = [Vertex::default(); N];
            for (col, &(u, bu)) in steps.iter().enumerate() {
                let mut last = Vertex::default();
                let mut diagonal = Vertex::default();
                for (row, &(v, bv)) in steps.iter().enumerate() {
                    let [px, py] = patch(corners, bu, bv);
                    // GL 的 y 轴朝上；横向视口按宽度等比裁掉上下两端。
                    let current = Vertex {
                        x: (px + 1.0) * WIDTH as f32 * 0.5,
                        y: (HEIGHT as f32 - py * WIDTH as f32) * 0.5,
                        u: (x as f32 + u) / span,
                        v: 1.0 - (y as f32 + v) / span,
                    };
                    if row > 0 && col > 0 {
                        triangle(&mut uv, diagonal, prev[row], last);
                        triangle(&mut uv, prev[row], current, last);
                    }
                    diagonal = prev[row];
                    prev[row] = current;
                    last = current;
                }
            }
        }
    }
    uv
}

fn triangle(uv: &mut [[f32; 2]], a: Vertex, b: Vertex, c: Vertex) {
    let left = (a.x.min(b.x).min(c.x) - 0.5).ceil().max(0.0) as usize;
    let right = ((a.x.max(b.x).max(c.x) + 0.5).max(0.0) as usize).min(WIDTH);
    let top = (a.y.min(b.y).min(c.y) - 0.5).ceil().max(0.0) as usize;
    let bottom = ((a.y.max(b.y).max(c.y) + 0.5).max(0.0) as usize).min(HEIGHT);
    if left >= right || top >= bottom {
        return;
    }
    let (bx, by) = (b.x - a.x, b.y - a.y);
    let (cx, cy) = (c.x - a.x, c.y - a.y);
    let det = bx * cy - by * cx;
    if det.abs() < f32::EPSILON {
        return;
    }
    for y in top..bottom {
        for x in left..right {
            let dx = x as f32 + 0.5 - a.x;
            let dy = y as f32 + 0.5 - a.y;
            let wb = (dx * cy - dy * cx) / det;
            let wc = (dy * bx - dx * by) / det;
            let wa = 1.0 - wb - wc;
            if wa.min(wb).min(wc) >= -1e-4 {
                uv[y * WIDTH + x] = [
                    wa * a.u + wb * b.u + wc * c.u,
                    wa * a.v + wb * b.v + wc * c.v,
                ];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset_grid(preset: Preset) -> (usize, Vec<Knot>) {
        let (side, changes) = preset;
        let mut grid = regular_grid(side);
        for &(i, point) in changes {
            grid[i] = point;
        }
        (side, grid)
    }

    #[test]
    fn cover_color_and_four_box_passes_keep_f32_precision() {
        let color = prepare_cover(&[80, 135, 165, 255].repeat(TEXELS));
        assert!(color.iter().all(|p| {
            (p[0] - 28.884).abs() < 0.01
                && (p[1] - 113.034).abs() < 0.01
                && (p[2] - 158.934).abs() < 0.01
                && p[3] == 255.0
        }));

        let mut split = [0u8; TEXELS * 4];
        for row in split.as_chunks_mut::<{ SIDE * 4 }>().0 {
            row[SIDE * 2..].fill(255);
        }
        let tex = prepare_cover(&split);
        for row in tex.as_chunks::<SIDE>().0 {
            assert!((row[0][0] - 31.0).abs() < 1.0);
            assert!(row[15][0] < row[16][0]);
            assert!((row[31][0] - 161.0).abs() < 1.0);
            // 验证相邻像素间过渡平滑，无 8-bit 截断跳变
            for pair in row.windows(2) {
                assert!(pair[1][0] >= pair[0][0]);
                assert!(pair[1][0] - pair[0][0] < 20.0);
            }
        }
    }

    #[test]
    fn bspline_mirror_sampling_is_symmetric_and_c2_smooth() {
        assert_eq!(mirror_texel(-2), 1);
        assert_eq!(mirror_texel(-1), 0);
        assert_eq!(mirror_texel(0), 0);
        assert_eq!(mirror_texel(31), 31);
        assert_eq!(mirror_texel(32), 31);
        assert_eq!(mirror_texel(33), 30);

        let weights = bspline_weights(0.37);
        assert!(weights.iter().all(|&w| w >= 0.0));
        assert!((weights.iter().sum::<f32>() - 1.0).abs() < 1e-6);

        let mut cover = [0u8; TEXELS * 4];
        for y in 0..SIDE {
            for x in 0..SIDE {
                let idx = (y * SIDE + x) * 4;
                cover[idx] = if x < SIDE / 2 { 255 } else { 20 };
                cover[idx + 1] = if y < SIDE / 2 { 110 } else { 60 };
                cover[idx + 2] = if x < SIDE / 2 { 20 } else { 220 };
                cover[idx + 3] = 255;
            }
        }
        let prepared = prepare_cover(&cover);
        // 跨越镜像轴 u=0 与 u=1 处应严格对称连续
        let a = sample_bspline(&prepared, -0.02, 0.4);
        let b = sample_bspline(&prepared, 0.02, 0.4);
        for k in 0..3 {
            assert!((a[k] - b[k]).abs() < 1e-3);
        }
        let c = sample_bspline(&prepared, 0.98, 0.4);
        let d = sample_bspline(&prepared, 1.02, 0.4);
        for k in 0..3 {
            assert!((c[k] - d[k]).abs() < 1e-3);
        }
    }

    #[test]
    fn regular_patches_preserve_orientation_and_center_crop() {
        let uv = rasterize(4, &regular_grid(4));
        for (i, [u, v]) in uv.into_iter().enumerate() {
            let x = (i % WIDTH) as f32 + 0.5;
            let y = (i / WIDTH) as f32 + 0.5;
            assert!((u * WIDTH as f32 - x).abs() < 0.001);
            assert!((v * WIDTH as f32 - y - 48.0).abs() < 0.001);
        }
    }

    #[test]
    fn relaxed_presets_and_random_meshes_have_no_folds_or_uv_seams() {
        let random_seeds: Vec<_> = (0..200)
            .filter(|&seed| raw_control_grid(seed).0 == 6)
            .take(16)
            .collect();
        assert!(!random_seeds.is_empty());

        let mut grids: Vec<_> = PRESETS
            .into_iter()
            .map(|preset| {
                let (side, mut grid) = preset_grid(preset);
                relax_grid_for_smoothness(side, &mut grid);
                (side, grid)
            })
            .collect();
        for seed in random_seeds {
            grids.push(control_grid(seed));
        }

        for (side, grid) in grids {
            assert!(
                min_jacobian_ratio(side, &grid) >= MIN_JACOBIAN_RATIO,
                "control grid must remain strictly orientation-preserving"
            );
            let uv = rasterize(side, &grid);
            assert!(uv.iter().flatten().all(|c| (0.0..=1.0).contains(c)));
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let [u0, v0] = uv[y * WIDTH + x];
                    if x + 1 < WIDTH {
                        let [u1, v1] = uv[y * WIDTH + x + 1];
                        let jump = (u1 - u0).hypot(v1 - v0);
                        assert!(jump < 0.025, "horizontal UV seam jump too large: {jump}");
                    }
                    if y + 1 < HEIGHT {
                        let [u1, v1] = uv[(y + 1) * WIDTH + x];
                        let jump = (u1 - u0).hypot(v1 - v0);
                        assert!(jump < 0.025, "vertical UV seam jump too large: {jump}");
                    }
                }
            }
        }
    }

    #[test]
    fn high_contrast_two_tone_cover_renders_without_jagged_color_edges() {
        let mut cover = [0u8; TEXELS * 4];
        for y in 0..SIDE {
            for x in 0..SIDE {
                let idx = (y * SIDE + x) * 4;
                if x < SIDE / 2 {
                    cover[idx..idx + 4].copy_from_slice(&[255, 110, 20, 255]);
                } else {
                    cover[idx..idx + 4].copy_from_slice(&[20, 60, 220, 255]);
                }
            }
        }
        // Preset 1 previously jumped >50 LSB in a single pixel along its fold seam.
        for seed in 0..20 {
            let mesh = Mesh::from_cover(&cover, seed);
            for phase_ms in [0.0, 4_000.0, 12_500.0] {
                let mut frame = vec![0u8; WIDTH * HEIGHT * 4];
                mesh.render(phase_ms, WIDTH, HEIGHT, &mut frame);
                let mut max_delta = 0i32;
                for y in 0..HEIGHT {
                    for x in 0..WIDTH {
                        let i0 = (y * WIDTH + x) * 4;
                        if x + 1 < WIDTH {
                            let i1 = i0 + 4;
                            for c in 0..3 {
                                max_delta = max_delta.max(
                                    (i32::from(frame[i1 + c]) - i32::from(frame[i0 + c])).abs(),
                                );
                            }
                        }
                        if y + 1 < HEIGHT {
                            let i1 = i0 + WIDTH * 4;
                            for c in 0..3 {
                                max_delta = max_delta.max(
                                    (i32::from(frame[i1 + c]) - i32::from(frame[i0 + c])).abs(),
                                );
                            }
                        }
                    }
                }
                assert!(
                    max_delta <= 10,
                    "seed {seed} phase {phase_ms} produced jagged color jump Δ={max_delta}"
                );
            }
        }
    }

    #[test]
    fn beat_disabled_applies_level_and_uv_zoom() {
        let mesh = Mesh::from_cover(&[255; TEXELS * 4], 0);
        let mut frame = vec![0; WIDTH * HEIGHT * 4];
        mesh.render(0.0, WIDTH, HEIGHT, &mut frame);
        assert_eq!(UV_SCALE, 0.8);
        assert!(frame.as_chunks::<4>().0.iter().all(|px| px[3] == 242));
        assert_eq!(
            frame.as_chunks::<4>().0.iter().map(|p| p[0]).max(),
            Some(153)
        );
    }

    #[test]
    fn rotation_is_periodic_and_has_no_frame_history() {
        let mut cover = [255u8; TEXELS * 4];
        cover[..TEXELS * 2].fill(0);
        let mesh = Mesh::from_cover(&cover, 0);
        let mut start = vec![0; WIDTH * HEIGHT * 4];
        mesh.render(0.0, WIDTH, HEIGHT, &mut start);
        let mut frame = start.clone();
        mesh.render(4_000.0, WIDTH, HEIGHT, &mut frame);
        assert_ne!(frame, start);
        mesh.render(std::f64::consts::PI * 10_000.0, WIDTH, HEIGHT, &mut frame);
        assert_eq!(frame, start);
    }
}
