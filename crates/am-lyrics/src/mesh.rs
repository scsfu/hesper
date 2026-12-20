//! AMLL 4d8e027 MeshGradientRenderer 的 CPU 路径。封面切换时把 Hermite 曲面
//! 光栅化成逐像素 UV 表，帧循环只旋转、双线性采样并写入 RGBA8。

use crate::fluid::{SplitMix64, interleaved_gradient_noise};

pub(crate) const WIDTH: usize = 128;
pub(crate) const HEIGHT: usize = 80;
const SIDE: usize = 32;
const TEXELS: usize = SIDE * SIDE;
const FLOW_SPEED: f64 = 4.0;

#[derive(Clone, Copy, Debug)]
struct Sample {
    u: f32,
    v: f32,
    vignette: f32,
    dither: f32,
}

#[derive(Debug)]
pub struct Mesh {
    cover: Box<[[f32; 4]]>,
    samples: Box<[Sample]>,
}

impl Mesh {
    /// Build the sampling map off the GTK thread from a 32×32 RGBA8 cover.
    pub fn from_cover(rgba: &[u8; SIDE * SIDE * 4], seed: u64) -> Self {
        let (side, points) = control_grid(seed);
        let samples = rasterize(side, &points)
            .into_iter()
            .enumerate()
            .map(|(i, [u, v])| {
                let x = (i % WIDTH) as f32 + 0.5;
                let y = HEIGHT as f32 - (i / WIDTH) as f32 - 0.5;
                let distance = (u - 0.5).hypot(v - 0.5);
                Sample {
                    u: u - 0.2,
                    v: v - 0.2,
                    vignette: 0.6 + 0.4 * smooth(((0.8 - distance) / 0.5).clamp(0.0, 1.0)),
                    dither: interleaved_gradient_noise(x, y) - 0.5,
                }
            })
            .collect();
        Self {
            cover: prepare_cover(rgba),
            samples,
        }
    }

    pub(crate) fn render(&self, phase_secs: f64, out: &mut [u8]) {
        debug_assert_eq!(out.len(), WIDTH * HEIGHT * 4);
        // 上游以毫秒为单位，角度 = 2 × (ms × flowSpeed / 10000)，无频谱输入。
        let (sin, cos) = (phase_secs * FLOW_SPEED * 0.2).sin_cos();
        let (sin, cos) = (sin as f32, cos as f32);
        for (sample, pixel) in self.samples.iter().zip(out.as_chunks_mut::<4>().0) {
            let (x0, x1, ax) = mirror(0.5 + cos * sample.u - sin * sample.v);
            let (y0, y1, ay) = mirror(0.5 + sin * sample.u + cos * sample.v);
            let a = self.cover[y0 * SIDE + x0];
            let b = self.cover[y0 * SIDE + x1];
            let c = self.cover[y1 * SIDE + x0];
            let d = self.cover[y1 * SIDE + x1];
            for k in 0..4 {
                let top = a[k] + ax * (b[k] - a[k]);
                let bottom = c[k] + ax * (d[k] - c[k]);
                let color = top + ay * (bottom - top);
                let value = if k == 3 {
                    color
                } else {
                    (color + sample.dither) * sample.vignette
                };
                pixel[k] = (value + 0.5) as u8;
            }
        }
    }
}

// MIRRORED_REPEAT + LINEAR，旋转后 |uv| ≤ 0.5 + √2 × 0.8 < 2。
// 纹素中心在 (i + 0.5) / 32，镜像轴两侧共享同一边缘纹素。
fn mirror(t: f32) -> (usize, usize, f32) {
    let coord = 1.0 - (1.0 - t.abs()).abs();
    let x = (coord * SIDE as f32 - 0.5).max(0.0);
    let i = x as usize;
    (i, (i + 1).min(SIDE - 1), x - i as f32)
}

fn prepare_cover(rgba: &[u8]) -> Box<[[f32; 4]]> {
    assert_eq!(rgba.len(), TEXELS * 4);
    let mut pixels = [[0u8; 4]; TEXELS];
    for (&[r, g, b, a], pixel) in rgba.as_chunks::<4>().0.iter().zip(&mut pixels) {
        // 与 ImageData 相同，颜色变换中途不截断，写回时才钳位并舍入。
        let [r, g, b] = [r, g, b].map(|c| (f64::from(c) - 128.0) * 0.4 + 128.0);
        let gray = 0.30 * r + 0.59 * g + 0.11 * b;
        let [r, g, b] = [r, g, b].map(|c| {
            let vivid = c * 3.0 - gray * 2.0;
            (((vivid - 128.0) * 1.7 + 128.0) * 0.75).round_ties_even() as u8
        });
        *pixel = [r, g, b, a];
    }

    // 半径 2 的可分离盒式卷积，复制边缘，每完成一次完整的 5×5 才舍入。
    let mut rows = [[0u16; 4]; TEXELS];
    for _ in 0..4 {
        for (i, sum) in rows.iter_mut().enumerate() {
            *sum = box_sum(&pixels, i, 1);
        }
        for (i, pixel) in pixels.iter_mut().enumerate() {
            *pixel = box_sum(&rows, i, SIDE).map(|v| ((v + 12) / 25) as u8);
        }
    }
    pixels.iter().map(|p| p.map(f32::from)).collect()
}

fn box_sum<T: Copy + Into<u16>>(src: &[[T; 4]], i: usize, stride: usize) -> [u16; 4] {
    let pos = i / stride % SIDE;
    let mut sum = [0; 4];
    for delta in -2..=2 {
        let offset = pos.saturating_add_signed(delta).min(SIDE - 1);
        let pixel = src[i - pos * stride + offset * stride];
        for (total, c) in sum.iter_mut().zip(pixel) {
            *total += c.into();
        }
    }
    sum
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

fn control_grid(seed: u64) -> (usize, Vec<Knot>) {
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

// 在规则控制网上压缩、倾斜或剪切部分区域；索引自左下按行递增。
// 与 AMLL 一样，四组 5×5、两组 4×4，这些是 Hesper 的独立近似预设。
const PRESETS: [Preset; 6] = [
    (
        5,
        &[
            (7, [-0.08, -0.65, 5.0, 0.0, 1.0, 0.9]),
            (11, [-0.4, -0.12, 0.0, 0.0, 1.0, 1.0]),
            (12, [-0.1, -0.04, -5.0, -50.0, 0.7, 0.9]),
            (16, [-0.06, 0.58, -30.0, -42.0, 1.0, 1.0]),
            (17, [0.25, 0.32, 10.0, -50.0, 0.6, 1.3]),
            (22, [0.25, 1.0, 0.0, 0.0, 1.0, 1.0]),
        ],
    ),
    (
        4,
        &[
            (4, [-1.0, -0.1, 0.0, 0.0, 1.0, 1.0]),
            (5, [-0.23, -0.26, 5.0, 0.0, 1.0, 0.8]),
            (6, [0.4, -0.06, 0.0, 0.0, 1.0, 1.0]),
            (9, [-0.34, 0.05, 0.0, 0.0, 1.0, 0.8]),
            (10, [0.28, 0.25, 0.0, 8.0, 1.0, 1.0]),
            (11, [1.0, 0.1, 0.0, 0.0, 1.0, 1.0]),
        ],
    ),
    (
        4,
        &[
            (6, [0.1, -0.54, -28.0, 40.0, 1.0, 1.0]),
            (8, [-1.0, -0.04, 0.0, 0.0, 1.0, 0.2]),
            (9, [-0.26, 0.14, 27.0, -20.0, 1.3, 0.1]),
            (10, [0.23, 0.48, 40.0, -35.0, 0.8, 1.0]),
            (14, [0.52, 1.0, 0.0, -20.0, 0.4, 1.6]),
        ],
    ),
    (
        5,
        &[
            (6, [-0.6, -0.63, 45.0, 0.0, 2.1, 0.4]),
            (7, [0.23, -0.52, -60.0, -30.0, 1.8, 1.2]),
            (11, [-0.53, 0.04, 80.0, 26.0, 1.0, 2.0]),
            (12, [0.05, -0.18, 0.0, 45.0, 1.0, 1.0]),
            (13, [0.45, 0.12, -32.0, 0.0, 1.9, 0.5]),
            (16, [-0.68, 0.55, -62.0, 0.0, 1.0, 1.0]),
            (17, [0.2, 0.4, 65.0, 0.0, 1.0, 1.0]),
            (18, [0.6, 0.54, -45.0, -55.0, 0.9, 1.7]),
            (22, [-0.3, 1.0, 0.0, -26.0, 0.4, 2.6]),
        ],
    ),
    (
        5,
        &[
            (6, [-0.7, -0.3, 0.0, 0.0, 1.0, 1.0]),
            (7, [0.04, -0.63, 0.0, 0.0, 1.0, 1.0]),
            (10, [-1.0, 0.32, 0.0, 0.0, 1.8, 1.0]),
            (12, [-0.21, -0.34, 0.0, 0.0, 1.2, 1.0]),
            (14, [1.0, -0.32, 0.0, 0.0, 1.0, 1.0]),
            (16, [-0.22, 0.45, 0.0, 0.0, 1.4, 1.2]),
            (17, [0.32, 0.26, 0.0, 0.0, 1.0, 0.75]),
        ],
    ),
    (
        5,
        &[
            (6, [-0.46, -0.38, 0.0, 0.0, 1.2, 0.8]),
            (7, [-0.13, -0.25, 0.0, 0.0, 1.0, 0.8]),
            (8, [0.32, -0.58, 0.0, 0.0, 1.0, 1.0]),
            (11, [-0.32, -0.02, 0.0, 0.0, 1.0, 1.1]),
            (13, [0.29, -0.09, 0.0, 0.0, 1.5, 1.0]),
            (16, [-0.3, 0.28, 0.0, 0.0, 1.0, 0.4]),
            (17, [0.11, 0.26, 0.0, 0.0, 0.7, 0.3]),
            (18, [0.39, 0.41, 0.0, 0.0, 0.8, 0.9]),
        ],
    ),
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

fn rasterize(side: usize, grid: &[Knot]) -> Vec<[f32; 2]> {
    const N: usize = 50;
    let span = (side - 1) as f32;
    let scale = 2.0 / span;
    let points: Vec<_> = grid
        .iter()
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
        .collect();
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
    let left = (a.x.min(b.x).min(c.x) - 0.5).ceil() as usize;
    let right = ((a.x.max(b.x).max(c.x) + 0.5) as usize).min(WIDTH);
    let top = (a.y.min(b.y).min(c.y) - 0.5).ceil() as usize;
    let bottom = ((a.y.max(b.y).max(c.y) + 0.5) as usize).min(HEIGHT);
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
            if wa.min(wb).min(wc) >= -1e-5 {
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

    #[test]
    fn cover_color_and_four_box_passes_match_image_data() {
        let color = prepare_cover(&[80, 135, 165, 255].repeat(TEXELS));
        assert!(color.iter().all(|p| *p == [29.0, 113.0, 159.0, 255.0]));

        let mut split = [0u8; TEXELS * 4];
        for row in split.as_chunks_mut::<{ SIDE * 4 }>().0 {
            row[SIDE * 2..].fill(255);
        }
        let tex = prepare_cover(&split);
        for row in tex.as_chunks::<SIDE>().0 {
            assert_eq!(row[0][0], 31.0);
            assert_eq!(row[15][0], 87.0);
            assert_eq!(row[16][0], 105.0);
            assert_eq!(row[31][0], 161.0);
        }
    }

    #[test]
    fn linear_sampling_reflects_at_both_edges() {
        assert_eq!(mirror(-0.25), mirror(0.25));
        assert_eq!(mirror(1.25), mirror(0.75));
        assert_eq!(mirror(0.5), (15, 16, 0.5));
        assert_eq!(mirror(1.0), (31, 31, 0.5));
    }

    #[test]
    fn regular_patches_preserve_orientation_and_center_crop() {
        let uv = rasterize(4, &regular_grid(4));
        for (i, [u, v]) in uv.into_iter().enumerate() {
            let x = (i % WIDTH) as f32 + 0.5;
            let y = (i / WIDTH) as f32 + 0.5;
            assert!((u * WIDTH as f32 - x).abs() < 0.001);
            assert!((v * WIDTH as f32 - y - 24.0).abs() < 0.001);
        }
    }

    #[test]
    fn all_meshes_cover_every_texel() {
        let random = (0..100).map(control_grid).find(|(n, _)| *n == 6).unwrap();
        let presets = PRESETS.map(|(side, changes)| {
            let mut grid = regular_grid(side);
            for &(i, point) in changes {
                grid[i] = point;
            }
            (side, grid)
        });
        for (n, grid) in presets.into_iter().chain([random]) {
            let uv = rasterize(n, &grid);
            assert!(uv.iter().flatten().all(|c| (0.0..=1.0).contains(c)));
        }
    }

    #[test]
    fn rotation_is_periodic_and_has_no_frame_history() {
        let mut cover = [255u8; TEXELS * 4];
        cover[..TEXELS * 2].fill(0);
        let mesh = Mesh::from_cover(&cover, 0);
        let mut start = vec![0; WIDTH * HEIGHT * 4];
        mesh.render(0.0, &mut start);
        let mut frame = start.clone();
        mesh.render(1.0, &mut frame);
        assert_ne!(frame, start);
        mesh.render(std::f64::consts::TAU / 0.8, &mut frame);
        assert_eq!(frame, start);
    }
}
