//! `material-colors 0.5.0` 封面取色、动态 CSS Provider 管理与 `LyricsView` 色板同步。

use std::cell::RefCell;
use std::io::Cursor;

use am_core::{DynamicPalette, RgbaColor};
use am_lyrics::LyricsView;
use gtk4 as gtk;
use gtk4::{gdk, prelude::*};
use image::{DynamicImage, ImageReader};
use material_colors::color::Rgb;
use material_colors::quantize::{Quantizer, QuantizerCelebi};
use material_colors::scheme::Scheme;
use material_colors::score::Score;
use material_colors::theme::ThemeBuilder;

pub const THEME_CLASS_DARK: &str = "hesper-dark";
pub const THEME_CLASS_LIGHT: &str = "hesper-light";
pub const THEME_CLASS_OPAQUE: &str = "hesper-opaque";

const MAX_QUANTIZE_DIMENSION: u32 = 128;

/// 封面解码或色板提取错误。
#[derive(Debug, thiserror::Error)]
pub enum PaletteError {
    #[error("无法读取封面图像数据: {0}")]
    Io(#[from] std::io::Error),
    #[error("无法解码封面图像: {0}")]
    ImageDecode(#[from] image::ImageError),
    #[error("封面图像尺寸为空")]
    EmptyImage,
}

/// 同时包含暗色与浅色方案的提取结果（供后台线程一次解码、主线程按主题切换）。
#[derive(Debug, Clone, PartialEq)]
pub struct PalettePair {
    pub dark: DynamicPalette,
    pub light: DynamicPalette,
}

/// 后台线程解码并居中裁剪缩放后的正方形 RGBA8 缩略图数据（供右侧播放列表抽屉直接上传 `gdk::MemoryTexture`）。
#[derive(Debug, Clone)]
pub struct DecodedRgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub luminance: Option<ArtworkLuminance>,
}

const LUMINANCE_BANDS: usize = 24;

/// Vertical luminance samples of decoded Hero artwork, including source alpha.
#[derive(Clone, Debug)]
pub struct ArtworkLuminance {
    aspect_ratio: f32,
    bands: [(f32, f32); LUMINANCE_BANDS],
}

impl ArtworkLuminance {
    pub(crate) fn from_rgba(rgba: &image::RgbaImage) -> Self {
        let (width, height) = rgba.dimensions();
        let bands = std::array::from_fn(|band| {
            let top = band as u32 * height / LUMINANCE_BANDS as u32;
            let bottom = ((band + 1) as u32 * height / LUMINANCE_BANDS as u32).max(top + 1);
            let (mut sum, mut alpha_sum, mut count) = (0.0, 0.0, 0);
            for y in (top..bottom).step_by(3) {
                for x in (0..width).step_by(3) {
                    let [r, g, b, a] = rgba.get_pixel(x, y).0.map(|c| f32::from(c) / 255.0);
                    sum += luminance(r, g, b) * a;
                    alpha_sum += a;
                    count += 1;
                }
            }
            (sum / count as f32, alpha_sum / count as f32)
        });
        Self {
            aspect_ratio: width as f32 / height as f32,
            bands,
        }
    }

    /// Sample the slice of the centered cover crop currently behind the toolbar.
    pub(crate) fn behind_header(
        &self,
        width: f32,
        height: f32,
        top: f32,
        header_height: f32,
        background: f32,
    ) -> f32 {
        let cover_height = height.max(width / self.aspect_ratio);
        let crop_top = (cover_height - height) * 0.5;
        let average = (0..4)
            .map(|sample| {
                let y = top + header_height * (sample as f32 + 0.5) / 4.0;
                if y >= height {
                    return background;
                }
                let index = ((crop_top + y).max(0.0) / cover_height * LUMINANCE_BANDS as f32)
                    .floor() as usize;
                let (value, alpha) = self.bands[index.min(LUMINANCE_BANDS - 1)];
                value + background * (1.0 - alpha)
            })
            .sum::<f32>();
        average / 4.0
    }
}

pub(crate) fn luminance(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// 在后台线程将封面字节解码并按比例缩放为 RGBA8 缩略图（兼顾正方封面、宽版 Hero 与高清小图；严禁在 GTK 主线程同步解码）。
pub fn decode_thumbnail_rgba(bytes: &[u8], target_px: u32) -> Option<DecodedRgbaImage> {
    decode_thumbnail_rgba_with_palette(bytes, target_px, false).map(|(image, _)| image)
}

/// Decode a thumbnail and optionally extract its tint from the same decoded artwork.
pub fn decode_thumbnail_rgba_with_palette(
    bytes: &[u8],
    target_px: u32,
    extract_palette: bool,
) -> Option<(DecodedRgbaImage, Option<PalettePair>)> {
    let size = target_px.clamp(16, 800);
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let decoded = reader.decode().ok()?;
    if decoded.width() == 0 || decoded.height() == 0 {
        return None;
    }
    let palette = extract_palette
        .then(|| extract_palette_from_decoded(&decoded).ok())
        .flatten();
    let resized = if decoded.width() <= size && decoded.height() <= size {
        decoded
    } else {
        decoded.resize(size, size, image::imageops::FilterType::CatmullRom)
    };
    let rgba = resized.to_rgba8();
    let rgba = if size == crate::ARTIST_BLUR_THUMBNAIL_PX {
        image::imageops::blur(&rgba, 1.8)
    } else {
        rgba
    };
    let luminance = (extract_palette || size == crate::ARTIST_BLUR_THUMBNAIL_PX)
        .then(|| ArtworkLuminance::from_rgba(&rgba));
    Some((
        DecodedRgbaImage {
            width: rgba.width(),
            height: rgba.height(),
            pixels: rgba.into_raw(),
            luminance,
        },
        palette,
    ))
}

impl PalettePair {
    pub fn for_scheme(&self, is_dark: bool) -> &DynamicPalette {
        if is_dark { &self.dark } else { &self.light }
    }
}

impl Default for PalettePair {
    fn default() -> Self {
        Self {
            dark: DynamicPalette::default_dark(),
            light: DynamicPalette::default_light(),
        }
    }
}

/// 按明暗主题返回默认 M3 基线 [`DynamicPalette`]。
pub fn default_palette_for_scheme(is_dark: bool) -> DynamicPalette {
    if is_dark {
        DynamicPalette::default_dark()
    } else {
        DynamicPalette::default_light()
    }
}

/// 在后台线程执行的纯 `Send` 封面取色函数：解码 + 缩略下采样 + Celebi 量化 + HCT 评分 + M3 Scheme 生成。
pub fn extract_palette_pair_from_image_bytes(bytes: &[u8]) -> Result<PalettePair, PaletteError> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let decoded = reader.decode()?;
    extract_palette_from_decoded(&decoded)
}

fn extract_palette_from_decoded(decoded: &DynamicImage) -> Result<PalettePair, PaletteError> {
    if decoded.width() == 0 || decoded.height() == 0 {
        return Err(PaletteError::EmptyImage);
    }

    let downscaled = decoded.thumbnail(MAX_QUANTIZE_DIMENSION, MAX_QUANTIZE_DIMENSION);
    let rgba = downscaled.to_rgba8();
    if rgba.width() == 0 || rgba.height() == 0 {
        return Err(PaletteError::EmptyImage);
    }

    let mut opaque_pixels = Vec::with_capacity((rgba.width() * rgba.height()) as usize);
    let mut all_pixels = Vec::with_capacity((rgba.width() * rgba.height()) as usize);
    for px in rgba.pixels() {
        let rgb = Rgb::new(px[0], px[1], px[2]);
        all_pixels.push(rgb);
        if px[3] >= 128 {
            opaque_pixels.push(rgb);
        }
    }

    let pixels = if opaque_pixels.is_empty() {
        &all_pixels
    } else {
        &opaque_pixels
    };
    if pixels.is_empty() {
        return Err(PaletteError::EmptyImage);
    }

    let quant = QuantizerCelebi::quantize(pixels, 128);
    let ranked = Score::score(&quant.color_to_count, Some(4), None, Some(true));
    let seed = ranked.first().copied().unwrap_or(Rgb::new(250, 45, 72));

    Ok(palette_pair_from_seed(seed, &ranked))
}

/// 从封面图像字节提取指定明暗模式的 [`DynamicPalette`]（纯 `Send`，可在非 GTK 线程运行）。
pub fn extract_palette_from_image_bytes(
    bytes: &[u8],
    is_dark: bool,
) -> Result<DynamicPalette, PaletteError> {
    let pair = extract_palette_pair_from_image_bytes(bytes)?;
    Ok(if is_dark { pair.dark } else { pair.light })
}

/// 基于 M3 种子色与 HCT 评分候选色构建暗/亮双色板。
pub fn palette_pair_from_seed(seed: Rgb, scored_accents: &[Rgb]) -> PalettePair {
    let theme = ThemeBuilder::with_source(seed).build();
    let dark = build_dynamic_palette(seed, &theme.schemes.dark, true, scored_accents);
    let light = build_dynamic_palette(seed, &theme.schemes.light, false, scored_accents);
    PalettePair { dark, light }
}

fn rgb_to_rgba(rgb: Rgb, alpha: f32) -> RgbaColor {
    RgbaColor::new(
        f32::from(rgb.red) / 255.0,
        f32::from(rgb.green) / 255.0,
        f32::from(rgb.blue) / 255.0,
        alpha,
    )
}

fn blend_rgba(a: RgbaColor, b: RgbaColor, t: f32) -> RgbaColor {
    let t = t.clamp(0.0, 1.0);
    RgbaColor::new(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

fn build_dynamic_palette(
    seed: Rgb,
    scheme: &Scheme,
    is_dark: bool,
    scored_accents: &[Rgb],
) -> DynamicPalette {
    let container_alpha = if is_dark { 0.94 } else { 0.95 };
    let tint_alpha = if is_dark { 0.14 } else { 0.08 };

    let base_surface = rgb_to_rgba(scheme.surface_container_lowest, 1.0);
    let primary_container = rgb_to_rgba(scheme.primary_container, 1.0);
    let secondary_container = rgb_to_rgba(scheme.secondary_container, 1.0);
    let tertiary_container = rgb_to_rgba(scheme.tertiary_container, 1.0);

    let secondary_hint = scored_accents
        .get(1)
        .copied()
        .map(|c| rgb_to_rgba(c, 1.0))
        .unwrap_or(secondary_container);

    // 暗色/浅色模式均保证歌词背景锚点对比度安全，避免高饱和纯色直接冲淡字幕可读性。
    let fluid_stops = if is_dark {
        [
            blend_rgba(base_surface, primary_container, 0.72),
            blend_rgba(base_surface, secondary_hint, 0.30),
            blend_rgba(base_surface, tertiary_container, 0.65),
            rgb_to_rgba(scheme.surface_dim, 1.0),
        ]
    } else {
        [
            blend_rgba(base_surface, primary_container, 0.55),
            blend_rgba(base_surface, secondary_container, 0.50),
            blend_rgba(base_surface, tertiary_container, 0.45),
            rgb_to_rgba(scheme.surface_container_low, 1.0),
        ]
    };

    DynamicPalette {
        seed_argb: seed.as_argb_u32(),
        is_dark,
        accent: rgb_to_rgba(scheme.primary, 1.0),
        on_accent: rgb_to_rgba(scheme.on_primary, 1.0),
        surface_tint: rgb_to_rgba(scheme.surface_tint, tint_alpha),
        surface_container: rgb_to_rgba(scheme.surface_container, container_alpha),
        lyric_active: rgb_to_rgba(scheme.on_surface, 0.96),
        lyric_inactive: rgb_to_rgba(scheme.on_surface, 0.42),
        lyric_bg_vocal: rgb_to_rgba(scheme.on_surface_variant, 0.62),
        fluid_stops,
    }
}

fn format_css_rgba(c: RgbaColor) -> String {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = c.a.clamp(0.0, 1.0);
    format!("rgba({r}, {g}, {b}, {a:.3})")
}

/// 生成用于注入 `GtkCssProvider` 的动态色板 CSS 变量规则。
pub fn generate_palette_css(palette: &DynamicPalette) -> String {
    let container_high = RgbaColor::new(
        palette.surface_container.r,
        palette.surface_container.g,
        palette.surface_container.b,
        (palette.surface_container.a + 0.03).clamp(0.0, 1.0),
    );
    let page = page_background(palette);
    let (chrome_strength, translucent_alpha) = (
        if *palette == default_palette_for_scheme(palette.is_dark) {
            0.78
        } else {
            0.62
        },
        if palette.is_dark { 0.72 } else { 0.76 },
    );
    let chrome = blend_rgba(page, palette.surface_container, chrome_strength);
    let translucent_page = RgbaColor::new(page.r, page.g, page.b, translucent_alpha);
    format!(
        ".hesper-window {{\n  --accent-bg-color: {};\n  --accent-fg-color: {};\n  --hesper-surface-tint: {};\n  --hesper-surface-container: {};\n  --hesper-surface-container-high: {};\n  --hesper-on-surface: {};\n  --hesper-on-surface-muted: {};\n  --hesper-page-bg: {};\n  --hesper-page-alpha: {};\n  --hesper-chrome-bg: {};\n}}\n",
        format_css_rgba(palette.accent),
        format_css_rgba(palette.on_accent),
        format_css_rgba(palette.surface_tint),
        format_css_rgba(palette.surface_container),
        format_css_rgba(container_high),
        format_css_rgba(palette.lyric_active),
        format_css_rgba(palette.lyric_bg_vocal),
        format_css_rgba(page),
        format_css_rgba(translucent_page),
        format_css_rgba(RgbaColor::rgb(chrome.r, chrome.g, chrome.b)),
    )
}

pub(crate) fn page_background(palette: &DynamicPalette) -> RgbaColor {
    let (base, tint_strength) = if palette.is_dark {
        (RgbaColor::rgb(0.078, 0.078, 0.094), 0.38)
    } else {
        (RgbaColor::rgb(0.965, 0.961, 0.980), 0.22)
    };
    // The primary container is already tone-mapped. The base further limits brightness and chroma.
    if *palette == default_palette_for_scheme(palette.is_dark) {
        base
    } else {
        blend_rgba(base, palette.fluid_stops[0], tint_strength)
    }
}

/// 可复用的单一 `gtk::CssProvider` 管理器，防止频繁换肤时叠加重复 Provider。
#[derive(Clone)]
pub struct DynamicCssManager {
    provider: gtk::CssProvider,
    last_css: RefCell<String>,
}

impl Default for DynamicCssManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DynamicCssManager {
    /// 创建并向默认显示设备注册单个动态色板 `CssProvider`。
    pub fn new() -> Self {
        let provider = gtk::CssProvider::new();
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
            );
        }
        Self {
            provider,
            last_css: RefCell::new(String::new()),
        }
    }

    /// 原地刷新 CSS 变量字符串（相同内容跳过 `load_from_string`，避免全窗口多余 CSS 重计算）。
    pub fn apply_palette(&self, palette: &DynamicPalette) {
        let css = generate_palette_css(palette);
        let mut prev = self.last_css.borrow_mut();
        if *prev == css {
            return;
        }
        *prev = css.clone();
        drop(prev);
        self.provider.load_from_string(&css);
    }

    /// 同步窗口 `.hesper-dark`/`.hesper-light`、刷新单 Provider CSS 并推送色板给 [`LyricsView`]。
    pub fn apply_to_window_and_lyrics(
        &self,
        window: &impl WidgetExt,
        lyrics_view: Option<&LyricsView>,
        palette: &DynamicPalette,
    ) {
        sync_window_theme_class(window, palette.is_dark);
        self.apply_palette(palette);
        if let Some(lv) = lyrics_view {
            lv.set_palette(palette);
        }
    }
}

/// 在顶层窗口维护 `.hesper-dark` / `.hesper-light` CSS class（不在 `am-lyrics` 热路径查 CSS）。
pub fn sync_window_theme_class(window: &impl WidgetExt, is_dark: bool) {
    if is_dark {
        window.remove_css_class(THEME_CLASS_LIGHT);
        window.add_css_class(THEME_CLASS_DARK);
    } else {
        window.remove_css_class(THEME_CLASS_DARK);
        window.add_css_class(THEME_CLASS_LIGHT);
    }
}

/// 在顶层窗口维护 `.hesper-opaque` 透明开关类。
pub fn sync_window_opaque_class(window: &impl WidgetExt, is_opaque: bool) {
    if is_opaque {
        window.add_css_class(THEME_CLASS_OPAQUE);
    } else {
        window.remove_css_class(THEME_CLASS_OPAQUE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};

    fn make_synthetic_png(
        width: u32,
        height: u32,
        top_rgba: [u8; 4],
        bottom_rgba: [u8; 4],
    ) -> Vec<u8> {
        let mut img = RgbaImage::new(width, height);
        for y in 0..height {
            let px = if y < height / 2 {
                Rgba(top_rgba)
            } else {
                Rgba(bottom_rgba)
            };
            for x in 0..width {
                img.put_pixel(x, y, px);
            }
        }
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, ImageFormat::Png)
            .expect("encode synthetic png");
        buf.into_inner()
    }

    #[test]
    fn generates_css_variables_for_dark_and_light_palettes() {
        let dark = default_palette_for_scheme(true);
        let light = default_palette_for_scheme(false);
        assert!(dark.is_dark);
        assert!(!light.is_dark);

        let css = generate_palette_css(&dark);
        assert!(css.contains(".hesper-window"));
        assert!(css.contains("--accent-bg-color:"));
        assert!(css.contains("--accent-fg-color:"));
        assert!(css.contains("--hesper-surface-tint:"));
        assert!(css.contains("--hesper-surface-container:"));
        assert!(css.contains("--hesper-surface-container-high:"));
        assert!(css.contains("--hesper-on-surface:"));
        assert!(css.contains("--hesper-on-surface-muted:"));
    }

    #[test]
    fn extracts_material_colors_palette_from_in_memory_png() {
        // 构造较大尺寸 PNG 验证缩略下采样 + Celebi 量化 + HCT 评分端到端管线
        let png = make_synthetic_png(256, 256, [220, 38, 92, 255], [40, 20, 60, 255]);
        let pair = extract_palette_pair_from_image_bytes(&png).expect("extract palette");

        assert!(pair.dark.is_dark);
        assert!(!pair.light.is_dark);
        assert_eq!(pair.dark.seed_argb, pair.light.seed_argb);
        assert_ne!(pair.dark.surface_container, pair.light.surface_container);
        assert!(pair.dark.lyric_active.a > 0.9);
        assert!(pair.light.lyric_active.a > 0.9);

        let dark_single = extract_palette_from_image_bytes(&png, true).expect("dark palette");
        assert_eq!(dark_single, pair.dark);

        // 生成的 CSS 必须同时包含暗色动态令牌
        let css = generate_palette_css(&pair.dark);
        assert!(css.contains("--accent-bg-color: rgba("));
    }

    #[test]
    fn rejects_invalid_image_bytes() {
        let err = extract_palette_pair_from_image_bytes(b"not-a-valid-image")
            .expect_err("invalid image must fail");
        assert!(matches!(err, PaletteError::ImageDecode(_)));
    }
}
