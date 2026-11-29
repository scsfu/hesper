//! AMLL 64×64 离屏流体渐变背景生成器（`GdkMemoryTexture` + Vulkan `GskTextureScaleNode`）。
//!
//! - 严禁使用 `GskGLShader`（GTK 4.16 已弃用）或热点路径 CSS 查找；
//! - 采用零像素三角函数的四核反比距离场，在 `64x64` RGBA8 缓冲区合成后按 `~30Hz` 节流上传 `GdkMemoryTexture`，
//!   其余 240Hz 帧直接复用已上传纹理并通过 `GskTextureScaleNode` (`Linear`) 在 GPU 侧硬件线性放大合成。

use am_core::{DynamicPalette, RgbaColor};
use gtk4::{gdk, glib};

/// 离屏流体纹理尺寸（64×64 RGBA8 = 16 KiB）。
pub const FLUID_TEXTURE_SIZE: usize = 64;

/// 离屏流体纹理节流刷新间隔（微秒，~30 Hz），守护 240Hz 帧预算。
pub const FLUID_REGEN_INTERVAL_US: i64 = 33_333;

/// AMLL 64×64 流体渐变动效与色板交叉缓动状态机。
pub struct FluidBackground {
    current_stops: [RgbaColor; 4],
    target_stops: [RgbaColor; 4],
    has_initialized_stops: bool,
    phase_secs: f64,
    last_regen_us: Option<i64>,
    pixel_buf: Vec<u8>,
    buffer_dirty: bool,
    cached_texture: Option<gdk::MemoryTexture>,
    generation: u64,
}

impl Default for FluidBackground {
    fn default() -> Self {
        let initial = DynamicPalette::default_dark().fluid_stops;
        Self {
            current_stops: initial,
            target_stops: initial,
            has_initialized_stops: false,
            phase_secs: 0.0,
            last_regen_us: None,
            pixel_buf: vec![0u8; FLUID_TEXTURE_SIZE * FLUID_TEXTURE_SIZE * 4],
            buffer_dirty: true,
            cached_texture: None,
            generation: 0,
        }
    }
}

impl FluidBackground {
    /// 最近一次生成离屏纹理的递增版本号（供共享该纹理的 `LyricsView` 精确同步重绘）。
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// 设定目标色板：首次立即贴合，后续切换时在帧回调中平滑缓动并使缓存按需刷新。
    pub fn set_palette(&mut self, palette: &DynamicPalette) {
        self.target_stops = palette.fluid_stops;
        if !self.has_initialized_stops {
            self.current_stops = palette.fluid_stops;
            self.has_initialized_stops = true;
            self.last_regen_us = None;
            self.buffer_dirty = true;
            self.cached_texture = None;
        }
    }

    /// 色板四停靠点是否已完成向目标曲目颜色的缓动收敛。
    pub fn is_palette_settled(&self) -> bool {
        self.current_stops
            .iter()
            .zip(self.target_stops.iter())
            .all(|(a, b)| {
                (a.r - b.r).abs() < 0.004
                    && (a.g - b.g).abs() < 0.004
                    && (a.b - b.b).abs() < 0.004
                    && (a.a - b.a).abs() < 0.004
            })
    }

    /// 推进流体相位与色板缓动；仅在达到节流间隔（~30Hz）或首次冷启动时重算 RGBA 缓冲并返回 `true`。
    pub fn step(&mut self, dt_secs: f64, now_us: i64, playing: bool) -> bool {
        let dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, 0.1)
        } else {
            0.0
        };
        if playing {
            self.phase_secs =
                (self.phase_secs + dt * 0.45).rem_euclid(std::f64::consts::TAU * 64.0);
        }

        let settled = self.is_palette_settled();
        if !settled {
            let alpha = (1.0 - (-dt * 4.5).exp()) as f32;
            for (cur, tgt) in self.current_stops.iter_mut().zip(self.target_stops.iter()) {
                cur.r += (tgt.r - cur.r) * alpha;
                cur.g += (tgt.g - cur.g) * alpha;
                cur.b += (tgt.b - cur.b) * alpha;
                cur.a += (tgt.a - cur.a) * alpha;
            }
            if self.is_palette_settled() {
                self.current_stops = self.target_stops;
            }
        }

        let due = match self.last_regen_us {
            None => true,
            Some(prev) => now_us.saturating_sub(prev) >= FLUID_REGEN_INTERVAL_US,
        };
        if due && (playing || !settled || self.cached_texture.is_none()) {
            self.last_regen_us = Some(now_us);
            self.render_rgba_buffer();
            self.buffer_dirty = false;
            self.cached_texture = None;
            true
        } else {
            false
        }
    }

    /// 获取已上传的 64×64 `GdkMemoryTexture`（若尚无缓存则直接封装已生成缓冲区或按需冷渲染）。
    pub fn ensure_texture(&mut self) -> &gdk::MemoryTexture {
        if self.cached_texture.is_none() {
            if !self.has_initialized_stops {
                self.has_initialized_stops = true;
            }
            if self.buffer_dirty {
                self.render_rgba_buffer();
                self.buffer_dirty = false;
            }
            let bytes = glib::Bytes::from(&self.pixel_buf);
            let tex = gdk::MemoryTexture::new(
                FLUID_TEXTURE_SIZE as i32,
                FLUID_TEXTURE_SIZE as i32,
                gdk::MemoryFormat::R8g8b8a8,
                &bytes,
                FLUID_TEXTURE_SIZE * 4,
            );
            self.cached_texture = Some(tex);
        }
        self.cached_texture.as_ref().expect("just created")
    }

    /// 直接推进给定相位并渲染 `64x64` RGBA8 像素切片（供纯单元测试无显示服务器校验）。
    pub fn advance_and_render_rgba(&mut self, phase_secs: f64) -> &[u8] {
        self.phase_secs = phase_secs;
        self.render_rgba_buffer();
        &self.pixel_buf
    }

    fn render_rgba_buffer(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        let t = self.phase_secs as f32;
        // 每帧仅调用 8 次三角函数计算 4 个流体核中心轨道
        let cx = [
            0.26 + 0.19 * (t * 0.71).sin(),
            0.74 + 0.18 * (t * 0.53 + 1.4).cos(),
            0.31 + 0.21 * (t * 0.61 + 2.7).cos(),
            0.69 + 0.19 * (t * 0.83 + 4.1).sin(),
        ];
        let cy = [
            0.28 + 0.18 * (t * 0.67 + 0.8).cos(),
            0.30 + 0.20 * (t * 0.79 + 2.1).sin(),
            0.72 + 0.18 * (t * 0.47 + 3.5).sin(),
            0.74 + 0.19 * (t * 0.63 + 5.0).cos(),
        ];

        // 预计算一维坐标平方差表，像素内循环零三角函数
        let inv_n = 1.0f32 / ((FLUID_TEXTURE_SIZE - 1) as f32);
        let mut dx2 = [[0.0f32; FLUID_TEXTURE_SIZE]; 4];
        let mut dy2 = [[0.0f32; FLUID_TEXTURE_SIZE]; 4];
        let mut vig_x = [0.0f32; FLUID_TEXTURE_SIZE];
        let mut vig_y = [0.0f32; FLUID_TEXTURE_SIZE];

        for i in 0..FLUID_TEXTURE_SIZE {
            let u = (i as f32) * inv_n;
            let du_center = u - 0.5;
            let v_axis = 1.0 - du_center * du_center * 0.36;
            vig_x[i] = v_axis;
            vig_y[i] = v_axis;
            for k in 0..4 {
                let d_x = u - cx[k];
                let d_y = u - cy[k];
                dx2[k][i] = d_x * d_x;
                dy2[k][i] = d_y * d_y;
            }
        }

        let s = self.current_stops;
        const EPS: f32 = 0.045;
        for (y, row) in self
            .pixel_buf
            .as_chunks_mut::<{ FLUID_TEXTURE_SIZE * 4 }>()
            .0
            .iter_mut()
            .enumerate()
        {
            let vy = vig_y[y];
            let d0y = dy2[0][y] + EPS;
            let d1y = dy2[1][y] + EPS;
            let d2y = dy2[2][y] + EPS;
            let d3y = dy2[3][y] + EPS;

            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let w0 = 1.0 / (dx2[0][x] + d0y);
                let w1 = 1.0 / (dx2[1][x] + d1y);
                let w2 = 1.0 / (dx2[2][x] + d2y);
                let w3 = 1.0 / (dx2[3][x] + d3y);
                // 平方增强色彩分离度，同时保留平滑连续流体渐变
                let p0 = w0 * w0;
                let p1 = w1 * w1;
                let p2 = w2 * w2;
                let p3 = w3 * w3;
                let inv_sum = 1.0 / (p0 + p1 + p2 + p3);
                let vig = (vig_x[x] * vy).clamp(0.72, 1.0);

                let r = (s[0].r * p0 + s[1].r * p1 + s[2].r * p2 + s[3].r * p3) * inv_sum * vig;
                let g = (s[0].g * p0 + s[1].g * p1 + s[2].g * p2 + s[3].g * p3) * inv_sum * vig;
                let b = (s[0].b * p0 + s[1].b * p1 + s[2].b * p2 + s[3].b * p3) * inv_sum * vig;

                px[0] = (r.clamp(0.0, 1.0) * 255.0) as u8;
                px[1] = (g.clamp(0.0, 1.0) * 255.0) as u8;
                px[2] = (b.clamp(0.0, 1.0) * 255.0) as u8;
                px[3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_64x64_opaque_fluid_frames_and_converges_palette() {
        let mut bg = FluidBackground::default();
        let mut p1 = DynamicPalette::default_dark();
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

        let frame_b = bg.advance_and_render_rgba(1.75).to_vec();
        assert_ne!(frame_a, frame_b);

        // 切换目标色板后应逐步收敛并最终 settled
        let mut p2 = DynamicPalette::default_dark();
        p2.fluid_stops = [RgbaColor::rgb(0.05, 0.05, 0.08); 4];
        bg.set_palette(&p2);
        assert!(!bg.is_palette_settled());

        for i in 1..=60 {
            bg.step(1.0 / 30.0, i * FLUID_REGEN_INTERVAL_US, true);
        }
        assert!(bg.is_palette_settled());
    }
}
