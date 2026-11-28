//! M3 动态色板纯数据结构体（零 GTK 依赖）。

use serde::{Deserialize, Serialize};

/// 归一化的 sRGB 浮点颜色。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RgbaColor {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl RgbaColor {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }
}

/// 由 `am-ui` 经 `material-colors` 提取并通过 `LyricsView::set_palette` 推送给 `am-lyrics`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicPalette {
    pub seed_argb: u32,
    pub is_dark: bool,
    pub accent: RgbaColor,
    pub on_accent: RgbaColor,
    pub surface_tint: RgbaColor,
    pub surface_container: RgbaColor,
    pub lyric_active: RgbaColor,
    pub lyric_inactive: RgbaColor,
    pub lyric_bg_vocal: RgbaColor,
    /// M2a 静态渐变与 M2b 64x64 离屏流体纹理使用的 4 个色阶锚点。
    pub fluid_stops: [RgbaColor; 4],
}

impl DynamicPalette {
    /// 默认暗色 M3 基线色板（无封面或启动初始态）。
    pub fn default_dark() -> Self {
        Self {
            seed_argb: 0xFFFA2D48,
            is_dark: true,
            accent: RgbaColor::rgb(0.98, 0.35, 0.44),
            on_accent: RgbaColor::rgb(1.0, 1.0, 1.0),
            surface_tint: RgbaColor::new(0.98, 0.35, 0.44, 0.14),
            surface_container: RgbaColor::rgb(0.11, 0.11, 0.13),
            lyric_active: RgbaColor::new(1.0, 1.0, 1.0, 0.96),
            lyric_inactive: RgbaColor::new(1.0, 1.0, 1.0, 0.40),
            lyric_bg_vocal: RgbaColor::new(1.0, 1.0, 1.0, 0.56),
            fluid_stops: [
                RgbaColor::rgb(0.24, 0.08, 0.14),
                RgbaColor::rgb(0.12, 0.10, 0.22),
                RgbaColor::rgb(0.32, 0.14, 0.20),
                RgbaColor::rgb(0.08, 0.08, 0.12),
            ],
        }
    }

    /// 默认浅色 M3 基线色板。
    pub fn default_light() -> Self {
        Self {
            seed_argb: 0xFFD6002F,
            is_dark: false,
            accent: RgbaColor::rgb(0.84, 0.0, 0.18),
            on_accent: RgbaColor::rgb(1.0, 1.0, 1.0),
            surface_tint: RgbaColor::new(0.84, 0.0, 0.18, 0.08),
            surface_container: RgbaColor::rgb(0.95, 0.94, 0.96),
            lyric_active: RgbaColor::new(0.08, 0.08, 0.10, 0.96),
            lyric_inactive: RgbaColor::new(0.08, 0.08, 0.10, 0.42),
            lyric_bg_vocal: RgbaColor::new(0.08, 0.08, 0.10, 0.58),
            fluid_stops: [
                RgbaColor::rgb(0.96, 0.85, 0.88),
                RgbaColor::rgb(0.88, 0.86, 0.96),
                RgbaColor::rgb(0.94, 0.88, 0.84),
                RgbaColor::rgb(0.96, 0.95, 0.98),
            ],
        }
    }
}
