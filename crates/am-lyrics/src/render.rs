//! GTK4 GSK 240Hz 纯原生歌词渲染管线（零 `GskGLShader`、零热路径 CSS 查询）。
//!
//! 特性：
//! - `Screen`（暗色）/ `Multiply`（亮色）原生 `gsk::BlendMode` 混合通道；
//! - 顶底 5 采样点 smoothstep 羽化渐隐遮罩（Unsynced 按 `scroll_y` 动态引入，纯音乐占位跳过）；
//! - 逐词/逐字素簇独立单元亚像素平移（`f32` `snapshot.translate`）、连续扫光波前（`push_mask(Alpha)`）、
//!   `gsk::Shadow` 柔和辉光、以及确定性双层亮度交叉淡出；
//! - 严密内扩裁剪景深 `push_blur` 与悬停平滑去模糊。

use am_core::{DynamicPalette, RgbaColor};
use gtk4 as gtk;
use gtk4::{gdk, graphene, gsk, prelude::*};

use crate::interlude::InterludeDotsSnapshot;
use crate::layout_engine::{
    CachedLineVisuals, CharUnit, LineAnimEntry, LyricsLayoutEngine, WordUnit,
};
use crate::timeline::ProcessedLine;
use crate::word_anim::{DEFAULT_WORD_FADE_WIDTH, WordCharTransform, compute_line_wave_pos};

#[derive(Clone, Copy)]
pub struct LyricsColorSet {
    pub active: gdk::RGBA,
    pub inactive: gdk::RGBA,
    pub bg_active: gdk::RGBA,
    pub bg_inactive: gdk::RGBA,
    pub sub_active: gdk::RGBA,
    pub sub_inactive: gdk::RGBA,
    pub glow: gdk::RGBA,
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

#[must_use]
pub fn build_lyrics_color_set(palette: &DynamicPalette, use_blend: bool) -> LyricsColorSet {
    if use_blend {
        if palette.is_dark {
            LyricsColorSet {
                active: gdk::RGBA::new(0.96, 0.98, 1.0, 0.96),
                inactive: gdk::RGBA::new(0.84, 0.88, 0.96, 0.44),
                bg_active: gdk::RGBA::new(0.90, 0.93, 1.0, 0.84),
                bg_inactive: gdk::RGBA::new(0.78, 0.83, 0.92, 0.34),
                sub_active: gdk::RGBA::new(0.90, 0.93, 0.98, 0.84),
                sub_inactive: gdk::RGBA::new(0.82, 0.86, 0.94, 0.38),
                glow: gdk::RGBA::new(
                    lerp_f32(1.0, palette.accent.r, 0.22),
                    lerp_f32(1.0, palette.accent.g, 0.22),
                    lerp_f32(1.0, palette.accent.b, 0.22),
                    1.0,
                ),
                hover_pill: gdk::RGBA::new(1.0, 1.0, 1.0, 0.085),
                dot_active: gdk::RGBA::new(0.96, 0.98, 1.0, 0.95),
            }
        } else {
            LyricsColorSet {
                active: gdk::RGBA::new(0.08, 0.09, 0.14, 0.95),
                inactive: gdk::RGBA::new(0.24, 0.26, 0.34, 0.48),
                bg_active: gdk::RGBA::new(0.14, 0.16, 0.24, 0.82),
                bg_inactive: gdk::RGBA::new(0.28, 0.30, 0.38, 0.36),
                sub_active: gdk::RGBA::new(0.16, 0.18, 0.26, 0.80),
                sub_inactive: gdk::RGBA::new(0.26, 0.28, 0.36, 0.40),
                glow: gdk::RGBA::new(palette.accent.r, palette.accent.g, palette.accent.b, 1.0),
                hover_pill: gdk::RGBA::new(0.0, 0.0, 0.0, 0.055),
                dot_active: gdk::RGBA::new(0.10, 0.12, 0.18, 0.90),
            }
        }
    } else {
        let active = to_gdk_rgba(palette.lyric_active);
        let inactive = to_gdk_rgba(palette.lyric_inactive);
        let bg_inactive = to_gdk_rgba(palette.lyric_bg_vocal);
        LyricsColorSet {
            active,
            inactive,
            bg_active: scale_alpha(active, 0.90),
            bg_inactive: scale_alpha(bg_inactive, 0.65),
            sub_active: scale_alpha(active, 0.78),
            sub_inactive: scale_alpha(inactive, 0.88),
            glow: gdk::RGBA::new(
                lerp_f32(active.red(), palette.accent.r, 0.32),
                lerp_f32(active.green(), palette.accent.g, 0.32),
                lerp_f32(active.blue(), palette.accent.b, 0.32),
                1.0,
            ),
            hover_pill: if palette.is_dark {
                gdk::RGBA::new(1.0, 1.0, 1.0, 0.08)
            } else {
                gdk::RGBA::new(0.0, 0.0, 0.0, 0.05)
            },
            dot_active: scale_alpha(active, 0.92),
        }
    }
}

/// 在已进入顶部/底部透明遮罩后的纯歌词前景渲染入口。
#[allow(clippy::too_many_arguments)]
pub fn render_lyrics_foreground(
    snapshot: &gtk::Snapshot,
    viewport_bounds: &graphene::Rect,
    engine: &LyricsLayoutEngine,
    colors: &LyricsColorSet,
    visible_indices: &[usize],
    interlude_draw: Option<(&InterludeDotsSnapshot, f32, f32)>,
    hover_unblur: f32,
    blur_allowed: bool,
    is_playing: bool,
    is_unsynced: bool,
    is_non_dynamic: bool,
    show_translations: bool,
    top_fade_strength: f32,
    bottom_fade_strength: f32,
) {
    let apply_edge_mask = top_fade_strength > 0.01 || bottom_fade_strength > 0.01;
    if apply_edge_mask {
        snapshot.push_mask(gsk::MaskMode::Alpha);
    }

    if let Some((dots_snap, dots_x, dots_y)) = interlude_draw {
        draw_interlude_dots(
            snapshot,
            dots_snap,
            dots_x,
            dots_y,
            engine.main_font_px,
            engine.interlude_box_height,
            colors,
        );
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

            draw_single_line_group(
                snapshot,
                line,
                cached,
                anim,
                h_pad,
                content_w,
                engine.main_font_px,
                has_duet,
                hover_unblur,
                blur_allowed,
                is_playing,
                is_unsynced,
                is_non_dynamic,
                show_translations,
                colors,
            );
        }
    }

    if apply_edge_mask {
        snapshot.pop();
        append_top_bottom_feather_mask(
            snapshot,
            viewport_bounds,
            top_fade_strength,
            bottom_fade_strength,
        );
        snapshot.pop();
    }
}

fn append_top_bottom_feather_mask(
    snapshot: &gtk::Snapshot,
    bounds: &graphene::Rect,
    top_strength: f32,
    bottom_strength: f32,
) {
    let h = bounds.height();
    if h <= 1.0 {
        return;
    }

    let top_px = (h * 0.12).clamp(32.0, 96.0);
    let bot_px = (h * 0.14).clamp(40.0, 112.0);
    let t_top = (top_px / h).clamp(0.01, 0.35);
    let t_bot = (bot_px / h).clamp(0.01, 0.35);

    // 5 点 smoothstep 曲线（3u^2 - 2u^3）消除马赫带
    const U_SAMPLES: [(f32, f32); 5] = [
        (0.00, 0.000),
        (0.25, 0.15625),
        (0.50, 0.500),
        (0.75, 0.84375),
        (1.00, 1.000),
    ];

    let mut stops = [gsk::ColorStop::new(0.0, gdk::RGBA::WHITE); 10];
    for (i, &(u, s)) in U_SAMPLES.iter().enumerate() {
        let a = lerp_f32(1.0, s, top_strength);
        stops[i] = gsk::ColorStop::new(u * t_top, gdk::RGBA::new(1.0, 1.0, 1.0, a));
    }
    for (i, &(u, s)) in U_SAMPLES.iter().enumerate() {
        let rev_s = 1.0 - s;
        let a = lerp_f32(1.0, rev_s, bottom_strength);
        let offset = (1.0 - t_bot) + u * t_bot;
        stops[5 + i] = gsk::ColorStop::new(offset, gdk::RGBA::new(1.0, 1.0, 1.0, a));
    }

    snapshot.append_linear_gradient(
        bounds,
        &graphene::Point::new(0.0, bounds.y()),
        &graphene::Point::new(0.0, bounds.y() + h),
        &stops,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_single_line_group(
    snapshot: &gtk::Snapshot,
    line: &ProcessedLine,
    cached: &CachedLineVisuals,
    anim: &LineAnimEntry,
    h_pad: f32,
    content_w: f32,
    main_font_px: f32,
    has_duet: bool,
    hover_unblur: f32,
    blur_allowed: bool,
    is_playing: bool,
    is_unsynced: bool,
    is_non_dynamic: bool,
    show_translations: bool,
    colors: &LyricsColorSet,
) {
    let draw_y = anim.pos_y.position() as f32;
    let line_x_off = if has_duet && line.is_duet_right {
        content_w * 0.15
    } else {
        0.0
    };

    snapshot.save();
    snapshot.translate(&graphene::Point::new(h_pad, draw_y));

    if !is_unsynced && anim.hover_alpha > 0.004 {
        let pill_color = scale_alpha(colors.hover_pill, anim.hover_alpha);
        let hover_rect =
            graphene::Rect::new(-14.0, -6.0, content_w + 28.0, anim.current_height + 12.0);
        let rounded = gsk::RoundedRect::from_rect(hover_rect, 14.0);
        snapshot.push_rounded_clip(&rounded);
        snapshot.append_color(&pill_color, &hover_rect);
        snapshot.pop();
    }

    // 主行缩放（基于中心偏左/偏右锚点）
    let main_scale = ((anim.main_scale.position() as f32) / 100.0).clamp(0.7, 1.2);
    let anchor_x = if has_duet && line.is_duet_right {
        content_w
    } else {
        0.0
    };
    let anchor_y = anim.current_height * 0.45;
    if (main_scale - 1.0).abs() > 0.001 {
        snapshot.translate(&graphene::Point::new(anchor_x, anchor_y));
        snapshot.scale(main_scale, main_scale);
        snapshot.translate(&graphene::Point::new(-anchor_x, -anchor_y));
    }

    // 景深模糊（受悬停平滑去模糊 hover_unblur 与 240Hz 看门狗控制；无裁剪闪烁）
    let effective_blur = if blur_allowed && !is_unsynced {
        anim.blur_px * (1.0 - hover_unblur).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let use_blur = effective_blur > 0.25;
    if use_blur {
        let pad = (effective_blur * 3.0).ceil() + 24.0;
        let clip_rect = graphene::Rect::new(
            cached.ink_bounds.x() - pad,
            cached.ink_bounds.y() - pad,
            cached.ink_bounds.width() + pad * 2.0,
            cached.ink_bounds.height() + pad * 2.0,
        );
        snapshot.push_clip(&clip_rect);
        snapshot.push_blur(f64::from(effective_blur));
    }

    let hover_boost = if is_unsynced { 0.0 } else { hover_unblur };
    let line_spacing_pad = main_font_px * 0.42;
    let sub_gap = main_font_px * 0.16;
    let bg_gap = main_font_px * 0.22;

    // 背景人声几何计算（bgSlideY + bgScale）
    let slide_y = anim.bg_slide_y.position() as f32;
    let bg_active_prog = (1.0 - slide_y.abs() / 80.0).clamp(0.0, 1.0);
    let bg_visible =
        cached.bg_layout.is_some() && (!is_playing || anim.is_active || bg_active_prog > 0.01);

    let mut cur_y = line_spacing_pad;
    if bg_visible && line.is_bg_first {
        let bg_total = cached.bg_height + bg_gap;
        let bg_y = cur_y + (slide_y / 100.0) * bg_total;
        draw_bg_line(
            snapshot,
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
        );
        cur_y += bg_total * bg_active_prog;
    }

    // 绘制主歌词行
    draw_main_line(
        snapshot,
        cached,
        anim,
        line_x_off,
        cur_y,
        main_font_px,
        hover_boost,
        is_unsynced,
        is_non_dynamic,
        colors,
    );
    cur_y += cached.main_height;

    // 翻译与音译副行
    if show_translations {
        let sub_alpha_factor = if is_unsynced {
            0.82
        } else {
            let base = lerp_f32(0.30, 0.78, anim.main_anim.bright_mix as f32);
            lerp_f32(base, 0.80, hover_boost * 0.55)
        };
        let sub_color = with_alpha(colors.sub_active, sub_alpha_factor);

        if let Some(ref tr) = cached.trans_layout {
            cur_y += sub_gap;
            snapshot.save();
            snapshot.translate(&graphene::Point::new(line_x_off, cur_y));
            snapshot.append_layout(tr, &sub_color);
            snapshot.restore();
            cur_y += cached.trans_height;
        }
        if let Some(ref rm) = cached.roman_layout {
            cur_y += sub_gap * 0.8;
            snapshot.save();
            snapshot.translate(&graphene::Point::new(line_x_off, cur_y));
            snapshot.append_layout(rm, &sub_color);
            snapshot.restore();
            cur_y += cached.roman_height;
        }
    }

    if bg_visible && !line.is_bg_first {
        let bg_y = cur_y + bg_gap + (slide_y / 100.0) * (cached.bg_height + bg_gap);
        draw_bg_line(
            snapshot,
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
        );
    }

    if use_blur {
        snapshot.pop();
        snapshot.pop();
    }

    snapshot.restore();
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
) {
    if is_unsynced {
        let color = with_alpha(colors.active, 0.92);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(line_x_off, y_top));
        snapshot.append_layout(&cached.main_layout, &color);
        snapshot.restore();
        return;
    }

    let mix = anim.main_anim.bright_mix as f32;
    let rest_alpha = lerp_f32(0.20, 0.50, hover_boost);

    if is_non_dynamic || !cached.main_words_built || cached.main_words.is_empty() {
        let alpha = lerp_f32(rest_alpha, 0.85, mix);
        let color = with_alpha(colors.active, alpha);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(line_x_off, y_top));
        snapshot.append_layout(&cached.main_layout, &color);
        snapshot.restore();
        return;
    }

    // 纯静止且亮层完全退出：走整行 L1 零开销快路径
    if mix <= 0.002 && !anim.main_anim.settling_words {
        let color = with_alpha(colors.active, rest_alpha);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(line_x_off, y_top));
        snapshot.append_layout(&cached.main_layout, &color);
        snapshot.restore();
        return;
    }

    let bright_alpha = lerp_f32(rest_alpha, 0.85, mix);
    let dark_alpha = lerp_f32(rest_alpha, 0.85 * 0.40, mix);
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
    draw_word_units(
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
        mix,
    );
    snapshot.restore();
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
) {
    let Some(ref bg_layout) = cached.bg_layout else {
        return;
    };
    let bg_spring_scale = ((anim.bg_scale.position() as f32) / 100.0).clamp(0.5, 1.2);
    let bg_scale = bg_spring_scale * (0.8 + 0.2 * bg_active_prog);
    let mix = anim.bg_anim.bright_mix as f32;
    let base_op = (0.4 * bg_active_prog).clamp(0.0, 1.0);
    let rest_alpha = lerp_f32(0.20, 0.45, hover_boost) * base_op;

    snapshot.save();
    snapshot.translate(&graphene::Point::new(line_x_off, y_top));
    if (bg_scale - 1.0).abs() > 0.001 {
        let ay = cached.bg_height * 0.5;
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
        let alpha = lerp_f32(rest_alpha, 0.85 * base_op, mix);
        let color = with_alpha(colors.bg_active, alpha);
        snapshot.append_layout(bg_layout, &color);
        snapshot.restore();
        return;
    }

    let bright_rgba = with_alpha(colors.bg_active, lerp_f32(rest_alpha, 0.85 * base_op, mix));
    let dark_rgba = with_alpha(
        colors.bg_active,
        lerp_f32(rest_alpha, 0.85 * 0.40 * base_op, mix),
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

    draw_word_units(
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
        mix,
    );
    snapshot.restore();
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
    bright_mix: f32,
) {
    for word in words {
        if !word.emp_chars.is_empty() {
            for ch in &word.emp_chars {
                let xform = emp_chars
                    .get(ch.emp_runtime_idx)
                    .map(|r| r.transform())
                    .unwrap_or(WordCharTransform::IDENTITY);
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
                    bright_mix,
                );
            }
            continue;
        }

        let float_y_px = word
            .float_runtime_idx
            .and_then(|idx| floats.get(idx))
            .map(|r| r.offset_y_em() * font_px)
            .unwrap_or(0.0);

        snapshot.save();
        snapshot.translate(&graphene::Point::new(word.x_left, word.y_top + float_y_px));
        draw_swept_layout(
            snapshot,
            &word.layout,
            word.width,
            word.height,
            word.width_before,
            wave_pos,
            fade_width,
            bright_rgba,
            dark_rgba,
        );
        snapshot.restore();
    }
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
    bright_mix: f32,
) {
    let dx = xform.offset_x_em * font_px;
    let dy = xform.offset_y_em * font_px;

    snapshot.save();
    snapshot.translate(&graphene::Point::new(ch.x_left + dx, ch.y_top + dy));

    if (xform.scale - 1.0).abs() > 0.001 {
        let ax = ch.width * 0.5;
        let ay = ch.baseline_local;
        snapshot.translate(&graphene::Point::new(ax, ay));
        snapshot.scale(xform.scale, xform.scale);
        snapshot.translate(&graphene::Point::new(-ax, -ay));
    }

    let glow_alpha = xform.glow_alpha * bright_mix;
    let glow_radius_px = xform.glow_radius_em * font_px;
    let use_shadow = glow_alpha > 0.01 && glow_radius_px > 0.25;
    if use_shadow {
        let shadow_color = with_alpha(glow_base, glow_alpha);
        snapshot.push_shadow(&[gsk::Shadow::new(shadow_color, 0.0, 0.0, glow_radius_px)]);
    }

    draw_swept_layout(
        snapshot,
        &ch.layout,
        ch.width,
        ch.height,
        ch.width_before,
        wave_pos,
        fade_width,
        bright_rgba,
        dark_rgba,
    );

    if use_shadow {
        snapshot.pop();
    }
    snapshot.restore();
}

#[allow(clippy::too_many_arguments)]
fn draw_swept_layout(
    snapshot: &gtk::Snapshot,
    layout: &gtk::pango::Layout,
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
        snapshot.append_layout(layout, &bright_rgba);
        return;
    }
    if grad_x1 <= 0.0 {
        snapshot.append_layout(layout, &dark_rgba);
        return;
    }

    let bounds = graphene::Rect::new(-2.0, -4.0, width + 4.0, height + 8.0);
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
    snapshot.append_layout(layout, &gdk::RGBA::WHITE);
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
    if (snap.scale - 1.0).abs() > 0.001 {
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
