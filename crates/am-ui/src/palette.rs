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
pub const LANG_CLASS_ZH: &str = "hesper-lang-zh";
pub const LANG_CLASS_EN: &str = "hesper-lang-en";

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

    /// Sample the slice of the focal-aligned cover crop currently behind the toolbar.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn behind_header(
        &self,
        width: f32,
        height: f32,
        overscan: f32,
        scroll: f32,
        progress: f32,
        header_height: f32,
        focal_y: f32,
        background: f32,
    ) -> f32 {
        let focal = focal_y.clamp(0.0, 1.0);
        let base_h = height + overscan;
        let cover_height = base_h.max(width / self.aspect_ratio);
        let crop_top = if (focal - 0.5).abs() <= 1e-4 {
            (cover_height - base_h) * 0.5 + overscan * (1.0 - progress)
        } else {
            let max_top = (cover_height - height).max(0.0);
            let top_at_rest = max_top * focal;
            let shift = if overscan > 0.0 {
                (progress * overscan) * (top_at_rest / overscan).min(1.0)
            } else {
                0.0
            };
            (top_at_rest - shift).max(0.0)
        };
        let average = (0..4)
            .map(|sample| {
                let y = scroll + header_height * (sample as f32 + 0.5) / 4.0;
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

/// Decode once on the artwork worker. Mesh input bypasses all theme processing.
pub fn extract_playback_artwork(
    bytes: &[u8],
) -> Result<(PalettePair, am_lyrics::CoverMesh), PaletteError> {
    let image = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .decode()?;
    let pair = extract_palette_from_decoded(&image)?;
    let rgba = image
        .resize_exact(32, 32, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let seed = uuid::Uuid::new_v4().as_u128() as u64;
    let mesh = am_lyrics::CoverMesh::from_cover(
        rgba.as_raw().as_slice().try_into().expect("32×32 RGBA"),
        seed,
    );
    Ok((pair, mesh))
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
    let ranked = Score::score(&quant.color_to_count, Some(8), None, Some(true));
    let seed = pick_clean_seed_color(&ranked).unwrap_or(Rgb::new(86, 178, 255));

    // Keep neutral and dark colors discarded by M3 scoring in the Isolation fallback.
    let mut colors: Vec<_> = quant.color_to_count.into_iter().collect();
    colors.sort_unstable_by_key(|(rgb, count)| (std::cmp::Reverse(*count), rgb.as_argb_u32()));
    let stops: Vec<_> = colors.iter().cycle().take(4).map(|&(rgb, _)| rgb).collect();
    Ok(palette_pair_from_seed(seed, &stops))
}

/// sRGB `(0..=1)` 转 HSL `(h_deg: 0..360, s: 0..=1, l: 0..=1)`。
fn srgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let delta = max - min;
    if delta <= 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = delta / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6);
    let mut h = if (max - r).abs() <= 1e-6 {
        ((g - b) / delta).rem_euclid(6.0)
    } else if (max - g).abs() <= 1e-6 {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    h *= 60.0;
    if h < 0.0 {
        h += 360.0;
    }
    (h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

/// HSL `(h_deg, s, l)` 转 sRGB `(0..=1)`。
fn hsl_to_srgb(h_deg: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let h = h_deg.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c * 0.5;
    let (r1, g1, b1) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        (r1 + m).clamp(0.0, 1.0),
        (g1 + m).clamp(0.0, 1.0),
        (b1 + m).clamp(0.0, 1.0),
    )
}

fn rgb_to_hsl(rgb: Rgb) -> (f32, f32, f32) {
    srgb_to_hsl(
        f32::from(rgb.red) / 255.0,
        f32::from(rgb.green) / 255.0,
        f32::from(rgb.blue) / 255.0,
    )
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> Rgb {
    let (r, g, b) = hsl_to_srgb(h, s, l);
    Rgb::new(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    )
}

fn hsl_to_rgba(h: f32, s: f32, l: f32, a: f32) -> RgbaColor {
    let (r, g, b) = hsl_to_srgb(h, s, l);
    RgbaColor::new(r, g, b, a)
}

/// 判定颜色是否落入易发脏的泥黄 / 暗棕 / 浑浊橄榄色区间。
fn is_muddy_yellow_olive(h: f32, s: f32, l: f32) -> bool {
    let in_yellow_olive_band = (22.0..=94.0).contains(&h);
    let low_clarity_mud = in_yellow_olive_band && (l < 0.52 || s < 0.50);
    let dark_dirty_olive = (40.0..=100.0).contains(&h) && l < 0.44;
    let dull_brown = (15.0..=45.0).contains(&h) && l < 0.36 && s < 0.58;
    low_clarity_mud || dark_dirty_olive || dull_brown
}

/// 对易发脏的种子色在 HSL 空间进行净化：
/// - 优先选用候选列表中的干净色相；
/// - 若封面整体处于泥黄/暗棕/浑浊橄榄区间，则微调色相并适度提亮/控饱和，避免界面浑浊发脏。
fn sanitize_seed_rgb(rgb: Rgb) -> Rgb {
    let (mut h, mut s, mut l) = rgb_to_hsl(rgb);
    if s < 0.14 {
        // 近无彩色封面回退清爽靛青倾向，避免死板灰泥
        return hsl_to_rgb(214.0, 0.36, 0.54);
    }
    if is_muddy_yellow_olive(h, s, l) {
        if h >= 58.0 {
            // 浑浊橄榄绿 -> 轻度向清透青松/海蓝绿微调并压低浑浊度
            h = (h + (152.0 - h) * 0.42).rem_euclid(360.0);
            s = s.clamp(0.28, 0.56);
            l = l.clamp(0.44, 0.58);
        } else {
            // 暗泥黄/暗棕 -> 向干净暖琥珀微调并提升明度，去除浑浊感
            h = h.min(34.0);
            s = s.clamp(0.32, 0.62);
            l = l.clamp(0.48, 0.62);
        }
    } else {
        s = s.clamp(0.24, 0.80);
        l = l.clamp(0.34, 0.66);
    }
    hsl_to_rgb(h, s, l)
}

fn pick_clean_seed_color(ranked: &[Rgb]) -> Option<Rgb> {
    let first = *ranked.first()?;
    let (h0, s0, l0) = rgb_to_hsl(first);
    if !is_muddy_yellow_olive(h0, s0, l0) && s0 >= 0.18 {
        return Some(sanitize_seed_rgb(first));
    }
    // 首选色偏泥黄/暗棕时，优先从靠前的候选色中挑选干净、有表现力的色相
    if let Some(&clean) = ranked.iter().skip(1).take(5).find(|&&c| {
        let (h, s, l) = rgb_to_hsl(c);
        s >= 0.24 && l >= 0.24 && !is_muddy_yellow_olive(h, s, l)
    }) {
        return Some(sanitize_seed_rgb(clean));
    }
    Some(sanitize_seed_rgb(first))
}

/// 根据种子色与明暗模式生成净化的背景色相与饱和度（严格压制泥黄/暗棕底色发脏）。
fn sanitize_surface_hsl(seed_argb: u32, is_dark: bool) -> (f32, f32) {
    let r = ((seed_argb >> 16) & 0xFF) as u8;
    let g = ((seed_argb >> 8) & 0xFF) as u8;
    let b = (seed_argb & 0xFF) as u8;
    let (mut h, s, _l) = rgb_to_hsl(Rgb::new(r, g, b));
    if s < 0.12 {
        return (216.0, if is_dark { 0.24 } else { 0.18 });
    }
    let in_mud_band = (22.0..=96.0).contains(&h);
    let max_sat = if in_mud_band {
        if is_dark { 0.16 } else { 0.18 }
    } else if is_dark {
        0.32
    } else {
        0.26
    };
    if in_mud_band {
        // 避免低亮度泥黄/橄榄在深色大背景中显脏
        if h >= 54.0 {
            h = (h + (176.0 - h) * 0.45).rem_euclid(360.0);
        } else {
            h = h.min(28.0);
        }
    }
    let clamped_sat = (s * 0.48).clamp(0.10, max_sat);
    (h, clamped_sat)
}

/// 共享整窗底色、侧边栏与底栏半透明叠层，以及柔和的顶部微光。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceTierColors {
    pub sidebar_bg: RgbaColor,
    pub sidebar_border: RgbaColor,
    pub page_bg: RgbaColor,
    pub page_glow: RgbaColor,
    pub playerbar_bg: RgbaColor,
    pub playerbar_border: RgbaColor,
}

/// 保留动态专辑底色，通过黑白叠层形成侧边栏与底栏的明度层次。
pub fn compute_surface_tiers(palette: &DynamicPalette) -> SurfaceTierColors {
    let is_default = *palette == default_palette_for_scheme(palette.is_dark);
    let (page_bg, page_glow) = if is_default {
        if palette.is_dark {
            (
                RgbaColor::rgb(0.055, 0.090, 0.157),
                RgbaColor::new(0.25, 0.61, 1.0, 0.08),
            )
        } else {
            (
                RgbaColor::rgb(0.953, 0.969, 0.992),
                RgbaColor::new(0.15, 0.46, 0.88, 0.07),
            )
        }
    } else {
        let (h, s) = sanitize_surface_hsl(palette.seed_argb, palette.is_dark);
        if palette.is_dark {
            (
                hsl_to_rgba(h, s, 0.098, 1.0),
                hsl_to_rgba(h, (s * 1.65).clamp(0.24, 0.56), 0.44, 0.08),
            )
        } else {
            (
                hsl_to_rgba(h, (s * 0.85).min(0.22), 0.956, 1.0),
                hsl_to_rgba(h, (s * 1.40).clamp(0.18, 0.44), 0.56, 0.07),
            )
        }
    };
    let (sidebar_bg, sidebar_border, playerbar_bg, playerbar_border) = if palette.is_dark {
        (
            RgbaColor::new(0.0, 0.0, 0.0, 0.24),
            RgbaColor::new(1.0, 1.0, 1.0, 0.06),
            RgbaColor::new(1.0, 1.0, 1.0, 0.04),
            RgbaColor::new(1.0, 1.0, 1.0, 0.08),
        )
    } else {
        (
            RgbaColor::new(0.0, 0.0, 0.0, 0.045),
            RgbaColor::new(0.0, 0.0, 0.0, 0.07),
            RgbaColor::new(1.0, 1.0, 1.0, 0.56),
            RgbaColor::new(0.0, 0.0, 0.0, 0.09),
        )
    };
    SurfaceTierColors {
        sidebar_bg,
        sidebar_border,
        page_bg,
        page_glow,
        playerbar_bg,
        playerbar_border,
    }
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
    let clean_seed = sanitize_seed_rgb(seed);
    let theme = ThemeBuilder::with_source(clean_seed).build();
    let stops =
        std::array::from_fn(|i| rgb_to_rgba(scored_accents.get(i).copied().unwrap_or(seed), 1.0));
    let dark = build_dynamic_palette(clean_seed, &theme.schemes.dark, true, stops);
    let light = build_dynamic_palette(clean_seed, &theme.schemes.light, false, stops);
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

fn composite_over_opaque(foreground: RgbaColor, background: RgbaColor) -> RgbaColor {
    let alpha = foreground.a.clamp(0.0, 1.0);
    RgbaColor::rgb(
        background.r + (foreground.r - background.r) * alpha,
        background.g + (foreground.g - background.g) * alpha,
        background.b + (foreground.b - background.b) * alpha,
    )
}

fn build_dynamic_palette(
    seed: Rgb,
    scheme: &Scheme,
    is_dark: bool,
    fluid_stops: [RgbaColor; 4],
) -> DynamicPalette {
    let container_alpha = if is_dark { 0.94 } else { 0.95 };
    let tint_alpha = if is_dark { 0.14 } else { 0.08 };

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

/// 生成整窗共享不透明底色、表面分层与实色控件及菜单的动态 CSS 变量。
pub fn generate_palette_css(palette: &DynamicPalette) -> String {
    let tiers = compute_surface_tiers(palette);
    let sidebar_surface = composite_over_opaque(tiers.sidebar_bg, tiers.page_bg);
    let playerbar_surface = composite_over_opaque(tiers.playerbar_bg, tiers.page_bg);
    let container_high = composite_over_opaque(
        if palette.is_dark {
            RgbaColor::new(1.0, 1.0, 1.0, 0.035)
        } else {
            RgbaColor::new(0.0, 0.0, 0.0, 0.04)
        },
        playerbar_surface,
    );
    let secondary_base = if *palette == default_palette_for_scheme(palette.is_dark) {
        if palette.is_dark {
            blend_rgba(playerbar_surface, palette.accent, 0.24)
        } else {
            blend_rgba(sidebar_surface, palette.accent, 0.16)
        }
    } else if palette.is_dark {
        blend_rgba(playerbar_surface, palette.accent, 0.28)
    } else {
        blend_rgba(sidebar_surface, palette.accent, 0.18)
    };
    let secondary_container = RgbaColor::rgb(secondary_base.r, secondary_base.g, secondary_base.b);
    let (menu_hue, menu_saturation) = sanitize_surface_hsl(palette.seed_argb, palette.is_dark);
    let drawer_bg = RgbaColor::rgb(sidebar_surface.r, sidebar_surface.g, sidebar_surface.b);
    let menu_bg = hsl_to_rgba(
        menu_hue,
        (menu_saturation * 0.65).clamp(0.06, 0.16),
        0.105,
        1.0,
    );
    format!(
        ".hesper-window {{\n  --accent-bg-color: {};\n  --accent-fg-color: {};\n  --dialog-bg-color: {};\n  --dialog-fg-color: {};\n  --hesper-surface-tint: {};\n  --hesper-surface-container: {};\n  --hesper-surface-container-high: {};\n  --hesper-secondary-container: {};\n  --hesper-on-secondary-container: {};\n  --hesper-on-surface: {};\n  --hesper-on-surface-muted: {};\n  --hesper-page-bg: {};\n  --hesper-page-glow: {};\n  --hesper-sidebar-bg: {};\n  --hesper-sidebar-border: {};\n  --hesper-drawer-bg: {};\n  --hesper-playerbar-bg: {};\n  --hesper-playerbar-border: {};\n  --hesper-chrome-bg: {};\n  --hesper-menu-bg: {};\n}}\n",
        format_css_rgba(palette.accent),
        format_css_rgba(palette.on_accent),
        format_css_rgba(container_high),
        format_css_rgba(palette.lyric_active),
        format_css_rgba(palette.surface_tint),
        format_css_rgba(playerbar_surface),
        format_css_rgba(container_high),
        format_css_rgba(secondary_container),
        format_css_rgba(palette.lyric_active),
        format_css_rgba(palette.lyric_active),
        format_css_rgba(palette.lyric_bg_vocal),
        format_css_rgba(tiers.page_bg),
        format_css_rgba(tiers.page_glow),
        format_css_rgba(tiers.sidebar_bg),
        format_css_rgba(tiers.sidebar_border),
        format_css_rgba(drawer_bg),
        format_css_rgba(tiers.playerbar_bg),
        format_css_rgba(tiers.playerbar_border),
        format_css_rgba(playerbar_surface),
        format_css_rgba(menu_bg),
    )
}

pub(crate) fn page_background(palette: &DynamicPalette) -> RgbaColor {
    compute_surface_tiers(palette).page_bg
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
        self.apply_palettes(palette, palette);
    }

    pub(crate) fn apply_palettes(&self, palette: &DynamicPalette, playback: &DynamicPalette) {
        let mut css = generate_palette_css(palette);
        // A detail page can tint the window independently of the currently playing album.
        if playback != palette {
            css.push_str(&generate_palette_css(playback).replacen(
                ".hesper-window",
                ".hesper-window popover.hesper-offset-popover",
                1,
            ));
        }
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

/// 在顶层窗口维护 `.hesper-lang-zh` / `.hesper-lang-en` CSS class，用于精准适配中英文字体基线差异。
pub fn sync_window_language_class(window: &impl WidgetExt, lang: am_core::ResolvedLanguage) {
    match lang {
        am_core::ResolvedLanguage::ZhCn => {
            window.remove_css_class(LANG_CLASS_EN);
            window.add_css_class(LANG_CLASS_ZH);
        }
        am_core::ResolvedLanguage::En => {
            window.remove_css_class(LANG_CLASS_ZH);
            window.add_css_class(LANG_CLASS_EN);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};

    fn css_color(css: &str, variable: &str) -> RgbaColor {
        let prefix = format!("  {variable}: rgba(");
        let value = css
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .expect("CSS color variable")
            .trim_end_matches(");");
        let components: Vec<f32> = value
            .split(", ")
            .map(|component| component.parse().expect("numeric color component"))
            .collect();
        assert_eq!(components.len(), 4);
        RgbaColor::new(
            components[0] / 255.0,
            components[1] / 255.0,
            components[2] / 255.0,
            components[3],
        )
    }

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
    fn playback_background_keeps_neutrals_independent_of_theme() {
        let png = make_synthetic_png(32, 32, [0, 0, 0, 255], [255; 4]);
        let (pair, _) = extract_playback_artwork(&png).unwrap();
        let stops = pair.dark.fluid_stops;
        assert_eq!(stops, pair.light.fluid_stops);
        assert!(stops.contains(&RgbaColor::rgb(0.0, 0.0, 0.0)));
        assert!(stops.contains(&RgbaColor::rgb(1.0, 1.0, 1.0)));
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
        assert!(css.contains("--hesper-sidebar-bg:"));
        assert!(css.contains("--hesper-playerbar-bg:"));
        assert!(css.contains("--hesper-page-glow:"));
        assert!(css.contains("--hesper-menu-bg:"));

        // 默认暗色保留深海蓝/午夜靛青基调，叠层与底色合成后维持明度层次。
        let dark_tiers = compute_surface_tiers(&dark);
        assert!(
            dark_tiers.page_bg.b > dark_tiers.page_bg.r + 0.05,
            "default dark page_bg must be ocean indigo, got {:?}",
            dark_tiers.page_bg
        );
        let dark_sidebar = composite_over_opaque(dark_tiers.sidebar_bg, dark_tiers.page_bg);
        let dark_playerbar = composite_over_opaque(dark_tiers.playerbar_bg, dark_tiers.page_bg);
        let l_side = luminance(dark_sidebar.r, dark_sidebar.g, dark_sidebar.b);
        let l_page = luminance(
            dark_tiers.page_bg.r,
            dark_tiers.page_bg.g,
            dark_tiers.page_bg.b,
        );
        let l_bar = luminance(dark_playerbar.r, dark_playerbar.g, dark_playerbar.b);
        assert!(
            l_side < l_page && l_page < l_bar,
            "3-tier surfaces must separate strictly: sidebar({l_side}) < page({l_page}) < playerbar({l_bar})"
        );

        let light_tiers = compute_surface_tiers(&light);
        let light_sidebar = composite_over_opaque(light_tiers.sidebar_bg, light_tiers.page_bg);
        let light_playerbar = composite_over_opaque(light_tiers.playerbar_bg, light_tiers.page_bg);
        let ll_side = luminance(light_sidebar.r, light_sidebar.g, light_sidebar.b);
        let ll_page = luminance(
            light_tiers.page_bg.r,
            light_tiers.page_bg.g,
            light_tiers.page_bg.b,
        );
        let ll_bar = luminance(light_playerbar.r, light_playerbar.g, light_playerbar.b);
        assert!(
            ll_side < ll_page && ll_page < ll_bar,
            "light 3-tier surfaces must separate strictly: sidebar({ll_side}) < page({ll_page}) < playerbar({ll_bar})"
        );

        let tinted = palette_pair_from_seed(Rgb::new(190, 48, 94), &[]);
        for palette in [&dark, &light, &tinted.dark, &tinted.light] {
            let tiers = compute_surface_tiers(palette);
            let css = generate_palette_css(palette);
            if palette.is_dark {
                assert_eq!(tiers.sidebar_bg, RgbaColor::new(0.0, 0.0, 0.0, 0.24));
                assert_eq!(tiers.playerbar_bg, RgbaColor::new(1.0, 1.0, 1.0, 0.04));
                assert_eq!(tiers.sidebar_border, RgbaColor::new(1.0, 1.0, 1.0, 0.06));
                assert_eq!(tiers.playerbar_border, RgbaColor::new(1.0, 1.0, 1.0, 0.08));
            } else {
                assert_eq!(tiers.sidebar_bg, RgbaColor::new(0.0, 0.0, 0.0, 0.045));
                assert_eq!(tiers.playerbar_bg, RgbaColor::new(1.0, 1.0, 1.0, 0.56));
                assert_eq!(tiers.sidebar_border, RgbaColor::new(0.0, 0.0, 0.0, 0.07));
                assert_eq!(tiers.playerbar_border, RgbaColor::new(0.0, 0.0, 0.0, 0.09));
            }
            assert!((0.06..=0.09).contains(&tiers.page_glow.a));

            let page = css_color(&css, "--hesper-page-bg");
            assert_eq!(page.a, 1.0);
            assert!(!css.contains("--hesper-page-alpha"));

            let container = composite_over_opaque(tiers.playerbar_bg, tiers.page_bg);
            assert!(css.contains(&format!(
                "--hesper-surface-container: {};",
                format_css_rgba(container)
            )));
            for variable in [
                "--hesper-surface-container",
                "--hesper-surface-container-high",
                "--hesper-secondary-container",
                "--hesper-chrome-bg",
            ] {
                assert_eq!(css_color(&css, variable).a, 1.0, "{variable}");
            }
            let drawer = css_color(&css, "--hesper-drawer-bg");
            assert_eq!(drawer.a, 1.0);
            let menu = css_color(&css, "--hesper-menu-bg");
            assert_eq!(menu.a, 1.0);
            assert!(luminance(menu.r, menu.g, menu.b) < 0.14);
            assert!(menu.r.max(menu.g).max(menu.b) - menu.r.min(menu.g).min(menu.b) < 0.04);
        }
        assert_ne!(
            css_color(&generate_palette_css(&dark), "--hesper-menu-bg"),
            css_color(&generate_palette_css(&tinted.dark), "--hesper-menu-bg")
        );
    }

    #[test]
    fn muddy_yellow_olive_cover_is_sanitized_and_keeps_three_clean_tiers() {
        // 纯浑浊暗黄/橄榄绿封面
        let png = make_synthetic_png(128, 128, [118, 108, 42, 255], [78, 72, 32, 255]);
        let pair = extract_palette_pair_from_image_bytes(&png).expect("extract muddy cover");
        let tiers = compute_surface_tiers(&pair.dark);
        let (_, s_page, l_page) = srgb_to_hsl(tiers.page_bg.r, tiers.page_bg.g, tiers.page_bg.b);
        assert!(
            s_page <= 0.34 && l_page <= 0.14,
            "dynamic dark page_bg must cap saturation & lightness: s={s_page}, l={l_page}"
        );
        let sidebar = composite_over_opaque(tiers.sidebar_bg, tiers.page_bg);
        let playerbar = composite_over_opaque(tiers.playerbar_bg, tiers.page_bg);
        assert_ne!(sidebar, tiers.page_bg);
        assert_ne!(tiers.page_bg, playerbar);
        assert!(
            luminance(sidebar.r, sidebar.g, sidebar.b)
                < luminance(tiers.page_bg.r, tiers.page_bg.g, tiers.page_bg.b)
                && luminance(tiers.page_bg.r, tiers.page_bg.g, tiers.page_bg.b)
                    < luminance(playerbar.r, playerbar.g, playerbar.b)
        );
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
