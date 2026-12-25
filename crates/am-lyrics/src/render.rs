//! GTK4 GSK 240Hz 纯原生歌词渲染管线（零 `GskGLShader`、零热路径 CSS 查询）。
//!
//! 特性：
//! - `Screen`（暗色）/ `Multiply`（亮色）原生 `gsk::BlendMode` 混合通道；
//! - 顶底各 11 个采样点的平滑渐隐遮罩（Unsynced 按 `scroll_y` 动态引入，纯音乐占位跳过）；
//! - 逐词/逐字素簇独立单元亚像素平移（`f32` `snapshot.translate`）、连续扫光波前（`push_mask(Alpha)`）、
//!   `gsk::Shadow` 柔和辉光、以及确定性双层亮度交叉淡出；
//! - 严密内扩裁剪景深 `push_blur`，悬停或手动滚动时平滑消退。

use std::time::Instant;

use am_core::{DynamicPalette, RgbaColor};
use gtk4 as gtk;
use gtk4::{gdk, graphene, gsk, prelude::*};

use crate::interlude::InterludeDotsSnapshot;
use crate::layout_engine::{
    BlurCacheKey, CachedLineVisuals, CharUnit, GlyphTexture, LINE_PAD_EM, LineAnimEntry,
    LyricsLayoutEngine, WordUnit, narrow_edge_fade_px,
};
use crate::timeline::ProcessedLine;
use crate::word_anim::{DEFAULT_WORD_FADE_WIDTH, WordCharTransform, compute_line_wave_pos};

/// GTK4 `GskBlurNode` 半径约等价于 `2σ`（是 CSS `filter: blur(σ)` 强度的 1/2），因此需乘以 2.0 还原。
const GTK_BLUR_RADIUS_SCALE: f32 = 2.0;
const MAX_GTK_BLUR_RADIUS_PX: f32 = 12.0;
const REDUCED_GTK_BLUR_RADIUS_PX: f32 = 3.0;
const MAX_BLUR_HALO_PX: f32 = 24.0;
/// GTK4 `gsk::Shadow` 同样采用 `2σ` 半径定义，对标 CSS `text-shadow` 需乘以 2.0。
const GTK_SHADOW_RADIUS_SCALE: f32 = 2.0;
/// 活跃正在扫光 / 已唱亮词的克制环境辉光强度与 CSS 半径（em）。
const AMBIENT_GLOW_ALPHA: f32 = 0.24;
const AMBIENT_GLOW_RADIUS_EM: f32 = 0.28;
const MAIN_ALPHA_INACTIVE: f32 = 0.20;
const MAIN_ALPHA_SUNG: f32 = 0.85;
const MAIN_ALPHA_UNSUNG: f32 = 0.34;
const MAX_BLUR_BAKES_PER_FRAME: usize = 1;
/// 逐词/逐字 GPU 白字形纹理四周扩展透明内边距（逻辑 px），防止双线性采样边缘裁切。
const GLYPH_TEX_PAD_PX: f32 = 2.0;
const MAX_WORD_TEX_BAKES_PER_FRAME: usize = 1;
const MAX_FRAME_BAKE_BUDGET_MS: f64 = 1.6;
/// 翻译/音译副行柔和透底透明度（保持次要层次，避免悬停纯白刺眼）。
const SUB_ALPHA_INACTIVE: f32 = 0.24;
const SUB_ALPHA_ACTIVE: f32 = 0.36;

#[inline]
fn bake_budget_exhausted(frame_start: Instant) -> bool {
    frame_start.elapsed().as_secs_f64() * 1_000.0 >= MAX_FRAME_BAKE_BUDGET_MS
}

#[derive(Clone, Copy)]
pub struct LyricsColorSet {
    pub active: gdk::RGBA,
    pub inactive: gdk::RGBA,
    pub bg_active: gdk::RGBA,
    pub bg_inactive: gdk::RGBA,
    pub sub_active: gdk::RGBA,
    pub sub_inactive: gdk::RGBA,
    pub glow: gdk::RGBA,
    pub glow_strength: f32,
    pub hover_pill: gdk::RGBA,
    pub dot_active: gdk::RGBA,
}

#[inline]
fn to_gdk_rgba(c: RgbaColor) -> gdk::RGBA {
    gdk::RGBA::new(c.r, c.g, c.b, c.a)
}

#[inline]
fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

#[inline]
fn scale_alpha(c: gdk::RGBA, alpha_scale: f32) -> gdk::RGBA {
    gdk::RGBA::new(
        c.red(),
        c.green(),
        c.blue(),
        (c.alpha() * alpha_scale).clamp(0.0, 1.0),
    )
}

#[inline]
fn with_alpha(c: gdk::RGBA, alpha: f32) -> gdk::RGBA {
    gdk::RGBA::new(c.red(), c.green(), c.blue(), alpha.clamp(0.0, 1.0))
}

#[inline]
fn glow_shadow(color: gdk::RGBA, radius: f32) -> gsk::Shadow {
    // Guard the GSK boundary as well as each effect's own visual range.
    // f32::clamp alone would pass a NaN from an animation through.
    gsk::Shadow::new(color, 0.0, 0.0, radius.max(0.0))
}

#[must_use]
pub fn build_lyrics_color_set(palette: &DynamicPalette, use_blend: bool) -> LyricsColorSet {
    // The full player supplies a light cover-derived ink in either app theme.
    // Keep its hue through the word sweep, rest state and cached blur pass.
    let ink = to_gdk_rgba(palette.lyric_active);
    LyricsColorSet {
        active: ink,
        inactive: with_alpha(ink, MAIN_ALPHA_INACTIVE),
        bg_active: with_alpha(ink, MAIN_ALPHA_SUNG),
        bg_inactive: with_alpha(ink, MAIN_ALPHA_INACTIVE),
        sub_active: with_alpha(ink, SUB_ALPHA_ACTIVE),
        sub_inactive: with_alpha(ink, SUB_ALPHA_INACTIVE),
        glow: ink,
        glow_strength: 1.0,
        hover_pill: with_alpha(ink, if use_blend { 0.085 } else { 0.08 }),
        dot_active: with_alpha(ink, 0.95),
    }
}

#[must_use]
pub fn compute_blur_cache_key(
    gtk_blur_radius: f32,
    main_scale: f32,
    show_translations: bool,
    colors: &LyricsColorSet,
) -> BlurCacheKey {
    let q = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    let color_hash = u64::from_le_bytes([
        q(colors.active.red()),
        q(colors.active.green()),
        q(colors.active.blue()),
        q(colors.active.alpha()),
        q(colors.sub_active.red()),
        q(colors.sub_active.green()),
        q(colors.sub_active.blue()),
        q(colors.sub_active.alpha()),
    ]);
    BlurCacheKey {
        blur_q: (gtk_blur_radius * 20.0).round() as u16,
        color_hash,
        show_translations,
        scale_q: (main_scale * 1000.0).round() as u16,
    }
}

#[inline]
fn is_line_blur_cache_eligible(
    cached: &CachedLineVisuals,
    anim: &LineAnimEntry,
    _is_playing: bool,
    gtk_blur_radius: f32,
    hover_intensity: f32,
) -> bool {
    // A texture contains the full resting radius. Never substitute it for
    // a live reading transition, even on rows away from the pointer.
    if gtk_blur_radius <= 0.35 || hover_intensity > 0.0 {
        return false;
    }
    let slide_y = anim.bg_slide_y.position() as f32;
    let bg_active_prog = (1.0 - slide_y.abs() / 80.0).clamp(0.0, 1.0);
    let bg_visible = cached.bg_layout.is_some() && (anim.is_active || bg_active_prog > 0.01);
    !bg_visible
        && !anim.is_active
        && anim.main_anim.bright_mix <= 0.002
        && !anim.main_anim.settling_words
        && !anim.main_scale.is_moving()
        && !anim.bg_slide_y.is_moving()
        && !anim.bg_scale.is_moving()
}

#[allow(clippy::too_many_arguments)]
pub fn prepare_blurred_line_caches(
    renderer: &gsk::Renderer,
    engine: &mut LyricsLayoutEngine,
    visible_indices: &[usize],
    colors: &LyricsColorSet,
    hover_intensity: f32,
    blur_allowed: bool,
    is_playing: bool,
    is_unsynced: bool,
    show_translations: bool,
    frame_start: Instant,
) {
    if !blur_allowed || is_unsynced || hover_intensity > 0.0 || bake_budget_exhausted(frame_start) {
        return;
    }
    let Some(ref proc_lyrics) = engine.processed else {
        return;
    };
    let content_w = engine.content_width;
    let main_font_px = engine.main_font_px;
    let has_duet = proc_lyrics.has_duet_line;
    let mut bakes = 0usize;

    // Pass 0 优先烘焙尚无可用模糊缓存的可见行（防止切入实时 push_blur）；
    // Pass 1 再逐帧温和刷新仅有 blur_q 变化的兼容旧模糊纹理。
    for pass in 0..2 {
        for &idx in visible_indices {
            if bakes >= MAX_BLUR_BAKES_PER_FRAME || bake_budget_exhausted(frame_start) {
                return;
            }
            let Some(line) = proc_lyrics.lines.get(idx) else {
                continue;
            };
            let Some(anim) = engine.anims.get(idx) else {
                continue;
            };
            let Some(cached) = engine.cached_lines.get_mut(idx) else {
                continue;
            };

            let gtk_blur_radius =
                (anim.blur_px * GTK_BLUR_RADIUS_SCALE).min(MAX_GTK_BLUR_RADIUS_PX);
            if !is_line_blur_cache_eligible(
                cached,
                anim,
                is_playing,
                gtk_blur_radius,
                hover_intensity,
            ) {
                continue;
            }

            let main_scale = ((anim.main_scale.position() as f32) / 100.0).clamp(0.7, 1.2);
            let key =
                compute_blur_cache_key(gtk_blur_radius, main_scale, show_translations, colors);
            let cache_state = match cached.blurred_cache.as_ref() {
                Some((k, _, _)) if *k == key => continue,
                Some((k, _, _)) if k.is_compatible_stale(&key) => 1usize,
                _ => 0usize,
            };
            if cache_state != pass {
                continue;
            }

            let line_x_off = if has_duet && line.is_duet_right {
                content_w * 0.15
            } else {
                0.0
            };
            let anchor_x = if has_duet && line.is_duet_right {
                content_w
            } else {
                0.0
            };
            let anchor_y = cached.main_center(main_font_px);
            let pad = (gtk_blur_radius * 1.8).ceil() + 20.0;
            let clip_rect = graphene::Rect::new(
                cached.ink_bounds.x() - pad,
                cached.ink_bounds.y() - pad,
                cached.ink_bounds.width() + pad * 2.0,
                cached.ink_bounds.height() + pad * 2.0,
            );
            let sx0 = anchor_x + (clip_rect.x() - anchor_x) * main_scale;
            let sy0 = anchor_y + (clip_rect.y() - anchor_y) * main_scale;
            let render_rect = graphene::Rect::new(
                sx0.floor(),
                sy0.floor(),
                (clip_rect.width() * main_scale).ceil() + 2.0,
                (clip_rect.height() * main_scale).ceil() + 2.0,
            );

            let tmp = gtk::Snapshot::new();
            if (main_scale - 1.0).abs() > 1e-5 {
                tmp.translate(&graphene::Point::new(anchor_x, anchor_y));
                tmp.scale(main_scale, main_scale);
                tmp.translate(&graphene::Point::new(-anchor_x, -anchor_y));
            }
            tmp.push_clip(&clip_rect);
            tmp.push_blur(f64::from(gtk_blur_radius));

            let line_spacing_pad = main_font_px * LINE_PAD_EM;
            let mut cur_y = line_spacing_pad;

            let main_color = colors.inactive;
            tmp.save();
            tmp.translate(&graphene::Point::new(
                line_x_off + cached.main_ink_offset_x,
                cur_y,
            ));
            tmp.append_layout(&cached.main_layout, &main_color);
            tmp.restore();
            cur_y += cached.main_height;

            if show_translations {
                let sub_color = colors.sub_inactive;
                if let Some(ref tr) = cached.trans_layout {
                    tmp.save();
                    tmp.translate(&graphene::Point::new(line_x_off, cur_y));
                    tmp.append_layout(tr, &sub_color);
                    tmp.restore();
                    cur_y += cached.trans_height;
                }
                if let Some(ref rm) = cached.roman_layout {
                    tmp.save();
                    tmp.translate(&graphene::Point::new(line_x_off, cur_y));
                    tmp.append_layout(rm, &sub_color);
                    tmp.restore();
                }
            }

            tmp.pop();
            tmp.pop();

            if let Some(node) = tmp.to_node() {
                let tex = renderer.render_texture(&node, Some(&render_rect));
                cached.blurred_cache = Some((key, tex, render_rect));
                bakes += 1;
            }
        }
    }
}

#[inline]
#[must_use]
pub fn compute_secondary_line_alpha(bright_mix: f32, hover_boost: f32, is_unsynced: bool) -> f32 {
    if is_unsynced {
        0.42
    } else {
        let base = lerp_f32(SUB_ALPHA_INACTIVE, SUB_ALPHA_ACTIVE, bright_mix);
        lerp_f32(base, SUB_ALPHA_ACTIVE, hover_boost * 0.55)
    }
}

#[must_use]
pub fn compute_glyph_texture_logical_rect(
    layout: &gtk::pango::Layout,
    logical_w: f32,
    logical_h: f32,
) -> graphene::Rect {
    let scale = gtk::pango::SCALE as f32;
    let (ink, log) = layout.extents();
    let mut min_x = 0.0f32.min((log.x() as f32) / scale);
    let mut min_y = 0.0f32.min((log.y() as f32) / scale);
    let mut max_x = logical_w.max(((log.x() + log.width()) as f32) / scale);
    let mut max_y = logical_h.max(((log.y() + log.height()) as f32) / scale);
    if ink.width() > 0 && ink.height() > 0 {
        min_x = min_x.min((ink.x() as f32) / scale);
        min_y = min_y.min((ink.y() as f32) / scale);
        max_x = max_x.max(((ink.x() + ink.width()) as f32) / scale);
        max_y = max_y.max(((ink.y() + ink.height()) as f32) / scale);
    }
    let rx = (min_x - GLYPH_TEX_PAD_PX).floor();
    let ry = (min_y - GLYPH_TEX_PAD_PX).floor();
    let rw = ((max_x + GLYPH_TEX_PAD_PX).ceil() - rx).max(1.0);
    let rh = ((max_y + GLYPH_TEX_PAD_PX).ceil() - ry).max(1.0);
    graphene::Rect::new(rx, ry, rw, rh)
}

fn bake_glyph_texture(
    renderer: &gsk::Renderer,
    layout: &gtk::pango::Layout,
    logical_w: f32,
    logical_h: f32,
    scale_factor: i32,
) -> Option<GlyphTexture> {
    let logical_rect = compute_glyph_texture_logical_rect(layout, logical_w, logical_h);
    let sf_i = scale_factor.clamp(1, 4);
    let sf = sf_i as f32;

    let tmp = gtk::Snapshot::new();
    if sf > 1.0 {
        tmp.scale(sf, sf);
    }
    tmp.append_layout(layout, &gdk::RGBA::WHITE);
    let node = tmp.to_node()?;

    let render_vp = graphene::Rect::new(
        logical_rect.x() * sf,
        logical_rect.y() * sf,
        logical_rect.width() * sf,
        logical_rect.height() * sf,
    );
    let texture = renderer.render_texture(&node, Some(&render_vp));
    Some(GlyphTexture {
        texture,
        logical_rect,
        scale_factor: sf_i,
    })
}

fn bake_word_list(
    renderer: &gsk::Renderer,
    words: &mut [WordUnit],
    sf_i: i32,
    bakes: &mut usize,
    frame_start: Instant,
) {
    for word in words {
        if *bakes >= MAX_WORD_TEX_BAKES_PER_FRAME || bake_budget_exhausted(frame_start) {
            return;
        }
        if word.emp_chars.is_empty() {
            let need = word
                .glyph_tex
                .as_ref()
                .is_none_or(|gt| gt.scale_factor != sf_i);
            if need
                && let Some(tex) =
                    bake_glyph_texture(renderer, &word.layout, word.width, word.height, sf_i)
            {
                word.glyph_tex = Some(tex);
                *bakes += 1;
            }
        } else {
            for ch in &mut word.emp_chars {
                if *bakes >= MAX_WORD_TEX_BAKES_PER_FRAME || bake_budget_exhausted(frame_start) {
                    return;
                }
                let need = ch
                    .glyph_tex
                    .as_ref()
                    .is_none_or(|gt| gt.scale_factor != sf_i);
                if need
                    && let Some(tex) =
                        bake_glyph_texture(renderer, &ch.layout, ch.width, ch.height, sf_i)
                {
                    ch.glyph_tex = Some(tex);
                    *bakes += 1;
                }
            }
        }
    }
}

/// 为活跃窗口内的 `WordUnit` / `CharUnit` 按需烘焙 HiDPI 纯白字形纹理，使 GPU 双线性插值实现真亚像素 Y 上浮。
#[allow(clippy::too_many_arguments)]
pub fn prepare_word_glyph_caches(
    renderer: &gsk::Renderer,
    engine: &mut LyricsLayoutEngine,
    win_from: usize,
    win_to: usize,
    scale_factor: i32,
    is_unsynced: bool,
    is_non_dynamic: bool,
    frame_start: Instant,
) -> usize {
    if is_unsynced || is_non_dynamic || bake_budget_exhausted(frame_start) {
        return 0;
    }
    let sf_i = scale_factor.clamp(1, 4);
    let mut bakes = 0usize;

    // 优先烘焙正在激活或退出的行，随后预热亮度窗口其余邻近行
    for pass in 0..2 {
        for (idx, (cached, anim)) in engine
            .cached_lines
            .iter_mut()
            .zip(engine.anims.iter())
            .enumerate()
        {
            if bakes >= MAX_WORD_TEX_BAKES_PER_FRAME || bake_budget_exhausted(frame_start) {
                return bakes;
            }
            let is_hot = anim.is_active
                || anim.main_anim.bright_mix > 0.002
                || anim.main_anim.settling_words
                || anim.bg_anim.bright_mix > 0.002
                || anim.bg_anim.settling_words;
            let in_window = idx >= win_from && idx <= win_to;
            let selected = if pass == 0 {
                is_hot
            } else {
                !is_hot && in_window
            };
            if !selected {
                continue;
            }
            if cached.main_words_built {
                bake_word_list(
                    renderer,
                    &mut cached.main_words,
                    sf_i,
                    &mut bakes,
                    frame_start,
                );
            }
            if cached.bg_words_built {
                bake_word_list(
                    renderer,
                    &mut cached.bg_words,
                    sf_i,
                    &mut bakes,
                    frame_start,
                );
            }
        }
    }
    bakes
}

/// The sharp foreground is retained so a hidden view can fade out without
/// snapshotting the widget again or blurring an already blurred texture.
pub(crate) struct LyricsForeground {
    groups: Vec<ForegroundGroup>,
    fade_blur_allowed: bool,
}

struct ForegroundGroup {
    sharp: gsk::RenderNode,
    ink_bounds: graphene::Rect,
    depth_radius: f32,
    cached_depth: Option<gsk::RenderNode>,
    hover_pill: Option<gsk::RenderNode>,
    feather: Option<gsk::RenderNode>,
}

impl ForegroundGroup {
    fn paint_bounds(&self) -> graphene::Rect {
        let halo_bounds = self
            .ink_bounds
            .inset_r(-MAX_BLUR_HALO_PX, -MAX_BLUR_HALO_PX);
        self.hover_pill
            .as_ref()
            .map_or(halo_bounds, |pill| halo_bounds.union(&pill.bounds()))
    }
}

impl LyricsForeground {
    pub(crate) fn bounds(&self) -> Option<graphene::Rect> {
        self.groups
            .iter()
            .map(ForegroundGroup::paint_bounds)
            .reduce(|a, b| a.union(&b))
    }

    pub(crate) fn snapshot(&self, snapshot: &gtk::Snapshot, opacity: f64, fade_blur_px: f32) {
        let fade_blur_px = if self.fade_blur_allowed {
            fade_blur_px
        } else {
            0.0
        };
        for group in &self.groups {
            if opacity < 1.0 {
                snapshot.push_opacity(opacity);
            }
            if group.feather.is_some() {
                snapshot.push_mask(gsk::MaskMode::Alpha);
            }
            if let Some(pill) = &group.hover_pill {
                snapshot.append_node(pill);
            }
            // Gaussian variances add. Respect the depth blur radius cap when
            // both effects are active.
            let radius = group
                .depth_radius
                .hypot(fade_blur_px)
                .min(MAX_GTK_BLUR_RADIUS_PX);
            if let Some(cached) = &group.cached_depth
                && radius - group.depth_radius <= 0.35
            {
                snapshot.append_node(cached);
            } else if radius > 0.35 {
                let pad = (radius * 1.8).ceil() + 2.0;
                snapshot.push_clip(&group.ink_bounds.inset_r(-pad, -pad));
                snapshot.push_blur(f64::from(radius));
                snapshot.append_node(&group.sharp);
                snapshot.pop();
                snapshot.pop();
            } else {
                snapshot.append_node(&group.sharp);
            }
            if let Some(feather) = &group.feather {
                snapshot.pop();
                snapshot.append_node(feather);
                snapshot.pop();
            }
            if opacity < 1.0 {
                snapshot.pop();
            }
        }
    }
}

/// Render the lyrics foreground with its normal depth and viewport feather.
#[allow(clippy::too_many_arguments)]
pub fn render_lyrics_foreground(
    snapshot: &gtk::Snapshot,
    viewport_bounds: &graphene::Rect,
    engine: &LyricsLayoutEngine,
    colors: &LyricsColorSet,
    visible_indices: &[usize],
    interlude_draw: Option<(&InterludeDotsSnapshot, f32, f32)>,
    hover_intensity: f32,
    depth_blur_enabled: bool,
    blur_allowed: bool,
    is_playing: bool,
    is_unsynced: bool,
    is_non_dynamic: bool,
    show_translations: bool,
    top_fade_strength: f32,
    bottom_fade_strength: f32,
) {
    if let Some(foreground) = capture_lyrics_foreground(
        viewport_bounds,
        engine,
        colors,
        visible_indices,
        interlude_draw,
        hover_intensity,
        depth_blur_enabled,
        blur_allowed,
        is_playing,
        is_unsynced,
        is_non_dynamic,
        show_translations,
        top_fade_strength,
        bottom_fade_strength,
    ) {
        foreground.snapshot(snapshot, 1.0, 0.0);
    }
}

/// Capture each lyric group and its viewport feather independently.
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_lyrics_foreground(
    viewport_bounds: &graphene::Rect,
    engine: &LyricsLayoutEngine,
    colors: &LyricsColorSet,
    visible_indices: &[usize],
    interlude_draw: Option<(&InterludeDotsSnapshot, f32, f32)>,
    hover_intensity: f32,
    depth_blur_enabled: bool,
    blur_allowed: bool,
    is_playing: bool,
    is_unsynced: bool,
    is_non_dynamic: bool,
    show_translations: bool,
    top_fade_strength: f32,
    bottom_fade_strength: f32,
) -> Option<LyricsForeground> {
    let mut groups =
        Vec::with_capacity(visible_indices.len() + usize::from(interlude_draw.is_some()));
    let vp_h = viewport_bounds.height();
    let vp_y = viewport_bounds.y();
    let fade = compute_vertical_fade_metrics(vp_h, engine.is_narrow_fullscreen());
    let fade_top_limit = vp_y + fade.top_fade_px;
    let fade_bot_limit = vp_y + vp_h - (fade.bot_clear_px + fade.bot_fade_px);

    let band_clip_for = |y0: f32, y1: f32| -> Option<graphene::Rect> {
        let hits_top = top_fade_strength > 0.01 && y0 < fade_top_limit;
        let hits_bot = bottom_fade_strength > 0.01 && y1 > fade_bot_limit;
        if !hits_top && !hits_bot {
            return None;
        }
        let cy0 = y0.clamp(vp_y, vp_y + vp_h);
        let cy1 = y1.clamp(cy0, vp_y + vp_h);
        if cy1 > cy0 + 0.5 {
            Some(graphene::Rect::new(
                viewport_bounds.x(),
                cy0,
                viewport_bounds.width(),
                cy1 - cy0,
            ))
        } else {
            None
        }
    };

    let capture_feather = |bounds: &graphene::Rect| {
        let clip = band_clip_for(bounds.y(), bounds.bottom_right().y())?;
        let clip = clip.intersection(bounds)?;
        let mask = gtk::Snapshot::new();
        append_top_bottom_feather_mask(
            &mask,
            viewport_bounds,
            &clip,
            fade,
            top_fade_strength,
            bottom_fade_strength,
        );
        mask.to_node()
    };

    if let Some((dots_snap, dots_x, dots_y)) = interlude_draw {
        let snapshot = gtk::Snapshot::new();
        draw_interlude_dots(
            &snapshot,
            dots_snap,
            dots_x,
            dots_y,
            engine.main_font_px,
            engine.interlude_box_height,
            colors,
        );
        if let Some(sharp) = snapshot.to_node() {
            let ink_bounds = sharp.bounds();
            let mut group = ForegroundGroup {
                sharp,
                ink_bounds,
                depth_radius: 0.0,
                cached_depth: None,
                hover_pill: None,
                feather: None,
            };
            group.feather = capture_feather(&group.paint_bounds());
            groups.push(group);
        }
    }

    if let Some(ref proc_lyrics) = engine.processed {
        let h_pad = engine.horizontal_padding;
        let content_w = engine.content_width;
        let has_duet = proc_lyrics.has_duet_line;

        for &idx in visible_indices {
            let Some(line) = proc_lyrics.lines.get(idx) else {
                continue;
            };
            let Some(cached) = engine.cached_lines.get(idx) else {
                continue;
            };
            let Some(anim) = engine.anims.get(idx) else {
                continue;
            };

            if let Some(mut group) = capture_single_line_group(
                line,
                cached,
                anim,
                h_pad,
                content_w,
                viewport_bounds.width(),
                engine.main_font_px,
                has_duet,
                hover_intensity,
                depth_blur_enabled,
                blur_allowed,
                is_playing,
                is_unsynced,
                is_non_dynamic,
                show_translations,
                colors,
            ) {
                group.feather = capture_feather(&group.paint_bounds());
                groups.push(group);
            }
        }
    }
    (!groups.is_empty()).then_some(LyricsForeground {
        groups,
        fade_blur_allowed: blur_allowed,
    })
}

/// AMLL 风格顶底渐隐遮罩几何比例（含防贴边与避让悬浮顶/底控制栏的透明安全区）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VerticalFadeMetrics {
    pub top_fade_px: f32,
    pub bot_clear_px: f32,
    pub bot_fade_px: f32,
}

fn compute_vertical_fade_metrics(viewport_h: f32, narrow: bool) -> VerticalFadeMetrics {
    let h = viewport_h.max(1.0);
    if !narrow {
        // Classic already excludes both bars from the lyrics slot. Fade from
        // the viewport edges, retaining the longer tail below the focus.
        return VerticalFadeMetrics {
            top_fade_px: h * 0.10,
            bot_clear_px: 0.0,
            bot_fade_px: h * 0.25,
        };
    }
    // The highest transport button starts 76px from the window bottom.
    // The stacked viewport already ends 12px above that edge.
    let mut bot_clear_px = 64.0;
    let mut edge_fade_px = narrow_edge_fade_px(f64::from(h)) as f32;

    // 极矮视口下等比例收缩，确保中部清晰可视带始终 >= 22%
    let max_edge_sum = h * 0.78;
    let edge_sum = edge_fade_px * 2.0 + bot_clear_px;
    if edge_sum > max_edge_sum && edge_sum > 1e-3 {
        let scale = max_edge_sum / edge_sum;
        edge_fade_px *= scale;
        bot_clear_px *= scale;
    }

    VerticalFadeMetrics {
        top_fade_px: edge_fade_px,
        bot_clear_px,
        bot_fade_px: edge_fade_px,
    }
}

fn append_top_bottom_feather_mask(
    snapshot: &gtk::Snapshot,
    viewport_bounds: &graphene::Rect,
    mask_clip_bounds: &graphene::Rect,
    fade: VerticalFadeMetrics,
    top_strength: f32,
    bottom_strength: f32,
) {
    let h = viewport_bounds.height();
    if h <= 1.0 {
        return;
    }

    let t_top_fade = (fade.top_fade_px / h).clamp(0.01, 0.35);
    let t_bot_clear = (fade.bot_clear_px / h).clamp(0.0, 0.25);
    let t_bot_fade = (fade.bot_fade_px / h).clamp(0.01, 0.35);

    let stop = |offset, alpha| gsk::ColorStop::new(offset, gdk::RGBA::new(1.0, 1.0, 1.0, alpha));
    let start = graphene::Point::new(0.0, viewport_bounds.y());
    let end = graphene::Point::new(0.0, viewport_bounds.y() + h);
    if fade.bot_clear_px == 0.0 {
        // Classic uses six piecewise-linear PlayerLyric stops.
        snapshot.append_linear_gradient(
            mask_clip_bounds,
            &start,
            &end,
            &[
                stop(0.0, 1.0 - top_strength),
                stop(t_top_fade * 0.5, lerp_f32(1.0, 0.6, top_strength)),
                stop(t_top_fade, 1.0),
                stop(1.0 - t_bot_fade, 1.0),
                stop(1.0 - t_bot_fade * 0.6, lerp_f32(1.0, 0.6, bottom_strength)),
                stop(1.0, 1.0 - bottom_strength),
            ],
        );
        return;
    }

    // Stacked lyrics retain eased ramps and a transparent band under the controls.
    const STEPS: usize = 10;
    let mut stops = [stop(0.0, 1.0 - top_strength); 2 * (STEPS + 1) + 1];
    let last = stops.len() - 1;
    stops[last] = stop(1.0, 1.0 - bottom_strength);
    for i in 0..=STEPS {
        let u = i as f32 / STEPS as f32;
        let smooth = u * u * (3.0 - 2.0 * u);
        let bias = (u * (1.0 - u)).powi(2);
        stops[i] = stop(
            u * t_top_fade,
            lerp_f32(1.0, smooth + 1.6 * bias, top_strength),
        );
        stops[last - 1 - i] = stop(
            1.0 - t_bot_clear - u * t_bot_fade,
            lerp_f32(1.0, smooth - (5.0 / 6.0) * bias, bottom_strength),
        );
    }
    snapshot.append_linear_gradient(mask_clip_bounds, &start, &end, &stops);
}

#[allow(clippy::too_many_arguments)]
fn capture_single_line_group(
    line: &ProcessedLine,
    cached: &CachedLineVisuals,
    anim: &LineAnimEntry,
    h_pad: f32,
    content_w: f32,
    viewport_w: f32,
    main_font_px: f32,
    has_duet: bool,
    hover_intensity: f32,
    depth_blur_enabled: bool,
    blur_allowed: bool,
    is_playing: bool,
    is_unsynced: bool,
    is_non_dynamic: bool,
    show_translations: bool,
    colors: &LyricsColorSet,
) -> Option<ForegroundGroup> {
    let draw_y = anim.pos_y.position() as f32;
    let line_x_off = if has_duet && line.is_duet_right {
        content_w * 0.15
    } else {
        0.0
    };

    let snapshot = gtk::Snapshot::new();
    let origin = graphene::Point::new(h_pad, draw_y);
    snapshot.translate(&origin);

    let desired_css_blur = if depth_blur_enabled && !is_unsynced {
        anim.blur_px
    } else {
        0.0
    };
    let desired_gtk_blur = (desired_css_blur * GTK_BLUR_RADIUS_SCALE).min(MAX_GTK_BLUR_RADIUS_PX);
    let main_scale = ((anim.main_scale.position() as f32) / 100.0).clamp(0.7, 1.2);

    let mut cached_depth = None;
    if depth_blur_enabled
        && !is_unsynced
        && is_line_blur_cache_eligible(cached, anim, is_playing, desired_gtk_blur, hover_intensity)
    {
        let key = compute_blur_cache_key(desired_gtk_blur, main_scale, show_translations, colors);
        if let Some((cached_key, ref tex, ref render_rect)) = cached.blurred_cache
            && (cached_key == key || (is_playing && cached_key.is_compatible_stale(&key)))
        {
            cached_depth =
                Some(gsk::TextureNode::new(tex, &render_rect.offset_r(h_pad, draw_y)).upcast());
        }
    }

    // 主行缩放（基于中心偏左/偏右锚点）
    let anchor_x = if has_duet && line.is_duet_right {
        content_w
    } else {
        0.0
    };
    let line_spacing_pad = main_font_px * LINE_PAD_EM;
    let bg_gap = main_font_px * 0.22;

    // 背景人声几何计算（bgSlideY + bgScale）
    let slide_y = anim.bg_slide_y.position() as f32;
    let bg_active_prog = (1.0 - slide_y.abs() / 80.0).clamp(0.0, 1.0);
    let bg_visible = cached.bg_layout.is_some() && (anim.is_active || bg_active_prog > 0.01);
    // The group and background use the same spring. Keep the signed
    // displacement through overshoot so a leading harmony cannot move
    // the main line. Opacity and background scale use clamped progress.
    let leading = if line.is_bg_first {
        cached.bg_extra_height * (1.0 - slide_y / 80.0)
    } else {
        0.0
    };
    let anchor_y = leading + cached.main_center(main_font_px);
    let track_ink = !is_unsynced && anim.hover_alpha > 0.004;
    let mut ink = VerticalInk::default();

    if (main_scale - 1.0).abs() > 1e-5 {
        snapshot.translate(&graphene::Point::new(anchor_x, anchor_y));
        snapshot.scale(main_scale, main_scale);
        snapshot.translate(&graphene::Point::new(-anchor_x, -anchor_y));
    }

    // Only the row under the pointer gets brighter ink and a pill.
    let hover_boost = if is_unsynced {
        0.0
    } else {
        anim.hover_alpha * hover_intensity
    };

    let mut cur_y = line_spacing_pad;
    if bg_visible && line.is_bg_first {
        let bg_total = cached.bg_height + bg_gap;
        let bg_y = cur_y + (slide_y / 100.0) * bg_total;
        let bg_ink = draw_bg_line(
            &snapshot,
            cached,
            anim,
            line_x_off,
            bg_y,
            anchor_x - line_x_off,
            bg_active_prog,
            hover_boost,
            is_unsynced,
            is_non_dynamic,
            colors,
            track_ink,
        );
        if let Some(span) = bg_ink {
            ink.include(bg_y, span);
        }
    }
    cur_y += leading;

    // 绘制主歌词行
    draw_main_line(
        &snapshot,
        cached,
        anim,
        line_x_off,
        cur_y,
        main_font_px,
        hover_boost,
        is_unsynced,
        is_non_dynamic,
        colors,
        track_ink,
    );
    // Preserve the full extent of stacked groups. For single-line lyrics use
    // the lazily cached optical ink centroid so Latin, descenders (g/j/p/q/y),
    // and CJK/Japanese glyphs center symmetrically inside the capsule without
    // per-frame readback or word-lift wobble.
    let stacked = bg_visible
        || (show_translations && (cached.trans_layout.is_some() || cached.roman_layout.is_some()));
    let (top, bottom) = cached.main_visual_ink_y;
    let main_y_correction = if track_ink && !stacked && cached.main_layout.line_count() == 1 {
        let center = *cached
            .main_optical_center
            .get_or_init(|| optical_center(cached).unwrap_or((top + bottom) * 0.5));
        center - (top + bottom) * 0.5
    } else {
        0.0
    };
    ink.include(cur_y + main_y_correction, (top, bottom));
    cur_y += cached.main_height;

    // 翻译与音译副行（位于同一 Screen 混合通道内，保持柔和次要层次）
    if show_translations {
        let sub_alpha_factor = compute_secondary_line_alpha(
            anim.main_anim.bright_mix as f32,
            hover_boost,
            is_unsynced,
        );
        let sub_color = with_alpha(colors.sub_active, sub_alpha_factor);

        if let Some(ref tr) = cached.trans_layout {
            snapshot.save();
            snapshot.translate(&graphene::Point::new(line_x_off, cur_y));
            snapshot.append_layout(tr, &sub_color);
            snapshot.restore();
            if let Some(span) = cached.trans_ink_y {
                ink.include(cur_y, span);
            }
            cur_y += cached.trans_height;
        }
        if let Some(ref rm) = cached.roman_layout {
            snapshot.save();
            snapshot.translate(&graphene::Point::new(line_x_off, cur_y));
            snapshot.append_layout(rm, &sub_color);
            snapshot.restore();
            if let Some(span) = cached.roman_ink_y {
                ink.include(cur_y, span);
            }
            cur_y += cached.roman_height;
        }
    }

    if bg_visible && !line.is_bg_first {
        let bg_y = cur_y + bg_gap + (slide_y / 100.0) * (cached.bg_height + bg_gap);
        let bg_ink = draw_bg_line(
            &snapshot,
            cached,
            anim,
            line_x_off,
            bg_y,
            anchor_x - line_x_off,
            bg_active_prog,
            hover_boost,
            is_unsynced,
            is_non_dynamic,
            colors,
            track_ink,
        );
        if let Some(span) = bg_ink {
            ink.include(bg_y, span);
        }
    }

    let hover_pill = if track_ink {
        let (ink_top, ink_bottom) = scaled_ink_y(
            ink.bounds
                .unwrap_or((line_spacing_pad, anim.current_height - line_spacing_pad)),
            draw_y,
            anchor_y,
            main_scale,
        );
        let (base_x0, base_x1) = cached.visual_ink_x;
        let (raw_x0, raw_x1) = if bg_visible && let Some((bx0, bx1)) = cached.bg_ink_x {
            (base_x0.min(bx0), base_x1.max(bx1))
        } else {
            (base_x0, base_x1)
        };
        let visual_x = scaled_ink_x((raw_x0, raw_x1), anchor_x, main_scale);
        let hover_rect = compute_hover_pill_rect(
            h_pad,
            content_w,
            viewport_w,
            draw_y,
            anim.current_height,
            main_font_px,
            ink_top,
            ink_bottom,
            visual_x.0,
            visual_x.1,
        );
        let pill_color = scale_alpha(colors.hover_pill, anim.hover_alpha);
        let rounded = gsk::RoundedRect::from_rect(hover_rect, 14.0);
        let color = gsk::ColorNode::new(&pill_color, &hover_rect);
        Some(gsk::RoundedClipNode::new(color, &rounded).upcast())
    } else {
        None
    };

    let sharp = snapshot.to_node()?;
    let ink_bounds = cached.ink_bounds.scale(main_scale, main_scale).offset_r(
        h_pad + anchor_x * (1.0 - main_scale),
        draw_y + anchor_y * (1.0 - main_scale),
    );
    let ink_bounds = ink_bounds
        .intersection(&sharp.bounds())
        .unwrap_or(ink_bounds);
    Some(ForegroundGroup {
        sharp,
        ink_bounds,
        // Reduce live playback cost under load. A paused frame may be the
        // last snapshot, so it cannot wait for the budget tracker to recover.
        depth_radius: if blur_allowed || !is_playing || cached_depth.is_some() {
            desired_gtk_blur
        } else {
            (desired_gtk_blur * 0.5).min(REDUCED_GTK_BLUR_RADIUS_PX)
        } * (1.0 - hover_intensity.clamp(0.0, 1.0)),
        cached_depth,
        hover_pill,
        feather: None,
    })
}

/// Union of visible glyphs only. Shadows, transparent texture padding and
/// whitespace must not move the hover target away from the rendered letters.
#[derive(Default)]
struct VerticalInk {
    bounds: Option<(f32, f32)>,
}

impl VerticalInk {
    fn include(&mut self, offset: f32, (top, bottom): (f32, f32)) {
        if bottom <= top {
            return;
        }
        let top = offset + top;
        let bottom = offset + bottom;
        self.bounds = Some(match self.bounds {
            Some((lo, hi)) => (lo.min(top), hi.max(bottom)),
            None => (top, bottom),
        });
    }
}

fn scaled_ink_y((top, bottom): (f32, f32), offset: f32, anchor: f32, scale: f32) -> (f32, f32) {
    (
        offset + anchor + (top - anchor) * scale,
        offset + anchor + (bottom - anchor) * scale,
    )
}

fn scaled_ink_x((left, right): (f32, f32), anchor: f32, scale: f32) -> (f32, f32) {
    (
        anchor + (left - anchor) * scale,
        anchor + (right - anchor) * scale,
    )
}

/// Measure uniform glyph coverage once per hovered layout, before applying
/// karaoke opacity or shadows. A short descender should carry only its share
/// of the visual weight. No renderer round trip or per-frame pixel readback.
fn optical_center(cached: &CachedLineVisuals) -> Option<f32> {
    let snapshot = gtk::Snapshot::new();
    snapshot.append_layout(&cached.main_layout, &gdk::RGBA::WHITE);
    let node = snapshot.to_node()?;
    let bounds = node.bounds();
    let x = bounds.x().floor();
    let y = bounds.y().floor();
    let w = (bounds.x() + bounds.width() - x).ceil() as i32;
    let h = (bounds.y() + bounds.height() - y).ceil() as i32;
    if w <= 0 || h <= 0 {
        return None;
    }
    let mut surface = gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, w, h).ok()?;
    let cr = gtk::cairo::Context::new(&surface).ok()?;
    cr.translate(f64::from(-x), f64::from(-y));
    node.draw(&cr);
    drop(cr);
    let stride = surface.stride() as usize;
    let pixels = surface.data().ok()?;
    let mut weight = 0.0_f64;
    let mut moment = 0.0_f64;
    for (row_idx, row) in pixels.chunks_exact(stride).enumerate() {
        let sum: f64 = row.iter().take(w as usize).map(|&a| f64::from(a)).sum();
        weight += sum;
        moment += sum * (row_idx as f64 + 0.5);
    }
    (weight > 0.0).then_some(y + (moment / weight) as f32)
}

#[allow(clippy::too_many_arguments)]
fn compute_hover_pill_rect(
    viewport_x: f32,
    content_w: f32,
    viewport_w: f32,
    draw_y: f32,
    current_height: f32,
    main_font_px: f32,
    ink_top: f32,
    ink_bottom: f32,
    ink_left: f32,
    ink_right: f32,
) -> graphene::Rect {
    // Match AMLL's symmetric 0.4em vertical padding. Expand horizontally and
    // symmetrically around the actual visual ink [ink_left, ink_right], capped
    // safely inside the viewport edges so neither left-aligned nor right-aligned
    // duet lines collapse padding on one side or clip against the viewport.
    let desired_v_pad = main_font_px * LINE_PAD_EM;
    let avail_top = (ink_top - draw_y).max(4.0);
    let avail_bot = (draw_y + current_height - ink_bottom).max(4.0);
    let v_pad = desired_v_pad.min(avail_top).min(avail_bot);
    let pad_x = desired_v_pad.max(8.0);
    let edge_guard = (viewport_x * 0.15).clamp(4.0, 12.0).min(viewport_w * 0.05);
    let safe_left = edge_guard;
    let safe_right = (viewport_w - edge_guard).max(safe_left + 1.0);
    let text_left = viewport_x + ink_left;
    let text_right = viewport_x + ink_right;
    let max_sym_pad = ((text_left - safe_left).min(safe_right - text_right)).max(0.0);
    let eff_pad_x = pad_x.min(max_sym_pad);
    let x = (text_left - eff_pad_x).max(safe_left);
    let right = (text_right + eff_pad_x).min(safe_right);
    let _ = content_w;
    graphene::Rect::new(
        x,
        ink_top - v_pad,
        (right - x).max(1.0),
        ink_bottom - ink_top + 2.0 * v_pad,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_main_line(
    snapshot: &gtk::Snapshot,
    cached: &CachedLineVisuals,
    anim: &LineAnimEntry,
    line_x_off: f32,
    y_top: f32,
    main_font_px: f32,
    hover_boost: f32,
    is_unsynced: bool,
    is_non_dynamic: bool,
    colors: &LyricsColorSet,
    track_ink: bool,
) -> VerticalInk {
    let line_x_off = line_x_off + cached.main_ink_offset_x;
    if is_unsynced {
        let color = with_alpha(colors.active, 0.68);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(line_x_off, y_top));
        snapshot.append_layout(&cached.main_layout, &color);
        snapshot.restore();
        return VerticalInk::default();
    }

    let mix = anim.main_anim.bright_mix as f32;
    let rest_alpha = lerp_f32(MAIN_ALPHA_INACTIVE, 0.50, hover_boost);

    if is_non_dynamic || !cached.main_words_built || cached.main_words.is_empty() {
        let alpha = lerp_f32(rest_alpha, MAIN_ALPHA_SUNG, mix);
        let color = with_alpha(colors.active, alpha);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(line_x_off, y_top));
        snapshot.append_layout(&cached.main_layout, &color);
        snapshot.restore();
        return VerticalInk::default();
    }

    // 纯静止且亮层完全退出：走整行 L1 零开销快路径
    if mix <= 0.002 && !anim.main_anim.settling_words {
        let color = with_alpha(colors.active, rest_alpha);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(line_x_off, y_top));
        snapshot.append_layout(&cached.main_layout, &color);
        snapshot.restore();
        return VerticalInk::default();
    }

    let bright_alpha = lerp_f32(rest_alpha, MAIN_ALPHA_SUNG, mix);
    let dark_alpha = lerp_f32(rest_alpha, MAIN_ALPHA_UNSUNG, mix);
    let bright_rgba = with_alpha(colors.active, bright_alpha);
    let dark_rgba = with_alpha(colors.active, dark_alpha);

    let ref_h = cached
        .main_words
        .first()
        .map(|w| w.height)
        .unwrap_or(main_font_px);
    let fade_width = (ref_h * DEFAULT_WORD_FADE_WIDTH).max(2.0);
    let wave_pos = compute_line_wave_pos(
        &cached.main_wave_spans,
        fade_width,
        anim.main_anim.frozen_wave_ms,
    );

    snapshot.save();
    snapshot.translate(&graphene::Point::new(line_x_off, y_top));
    let ink = draw_word_units(
        snapshot,
        &cached.main_words,
        &anim.main_anim.floats,
        &anim.main_anim.emp_chars,
        wave_pos,
        fade_width,
        main_font_px,
        bright_rgba,
        dark_rgba,
        colors.glow,
        colors.glow_strength,
        mix,
        track_ink,
    );
    snapshot.restore();
    ink
}

#[allow(clippy::too_many_arguments)]
fn draw_bg_line(
    snapshot: &gtk::Snapshot,
    cached: &CachedLineVisuals,
    anim: &LineAnimEntry,
    line_x_off: f32,
    y_top: f32,
    local_anchor_x: f32,
    bg_active_prog: f32,
    hover_boost: f32,
    is_unsynced: bool,
    is_non_dynamic: bool,
    colors: &LyricsColorSet,
    track_ink: bool,
) -> Option<(f32, f32)> {
    let bg_layout = cached.bg_layout.as_ref()?;
    let bg_spring_scale = ((anim.bg_scale.position() as f32) / 100.0).clamp(0.5, 1.2);
    let bg_scale = bg_spring_scale * (0.8 + 0.2 * bg_active_prog);
    let mix = anim.bg_anim.bright_mix as f32;
    let base_op = (0.4 * bg_active_prog).clamp(0.0, 1.0);
    let rest_alpha = lerp_f32(MAIN_ALPHA_INACTIVE, 0.45, hover_boost) * base_op;

    snapshot.save();
    snapshot.translate(&graphene::Point::new(line_x_off, y_top));
    let ay = cached.bg_height * 0.5;
    let scaled = |ink| scaled_ink_y(ink, 0.0, ay, bg_scale);
    if (bg_scale - 1.0).abs() > 1e-5 {
        snapshot.translate(&graphene::Point::new(local_anchor_x, ay));
        snapshot.scale(bg_scale, bg_scale);
        snapshot.translate(&graphene::Point::new(-local_anchor_x, -ay));
    }

    if is_unsynced
        || is_non_dynamic
        || !cached.bg_words_built
        || cached.bg_words.is_empty()
        || (mix <= 0.002 && !anim.bg_anim.settling_words)
    {
        let alpha = lerp_f32(rest_alpha, MAIN_ALPHA_SUNG * base_op, mix);
        let color = with_alpha(colors.bg_active, alpha);
        snapshot.append_layout(bg_layout, &color);
        snapshot.restore();
        return cached.bg_ink_y.filter(|_| base_op > 0.0).map(scaled);
    }

    let bright_rgba = with_alpha(
        colors.bg_active,
        lerp_f32(rest_alpha, MAIN_ALPHA_SUNG * base_op, mix),
    );
    let dark_rgba = with_alpha(
        colors.bg_active,
        lerp_f32(rest_alpha, MAIN_ALPHA_UNSUNG * base_op, mix),
    );
    let ref_h = cached
        .bg_words
        .first()
        .map(|w| w.height)
        .unwrap_or(cached.bg_height);
    let fade_width = (ref_h * DEFAULT_WORD_FADE_WIDTH).max(2.0);
    let wave_pos = compute_line_wave_pos(
        &cached.bg_wave_spans,
        fade_width,
        anim.bg_anim.frozen_wave_ms,
    );

    let ink = draw_word_units(
        snapshot,
        &cached.bg_words,
        &anim.bg_anim.floats,
        &anim.bg_anim.emp_chars,
        wave_pos,
        fade_width,
        ref_h,
        bright_rgba,
        dark_rgba,
        colors.glow,
        colors.glow_strength * 0.45 * bg_active_prog,
        mix,
        track_ink,
    );
    snapshot.restore();
    ink.bounds
        .or(cached.bg_ink_y)
        .filter(|_| base_op > 0.0)
        .map(scaled)
}

#[allow(clippy::too_many_arguments)]
fn draw_word_units(
    snapshot: &gtk::Snapshot,
    words: &[WordUnit],
    floats: &[crate::word_anim::FloatRuntime],
    emp_chars: &[crate::word_anim::EmphasizeCharRuntime],
    wave_pos: f32,
    fade_width: f32,
    font_px: f32,
    bright_rgba: gdk::RGBA,
    dark_rgba: gdk::RGBA,
    glow_base: gdk::RGBA,
    glow_strength: f32,
    bright_mix: f32,
    track_ink: bool,
) -> VerticalInk {
    let mut ink = VerticalInk::default();
    let ambient_radius =
        (AMBIENT_GLOW_RADIUS_EM * font_px * GTK_SHADOW_RADIUS_SCALE).clamp(4.0, 26.0);
    let full_ambient_alpha = (AMBIENT_GLOW_ALPHA * bright_mix * glow_strength).clamp(0.0, 0.30);

    // Share the same floating baseline for the fast texture path, the layout
    // fallback and the sweep. Reuse this frame's transform for hover bounds.
    let word_origin = |word: &WordUnit, ink: &mut VerticalInk| {
        let dy = word
            .float_runtime_idx
            .and_then(|idx| floats.get(idx))
            .map_or(0.0, |r| r.offset_y_em() * font_px);
        let y = word.y_top + dy;
        if track_ink {
            ink.include(y, word.ink_y);
        }
        graphene::Point::new(word.x_left, y)
    };

    let is_fully_sung_normal = |word: &WordUnit| -> bool {
        if !word.emp_chars.is_empty() {
            return false;
        }
        let local_front = wave_pos - (word.width_before + fade_width);
        local_front - fade_width >= word.width
    };

    if full_ambient_alpha > 0.015 && words.iter().any(is_fully_sung_normal) {
        snapshot.push_shadow(&[glow_shadow(
            with_alpha(glow_base, full_ambient_alpha),
            ambient_radius,
        )]);
        let has_tex = words
            .iter()
            .any(|w| is_fully_sung_normal(w) && w.glyph_tex.is_some());
        if has_tex {
            let (mat, off) = tint_color_matrix(&bright_rgba);
            snapshot.push_color_matrix(&mat, &off);
            for word in words {
                if !is_fully_sung_normal(word) {
                    continue;
                }
                let Some(ref gt) = word.glyph_tex else {
                    continue;
                };
                snapshot.save();
                snapshot.translate(&word_origin(word, &mut ink));
                snapshot.append_texture(&gt.texture, &gt.logical_rect);
                snapshot.restore();
            }
            snapshot.pop();
        }
        for word in words {
            if !is_fully_sung_normal(word) || word.glyph_tex.is_some() {
                continue;
            }
            snapshot.save();
            snapshot.translate(&word_origin(word, &mut ink));
            snapshot.append_layout(&word.layout, &bright_rgba);
            snapshot.restore();
        }
        snapshot.pop();
    }

    for word in words {
        if is_fully_sung_normal(word) && full_ambient_alpha > 0.015 {
            continue;
        }
        if !word.emp_chars.is_empty() {
            for ch in &word.emp_chars {
                let xform = emp_chars
                    .get(ch.emp_runtime_idx)
                    .map(|r| r.transform())
                    .unwrap_or(WordCharTransform::IDENTITY);
                if track_ink {
                    ink.include(
                        ch.y_top,
                        scaled_ink_y(
                            ch.ink_y,
                            xform.offset_y_em * font_px,
                            ch.baseline_local,
                            xform.scale,
                        ),
                    );
                }
                draw_char_unit(
                    snapshot,
                    ch,
                    xform,
                    wave_pos,
                    fade_width,
                    font_px,
                    bright_rgba,
                    dark_rgba,
                    glow_base,
                    glow_strength,
                    bright_mix,
                );
            }
            continue;
        }

        let local_front = wave_pos - (word.width_before + fade_width);
        let sung_frac = (local_front / (word.width + fade_width * 0.5)).clamp(0.0, 1.0);
        let ambient_alpha =
            (AMBIENT_GLOW_ALPHA * bright_mix * sung_frac * glow_strength).clamp(0.0, 0.30);

        snapshot.save();
        snapshot.translate(&word_origin(word, &mut ink));
        let use_ambient = ambient_alpha > 0.015;
        if use_ambient {
            let shadow_color = with_alpha(glow_base, ambient_alpha);
            snapshot.push_shadow(&[glow_shadow(shadow_color, ambient_radius)]);
        }
        draw_swept_layout(
            snapshot,
            &word.layout,
            word.glyph_tex.as_ref(),
            word.width,
            word.height,
            word.width_before,
            wave_pos,
            fade_width,
            bright_rgba,
            dark_rgba,
        );
        if use_ambient {
            snapshot.pop();
        }
        snapshot.restore();
    }
    ink
}

#[allow(clippy::too_many_arguments)]
fn draw_char_unit(
    snapshot: &gtk::Snapshot,
    ch: &CharUnit,
    xform: WordCharTransform,
    wave_pos: f32,
    fade_width: f32,
    font_px: f32,
    bright_rgba: gdk::RGBA,
    dark_rgba: gdk::RGBA,
    glow_base: gdk::RGBA,
    glow_strength: f32,
    bright_mix: f32,
) {
    let dx = xform.offset_x_em * font_px;
    let dy = xform.offset_y_em * font_px;

    snapshot.save();
    snapshot.translate(&graphene::Point::new(ch.x_left + dx, ch.y_top + dy));

    if (xform.scale - 1.0).abs() > 1e-5 {
        let ax = ch.width * 0.5;
        let ay = ch.baseline_local;
        snapshot.translate(&graphene::Point::new(ax, ay));
        snapshot.scale(xform.scale, xform.scale);
        snapshot.translate(&graphene::Point::new(-ax, -ay));
    }

    let local_front = wave_pos - (ch.width_before + fade_width);
    let sung_frac = (local_front / (ch.width + fade_width * 0.5)).clamp(0.0, 1.0);
    let ambient_alpha =
        (AMBIENT_GLOW_ALPHA * bright_mix * sung_frac * glow_strength).clamp(0.0, 0.30);
    let emp_alpha = (xform.glow_alpha * bright_mix * glow_strength).clamp(0.0, 0.92);

    let pushed_shadow = if emp_alpha > 0.02 {
        let css_r = (xform.glow_radius_em * font_px).max(font_px * 0.22);
        let inner_r = (css_r * 0.48 * GTK_SHADOW_RADIUS_SCALE).clamp(2.5, 16.0);
        let inner_a = (emp_alpha * 0.72 + ambient_alpha * 0.35).clamp(0.0, 0.78);
        let outer_r = (css_r * 1.15 * GTK_SHADOW_RADIUS_SCALE).clamp(7.0, 36.0);
        let outer_a = (emp_alpha * 0.44 + ambient_alpha * 0.25).clamp(0.0, 0.50);
        snapshot.push_shadow(&[
            glow_shadow(with_alpha(glow_base, inner_a), inner_r),
            glow_shadow(with_alpha(glow_base, outer_a), outer_r),
        ]);
        true
    } else if ambient_alpha > 0.015 {
        let ambient_r =
            (AMBIENT_GLOW_RADIUS_EM * font_px * GTK_SHADOW_RADIUS_SCALE).clamp(4.0, 26.0);
        snapshot.push_shadow(&[glow_shadow(with_alpha(glow_base, ambient_alpha), ambient_r)]);
        true
    } else {
        false
    };

    draw_swept_layout(
        snapshot,
        &ch.layout,
        ch.glyph_tex.as_ref(),
        ch.width,
        ch.height,
        ch.width_before,
        wave_pos,
        fade_width,
        bright_rgba,
        dark_rgba,
    );

    if pushed_shadow {
        snapshot.pop();
    }
    snapshot.restore();
}

#[inline]
fn tint_color_matrix(color: &gdk::RGBA) -> (graphene::Matrix, graphene::Vec4) {
    let mat = graphene::Matrix::from_float([
        color.red(),
        0.0,
        0.0,
        0.0,
        0.0,
        color.green(),
        0.0,
        0.0,
        0.0,
        0.0,
        color.blue(),
        0.0,
        0.0,
        0.0,
        0.0,
        color.alpha(),
    ]);
    (mat, graphene::Vec4::from_float([0.0; 4]))
}

#[inline]
fn append_tinted_glyph(
    snapshot: &gtk::Snapshot,
    layout: &gtk::pango::Layout,
    glyph_tex: Option<&GlyphTexture>,
    color: &gdk::RGBA,
) {
    if let Some(gt) = glyph_tex {
        let (mat, off) = tint_color_matrix(color);
        snapshot.push_color_matrix(&mat, &off);
        snapshot.append_texture(&gt.texture, &gt.logical_rect);
        snapshot.pop();
    } else {
        snapshot.append_layout(layout, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_swept_layout(
    snapshot: &gtk::Snapshot,
    layout: &gtk::pango::Layout,
    glyph_tex: Option<&GlyphTexture>,
    width: f32,
    height: f32,
    width_before: f32,
    wave_pos: f32,
    fade_width: f32,
    bright_rgba: gdk::RGBA,
    dark_rgba: gdk::RGBA,
) {
    let local_front = wave_pos - (width_before + fade_width);
    let grad_x0 = local_front - fade_width;
    let grad_x1 = local_front;

    if grad_x0 >= width {
        append_tinted_glyph(snapshot, layout, glyph_tex, &bright_rgba);
        return;
    }
    if grad_x1 <= 0.0 {
        append_tinted_glyph(snapshot, layout, glyph_tex, &dark_rgba);
        return;
    }

    let bounds = glyph_tex
        .map(|gt| gt.logical_rect)
        .unwrap_or_else(|| graphene::Rect::new(-2.0, -4.0, width + 4.0, height + 8.0));
    snapshot.push_mask(gsk::MaskMode::Alpha);
    snapshot.append_linear_gradient(
        &bounds,
        &graphene::Point::new(grad_x0, 0.0),
        &graphene::Point::new(grad_x1, 0.0),
        &[
            gsk::ColorStop::new(0.0, bright_rgba),
            gsk::ColorStop::new(1.0, dark_rgba),
        ],
    );
    snapshot.pop();
    // GTK records the alpha mask first. Only the second child contributes
    // RGB, so tint the cached white glyph (or layout) at full opacity here.
    append_tinted_glyph(snapshot, layout, glyph_tex, &with_alpha(bright_rgba, 1.0));
    snapshot.pop();
}

fn draw_interlude_dots(
    snapshot: &gtk::Snapshot,
    snap: &InterludeDotsSnapshot,
    left: f32,
    top: f32,
    main_font_px: f32,
    box_height: f32,
    colors: &LyricsColorSet,
) {
    if !snap.is_active || snap.opacity <= 0.004 {
        return;
    }

    let d = main_font_px * 0.3;
    let gap = main_font_px * 0.18;
    let total_w = d * 3.0 + gap * 2.0;
    let center_x = left + total_w * 0.5;
    let center_y = top + box_height * 0.5;

    snapshot.save();
    snapshot.translate(&graphene::Point::new(center_x, center_y));
    if (snap.scale - 1.0).abs() > 1e-5 {
        snapshot.scale(snap.scale, snap.scale);
    }
    snapshot.translate(&graphene::Point::new(-total_w * 0.5, -d * 0.5));

    for (i, &dot_op) in snap.dot_opacities.iter().enumerate() {
        let a = (dot_op * snap.opacity).clamp(0.0, 1.0);
        if a <= 0.002 {
            continue;
        }
        let x = (i as f32) * (d + gap);
        let rect = graphene::Rect::new(x, 0.0, d, d);
        let rounded = gsk::RoundedRect::from_rect(rect, d * 0.5);
        snapshot.push_rounded_clip(&rounded);
        snapshot.append_color(&with_alpha(colors.dot_active, a), &rect);
        snapshot.pop();
    }

    snapshot.restore();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn glow_radius_cannot_undershoot_zero() {
        crate::run_gtk_test(|| {
            for radius in [f32::NEG_INFINITY, -0.01, 0.0, f32::NAN] {
                assert_eq!(glow_shadow(gdk::RGBA::WHITE, radius).radius(), 0.0);
            }
            assert_eq!(glow_shadow(gdk::RGBA::WHITE, 8.5).radius(), 8.5);
        });
    }

    #[test]
    fn cover_ink_keeps_its_hue_in_both_window_themes_and_blend_modes() {
        let ink = RgbaColor::new(0.98, 0.92, 0.84, 0.96);
        for mut palette in [
            DynamicPalette::default_dark(),
            DynamicPalette::default_light(),
        ] {
            palette.lyric_active = ink;
            for blend in [false, true] {
                let colors = build_lyrics_color_set(&palette, blend);
                assert_eq!(colors.active, to_gdk_rgba(ink));
                assert_eq!(colors.glow, colors.active);
                assert_eq!(colors.inactive, with_alpha(colors.active, 0.20));
                assert_eq!(colors.bg_active, with_alpha(colors.active, 0.85));
                assert_eq!(colors.sub_active, with_alpha(colors.active, 0.36));
                assert_eq!(colors.sub_inactive, with_alpha(colors.active, 0.24));
            }
        }
    }

    #[test]
    fn swept_glyph_uses_cover_ink_before_during_and_after_the_wave() {
        crate::run_gtk_test(|| {
            let view = crate::LyricsView::new(Arc::new(am_core::AtomicClockStore::new()));
            let layout = view.create_pango_layout(Some("MMMM"));
            layout.set_font_description(Some(&LyricsLayoutEngine::font_desc(
                44.0,
                gtk::pango::Weight::Bold,
            )));
            let (w, h) = layout.pixel_size();
            let renderer = gsk::CairoRenderer::new();
            renderer.realize_for_display(&view.display()).unwrap();
            let texture =
                bake_glyph_texture(renderer.upcast_ref(), &layout, w as f32, h as f32, 2).unwrap();
            renderer.unrealize();
            let ink = gdk::RGBA::new(1.0, 0.8, 0.4, 1.0);
            for cached in [false, true] {
                for front in [0.0, w as f32 * 0.5, w as f32 + 16.0] {
                    let snapshot = gtk::Snapshot::new();
                    draw_swept_layout(
                        &snapshot,
                        &layout,
                        cached.then_some(&texture),
                        w as f32,
                        h as f32,
                        0.0,
                        front + 16.0,
                        16.0,
                        with_alpha(ink, MAIN_ALPHA_SUNG),
                        with_alpha(ink, MAIN_ALPHA_UNSUNG),
                    );
                    let mut surface =
                        gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, w, h).unwrap();
                    snapshot
                        .to_node()
                        .unwrap()
                        .draw(&gtk::cairo::Context::new(&surface).unwrap());
                    let pixels = surface.data().unwrap();
                    let mut checked = 0;
                    let mut alpha_peaks = [0u8; 2];
                    for (i, p) in pixels.as_chunks::<4>().0.iter().enumerate() {
                        let [a, r, g, b] = u32::from_ne_bytes(*p).to_be_bytes();
                        let side = usize::from((i % w as usize) >= w as usize / 2);
                        alpha_peaks[side] = alpha_peaks[side].max(a);
                        if a < 60 {
                            continue;
                        }
                        for (value, channel) in [(r, ink.red()), (g, ink.green()), (b, ink.blue())]
                        {
                            assert!(
                                (f32::from(value) - channel * f32::from(a)).abs() < 4.0,
                                "cached={cached} front={front} argb={a} {r} {g} {b}"
                            );
                        }
                        checked += 1;
                    }
                    assert!(checked > 100);
                    for (alpha, sung) in
                        alpha_peaks.into_iter().zip([front > 0.0, front > w as f32])
                    {
                        let expected = if sung {
                            MAIN_ALPHA_SUNG
                        } else {
                            MAIN_ALPHA_UNSUNG
                        };
                        assert!((f32::from(alpha) / 255.0 - expected).abs() < 0.01);
                    }
                }
            }
        });
    }

    #[test]
    fn secondary_line_alpha_is_softened_at_rest_active_and_hover() {
        let inactive = compute_secondary_line_alpha(0.0, 0.0, false);
        let active = compute_secondary_line_alpha(1.0, 0.0, false);
        let active_hover = compute_secondary_line_alpha(1.0, 1.0, false);
        let inactive_hover = compute_secondary_line_alpha(0.0, 1.0, false);

        assert!((inactive - 0.24).abs() < 1e-5);
        assert!((active - 0.36).abs() < 1e-5);
        assert!((active_hover - 0.36).abs() < 1e-5);
        assert!(inactive_hover > inactive && inactive_hover < active);
    }

    #[test]
    fn compatible_stale_blur_key_preserves_blur_across_line_switch() {
        let colors = build_lyrics_color_set(&DynamicPalette::default_dark(), true);
        let prev = compute_blur_cache_key(6.0, 0.97, true, &colors);
        let next = compute_blur_cache_key(8.0, 0.97, true, &colors);
        assert!(prev.is_compatible_stale(&next));

        let unblurred = compute_blur_cache_key(0.0, 0.97, true, &colors);
        assert!(!unblurred.is_compatible_stale(&next));

        let toggled_sub = compute_blur_cache_key(8.0, 0.97, false, &colors);
        assert!(!prev.is_compatible_stale(&toggled_sub));

        let rescaled = compute_blur_cache_key(8.0, 1.00, true, &colors);
        assert!(!prev.is_compatible_stale(&rescaled));
    }

    #[test]
    fn hover_pill_centers_asymmetric_cjk_ink_vertically_without_line_overlap() {
        let draw_y = 240.0;
        let main_font_px = 36.0;
        let line_spacing_pad = main_font_px * LINE_PAD_EM;
        let main_height = 48.0;
        let current_height = main_height + line_spacing_pad * 2.0;

        // Simulate CJK glyph ink shifted visibly downward inside logical_rect (12px top vs 2px bottom)
        let cjk_ink_y = (12.0, 46.0);
        for main_scale in [0.97_f32, 1.0_f32, 1.05_f32] {
            let (ink_top, ink_bot) = scaled_ink_y(
                cjk_ink_y,
                draw_y + line_spacing_pad * main_scale,
                current_height * 0.45,
                main_scale,
            );
            let rect = compute_hover_pill_rect(
                36.0,
                500.0,
                572.0,
                draw_y,
                current_height,
                main_font_px,
                ink_top,
                ink_bot,
                0.0,
                120.0,
            );
            let top_pad = ink_top - rect.y();
            let bot_pad = (rect.y() + rect.height()) - ink_bot;
            assert!(
                (top_pad - bot_pad).abs() <= 0.5,
                "CJK hover pill top pad ({top_pad}) must equal bottom pad ({bot_pad}) at scale {main_scale}"
            );
            let left_pad = 36.0 - rect.x();
            let right_pad = (rect.x() + rect.width()) - (36.0 + 120.0);
            assert!(
                (left_pad - right_pad).abs() <= 0.5,
                "hover pill left pad ({left_pad}) must equal right pad ({right_pad}) at scale {main_scale}"
            );
            assert!(
                rect.y() >= draw_y - 0.01
                    && rect.y() + rect.height() <= draw_y + current_height + 0.01,
                "hover pill ({rect:?}) must not overlap adjacent lines [{draw_y}, {}]",
                draw_y + current_height
            );
        }

        // With translation + trailing background vocal visible
        let trans_h = 22.0;
        let bg_h = 30.0;
        let bg_gap = main_font_px * 0.22;
        let total_h = main_height + trans_h + line_spacing_pad * 2.0 + bg_h + bg_gap;
        let mut ink = VerticalInk::default();
        let main_y = draw_y + line_spacing_pad;
        let trans_y = main_y + main_height;
        ink.include(main_y, (11.0, 45.0));
        ink.include(trans_y, (5.0, 20.0));
        ink.include(trans_y + trans_h + bg_gap, (7.0, 27.0));
        let (ink_top, ink_bot) = ink.bounds.unwrap();
        let rect = compute_hover_pill_rect(
            36.0,
            500.0,
            572.0,
            draw_y,
            total_h,
            main_font_px,
            ink_top,
            ink_bot,
            0.0,
            180.0,
        );
        let top_pad = ink_top - rect.y();
        let bot_pad = (rect.y() + rect.height()) - ink_bot;
        assert!((top_pad - bot_pad).abs() <= 0.5);
        assert!(rect.y() >= draw_y - 0.01 && rect.y() + rect.height() <= draw_y + total_h + 0.01);
    }

    #[test]
    fn hover_pill_centers_rasterized_lyrics_with_word_motion_and_sublines() {
        crate::run_gtk_test(|| {
            let mut engine = LyricsLayoutEngine::default();
            let context =
                crate::LyricsView::new(Arc::new(am_core::AtomicClockStore::new())).pango_context();
            let lyrics = Arc::new(
                crate::parse_ttml(
                    "<tt xmlns:ttm='http://www.w3.org/ns/ttml#metadata'><body><div>\
                     <p begin='0s' end='4s'>中文歌词居中测试</p>\
                     <p begin='4s' end='8s'>English Lyric Line that wraps over several rows at smaller widths</p>\
                     <p begin='8s' end='12s'><span begin='8s' end='8.4s'>中英 </span><span begin='8.4s' end='12s'>Mixed</span>\
                     <span ttm:role='x-translation' xml:lang='zh'>中文翻译</span>\
                     <span ttm:role='x-roman' xml:lang='en-Latn'>zhong ying</span></p>\
                     <p begin='12s' end='16s'><span begin='12s' end='12.4s'>Good </span><span begin='12.4s' end='16s'>night</span></p>\
                     <p begin='16s' end='20s'>Test <span ttm:role='x-bg'>(echo)</span></p>\
                     <p begin='20s' end='24s'>Moonlit seas</p>\
                     <p begin='24s' end='28s'>Enjoy quiet spring</p>\
                     <p begin='28s' end='32s'>君と歩く夜道</p>\
                     </div></body></tt>",
                )
                .unwrap(),
            );
            let mut colors = build_lyrics_color_set(&DynamicPalette::default_dark(), true);
            // Ignore the diffuse halo when measuring actual glyph edges.
            colors.glow_strength = 0.0;
            for (width, narrow) in [
                (480, false),
                (500, true),
                (740, true),
                (800, false),
                (900, false),
            ] {
                engine.set_narrow_fullscreen_layout(narrow);
                let height = if width == 800 { 1000 } else { 800 };
                engine.set_fullscreen_size(if narrow { width } else { 1600 }, height);
                engine.ensure_measured(
                    &context,
                    width,
                    height - if narrow { 154 } else { 136 },
                    Some(&lyrics),
                    true,
                    true,
                );
                for idx in 0..engine.cached_lines.len() {
                    engine.ensure_line_words(&context, idx);
                    let line = &engine.processed.as_ref().unwrap().lines[idx];
                    let cached = &engine.cached_lines[idx];
                    if idx == 2 {
                        assert!(cached.trans_layout.is_some() && cached.roman_layout.is_some());
                        assert!(!cached.main_words.is_empty());
                        let sub_h = engine.sub_font_px * 1.5;
                        assert!((cached.trans_height - sub_h).abs() < 0.01);
                        assert!((cached.roman_height - sub_h).abs() < 0.01);
                        let group_height =
                            cached.main_height + 2.0 * (engine.main_font_px * LINE_PAD_EM + sub_h);
                        assert!((cached.base_height - group_height).abs() < 0.01);
                    }
                    for active in [false, true] {
                        let anim = &mut engine.anims[idx];
                        anim.is_active = active;
                        anim.hover_alpha = 1.0;
                        anim.pos_y.set_position(30.25);
                        anim.main_scale
                            .set_position(if active { 100.0 } else { 97.0 });
                        anim.main_anim
                            .set_active(active, line.raw_start_ms as f64 + 2200.0, true);
                        anim.bg_anim
                            .set_active(active, line.raw_start_ms as f64 + 2200.0, true);
                        anim.bg_slide_y
                            .set_position(if active { 0.0 } else { -80.0 });
                        if active {
                            anim.current_height = cached.base_height + cached.bg_extra_height;
                        }
                        let group = capture_single_line_group(
                            line,
                            cached,
                            anim,
                            engine.horizontal_padding,
                            engine.content_width,
                            width as f32,
                            engine.main_font_px,
                            false,
                            1.0,
                            true,
                            true,
                            true,
                            false,
                            false,
                            true,
                            &colors,
                        )
                        .unwrap();
                        let rect = group.hover_pill.unwrap().bounds();
                        // Capsule must stay strictly inside the viewport (never clipped).
                        assert!(
                            rect.x() >= 4.0 - 0.01
                                && rect.x() + rect.width() <= width as f32 - 3.99,
                            "width {width} idx {idx} active {active}: pill {rect:?} clipped viewport"
                        );
                        if narrow {
                            if idx == 0 {
                                assert!(rect.width() < engine.content_width - 1.0);
                            }
                            if !active && idx == 0 {
                                // Check the transform itself, independent of animated word ink.
                                let node =
                                    group.sharp.downcast_ref::<gsk::TransformNode>().unwrap();
                                let (sx, _, _, sy, _, _) = node.transform().to_2d();
                                assert!((sx - 0.97).abs() < 0.001);
                                assert_eq!(sx, sy);
                            }
                        }
                        let mut surface =
                            gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, width, 500)
                                .unwrap();
                        group
                            .sharp
                            .draw(&gtk::cairo::Context::new(&surface).unwrap());
                        let stride = surface.stride() as usize;
                        let pixels = surface.data().unwrap();
                        let mut rows =
                            pixels
                                .chunks_exact(stride)
                                .enumerate()
                                .filter_map(|(y, row)| {
                                    row.iter().any(|&alpha| alpha >= 12).then_some(y)
                                });
                        let top = rows.next().unwrap() as f32;
                        let bottom = rows.next_back().unwrap() as f32 + 1.0;
                        let mut min_col = width;
                        let mut max_col = 0i32;
                        for row in pixels.chunks_exact(stride) {
                            for (x, &alpha) in row.iter().take(width as usize).enumerate() {
                                if alpha >= 12 {
                                    min_col = min_col.min(x as i32);
                                    max_col = max_col.max(x as i32 + 1);
                                }
                            }
                        }
                        // Symmetric horizontal padding around visible ink (exact at rest;
                        // active emphasize word scale may expand the first/last glyph by a few px).
                        let left_pad = min_col as f32 - rect.x();
                        let right_pad = (rect.x() + rect.width()) - max_col as f32;
                        let h_tol = if active { 4.5 } else { 2.5 };
                        assert!(
                            (left_pad - right_pad).abs() <= h_tol,
                            "width {width} idx {idx} active {active}: asymmetric hover pill horizontal pad left={left_pad} right={right_pad} (tol={h_tol}) rect={rect:?} ink_x=({min_col},{max_col})"
                        );
                        // Verify optical vertical centroid stays centered on resting lines
                        // and within the word-float lift allowance while actively singing.
                        if [5, 6, 0, 7].contains(&idx) {
                            assert_eq!(cached.main_layout.line_count(), 1);
                            let mut weight = 0.0_f64;
                            let mut moment = 0.0_f64;
                            for (y, row) in pixels.chunks_exact(stride).enumerate() {
                                let alpha: f64 =
                                    row.iter().take(width as usize).map(|&a| f64::from(a)).sum();
                                weight += alpha;
                                moment += alpha * (y as f64 + 0.5);
                            }
                            let offset = (moment / weight) as f32 - rect.center().y();
                            let tol = if active {
                                engine.main_font_px * 0.12
                            } else {
                                1.0
                            };
                            assert!(
                                offset.abs() <= tol,
                                "width {width} idx {idx} active {active}: optical vertical offset {offset} (tol={tol})"
                            );
                        }
                        assert!(top >= rect.y() - 1.5);
                        assert!(bottom <= rect.y() + rect.height() + 1.5);
                    }
                }
            }
        });
    }

    #[test]
    fn duet_right_aligned_lines_keep_symmetric_margin_and_never_clip() {
        crate::run_gtk_test(|| {
            let mut engine = LyricsLayoutEngine::default();
            let context =
                crate::LyricsView::new(Arc::new(am_core::AtomicClockStore::new())).pango_context();
            let lyrics = Arc::new(
                crate::parse_ttml(
                    "<tt xmlns:ttm='http://www.w3.org/ns/ttml#metadata'>\
                     <head><metadata>\
                       <ttm:agent type='person' xml:id='v1'/>\
                       <ttm:agent type='person' xml:id='v2'/>\
                     </metadata></head>\
                     <body><div>\
                       <p begin='0s' end='4s' ttm:agent='v1'>Left singer opening phrase</p>\
                       <p begin='4s' end='8s' ttm:agent='v2'>Oh</p>\
                       <p begin='8s' end='14s' ttm:agent='v2'>Right singer long line that definitely must wrap before reaching the right viewport edge safely</p>\
                       <p begin='14s' end='18s' ttm:agent='v2'>中文对唱右对齐测试</p>\
                     </div></body></tt>",
                )
                .unwrap(),
            );
            let mut colors = build_lyrics_color_set(&DynamicPalette::default_dark(), true);
            colors.glow_strength = 0.0;

            for (width, height, narrow) in [
                (500, 800, true),
                (740, 900, true),
                (880, 800, false),
                (1280, 800, false),
                (1920, 1080, false),
            ] {
                let col_w = if narrow {
                    width
                } else {
                    width - (width as f32 * 0.45).round() as i32 - 80
                };
                engine.set_narrow_fullscreen_layout(narrow);
                engine.set_fullscreen_size(if narrow { width } else { col_w + 80 }, height);
                engine.ensure_measured(
                    &context,
                    col_w,
                    height - if narrow { 154 } else { 136 },
                    Some(&lyrics),
                    true,
                    true,
                );
                let proc_lyrics = engine.processed.as_ref().unwrap();
                assert!(proc_lyrics.has_duet_line);
                assert!(!proc_lyrics.lines[0].is_duet_right);
                assert!(proc_lyrics.lines[1].is_duet_right);
                assert!(proc_lyrics.lines[2].is_duet_right);
                assert!(proc_lyrics.lines[3].is_duet_right);

                // Symmetric left/right horizontal margin inside the lyric viewport.
                let h_pad = engine.horizontal_padding;
                assert!(
                    (h_pad + engine.content_width - (col_w as f32 - h_pad)).abs() < 0.01,
                    "col_w={col_w} h_pad={h_pad} content_w={}",
                    engine.content_width
                );

                for idx in [0, 1, 2, 3] {
                    let line = &proc_lyrics.lines[idx];
                    let cached = &engine.cached_lines[idx];
                    for active in [false, true] {
                        let anim = &mut engine.anims[idx];
                        anim.is_active = active;
                        anim.hover_alpha = 1.0;
                        anim.pos_y.set_position(40.0);
                        anim.main_scale
                            .set_position(if active { 100.0 } else { 97.0 });
                        anim.current_height = cached.base_height;
                        let group = capture_single_line_group(
                            line,
                            cached,
                            anim,
                            h_pad,
                            engine.content_width,
                            col_w as f32,
                            engine.main_font_px,
                            true,
                            1.0,
                            true,
                            true,
                            true,
                            false,
                            false,
                            true,
                            &colors,
                        )
                        .unwrap();
                        let rect = group.hover_pill.unwrap().bounds();
                        assert!(
                            rect.x() >= 4.0 - 0.01
                                && rect.x() + rect.width() <= col_w as f32 - 3.99,
                            "col_w={col_w} narrow={narrow} idx={idx} active={active}: hover pill {rect:?} out of bounds"
                        );
                        let mut surface =
                            gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, col_w, 500)
                                .unwrap();
                        group
                            .sharp
                            .draw(&gtk::cairo::Context::new(&surface).unwrap());
                        let stride = surface.stride() as usize;
                        let pixels = surface.data().unwrap();
                        let mut min_col = col_w;
                        let mut max_col = 0i32;
                        for row in pixels.chunks_exact(stride) {
                            for (x, &alpha) in row.iter().take(col_w as usize).enumerate() {
                                if alpha >= 12 {
                                    min_col = min_col.min(x as i32);
                                    max_col = max_col.max(x as i32 + 1);
                                }
                            }
                        }
                        assert!(
                            min_col >= (h_pad - 2.5).floor() as i32,
                            "col_w={col_w} idx={idx} active={active}: min_col={min_col} < h_pad={h_pad}"
                        );
                        assert!(
                            max_col <= (col_w as f32 - h_pad + 2.5).ceil() as i32,
                            "col_w={col_w} idx={idx} active={active}: max_col={max_col} > right_edge={}",
                            col_w as f32 - h_pad
                        );
                        if line.is_duet_right {
                            let left_pad = min_col as f32 - rect.x();
                            let right_pad = (rect.x() + rect.width()) - max_col as f32;
                            assert!(
                                (left_pad - right_pad).abs() <= 2.5,
                                "col_w={col_w} idx={idx} active={active}: duet hover pill asymmetric left={left_pad} right={right_pad}"
                            );
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn wide_lyrics_fade_only_at_the_edges_of_the_inset_viewport() {
        crate::run_gtk_test(|| {
            for h in [364.0, 664.0, 864.0, 944.0, 1304.0] {
                let bounds = graphene::Rect::new(0.0, 0.0, 500.0, h);
                let fade = compute_vertical_fade_metrics(h, false);
                let snapshot = gtk::Snapshot::new();
                append_top_bottom_feather_mask(&snapshot, &bounds, &bounds, fade, 1.0, 1.0);
                let node = snapshot.to_node().unwrap();
                let stops = node
                    .downcast_ref::<gsk::LinearGradientNode>()
                    .unwrap()
                    .color_stops();
                assert_eq!(stops.len(), 6);
                for (offset, alpha) in [
                    (0.0, 0.0),
                    (0.05, 0.6),
                    (0.10, 1.0),
                    (0.75, 1.0),
                    (0.85, 0.6),
                    (1.0, 0.0),
                ] {
                    let stop = stops
                        .iter()
                        .find(|s| (s.offset() - offset).abs() < 1e-6)
                        .unwrap();
                    assert!((stop.color().alpha() - alpha).abs() < 1e-6);
                }
            }
        });
    }

    #[test]
    fn narrow_fade_metrics_protect_overlay_safe_zones_and_clamp() {
        for (height, ramp) in [
            (346.0, 27.68),
            (646.0, 51.68),
            (926.0, 74.08),
            (1286.0, 80.0),
        ] {
            let fade = compute_vertical_fade_metrics(height, true);
            assert!((fade.top_fade_px - ramp).abs() < 0.001);
            assert_eq!(fade.bot_fade_px, fade.top_fade_px);
            assert_eq!(fade.bot_clear_px, 64.0);
        }
        let compact = compute_vertical_fade_metrics(120.0, true);
        let total = compact.top_fade_px + compact.bot_clear_px + compact.bot_fade_px;
        assert!(total <= 120.0 * 0.78 + 0.01);
    }

    #[test]
    fn paused_lyrics_keep_depth_blur_and_cache_eligibility() {
        crate::run_gtk_test(|| {
            let mut engine = LyricsLayoutEngine::default();
            let context = gtk::Label::new(None).pango_context();
            let lyrics = Arc::new(
                crate::parse_ttml(
                    "<tt xmlns:ttm='http://www.w3.org/ns/ttml#metadata'><body><div>\
                     <p begin='0s' end='4s'>Active line</p>\
                     <p begin='4s' end='8s'>Next line with bg <span ttm:role='x-bg'>(echo)</span></p>\
                     </div></body></tt>",
                )
                .unwrap(),
            );
            assert!(engine.ensure_measured(&context, 900, 720, Some(&lyrics), true, true));
            engine.anims[0].is_active = true;
            engine.anims[0].blur_px = 0.0;
            engine.anims[1].is_active = false;
            engine.anims[1].blur_px = 3.0;
            engine.anims[1].main_scale.set_position(97.0);
            engine.anims[1].bg_slide_y.set_position(-80.0);
            engine.anims[1].bg_scale.set_position(75.0);

            let gtk_blur =
                (engine.anims[1].blur_px * GTK_BLUR_RADIUS_SCALE).min(MAX_GTK_BLUR_RADIUS_PX);
            assert!(
                is_line_blur_cache_eligible(
                    &engine.cached_lines[1],
                    &engine.anims[1],
                    false,
                    gtk_blur,
                    0.0
                ),
                "paused inactive line must remain eligible for pre-baked depth blur cache"
            );
            assert!(
                !is_line_blur_cache_eligible(
                    &engine.cached_lines[1],
                    &engine.anims[1],
                    false,
                    gtk_blur,
                    0.5
                ),
                "a reading transition must bypass all fully blurred rows"
            );
            engine.anims[1].hover_alpha = 1.0;
            assert!(
                !is_line_blur_cache_eligible(
                    &engine.cached_lines[1],
                    &engine.anims[1],
                    false,
                    gtk_blur,
                    1.0
                ),
                "a hovered row should remain clear"
            );
        });
    }
}
