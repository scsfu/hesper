//! `material-colors 0.5.0` 封面取色、动态 CSS Provider 管理与 `LyricsView` 色板同步。

use std::cell::RefCell;
use std::io::Cursor;

use am_core::{DynamicPalette, RgbaColor};
use am_lyrics::LyricsView;
use gtk4 as gtk;
use gtk4::{gdk, prelude::*};
use image::{DynamicImage, ImageReader};
use material_colors::color::Rgb;
use material_colors::dynamic_color::Variant;
use material_colors::hct::Hct;
use material_colors::quantize::{Quantizer, QuantizerCelebi};
use material_colors::scheme::Scheme;
use material_colors::score::Score;
use material_colors::theme::ThemeBuilder;

pub const THEME_CLASS_DARK: &str = "hesper-dark";
pub const THEME_CLASS_LIGHT: &str = "hesper-light";
pub const LANG_CLASS_ZH: &str = "hesper-lang-zh";
pub const LANG_CLASS_EN: &str = "hesper-lang-en";

const MAX_QUANTIZE_DIMENSION: u32 = 128;
const MAX_THUMBNAIL_PX: u32 = crate::ARTIST_HERO_THUMBNAIL_PX;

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
    pub(crate) letterbox_inset: f32,
    bands: [(f32, f32); LUMINANCE_BANDS],
}

// Sample a few columns per row on the decoder thread. A fade to black,
// one-sided shadow or dark scene without clear edges isn't a letterbox.
fn letterbox_inset(rgba: &image::RgbaImage) -> f32 {
    let (width, height) = rgba.dimensions();
    if height < 24 || width <= height {
        return 0.0;
    }
    let step = (width / 48).max(1) as usize;
    let black = |y: &u32| {
        (0..width).step_by(step).all(|x| {
            let [r, g, b, a] = rgba.get_pixel(x, *y).0;
            a >= 250 && r.max(g).max(b) <= 8
        })
    };
    let limit = height / 3;
    let top = (0..limit).take_while(black).count() as u32;
    if top < height / 16 || top == limit {
        return 0.0;
    }
    let bottom = (height - limit..height).rev().take_while(black).count() as u32;
    if top.abs_diff(bottom) > (height / 100).max(1) || bottom == limit {
        return 0.0;
    }
    top.min(bottom) as f32 / height as f32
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
            letterbox_inset: letterbox_inset(rgba),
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
        inset: f32,
    ) -> f32 {
        let (cover_height, crop_top) = if inset > 0.0 {
            let crop = crate::artwork::letterboxed_crop(width, height, self.aspect_ratio, inset);
            (crop.height, crop.top)
        } else {
            let cover = (height + overscan).max(width / self.aspect_ratio);
            let top = crate::artwork::vertical_cover_top(
                cover - height,
                focal_y.clamp(0.0, 1.0),
                overscan,
                progress * overscan,
            );
            (cover, top)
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
    let size = target_px.clamp(16, MAX_THUMBNAIL_PX);
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let decoded = reader.decode().ok()?;
    if decoded.width() == 0 || decoded.height() == 0 {
        return None;
    }
    let palette = extract_palette
        .then(|| extract_theme(&decoded, target_px == crate::ARTIST_HERO_THUMBNAIL_PX).ok())
        .flatten();
    let resized = if decoded.width() <= size && decoded.height() <= size {
        decoded
    } else {
        decoded.resize(size, size, image::imageops::FilterType::CatmullRom)
    };
    let rgba = resized.into_rgba8();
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
        static PAIR: std::sync::LazyLock<PalettePair> = std::sync::LazyLock::new(|| {
            let mut pair =
                palette_pair_with_ink(Rgb::new(66, 133, 244), &[], Rgb::new(239, 239, 239));
            let stops = DynamicPalette::default_dark().fluid_stops;
            pair.dark.fluid_stops = stops;
            pair.light.fluid_stops = stops;
            pair
        });
        PAIR.clone()
    }
}

pub fn default_palette_for_scheme(is_dark: bool) -> DynamicPalette {
    PalettePair::default().for_scheme(is_dark).clone()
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
    let mut pair = extract_theme(decoded, false)?;
    let stops = crate::auto_palette::dominant(decoded);
    pair.dark.fluid_stops = stops;
    pair.light.fluid_stops = stops;
    Ok(pair)
}

const NEUTRAL_ARTIST_SEED: Rgb = Rgb::new(128, 128, 128);

pub(crate) fn neutral_artist_palette(is_dark: bool) -> DynamicPalette {
    static NEUTRAL: std::sync::LazyLock<PalettePair> =
        std::sync::LazyLock::new(|| palette_pair_from_seed(NEUTRAL_ARTIST_SEED, &[]));
    NEUTRAL.for_scheme(is_dark).clone()
}

// Detail thumbnails need only the theme. Avoid clustering them for Isolation.
fn extract_theme(decoded: &DynamicImage, artist: bool) -> Result<PalettePair, PaletteError> {
    if decoded.width() == 0 || decoded.height() == 0 {
        return Err(PaletteError::EmptyImage);
    }

    let downscaled = decoded.thumbnail(MAX_QUANTIZE_DIMENSION, MAX_QUANTIZE_DIMENSION);
    let rgba = downscaled.into_rgba8();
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

    // A monochrome photo can have a few colored pixels from JPEG noise.
    // Ignore near-black letterboxing when estimating the colored fraction.
    if artist {
        let mut visible = 0;
        let mut colored = 0;
        for pixel in pixels {
            let high = pixel.red.max(pixel.green).max(pixel.blue);
            let low = pixel.red.min(pixel.green).min(pixel.blue);
            if high > 16 && low < 240 {
                visible += 1;
                colored += i32::from(high - low > 12);
            }
        }
        if colored * 50 <= visible {
            return Ok(palette_pair_from_seed(NEUTRAL_ARTIST_SEED, &[]));
        }
    }
    let quant = QuantizerCelebi::quantize(pixels, 128);
    // Preserve Score's default blue fallback for playback and collections.
    let fallback = artist.then_some(NEUTRAL_ARTIST_SEED);
    let seed = Score::score(&quant.color_to_count, None, fallback, None)[0];
    Ok(palette_pair_from_seed(seed, &[]))
}

/// 应用窗口直接映射 TonalSpot 表面角色。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceTierColors {
    pub sidebar_bg: RgbaColor,
    pub sidebar_border: RgbaColor,
    pub page_bg: RgbaColor,
    pub page_glow: RgbaColor,
    pub playerbar_bg: RgbaColor,
    pub playerbar_border: RgbaColor,
}

fn surface_schemes(seed: Rgb) -> material_colors::theme::Schemes {
    // TonalSpot adds chroma even to a perfectly gray source.
    let variant = if seed.red == seed.green && seed.green == seed.blue {
        Variant::Monochrome
    } else {
        Variant::TonalSpot
    };
    ThemeBuilder::with_source(seed)
        .variant(variant)
        .build()
        .schemes
}

fn scheme_for(palette: &DynamicPalette) -> Scheme {
    let pair = surface_schemes(Rgb::from_u32(palette.seed_argb));
    if palette.is_dark {
        pair.dark
    } else {
        pair.light
    }
}

pub fn compute_surface_tiers(palette: &DynamicPalette) -> SurfaceTierColors {
    surface_tiers(&scheme_for(palette))
}

fn surface_tiers(scheme: &Scheme) -> SurfaceTierColors {
    SurfaceTierColors {
        sidebar_bg: rgb_to_rgba(scheme.surface_container_low, 1.0),
        sidebar_border: rgb_to_rgba(scheme.outline_variant, 1.0),
        page_bg: rgb_to_rgba(scheme.surface, 1.0),
        page_glow: rgb_to_rgba(scheme.surface, 0.0),
        playerbar_bg: rgb_to_rgba(scheme.surface_container, 1.0),
        playerbar_border: rgb_to_rgba(scheme.outline_variant, 1.0),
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
    // SPlayer-Next 4f6dab8e derives --s-cover from the gamut-mapped cover
    // base. Keep the original seed for all non-lyric Material surface roles.
    let source = Hct::new(seed);
    let base = Hct::from(
        source.get_hue(),
        source.get_chroma().clamp(12.0, 64.0),
        source.get_tone().clamp(28.0, 72.0),
    );
    let ink = Hct::from(
        base.get_hue(),
        (base.get_chroma() * 0.48).clamp(14.0, 30.0),
        88.0,
    );
    palette_pair_with_ink(seed, scored_accents, Rgb::from(ink))
}

fn palette_pair_with_ink(seed: Rgb, scored_accents: &[Rgb], ink: Rgb) -> PalettePair {
    let schemes = surface_schemes(seed);
    let stops =
        std::array::from_fn(|i| rgb_to_rgba(scored_accents.get(i).copied().unwrap_or(seed), 1.0));
    let dark = build_dynamic_palette(seed, &schemes.dark, true, stops, ink);
    let light = build_dynamic_palette(seed, &schemes.light, false, stops, ink);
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

fn build_dynamic_palette(
    seed: Rgb,
    scheme: &Scheme,
    is_dark: bool,
    fluid_stops: [RgbaColor; 4],
    ink: Rgb,
) -> DynamicPalette {
    DynamicPalette {
        seed_argb: seed.as_argb_u32(),
        is_dark,
        accent: rgb_to_rgba(scheme.primary, 1.0),
        on_accent: rgb_to_rgba(scheme.on_primary, 1.0),
        surface_tint: rgb_to_rgba(scheme.surface_tint, 1.0),
        surface_container: rgb_to_rgba(scheme.surface_container, 1.0),
        lyric_active: rgb_to_rgba(ink, 1.0),
        lyric_inactive: rgb_to_rgba(ink, 0.20),
        lyric_bg_vocal: rgb_to_rgba(ink, 0.34),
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
    palette_css(palette, palette)
}

fn write_surface_roles(css: &mut String, ui: &Scheme, track: &Scheme) {
    use std::fmt::Write;
    for (name, color) in [
        ("accent-bg-color", ui.primary),
        ("accent-fg-color", ui.on_primary),
        ("dialog-bg-color", ui.surface_container_high),
        ("dialog-fg-color", ui.on_surface),
        ("hesper-surface-tint", ui.surface_tint),
        ("hesper-surface", ui.surface),
        (
            "hesper-surface-container-lowest",
            ui.surface_container_lowest,
        ),
        ("hesper-surface-container-low", ui.surface_container_low),
        ("hesper-surface-container", ui.surface_container),
        ("hesper-surface-container-high", ui.surface_container_high),
        (
            "hesper-surface-container-highest",
            ui.surface_container_highest,
        ),
        ("hesper-secondary-container", ui.secondary_container),
        ("hesper-on-secondary-container", ui.on_secondary_container),
        ("hesper-on-surface", ui.on_surface),
        ("hesper-on-surface-muted", ui.on_surface_variant),
        ("hesper-outline", ui.outline),
        ("hesper-outline-variant", ui.outline_variant),
        ("hesper-drawer-bg", ui.surface_container_low),
        ("hesper-chrome-bg", ui.surface_container),
        ("hesper-menu-bg", ui.surface_container_high),
        // Dark primary tone 20 pairs with the cover foreground (tone 88).
        ("hesper-offset-bg", track.on_primary),
    ] {
        writeln!(
            css,
            "  --{name}: {};",
            format_css_rgba(rgb_to_rgba(color, 1.0))
        )
        .unwrap();
    }
}

fn palette_css(palette: &DynamicPalette, playback: &DynamicPalette) -> String {
    use std::fmt::Write;
    let schemes = surface_schemes(Rgb::from_u32(palette.seed_argb));
    let ui = if palette.is_dark {
        &schemes.dark
    } else {
        &schemes.light
    };
    let track = if palette.seed_argb == playback.seed_argb {
        schemes
    } else {
        surface_schemes(Rgb::from_u32(playback.seed_argb))
    };
    let tiers = surface_tiers(ui);
    let mut css = String::from(".hesper-window {\n");
    write_surface_roles(&mut css, ui, &track.dark);
    for (name, color) in [
        ("page-bg", tiers.page_bg),
        ("page-glow", tiers.page_glow),
        ("sidebar-bg", tiers.sidebar_bg),
        ("sidebar-border", tiers.sidebar_border),
        ("playerbar-bg", tiers.playerbar_bg),
        ("playerbar-border", tiers.playerbar_border),
        ("lyric-active", playback.lyric_active),
    ] {
        writeln!(css, "  --hesper-{name}: {};", format_css_rgba(color)).unwrap();
    }
    css.push_str("}\n");

    // The artist content is always on a dark canvas. Limit dark roles to
    // its subtree so the dock, sidebar and other pages keep their own theme.
    if !palette.is_dark {
        css.push_str(".hesper-window .hesper-artist-stage {\n");
        write_surface_roles(&mut css, &schemes.dark, &track.dark);
        css.push_str("}\n");
    }

    // The dock is painted on the visible page's surface. Only fullscreen
    // lyrics use the playing artwork independently of navigation.
    for (selector, dark, scheme) in [
        ("hesper-quality-button", palette.is_dark, ui),
        ("hesper-lyrics-quality-badge", true, &track.dark),
    ] {
        // Status ink stays opaque and independent of the artwork. CSS derives
        // the outline and hover state layer from the same foreground.
        let (on_amber, on_red) = if dark {
            (Rgb::new(255, 221, 140), Rgb::new(255, 193, 188))
        } else {
            (Rgb::new(113, 71, 0), Rgb::new(153, 30, 37))
        };
        if selector == "hesper-quality-button" {
            css.push_str(".hesper-window .hesper-player-bar,\n");
        }
        writeln!(css, ".hesper-window menubutton.{selector} {{").unwrap();
        for (role, color) in [
            ("ink", scheme.on_surface_variant),
            ("outline", scheme.outline_variant),
            ("on-warning", on_amber),
            ("on-error", on_red),
        ] {
            let rgba = format_css_rgba(rgb_to_rgba(color, 1.0));
            writeln!(css, "  --quality-{role}: {rgba};").unwrap();
        }
        css.push_str("}\n");
    }
    css
}

/// The artist stage uses the dark role even under light window chrome.
pub(crate) fn page_surfaces(palette: &DynamicPalette) -> (RgbaColor, RgbaColor) {
    let schemes = surface_schemes(Rgb::from_u32(palette.seed_argb));
    let page = if palette.is_dark {
        &schemes.dark
    } else {
        &schemes.light
    };
    (
        rgb_to_rgba(page.surface, 1.0),
        rgb_to_rgba(schemes.dark.surface, 1.0),
    )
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
        let css = palette_css(palette, playback);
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
    fn thumbnail_preserves_source_crop_and_caps_rgba_allocation() {
        for (w, h, target, expected) in [
            (500, 500, 384, (384, 384)),
            (640, 360, 640, (640, 360)),
            (800, 459, 704, (704, 404)),
            (64, 64, 128, (64, 64)),
            (1440, 720, crate::ARTIST_HERO_THUMBNAIL_PX, (1440, 720)),
            (1600, 800, u32::MAX, (1440, 720)),
        ] {
            let encoded = make_synthetic_png(w, h, [255; 4], [0, 0, 0, 255]);
            let (image, palette) =
                decode_thumbnail_rgba_with_palette(&encoded, target, false).unwrap();
            assert_eq!((image.width, image.height), expected);
            assert_eq!(image.pixels.len(), (expected.0 * expected.1 * 4) as usize);
            assert!(palette.is_none());
        }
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
        assert_eq!(dark.lyric_active, rgb_to_rgba(Rgb::new(239, 239, 239), 1.0));
        assert_eq!(light.lyric_active, dark.lyric_active);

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

        let seed = Rgb::new(118, 108, 42);
        let pair = palette_pair_from_seed(seed, &[]);
        let expected = ThemeBuilder::with_source(seed)
            .variant(Variant::TonalSpot)
            .build();
        for (palette, scheme) in [
            (&pair.dark, expected.schemes.dark),
            (&pair.light, expected.schemes.light),
        ] {
            let css = generate_palette_css(palette);
            assert_eq!(palette.seed_argb, seed.as_argb_u32());
            let ink = palette.lyric_active;
            let rgb = Rgb::new(
                (ink.r * 255.0).round() as u8,
                (ink.g * 255.0).round() as u8,
                (ink.b * 255.0).round() as u8,
            );
            let hct = Hct::new(rgb);
            assert!((hct.get_tone() - 88.0).abs() < 0.3);
            assert!((hct.get_chroma() - Hct::new(seed).get_chroma() * 0.48).abs() < 1.0);
            assert_eq!(palette.lyric_inactive, rgb_to_rgba(rgb, 0.20));
            assert_eq!(palette.lyric_bg_vocal, rgb_to_rgba(rgb, 0.34));
            for (variable, color) in [
                ("--hesper-page-bg", scheme.surface),
                ("--hesper-sidebar-bg", scheme.surface_container_low),
                ("--hesper-playerbar-bg", scheme.surface_container),
                ("--hesper-outline", scheme.outline),
                ("--hesper-on-surface", scheme.on_surface),
                ("--accent-bg-color", scheme.primary),
                ("--accent-fg-color", scheme.on_primary),
            ] {
                assert_eq!(css_color(&css, variable), rgb_to_rgba(color, 1.0));
            }
        }
        // The dock follows the visible surface while lyrics follow playback.
        let css = palette_css(&light, &pair.light);
        let (dock, lyrics) = css
            .split_once("menubutton.hesper-lyrics-quality-badge")
            .unwrap();
        for (rules, scheme) in [
            (dock, surface_schemes(Rgb::from_u32(light.seed_argb)).light),
            (lyrics, expected.schemes.dark),
        ] {
            for (role, color) in [
                ("--quality-ink", scheme.on_surface_variant),
                ("--quality-outline", scheme.outline_variant),
            ] {
                assert_eq!(css_color(rules, role), rgb_to_rgba(color, 1.0));
            }
        }
        assert_eq!(
            css_color(&css, "--hesper-lyric-active"),
            pair.dark.lyric_active
        );
        assert_eq!(
            css_color(&css, "--hesper-offset-bg"),
            rgb_to_rgba(expected.schemes.dark.on_primary, 1.0)
        );
    }

    #[test]
    fn loading_live_badges_follow_the_visible_bar_even_with_warm_playback_artwork() {
        use gtk::subclass::prelude::ObjectSubclassIsExt;
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let bar = crate::player_bar::HesperPlayerBar::new();
            let host = gtk::Window::builder().child(&bar).build();
            host.add_css_class("hesper-window");
            let manager = DynamicCssManager::new();
            let cold = palette_pair_from_seed(Rgb::new(36, 94, 192), &[]);
            let warm = palette_pair_from_seed(Rgb::new(245, 111, 22), &[]);
            let track_id = am_core::live_track_id("ra.new");
            let loading = am_core::PlaybackSnapshot {
                current_track: Some(am_core::TrackMetadata {
                    track_id: track_id.clone(),
                    title: "Station".into(),
                    artist: String::new(),
                    album: String::new(),
                    codec: "LIVE".into(),
                    sample_rate_hz: 0,
                    bit_depth: 0,
                    channels: 0,
                    duration_ms: 0,
                }),
                state: am_core::PlaybackState::PreBuffering {
                    track_id,
                    buffered_bytes: 0,
                    target_bytes: 0,
                },
                ..Default::default()
            };
            for dark in [true, false] {
                let palette = cold.for_scheme(dark);
                manager.apply_palettes(palette, warm.for_scheme(dark));
                sync_window_theme_class(&host, dark);
                host.present();
                bar.allocate(1200, 86, -1, None);
                bar.bind_snapshot(&loading);
                let imp = bar.imp();
                let quality = bar.quality_menu_button();
                assert!(quality.has_css_class("hesper-quality-neutral"));
                assert_eq!(bar.compact_badge_text(), am_core::tr("Audio"));
                let scheme = surface_schemes(Rgb::from_u32(palette.seed_argb));
                let expected = if dark { scheme.dark } else { scheme.light }.on_surface_variant;
                for label in [&*imp.live_label, &*imp.badge_label] {
                    let c = label.color();
                    let rgb = [c.red(), c.green(), c.blue()].map(|v| (v * 255.).round() as u8);
                    assert_eq!(c.alpha(), 1.0);
                    assert_eq!(
                        Rgb::new(rgb[0], rgb[1], rgb[2]),
                        expected,
                        "{} {:?}",
                        label.label(),
                        label.parent().unwrap().css_classes()
                    );
                }
            }
            gtk::style_context_remove_provider_for_display(&bar.display(), &manager.provider);
            host.close();
        });
    }

    #[test]
    fn quality_status_colors_are_independent_of_artwork() {
        for seed in [
            Rgb::new(246, 189, 65),
            Rgb::new(118, 108, 42),
            Rgb::new(36, 94, 192),
        ] {
            let pair = palette_pair_from_seed(seed, &[]);
            for palette in [&pair.light, &pair.dark] {
                let css = generate_palette_css(palette);
                let (dock, lyrics) = css
                    .split_once("menubutton.hesper-lyrics-quality-badge")
                    .unwrap();
                for (rules, dark) in [(dock, palette.is_dark), (lyrics, true)] {
                    let (amber, red) = if dark {
                        (Rgb::new(255, 221, 140), Rgb::new(255, 193, 188))
                    } else {
                        (Rgb::new(113, 71, 0), Rgb::new(153, 30, 37))
                    };
                    assert_eq!(
                        css_color(rules, "--quality-on-warning"),
                        rgb_to_rgba(amber, 1.0)
                    );
                    assert_eq!(
                        css_color(rules, "--quality-on-error"),
                        rgb_to_rgba(red, 1.0)
                    );
                }
            }
        }
    }

    #[test]
    fn lyrics_quality_badge_keeps_its_ink_without_a_popover() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let badge = gtk::MenuButton::new();
            badge.set_css_classes(&[
                "flat",
                "hesper-lyrics-quality-badge",
                "hesper-quality-neutral",
            ]);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            row.add_css_class("ink-sample");
            badge.set_child(Some(&row));

            // Reproduce Adwaita's disabled filter even on other host themes.
            let theme = gtk::CssProvider::new();
            theme.load_from_string(
                ".badge-test menubutton.flat > button:disabled:not(:checked) { filter: opacity(30%); }
                 .badge-test .ink-sample { background-color: currentColor; }",
            );
            gtk::style_context_add_provider_for_display(
                &badge.display(),
                &theme,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
            let win = gtk::Window::builder().child(&badge).opacity(0.0).build();
            win.add_css_class("badge-test");
            win.present();
            badge.allocate(80, 32, -1, None);
            let button = badge.first_child().unwrap();
            assert!(!button.is_sensitive());

            // Include the button's filter and sample solid ink without glyph antialiasing.
            let snapshot = gtk::Snapshot::new();
            badge.snapshot_child(&button, &snapshot);
            let mut pixel = gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, 1, 1).unwrap();
            {
                let cr = gtk::cairo::Context::new(&pixel).unwrap();
                let center = row.compute_bounds(&badge).unwrap().center();
                cr.translate(-f64::from(center.x()), -f64::from(center.y()));
                snapshot.to_node().unwrap().draw(&cr);
            }
            win.close();
            gtk::style_context_remove_provider_for_display(&badge.display(), &theme);
            let alpha = pixel.data().unwrap()[0];
            assert!(
                alpha.abs_diff(153) <= 1,
                "expected 60% ink, got {alpha}/255"
            );
        });
    }

    #[test]
    fn quality_badges_render_independent_outlines_fills_and_foregrounds() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let css = DynamicCssManager::new();
            let palette = palette_pair_from_seed(Rgb::new(118, 108, 42), &[]).light;
            // Paint the row's foreground as a solid strip to avoid glyph antialiasing.
            let rules = generate_palette_css(&palette)
                + ".hesper-window menubutton > button { transition: none; }
                   .ink-sample { background-color: currentColor; }";
            css.provider.load_from_string(&rules);
            let badge = gtk::MenuButton::new();
            badge.set_popover(Some(&gtk::Popover::new()));
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            row.add_css_class("ink-sample");
            row.set_hexpand(true);
            row.set_valign(gtk::Align::Center);
            row.set_height_request(4);
            badge.set_child(Some(&row));
            let win = gtk::Window::builder().child(&badge).build();
            win.add_css_class("hesper-window");
            win.present();
            let button = badge.first_child().unwrap();
            let sample = || {
                row.queue_draw();
                let snapshot = gtk::Snapshot::new();
                badge.snapshot_child(&button, &snapshot);
                let bounds = button.compute_bounds(&badge).unwrap();
                let mut image =
                    gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 1, badge.height())
                        .unwrap();
                {
                    let cr = gtk::cairo::Context::new(&image).unwrap();
                    cr.translate(-f64::from(bounds.center().x()), -f64::from(bounds.y()));
                    snapshot.to_node().unwrap().draw(&cr);
                }
                let data = image.data().unwrap();
                let pixels = data.as_chunks::<4>().0;
                [0, 1, bounds.height() as usize / 2]
                    .map(|i| u32::from_ne_bytes(pixels[i]).to_be_bytes())
            };
            for (surface, alpha) in [
                ("hesper-quality-button", 1.0),
                ("hesper-lyrics-quality-badge", 0.60),
            ] {
                for tone in ["neutral", "ok", "warning", "error"] {
                    badge.set_css_classes(&["flat", surface, &format!("hesper-quality-{tone}")]);
                    badge.allocate(80, 32, -1, None);
                    button.unset_state_flags(gtk::StateFlags::PRELIGHT);
                    let [border, idle, foreground] = sample();
                    button.set_state_flags(gtk::StateFlags::PRELIGHT, false);
                    let [highlight, hover, hover_foreground] = sample();
                    let ink = button.color();
                    let alpha_byte = |alpha: f32| (alpha * 255.0).round() as u8;
                    let case = format!(
                        "{surface} {tone} idle {border:?}/{idle:?} hover {highlight:?}/{hover:?}"
                    );
                    assert_eq!(idle, [0; 4], "{case}");
                    // The hover fill sits under the foreground and stops inside the outline.
                    for ([a, r, g, b], expected) in [
                        (border, 0.30),
                        (highlight, 0.60),
                        (hover, 0.04),
                        (foreground, alpha),
                        (hover_foreground, alpha + (1.0 - alpha) * 0.04),
                    ] {
                        assert!(
                            a.abs_diff(alpha_byte(expected)) <= 1,
                            "{case}: {a} vs {expected}"
                        );
                        let rgb = [ink.red(), ink.green(), ink.blue()];
                        for (channel, color) in [r, g, b].into_iter().zip(rgb) {
                            assert!(
                                (f32::from(channel) - color * f32::from(a)).abs() <= 2.0,
                                "{case}"
                            );
                        }
                    }
                }
            }
            win.close();
            gtk::style_context_remove_provider_for_display(&badge.display(), &css.provider);
        });
    }

    #[test]
    fn artist_framing_removes_only_paired_black_bars_at_source_resolution() {
        let profile = |top: u32, end: u32| {
            let image = image::RgbaImage::from_fn(320, 180, |_, y| {
                let level = if (top..end).contains(&y) { 24 } else { 0 };
                image::Rgba([level, level, level, 255])
            });
            ArtworkLuminance::from_rgba(&image).letterbox_inset
        };
        assert_eq!(profile(47, 133), 47.0 / 180.0);
        assert_eq!(profile(0, 180), 0.0);
        assert_eq!(profile(47, 180), 0.0);
        assert_eq!(profile(0, 0), 0.0);
    }

    #[test]
    fn artist_thumbnail_keeps_grays_neutral_and_scores_colored_preview_frames() {
        let from_hero = |png: &[u8]| {
            decode_thumbnail_rgba_with_palette(png, crate::ARTIST_HERO_THUMBNAIL_PX, true)
                .unwrap()
                .1
                .unwrap()
        };
        for gray in [
            [0, 0, 0, 255],
            [26, 24, 17, 255],
            [147, 142, 145, 255],
            [255; 4],
        ] {
            let pair = from_hero(&make_synthetic_png(128, 72, [0, 0, 0, 255], gray));
            assert_eq!(pair.dark, neutral_artist_palette(true));
            let css = generate_palette_css(&pair.light);
            let (_, stage) = css
                .split_once(".hesper-window .hesper-artist-stage")
                .unwrap();
            for role in [
                "--hesper-surface-tint",
                "--hesper-secondary-container",
                "--hesper-on-surface",
            ] {
                let color = css_color(stage, role);
                assert_eq!(color.r, color.g);
                assert_eq!(color.g, color.b);
            }
            assert!(css_color(stage, "--hesper-on-surface").r > 0.8);
            assert!(css_color(&css, "--hesper-on-surface").r < 0.3);
        }

        let preview = make_synthetic_png(128, 72, [0, 0, 0, 255], [198, 65, 106, 255]);
        let pair = from_hero(&preview);
        assert_eq!(pair.dark.seed_argb, Rgb::new(198, 65, 106).as_argb_u32());
    }

    #[test]
    fn score_selects_unmodified_seed_or_its_own_fallback() {
        for gray in [0, 64, 128, 255] {
            let pixel = [gray, gray, gray, 255];
            let png = make_synthetic_png(32, 32, pixel, pixel);
            assert_eq!(
                extract_palette_pair_from_image_bytes(&png)
                    .unwrap()
                    .dark
                    .seed_argb,
                0xff4285f4
            );
        }
        let olive = [118, 108, 42, 255];
        let png = make_synthetic_png(32, 32, olive, olive);
        assert_eq!(
            extract_palette_pair_from_image_bytes(&png)
                .unwrap()
                .dark
                .seed_argb,
            0xff766c2a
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
