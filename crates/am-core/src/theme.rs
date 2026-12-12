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
    /// 默认暗色基线色板（通透深海蓝 / 午夜靛青基调 + 清爽高亮天蓝强调色，无封面或取色不可用时使用）。
    pub fn default_dark() -> Self {
        Self {
            seed_argb: 0xFF56B2FF,
            is_dark: true,
            accent: RgbaColor::rgb(0.38, 0.75, 1.0),
            on_accent: RgbaColor::rgb(0.03, 0.11, 0.22),
            surface_tint: RgbaColor::new(0.38, 0.75, 1.0, 0.16),
            surface_container: RgbaColor::new(0.082, 0.125, 0.204, 0.95),
            lyric_active: RgbaColor::new(0.95, 0.97, 1.0, 0.96),
            lyric_inactive: RgbaColor::new(0.82, 0.89, 0.98, 0.42),
            lyric_bg_vocal: RgbaColor::new(0.76, 0.85, 0.97, 0.62),
            fluid_stops: [
                RgbaColor::rgb(0.07, 0.16, 0.30),
                RgbaColor::rgb(0.05, 0.23, 0.37),
                RgbaColor::rgb(0.11, 0.14, 0.33),
                RgbaColor::rgb(0.04, 0.08, 0.15),
            ],
        }
    }

    /// 默认浅色基线色板（清透晴空靛青基调）。
    pub fn default_light() -> Self {
        Self {
            seed_argb: 0xFF1A68C8,
            is_dark: false,
            accent: RgbaColor::rgb(0.10, 0.41, 0.78),
            on_accent: RgbaColor::rgb(1.0, 1.0, 1.0),
            surface_tint: RgbaColor::new(0.10, 0.41, 0.78, 0.08),
            surface_container: RgbaColor::new(0.925, 0.948, 0.980, 0.96),
            lyric_active: RgbaColor::new(0.06, 0.10, 0.18, 0.96),
            lyric_inactive: RgbaColor::new(0.06, 0.10, 0.18, 0.42),
            lyric_bg_vocal: RgbaColor::new(0.12, 0.20, 0.34, 0.62),
            fluid_stops: [
                RgbaColor::rgb(0.84, 0.91, 0.98),
                RgbaColor::rgb(0.86, 0.94, 0.97),
                RgbaColor::rgb(0.88, 0.90, 0.98),
                RgbaColor::rgb(0.94, 0.96, 0.99),
            ],
        }
    }
}
