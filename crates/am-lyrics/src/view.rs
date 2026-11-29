//! `LyricsView` 自定义 GTK4 AMLL 原生歌词引擎：
//! - 240Hz `GdkFrameClock` 驱动（`map`/`unmap` 按需挂载，呈现时钟对齐，零每帧堆分配）；
//! - SPlayer-Next AMLL 基准参数：自适应 `48px/700` 主字号 + `0.5×` 翻译字号、`0.35` 焦距重心、
//!   滚屏弹簧 (`mass=1, damping=15, stiffness=100`) + 聚焦行缩放弹簧 (`mass=1, damping=20, stiffness=100`)；
//! - 预缓存单音节布局实现零重排逐字弹性上浮、`0.5` 宽羽化掩码扫光、柔和发光光晕与 420ms 平滑淡出；
//! - 显着分层且严密裁剪的逐行景深 `push_blur`、180ms 悬停平滑过渡与区域裁剪 `Screen` (`Plus-Lighter`) 融合。

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Instant;

use am_core::{AudioClockReader, DynamicPalette, RgbaColor};
use gtk4 as gtk;
use gtk4::gdk;
use gtk4::glib;
use gtk4::graphene;
use gtk4::gsk;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::fluid::FluidBackground;
use crate::fluid_view::FluidBackgroundView;
use crate::layout::{
    CachedMeasuredLine, CachedSyllable, ClockTracker, FrameLatencyStats, FrameLatencyTracker,
    InterludeLayout, LineAnimationBank, LyricsLayoutCache, SpringScrollState,
    WORD_FADE_WIDTH_RATIO, compute_active_interlude, compute_active_lines_from_metas_into,
    compute_active_lines_into, compute_placeholder_geometry, compute_scroll_focus_index,
    compute_syllable_lift_y_f64, compute_target_scroll_y, hit_test_animated_lines,
};
use crate::ttml::{AgentRole, LyricsTimingMode, ParsedLyrics};

const USER_SCROLL_COOLDOWN_US: i64 = 1_500_000;
const WHEEL_SCROLL_STEP_PX: f64 = 72.0;

/// 基于距当前焦点的行数计算渐进景深模糊与透明度衰减（轻量化 240Hz 友好半径，结合 180ms 悬停去模糊因子）。
fn progressive_depth_params(
    distance_from_focus: usize,
    highlight_alpha: f32,
    blur_suppress: f32,
) -> (Option<(f64, f32)>, f32) {
    let (base_blur, pad, base_opacity) = match distance_from_focus {
        0 => (0.0, 0.0f32, 1.0f32),
        1 => (1.5, 6.0, 0.64),
        2 => (2.6, 10.0, 0.44),
        3 => (3.8, 14.0, 0.30),
        _ => (4.8, 18.0, 0.20),
    };

    let active_keep = (1.0 - highlight_alpha * 1.15).clamp(0.0, 1.0);
    let hover_keep = (1.0 - blur_suppress).clamp(0.0, 1.0);
    let radius = base_blur * f64::from(active_keep * hover_keep);
    let opacity = lerp_f32(base_opacity, 0.92, blur_suppress * 0.72).max(highlight_alpha * 0.96);

    if radius > 0.3 {
        (Some((radius, pad)), opacity)
    } else {
        (None, opacity)
    }
}

fn to_gdk_rgba(c: RgbaColor) -> gdk::RGBA {
    gdk::RGBA::new(c.r, c.g, c.b, c.a)
}

fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

fn lerp_rgba(a: gdk::RGBA, b: gdk::RGBA, t: f32) -> gdk::RGBA {
    let k = t.clamp(0.0, 1.0);
    gdk::RGBA::new(
        a.red() + (b.red() - a.red()) * k,
        a.green() + (b.green() - a.green()) * k,
        a.blue() + (b.blue() - a.blue()) * k,
        a.alpha() + (b.alpha() - a.alpha()) * k,
    )
}

fn scale_alpha(c: gdk::RGBA, alpha_scale: f32) -> gdk::RGBA {
    gdk::RGBA::new(
        c.red(),
        c.green(),
        c.blue(),
        (c.alpha() * alpha_scale).clamp(0.0, 1.0),
    )
}

fn rect_union(a: Option<graphene::Rect>, b: &graphene::Rect) -> graphene::Rect {
    match a {
        Some(prev) => prev.union(b),
        None => *b,
    }
}

#[derive(Clone, Copy)]
struct LyricsColorSet {
    active: gdk::RGBA,
    inactive: gdk::RGBA,
    bg_active: gdk::RGBA,
    bg_inactive: gdk::RGBA,
    sub_active: gdk::RGBA,
    sub_inactive: gdk::RGBA,
    glow: gdk::RGBA,
    hover_pill: gdk::RGBA,
    dot_active: gdk::RGBA,
    dot_dim: gdk::RGBA,
}

fn build_lyrics_color_set(palette: &DynamicPalette, plus_lighter_blend: bool) -> LyricsColorSet {
    if plus_lighter_blend {
        if palette.is_dark {
            // SPlayer-Next `Plus-Lighter` 风格 (`gsk::BlendMode::Screen`) 前景提亮补偿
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
                    0.36,
                ),
                hover_pill: gdk::RGBA::new(1.0, 1.0, 1.0, 0.09),
                dot_active: gdk::RGBA::new(0.96, 0.98, 1.0, 0.92),
                dot_dim: gdk::RGBA::new(0.84, 0.88, 0.96, 0.32),
            }
        } else {
            // 浅色主题下使用深墨色 `Multiply` 透色融合
            LyricsColorSet {
                active: gdk::RGBA::new(0.08, 0.09, 0.14, 0.95),
                inactive: gdk::RGBA::new(0.24, 0.26, 0.34, 0.48),
                bg_active: gdk::RGBA::new(0.14, 0.16, 0.24, 0.82),
                bg_inactive: gdk::RGBA::new(0.28, 0.30, 0.38, 0.36),
                sub_active: gdk::RGBA::new(0.16, 0.18, 0.26, 0.80),
                sub_inactive: gdk::RGBA::new(0.26, 0.28, 0.36, 0.40),
                glow: gdk::RGBA::new(palette.accent.r, palette.accent.g, palette.accent.b, 0.22),
                hover_pill: gdk::RGBA::new(0.0, 0.0, 0.0, 0.06),
                dot_active: gdk::RGBA::new(0.10, 0.12, 0.18, 0.90),
                dot_dim: gdk::RGBA::new(0.26, 0.28, 0.36, 0.30),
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
                0.30,
            ),
            hover_pill: if palette.is_dark {
                gdk::RGBA::new(1.0, 1.0, 1.0, 0.08)
            } else {
                gdk::RGBA::new(0.0, 0.0, 0.0, 0.05)
            },
            dot_active: scale_alpha(active, 0.90),
            dot_dim: scale_alpha(inactive, 0.72),
        }
    }
}

mod imp {
    use super::*;

    type SeekCallback = Box<dyn Fn(u64) + 'static>;

    pub struct LyricsView {
        pub(super) clock_reader: RefCell<Option<Arc<dyn AudioClockReader>>>,
        pub(super) lyrics: RefCell<Option<Arc<ParsedLyrics>>>,
        pub(super) palette: RefCell<DynamicPalette>,
        pub(super) fluid_bg: RefCell<FluidBackground>,
        pub(super) shared_bg: RefCell<Option<glib::WeakRef<FluidBackgroundView>>>,
        pub(super) last_shared_bg_gen: Cell<u64>,
        pub(super) offset_ms: Cell<i32>,
        pub(super) is_playing: Cell<bool>,
        pub(super) render_background: Cell<bool>,
        pub(super) immersive_style: Cell<bool>,
        pub(super) blend_plus_lighter: Cell<bool>,
        pub(super) show_translations: Cell<bool>,
        pub(super) seek_callbacks: RefCell<Vec<SeekCallback>>,
        pub(super) spring: RefCell<SpringScrollState>,
        pub(super) line_anims: RefCell<LineAnimationBank>,
        pub(super) layout_cache: RefCell<LyricsLayoutCache>,
        pub(super) clock_tracker: RefCell<ClockTracker>,
        pub(super) latency_tracker: RefCell<FrameLatencyTracker>,
        pub(super) tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) last_frame_time_us: Cell<Option<i64>>,
        pub(super) user_scroll_until_us: Cell<i64>,
        pub(super) was_user_scroll_active: Cell<bool>,
        pub(super) transition_until_us: Cell<i64>,
        pub(super) last_focus_line: Cell<Option<usize>>,
        pub(super) last_effective_ms: Cell<i64>,
        pub(super) last_effective_ms_f64: Cell<f64>,
        pub(super) pointer_hovering: Cell<bool>,
        pub(super) hovered_line: Cell<Option<usize>>,
        pub(super) scratch_active: RefCell<Vec<usize>>,
        pub(super) scratch_visible: RefCell<Vec<usize>>,
    }

    impl Default for LyricsView {
        fn default() -> Self {
            Self {
                clock_reader: RefCell::new(None),
                lyrics: RefCell::new(None),
                palette: RefCell::new(DynamicPalette::default_dark()),
                fluid_bg: RefCell::new(FluidBackground::default()),
                shared_bg: RefCell::new(None),
                last_shared_bg_gen: Cell::new(0),
                offset_ms: Cell::new(0),
                is_playing: Cell::new(false),
                render_background: Cell::new(true),
                immersive_style: Cell::new(true),
                blend_plus_lighter: Cell::new(true),
                show_translations: Cell::new(true),
                seek_callbacks: RefCell::new(Vec::new()),
                spring: RefCell::new(SpringScrollState::default()),
                line_anims: RefCell::new(LineAnimationBank::default()),
                layout_cache: RefCell::new(LyricsLayoutCache::default()),
                clock_tracker: RefCell::new(ClockTracker::default()),
                latency_tracker: RefCell::new(FrameLatencyTracker::default()),
                tick_id: RefCell::new(None),
                last_frame_time_us: Cell::new(None),
                user_scroll_until_us: Cell::new(0),
                was_user_scroll_active: Cell::new(false),
                transition_until_us: Cell::new(0),
                last_focus_line: Cell::new(None),
                last_effective_ms: Cell::new(0),
                last_effective_ms_f64: Cell::new(0.0),
                pointer_hovering: Cell::new(false),
                hovered_line: Cell::new(None),
                scratch_active: RefCell::new(Vec::with_capacity(8)),
                scratch_visible: RefCell::new(Vec::with_capacity(32)),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LyricsView {
        const NAME: &'static str = "HesperLyricsView";
        type Type = super::LyricsView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for LyricsView {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            // 冻结契约：LyricsView 自管滚动与布局扩展，严禁外部覆写或外套 GtkScrolledWindow。
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_overflow(gtk::Overflow::Hidden);

            let scroll_ctrl =
                gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
            let view_weak = obj.downgrade();
            scroll_ctrl.connect_scroll(move |_, _dx, dy| {
                let Some(view) = view_weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                view.handle_wheel_scroll(dy);
                glib::Propagation::Stop
            });
            obj.add_controller(scroll_ctrl);

            let motion_ctrl = gtk::EventControllerMotion::new();
            let view_weak = obj.downgrade();
            motion_ctrl.connect_enter(move |_, _x, y| {
                if let Some(view) = view_weak.upgrade() {
                    view.handle_pointer_motion(Some(y));
                }
            });
            let view_weak = obj.downgrade();
            motion_ctrl.connect_motion(move |_, _x, y| {
                if let Some(view) = view_weak.upgrade() {
                    view.handle_pointer_motion(Some(y));
                }
            });
            let view_weak = obj.downgrade();
            motion_ctrl.connect_leave(move |_| {
                if let Some(view) = view_weak.upgrade() {
                    view.handle_pointer_motion(None);
                }
            });
            obj.add_controller(motion_ctrl);

            let click_ctrl = gtk::GestureClick::new();
            let view_weak = obj.downgrade();
            click_ctrl.connect_released(move |_, _n_press, _x, y| {
                let Some(view) = view_weak.upgrade() else {
                    return;
                };
                view.handle_click_at(y);
            });
            obj.add_controller(click_ctrl);
        }

        fn dispose(&self) {
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
        }
    }

    impl WidgetImpl for LyricsView {
        fn map(&self) {
            self.parent_map();
            self.obj().sync_tick_state();
        }

        fn unmap(&self) {
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
            self.last_frame_time_us.set(None);
            self.parent_unmap();
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (160, 320, -1, -1),
                gtk::Orientation::Vertical => (120, 240, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            // 240Hz 渲染热路径约束：零 CSS 查找/解析，零每帧 Vec 堆分配，仅渲染视口内可见行。
            let frame_start = Instant::now();
            let widget = self.obj();
            let width_i = widget.width();
            let height_i = widget.height();
            let width = width_i as f32;
            let height = height_i as f32;
            if width <= 0.0 || height <= 0.0 {
                return;
            }

            let palette = self.palette.borrow();
            let blend_plus_lighter = self.blend_plus_lighter.get();
            let shared_bg = self.shared_bg.borrow().as_ref().and_then(|w| w.upgrade());
            let viewport_bounds = graphene::Rect::new(0.0, 0.0, width, height);

            // 若独立渲染背景（如 demo），先铺底流体渐变
            if shared_bg.is_none() && self.render_background.get() {
                let mut fluid = self.fluid_bg.borrow_mut();
                let tex = fluid.ensure_texture();
                snapshot.append_scaled_texture(tex, gsk::ScalingFilter::Linear, &viewport_bounds);
            }

            let shared_tex_and_rect = if let Some(ref bg_widget) = shared_bg {
                let tex = bg_widget.ensure_texture_clone();
                let bg_w = bg_widget.width() as f32;
                let bg_h = bg_widget.height() as f32;
                let rect =
                    if let Some(pt) = widget.compute_point(bg_widget, &graphene::Point::zero()) {
                        graphene::Rect::new(-pt.x(), -pt.y(), bg_w.max(width), bg_h.max(height))
                    } else {
                        viewport_bounds
                    };
                Some((tex, rect))
            } else {
                None
            };

            let use_screen_blend = blend_plus_lighter
                && (shared_tex_and_rect.is_some() || self.render_background.get());
            let colors = build_lyrics_color_set(&palette, use_screen_blend);

            let lyrics_opt = self.lyrics.borrow().clone();
            let mut cache = self.layout_cache.borrow_mut();

            let Some(lyrics) = lyrics_opt.as_deref().filter(|l| !l.lines.is_empty()) else {
                let (origin_x, origin_y, clip) = {
                    let placeholder = cache.ensure_placeholder(&widget.pango_context(), width_i);
                    let (_, logical) = placeholder.pixel_extents();
                    let wrap_w = cache.placeholder_wrap_width;
                    compute_placeholder_geometry(
                        width,
                        height,
                        wrap_w,
                        logical.x() as f32,
                        logical.y() as f32,
                        logical.width() as f32,
                        logical.height() as f32,
                    )
                };
                if use_screen_blend {
                    let clip_r = graphene::Rect::new(clip[0], clip[1], clip[2], clip[3]);
                    snapshot.push_clip(&clip_r);
                    let mode = if palette.is_dark {
                        gsk::BlendMode::Screen
                    } else {
                        gsk::BlendMode::Multiply
                    };
                    snapshot.push_blend(mode);
                    self.append_blend_backdrop(snapshot, &shared_tex_and_rect, &viewport_bounds);
                    snapshot.pop();
                }

                if let Some(placeholder) = cache.placeholder_layout.as_ref() {
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(origin_x, origin_y));
                    let placeholder_color = scale_alpha(colors.active, 0.72);
                    snapshot.append_layout(placeholder, &placeholder_color);
                    snapshot.restore();
                }

                if use_screen_blend {
                    snapshot.pop();
                    snapshot.pop();
                }

                drop(cache);
                drop(palette);
                self.record_frame_time(frame_start);
                return;
            };

            let pango_ctx = widget.pango_context();
            let remeasured = cache.ensure_measured(
                &pango_ctx,
                width_i,
                height_i,
                Some(lyrics),
                self.immersive_style.get(),
                self.show_translations.get(),
            );
            let is_unsynced = lyrics.timing_mode == LyricsTimingMode::Unsynced;
            let effective_ms = self.last_effective_ms.get();
            let effective_ms_f64 = self.last_effective_ms_f64.get();
            let active_interlude = if is_unsynced {
                None
            } else {
                compute_active_interlude(&cache.interludes, effective_ms)
            };
            let hovered_line = if is_unsynced {
                None
            } else {
                self.hovered_line.get()
            };
            let mono_us = glib::monotonic_time();
            let user_scroll_active = !is_unsynced && mono_us < self.user_scroll_until_us.get();
            let in_transition = mono_us < self.transition_until_us.get();

            if remeasured || self.line_anims.borrow().lines.len() != cache.metas.len() {
                let focus_idx = if is_unsynced {
                    0
                } else {
                    compute_scroll_focus_index(&cache.metas, effective_ms)
                        .or(self.last_focus_line.get())
                        .unwrap_or(0)
                };
                let target = if is_unsynced {
                    0.0
                } else {
                    compute_target_scroll_y(
                        &cache.metas,
                        focus_idx,
                        height as f64,
                        cache.total_height,
                    )
                };
                self.spring.borrow_mut().jump_to(target);
                let mut anims = self.line_anims.borrow_mut();
                anims.jump_all_y(&cache.metas, target);
                anims.update_targets(
                    &cache.metas,
                    lyrics.timing_mode,
                    effective_ms,
                    target,
                    focus_idx,
                    false,
                    active_interlude.is_some(),
                    self.pointer_hovering.get(),
                    hovered_line,
                    true,
                    user_scroll_active || in_transition,
                );
            }

            let scroll_y = self.spring.borrow().scroll_y;
            let anims = self.line_anims.borrow();
            let mut active_buf = self.scratch_active.borrow_mut();
            let active_focus = if is_unsynced {
                active_buf.clear();
                Some(0)
            } else {
                compute_active_lines_from_metas_into(&cache.metas, effective_ms, &mut active_buf)
            };
            let focus_idx = if is_unsynced {
                0
            } else {
                active_focus
                    .or_else(|| compute_scroll_focus_index(&cache.metas, effective_ms))
                    .unwrap_or(0)
            };

            let h_pad = cache.horizontal_padding;
            let content_w = cache.content_width;
            let main_font_px = cache.main_font_px;
            let bg_font_px = cache.bg_font_px;
            let blur_allowed = !in_transition
                && !user_scroll_active
                && !is_unsynced
                && !self.latency_tracker.borrow().is_blur_downgraded();

            // 预扫描视口可见行：按需懒构建活跃行单音节布局，并仅对高亮/间奏 1–2 行启用紧凑 Screen 混合通道
            let mut visible_buf = self.scratch_visible.borrow_mut();
            visible_buf.clear();
            let mut active_blend_rect: Option<graphene::Rect> = None;

            let slot_rect_opt = active_interlude.and_then(|(slot_idx, progress, alpha)| {
                let slot = cache.interludes.get(slot_idx)?;
                let slot_y = if let Some(next_meta) = cache.metas.get(slot.insert_before_line) {
                    let next_screen_y =
                        anims.screen_y_for(next_meta.line_index, next_meta.y_top - scroll_y);
                    next_screen_y - (slot.height + 16.0)
                } else {
                    slot.y_top - scroll_y
                };
                if slot_y + slot.height >= -24.0 && slot_y <= (height as f64) + 24.0 {
                    let r = graphene::Rect::new(
                        h_pad,
                        (slot_y as f32) - 4.0,
                        content_w,
                        (slot.height as f32) + 8.0,
                    );
                    active_blend_rect = Some(rect_union(active_blend_rect, &r));
                    Some((slot_idx, slot_y as f32, progress, alpha))
                } else {
                    None
                }
            });

            let view_top = -36.0f64;
            let view_bottom = (height as f64) + 36.0;
            let num_lines = cache.lines.len();
            for idx in 0..num_lines {
                let line_height = cache.lines[idx].meta.height;
                let anim = anims.lines.get(idx).copied().unwrap_or_default();
                let draw_y = anim.y_screen;
                if draw_y + line_height < view_top || draw_y > view_bottom {
                    continue;
                }
                visible_buf.push(idx);

                let hl = anim.highlight_alpha;
                let is_singing_now = !is_unsynced && active_buf.contains(&idx);
                let hold_or_fading = !is_unsynced && !is_singing_now && hl > 0.004;
                if (is_singing_now || hold_or_fading)
                    && lyrics.timing_mode == LyricsTimingMode::Word
                {
                    cache.ensure_line_syllables(&pango_ctx, idx);
                }

                if use_screen_blend && !is_unsynced && (hl > 0.004 || anim.hover_alpha > 0.004) {
                    let line = &cache.lines[idx];
                    let pad_x = 28.0f32;
                    let pad_y = 24.0f32;
                    let r = graphene::Rect::new(
                        (h_pad + line.ink_x_left - pad_x).max(0.0),
                        ((draw_y as f32) - pad_y).max(0.0),
                        (line.ink_width + pad_x * 2.0).min(width),
                        ((line_height as f32) + pad_y * 2.0).min(height),
                    );
                    if r.width() > 0.0 && r.height() > 0.0 {
                        active_blend_rect = Some(rect_union(active_blend_rect, &r));
                    }
                }
            }

            // Pass A: 非活跃/失焦/纯文本阅读行直接绘制（零全屏离屏 Screen 混合 + 轻量裁剪模糊）
            for &idx in visible_buf.iter() {
                let line = &cache.lines[idx];
                let anim = anims.lines.get(idx).copied().unwrap_or_default();
                let hl = if is_unsynced {
                    1.0
                } else {
                    anim.highlight_alpha
                };
                if !is_unsynced && (hl > 0.004 || anim.hover_alpha > 0.004) {
                    continue;
                }
                let draw_y = anim.y_screen as f32;
                let distance_from_focus = idx.abs_diff(focus_idx);
                let (blur_params, dist_opacity) = if is_unsynced {
                    (None, 1.0)
                } else {
                    progressive_depth_params(distance_from_focus, hl, anim.blur_suppress)
                };
                let blur_params = if blur_allowed { blur_params } else { None };

                snapshot.save();
                snapshot.translate(&graphene::Point::new(h_pad, draw_y));

                let scale = anim.scale as f32;
                let anchor_x = match line.meta.agent_role {
                    AgentRole::Secondary => content_w,
                    AgentRole::Primary | AgentRole::Other(_) => 0.0,
                };
                let anchor_y = (line.meta.height as f32) * 0.45;
                if (scale - 1.0).abs() > 0.001 {
                    snapshot.translate(&graphene::Point::new(anchor_x, anchor_y));
                    snapshot.scale(scale, scale);
                    snapshot.translate(&graphene::Point::new(-anchor_x, -anchor_y));
                }

                let clipped_blur = if let Some((blur_radius, clip_pad)) = blur_params {
                    let min_local_y = (-draw_y - 4.0).max(-clip_pad);
                    let max_local_y =
                        ((height - draw_y) + 4.0).min((line.meta.height as f32) + clip_pad);
                    if max_local_y > min_local_y {
                        let blur_bounds = graphene::Rect::new(
                            line.ink_x_left - clip_pad,
                            min_local_y,
                            line.ink_width + clip_pad * 2.0,
                            max_local_y - min_local_y,
                        );
                        snapshot.push_clip(&blur_bounds);
                        snapshot.push_blur(blur_radius);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                draw_amll_line(
                    snapshot,
                    line,
                    main_font_px,
                    bg_font_px,
                    lyrics.timing_mode,
                    effective_ms_f64,
                    hl,
                    is_unsynced,
                    false,
                    dist_opacity,
                    blur_allowed,
                    &colors,
                );

                if clipped_blur {
                    snapshot.pop();
                    snapshot.pop();
                }

                snapshot.restore();
            }

            // Pass B: 间奏点与正在演唱/淡出/悬停的 1–2 行（严格裁剪极小区域的 Screen / Plus-Lighter 融合）
            let has_pass_b = slot_rect_opt.is_some()
                || (!is_unsynced
                    && visible_buf.iter().any(|&idx| {
                        let a = anims.lines.get(idx).copied().unwrap_or_default();
                        a.highlight_alpha > 0.004 || a.hover_alpha > 0.004
                    }));

            if has_pass_b {
                let pushed_blend = if use_screen_blend {
                    if let Some(clip_r) =
                        active_blend_rect.and_then(|r| r.intersection(&viewport_bounds))
                    {
                        snapshot.push_clip(&clip_r);
                        let mode = if palette.is_dark {
                            gsk::BlendMode::Screen
                        } else {
                            gsk::BlendMode::Multiply
                        };
                        snapshot.push_blend(mode);
                        self.append_blend_backdrop(
                            snapshot,
                            &shared_tex_and_rect,
                            &viewport_bounds,
                        );
                        snapshot.pop();
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                if let Some((slot_idx, slot_y, progress, alpha)) = slot_rect_opt
                    && let Some(slot) = cache.interludes.get(slot_idx)
                {
                    draw_interlude_dots(
                        snapshot,
                        slot,
                        h_pad,
                        content_w,
                        slot_y,
                        progress,
                        alpha,
                        effective_ms,
                        &colors,
                    );
                }

                for &idx in visible_buf.iter() {
                    if is_unsynced {
                        continue;
                    }
                    let line = &cache.lines[idx];
                    let anim = anims.lines.get(idx).copied().unwrap_or_default();
                    let hl = anim.highlight_alpha;
                    if hl <= 0.004 && anim.hover_alpha <= 0.004 {
                        continue;
                    }
                    let draw_y = anim.y_screen as f32;
                    let is_singing_now = active_buf.contains(&idx);
                    let hold_or_fading = !is_singing_now && hl > 0.004;
                    let distance_from_focus = idx.abs_diff(focus_idx);
                    let (_, dist_opacity) =
                        progressive_depth_params(distance_from_focus, hl, anim.blur_suppress);

                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(h_pad, draw_y));

                    if anim.hover_alpha > 0.004 {
                        let pill_color = scale_alpha(colors.hover_pill, anim.hover_alpha);
                        let hover_rect = graphene::Rect::new(
                            -14.0,
                            -8.0,
                            content_w + 28.0,
                            (line.meta.height as f32) + 16.0,
                        );
                        let rounded = gsk::RoundedRect::from_rect(hover_rect, 14.0);
                        snapshot.push_rounded_clip(&rounded);
                        snapshot.append_color(&pill_color, &hover_rect);
                        snapshot.pop();
                    }

                    let scale = anim.scale as f32;
                    let anchor_x = match line.meta.agent_role {
                        AgentRole::Secondary => content_w,
                        AgentRole::Primary | AgentRole::Other(_) => 0.0,
                    };
                    let anchor_y = (line.meta.height as f32) * 0.45;
                    if (scale - 1.0).abs() > 0.001 {
                        snapshot.translate(&graphene::Point::new(anchor_x, anchor_y));
                        snapshot.scale(scale, scale);
                        snapshot.translate(&graphene::Point::new(-anchor_x, -anchor_y));
                    }

                    draw_amll_line(
                        snapshot,
                        line,
                        main_font_px,
                        bg_font_px,
                        lyrics.timing_mode,
                        effective_ms_f64,
                        hl,
                        is_singing_now,
                        hold_or_fading,
                        dist_opacity,
                        blur_allowed,
                        &colors,
                    );

                    snapshot.restore();
                }

                if pushed_blend {
                    snapshot.pop();
                    snapshot.pop();
                }
            }

            drop(visible_buf);
            drop(active_buf);
            drop(anims);
            drop(cache);
            drop(palette);
            self.record_frame_time(frame_start);
        }
    }

    impl LyricsView {
        fn append_blend_backdrop(
            &self,
            snapshot: &gtk::Snapshot,
            shared_tex_and_rect: &Option<(gdk::MemoryTexture, graphene::Rect)>,
            viewport_bounds: &graphene::Rect,
        ) {
            if let Some((tex, rect)) = shared_tex_and_rect {
                snapshot.append_scaled_texture(tex, gsk::ScalingFilter::Linear, rect);
            } else {
                let mut fluid = self.fluid_bg.borrow_mut();
                let tex = fluid.ensure_texture();
                snapshot.append_scaled_texture(tex, gsk::ScalingFilter::Linear, viewport_bounds);
            }
        }

        fn record_frame_time(&self, start: Instant) {
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            self.latency_tracker.borrow_mut().record(elapsed_ms);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_interlude_dots(
    snapshot: &gtk::Snapshot,
    slot: &InterludeLayout,
    h_pad: f32,
    content_w: f32,
    y_top: f32,
    progress: f32,
    visibility_alpha: f32,
    effective_ms: i64,
    colors: &LyricsColorSet,
) {
    if visibility_alpha <= 0.01 {
        return;
    }
    let dot_spacing = 20.0f32;
    let total_w = dot_spacing * 2.0 + 14.0;
    let start_x = if slot.agent_role_right {
        h_pad + (content_w - total_w).max(0.0)
    } else {
        h_pad + 6.0
    };
    let cy = y_top + (slot.height as f32) * 0.5;
    let phase = (effective_ms as f32) * 0.0042;

    for i in 0..3 {
        let seg_start = (i as f32) / 3.0;
        let fill = ((progress - seg_start) * 3.0).clamp(0.0, 1.0);
        let breath = 0.88 + 0.16 * (phase - (i as f32) * 0.8).sin();
        let radius = (5.0 + 1.5 * fill) * breath;
        let col = scale_alpha(
            lerp_rgba(colors.dot_dim, colors.dot_active, fill),
            visibility_alpha,
        );
        let cx = start_x + (i as f32) * dot_spacing;
        let rect = graphene::Rect::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0);
        let rounded = gsk::RoundedRect::from_rect(rect, radius);
        snapshot.push_rounded_clip(&rounded);
        snapshot.append_color(&col, &rect);
        snapshot.pop();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_amll_line(
    snapshot: &gtk::Snapshot,
    line: &CachedMeasuredLine,
    main_font_px: f32,
    bg_font_px: f32,
    timing_mode: LyricsTimingMode,
    effective_ms_f64: f64,
    hl: f32,
    is_singing_now: bool,
    hold_or_fading: bool,
    dist_opacity: f32,
    blur_allowed: bool,
    colors: &LyricsColorSet,
) {
    let base_inactive = scale_alpha(colors.inactive, dist_opacity);
    let lit_color = lerp_rgba(colors.inactive, colors.active, hl);

    // 1. 主唱文本：逐字演唱期使用预缓存单音节布局（AMLL Y 轴柔顺缓动上浮 + 0.5 羽化掩码扫光 + 柔和发光光晕）
    if line.has_main_text {
        if (is_singing_now || hold_or_fading)
            && timing_mode == LyricsTimingMode::Word
            && !line.main_cached_syllables.is_empty()
        {
            draw_syllable_line(
                snapshot,
                &line.main_cached_syllables,
                main_font_px,
                effective_ms_f64,
                hl,
                hold_or_fading,
                &lit_color,
                &base_inactive,
                (hl > 0.20 && blur_allowed).then_some(scale_alpha(colors.glow, hl)),
            );
        } else {
            let color = lerp_rgba(base_inactive, colors.active, hl);
            snapshot.append_layout(&line.main_layout, &color);
        }
    }

    // 2. 背景人声 (x-bg)
    if let Some(bg_layout) = line.bg_layout.as_ref() {
        let bg_inactive = scale_alpha(colors.bg_inactive, dist_opacity);
        let bg_lit = lerp_rgba(colors.bg_inactive, colors.bg_active, hl);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(0.0, line.bg_y_offset));
        if (is_singing_now || hold_or_fading)
            && timing_mode == LyricsTimingMode::Word
            && !line.bg_cached_syllables.is_empty()
        {
            draw_syllable_line(
                snapshot,
                &line.bg_cached_syllables,
                bg_font_px,
                effective_ms_f64,
                hl,
                hold_or_fading,
                &bg_lit,
                &bg_inactive,
                None,
            );
        } else {
            snapshot.append_layout(bg_layout, &lerp_rgba(bg_inactive, colors.bg_active, hl));
        }
        snapshot.restore();
    }

    // 3. 音译与翻译副行（已严格 0.5× 主字号缩放）
    let sub_color = scale_alpha(
        lerp_rgba(colors.sub_inactive, colors.sub_active, hl),
        if hl > 0.05 {
            1.0
        } else {
            dist_opacity.max(0.45)
        },
    );
    for (sub_layout, y_off) in &line.sub_layouts {
        snapshot.save();
        snapshot.translate(&graphene::Point::new(0.0, *y_off));
        snapshot.append_layout(sub_layout, &sub_color);
        snapshot.restore();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_syllable_line(
    snapshot: &gtk::Snapshot,
    syllables: &[CachedSyllable],
    font_px: f32,
    effective_ms_f64: f64,
    hl: f32,
    hold_or_fading: bool,
    lit_color: &gdk::RGBA,
    inactive_color: &gdk::RGBA,
    glow_color_opt: Option<gdk::RGBA>,
) {
    // Pass 1: 紧致裁剪当前已起唱音节的柔和发光光晕（轻量化半径 3.4px，无嵌套 mask）
    if let Some(glow_color) = glow_color_opt {
        let mut glow_bounds: Option<graphene::Rect> = None;
        for syl in syllables {
            let started = hold_or_fading || effective_ms_f64 >= syl.begin_ms as f64;
            if !started {
                continue;
            }
            let lift_y = compute_syllable_lift_y_f64(
                syl.begin_ms,
                syl.end_ms,
                effective_ms_f64,
                font_px,
                hl,
            );
            let r = graphene::Rect::new(
                syl.x_left - 8.0,
                syl.y_top + lift_y - 8.0,
                syl.width + 16.0,
                syl.height + 16.0,
            );
            glow_bounds = Some(rect_union(glow_bounds, &r));
        }
        if let Some(bounds) = glow_bounds {
            snapshot.push_clip(&bounds);
            snapshot.push_blur(3.4);
            for syl in syllables {
                let started = hold_or_fading || effective_ms_f64 >= syl.begin_ms as f64;
                if !started {
                    continue;
                }
                let lift_y = compute_syllable_lift_y_f64(
                    syl.begin_ms,
                    syl.end_ms,
                    effective_ms_f64,
                    font_px,
                    hl,
                );
                snapshot.save();
                snapshot.translate(&graphene::Point::new(syl.x_left, syl.y_top + lift_y));
                snapshot.append_layout(&syl.layout, &glow_color);
                snapshot.restore();
            }
            snapshot.pop();
            snapshot.pop();
        }
    }

    // Pass 2: 逐音节精确绘制 —— 未唱音节 & 已唱音节 0 离屏直绘，仅当前扫光音节启用迷你 push_mask
    let feather_px = (font_px * WORD_FADE_WIDTH_RATIO).max(8.0);
    for syl in syllables {
        let b_f64 = syl.begin_ms as f64;
        let e_f64 = syl.end_ms as f64;
        if hold_or_fading || effective_ms_f64 >= e_f64 {
            let lift_y = compute_syllable_lift_y_f64(
                syl.begin_ms,
                syl.end_ms,
                effective_ms_f64,
                font_px,
                hl,
            );
            snapshot.save();
            snapshot.translate(&graphene::Point::new(syl.x_left, syl.y_top + lift_y));
            snapshot.append_layout(&syl.layout, lit_color);
            snapshot.restore();
        } else if effective_ms_f64 <= b_f64 {
            snapshot.save();
            snapshot.translate(&graphene::Point::new(syl.x_left, syl.y_top));
            snapshot.append_layout(&syl.layout, inactive_color);
            snapshot.restore();
        } else {
            let dur = (syl.end_ms.saturating_sub(syl.begin_ms)).max(1) as f64;
            let progress = ((effective_ms_f64 - b_f64) / dur).clamp(0.0, 1.0) as f32;
            let lift_y = compute_syllable_lift_y_f64(
                syl.begin_ms,
                syl.end_ms,
                effective_ms_f64,
                font_px,
                hl,
            );

            snapshot.save();
            snapshot.translate(&graphene::Point::new(syl.x_left, syl.y_top + lift_y));

            let span = syl.width.max(1.0);
            // 以羽化宽度 0.5× 字号做平滑跨字 sweep（起点留出左羽化裕度，终点自然收拢至完全高亮）
            let sweep_px = -feather_px * 0.5 + (span + feather_px) * progress;
            let s0 = ((sweep_px - feather_px * 0.5) / span).clamp(0.0, 1.0);
            let s_mid = (sweep_px / span).clamp(s0, 1.0);
            let s1 = ((sweep_px + feather_px * 0.5) / span).clamp(s_mid, 1.0);
            let crest = gdk::RGBA::new(
                (lit_color.red() + 0.06).min(1.0),
                (lit_color.green() + 0.06).min(1.0),
                (lit_color.blue() + 0.06).min(1.0),
                (lit_color.alpha() + 0.05).min(1.0),
            );
            let stops = [
                gsk::ColorStop::new(0.0, *lit_color),
                gsk::ColorStop::new(s0, *lit_color),
                gsk::ColorStop::new(s_mid, crest),
                gsk::ColorStop::new(s1, *inactive_color),
                gsk::ColorStop::new(1.0, *inactive_color),
            ];
            let local_rect = graphene::Rect::new(-2.0, -2.0, span + 4.0, syl.height + 4.0);
            snapshot.push_mask(gsk::MaskMode::Alpha);
            snapshot.append_linear_gradient(
                &local_rect,
                &graphene::Point::new(0.0, 0.0),
                &graphene::Point::new(span, 0.0),
                &stops,
            );
            snapshot.pop();
            snapshot.append_layout(&syl.layout, &gdk::RGBA::WHITE);
            snapshot.pop();

            snapshot.restore();
        }
    }
}

glib::wrapper! {
    /// 240Hz AMLL 原生歌词视图控件（`PLAN.md` §3.6 冻结挂载契约）。
    ///
    /// # 挂载与渲染契约（严禁违反）
    /// - **自管滚动，禁止外套 `GtkScrolledWindow`**：`LyricsView` 内部直接管理行坐标、逐行阻尼弹簧滚动与点击 Seek 热区。
    /// - **默认布局属性**：构造时自动设置 `hexpand = true`、`vexpand = true` 与 `gtk::Overflow::Hidden`。
    /// - **主题与零 CSS 热路径**：`am-ui` 在顶层窗口维护 `.hesper-dark` / `.hesper-light` 并通过 [`LyricsView::set_palette`] 显式推送色板；`snapshot()` 热路径严禁查询 `StyleContext` 或解析 CSS。
    pub struct LyricsView(ObjectSubclass<imp::LyricsView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl LyricsView {
    /// 使用只读原子音频时钟构造 [`LyricsView`]。
    ///
    /// 构造后默认启用 `hexpand = true`、`vexpand = true` 与 `Overflow::Hidden`，
    /// 应直接挂载至容器并**禁止外套 `GtkScrolledWindow`**。
    pub fn new(clock_reader: Arc<dyn AudioClockReader>) -> Self {
        let view: Self = glib::Object::new();
        *view.imp().clock_reader.borrow_mut() = Some(clock_reader);
        view
    }

    /// 设置当前曲目解析后的歌词（传入 `None` 渲染无歌词/纯音乐占位状态）。
    pub fn set_lyrics(&self, lyrics: Option<Arc<ParsedLyrics>>) {
        let line_count = lyrics.as_ref().map(|l| l.lines.len()).unwrap_or(0);
        tracing::debug!(line_count, "LyricsView updated lyrics");
        let imp = self.imp();
        *imp.lyrics.borrow_mut() = lyrics;
        imp.layout_cache.borrow_mut().invalidate();
        imp.line_anims.borrow_mut().reset();
        imp.clock_tracker.borrow_mut().reset();
        imp.spring.borrow_mut().jump_to(0.0);
        imp.last_focus_line.set(None);
        imp.last_effective_ms.set(0);
        imp.last_effective_ms_f64.set(0.0);
        imp.user_scroll_until_us.set(0);
        imp.was_user_scroll_active.set(false);
        imp.hovered_line.set(None);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 通知歌词视图即将展开（短时压低离焦模糊，保证页滑动画在 240Hz 下零掉帧）。
    pub fn notify_transition_started(&self, duration_ms: u64) {
        let until = glib::monotonic_time()
            .saturating_add((duration_ms.min(600) as i64).saturating_mul(1_000));
        self.imp().transition_until_us.set(until);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 显式推送从封面/主题同步来的 [`DynamicPalette`]（替代 240Hz 热路径 CSS 查询）。
    pub fn set_palette(&self, palette: &DynamicPalette) {
        *self.imp().palette.borrow_mut() = palette.clone();
        self.imp().fluid_bg.borrow_mut().set_palette(palette);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 更新当前输出设备/路由模式对应的歌词时间偏移（毫秒，正数提前歌词，负数延后）。
    pub fn set_offset_ms(&self, offset_ms: i32) {
        self.imp().offset_ms.set(offset_ms);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 通知歌词视图当前播放态（仅在 `mapped` 且播放、物理动画未收敛或流体色板缓动时挂载 `GdkFrameClock` Tick）。
    pub fn set_playing(&self, playing: bool) {
        self.imp().is_playing.set(playing);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 控制是否在 `LyricsView::snapshot` 内部绘制独立流体背景。
    pub fn set_render_background(&self, enabled: bool) {
        self.imp().render_background.set(enabled);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 绑定全屏页外层共享的 `FluidBackgroundView`，供原生 `gsk::BlendMode::Screen` (`Plus-Lighter` 风格) 直接合成对齐纹理。
    pub fn bind_shared_background(&self, bg: &FluidBackgroundView) {
        *self.imp().shared_bg.borrow_mut() = Some(bg.downgrade());
        self.imp().render_background.set(false);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 开关 SPlayer-Next `Plus-Lighter` 风格背景滤色混合（默认开启）。
    pub fn set_blend_plus_lighter(&self, enabled: bool) {
        if self.imp().blend_plus_lighter.replace(enabled) != enabled {
            self.queue_draw();
        }
    }

    pub fn blend_plus_lighter(&self) -> bool {
        self.imp().blend_plus_lighter.get()
    }

    /// 开关翻译/音译副行显示（默认开启）。
    pub fn set_show_translations(&self, show: bool) {
        if self.imp().show_translations.replace(show) != show {
            self.imp().layout_cache.borrow_mut().invalidate();
            self.imp().line_anims.borrow_mut().reset();
            self.queue_resize();
            self.queue_draw();
        }
    }

    pub fn show_translations(&self) -> bool {
        self.imp().show_translations.get()
    }

    /// 切换 SPlayer-Next 沉浸大字号排版模式。
    pub fn set_immersive_style(&self, enabled: bool) {
        if self.imp().immersive_style.replace(enabled) != enabled {
            self.imp().layout_cache.borrow_mut().invalidate();
            self.imp().line_anims.borrow_mut().reset();
            self.queue_resize();
            self.queue_draw();
        }
    }

    /// 注册点击歌词行触发 Seek 的回调（参数为目标曲目毫秒位置）。
    pub fn connect_seek_requested<F: Fn(u64) + 'static>(&self, f: F) {
        self.imp().seek_callbacks.borrow_mut().push(Box::new(f));
    }

    /// 读取当前生效的主歌词字号（px，供诊断与压测确认自适应字号）。
    pub fn main_font_px(&self) -> f32 {
        self.imp().layout_cache.borrow().main_font_px
    }

    /// 读取当前生效的歌词偏移（毫秒）。
    pub fn offset_ms(&self) -> i32 {
        self.imp().offset_ms.get()
    }

    /// 读取当前播放标记。
    pub fn is_playing(&self) -> bool {
        self.imp().is_playing.get()
    }

    /// 读取最近一次通过 [`LyricsView::set_palette`] 注入的色板副本。
    pub fn palette(&self) -> DynamicPalette {
        self.imp().palette.borrow().clone()
    }

    /// 当前是否已挂载歌词树。
    pub fn has_lyrics(&self) -> bool {
        self.imp().lyrics.borrow().is_some()
    }

    /// 是否已绑定只读时钟引用。
    pub fn has_clock_reader(&self) -> bool {
        self.imp().clock_reader.borrow().is_some()
    }

    /// 向已注册的监听器派发 Seek 请求（供点击交互与契约测试使用）。
    pub fn emit_seek_requested(&self, target_ms: u64) {
        tracing::debug!(target_ms, "LyricsView emit_seek_requested");
        let callbacks = self.imp().seek_callbacks.borrow();
        for cb in callbacks.iter() {
            cb(target_ms);
        }
    }

    /// 读取帧渲染耗时统计（供 `examples/demo.rs` 与压测检查）。
    pub fn frame_latency_stats(&self) -> FrameLatencyStats {
        self.imp().latency_tracker.borrow().stats()
    }

    /// 重置帧渲染耗时统计。
    pub fn reset_frame_latency_stats(&self) {
        self.imp().latency_tracker.borrow_mut().reset();
    }

    fn handle_pointer_motion(&self, viewport_y: Option<f64>) {
        let imp = self.imp();
        let is_unsynced = imp
            .lyrics
            .borrow()
            .as_deref()
            .is_some_and(|l| l.timing_mode == LyricsTimingMode::Unsynced);
        if is_unsynced {
            imp.pointer_hovering.set(false);
            if imp.hovered_line.replace(None).is_some() {
                self.set_cursor_from_name(None);
            }
            return;
        }
        let next_hovering = viewport_y.is_some();
        let prev_hovering = imp.pointer_hovering.replace(next_hovering);

        let next_hovered_line = viewport_y.and_then(|y| {
            let cache = imp.layout_cache.borrow();
            let anims = imp.line_anims.borrow();
            let scroll_y = imp.spring.borrow().scroll_y;
            hit_test_animated_lines(&cache.metas, &anims, y, scroll_y).map(|h| h.line_index)
        });
        let prev_line = imp.hovered_line.replace(next_hovered_line);

        if prev_line != next_hovered_line {
            self.set_cursor_from_name(if next_hovered_line.is_some() {
                Some("pointer")
            } else {
                None
            });
        }

        if prev_hovering != next_hovering || prev_line != next_hovered_line {
            let cache = imp.layout_cache.borrow();
            let timing_mode = imp
                .lyrics
                .borrow()
                .as_ref()
                .map(|l| l.timing_mode)
                .unwrap_or_default();
            let effective_ms = imp.last_effective_ms.get();
            let target_y = imp.spring.borrow().target_y;
            let scroll_focus_idx = compute_scroll_focus_index(&cache.metas, effective_ms)
                .or(imp.last_focus_line.get())
                .unwrap_or(0);
            let in_interlude = compute_active_interlude(&cache.interludes, effective_ms).is_some();
            let user_scroll_active = glib::monotonic_time() < imp.user_scroll_until_us.get();
            imp.line_anims.borrow_mut().update_targets(
                &cache.metas,
                timing_mode,
                effective_ms,
                target_y,
                scroll_focus_idx,
                false,
                in_interlude,
                next_hovering,
                next_hovered_line,
                false,
                user_scroll_active,
            );
            drop(cache);
            self.sync_tick_state();
            self.queue_draw();
        }
    }

    fn handle_wheel_scroll(&self, dy: f64) {
        let imp = self.imp();
        let lyrics_opt = imp.lyrics.borrow().clone();
        let Some(lyrics) = lyrics_opt.as_deref().filter(|l| !l.lines.is_empty()) else {
            return;
        };
        let is_unsynced = lyrics.timing_mode == LyricsTimingMode::Unsynced;
        let max_scroll = {
            let cache = imp.layout_cache.borrow();
            (cache.total_height - (self.height() as f64)).max(0.0)
        };
        {
            let mut spring = imp.spring.borrow_mut();
            let t = (spring.target_y + dy * WHEEL_SCROLL_STEP_PX).clamp(0.0, max_scroll);
            spring.set_target(t);
        }
        if is_unsynced {
            imp.user_scroll_until_us.set(0);
            imp.was_user_scroll_active.set(false);
        } else {
            imp.user_scroll_until_us
                .set(glib::monotonic_time() + USER_SCROLL_COOLDOWN_US);
            imp.was_user_scroll_active.set(true);
        }
        // 不在此处跳变 Y 坐标，交由 240Hz `on_frame_tick` 中的弹簧顺滑驱动并免去全量模糊
        self.sync_tick_state();
        self.queue_draw();
    }

    fn handle_click_at(&self, viewport_y: f64) {
        let imp = self.imp();
        let is_unsynced = imp
            .lyrics
            .borrow()
            .as_deref()
            .is_some_and(|l| l.timing_mode == LyricsTimingMode::Unsynced);
        if is_unsynced {
            return;
        }
        let scroll_y = imp.spring.borrow().scroll_y;
        let hit = {
            let cache = imp.layout_cache.borrow();
            let anims = imp.line_anims.borrow();
            hit_test_animated_lines(&cache.metas, &anims, viewport_y, scroll_y)
        };
        if let Some(hit) = hit {
            imp.user_scroll_until_us.set(0);
            imp.was_user_scroll_active.set(false);
            self.emit_seek_requested(hit.begin_ms);
        }
    }

    fn sync_tick_state(&self) {
        if !self.is_mapped() {
            if let Some(id) = self.imp().tick_id.borrow_mut().take() {
                id.remove();
            }
            self.imp().last_frame_time_us.set(None);
            return;
        }
        let imp = self.imp();
        let now_us = glib::monotonic_time();
        let is_unsynced = imp
            .lyrics
            .borrow()
            .as_deref()
            .is_some_and(|l| l.timing_mode == LyricsTimingMode::Unsynced);
        let user_scroll_active = !is_unsynced && imp.user_scroll_until_us.get() > now_us;
        let spring_active = !imp.spring.borrow().is_settled();
        let line_anims_active = !imp.line_anims.borrow().is_settled();
        let palette_animating =
            imp.render_background.get() && !imp.fluid_bg.borrow().is_palette_settled();
        let shared_animating = imp
            .shared_bg
            .borrow()
            .as_ref()
            .and_then(|w| w.upgrade())
            .is_some_and(|bg| !bg.is_palette_settled());
        let needs_tick = (imp.is_playing.get() && !is_unsynced)
            || spring_active
            || line_anims_active
            || user_scroll_active
            || now_us < imp.transition_until_us.get()
            || palette_animating
            || shared_animating;

        if needs_tick && imp.tick_id.borrow().is_none() {
            imp.last_frame_time_us.set(None);
            let tick_id =
                self.add_tick_callback(|widget, frame_clock| widget.on_frame_tick(frame_clock));
            *imp.tick_id.borrow_mut() = Some(tick_id);
            tracing::trace!("Attached 240Hz GdkFrameClock tick callback");
        }
    }

    fn on_frame_tick(&self, frame_clock: &gdk::FrameClock) -> glib::ControlFlow {
        if !self.is_mapped() {
            *self.imp().tick_id.borrow_mut() = None;
            self.imp().last_frame_time_us.set(None);
            return glib::ControlFlow::Break;
        }
        let imp = self.imp();
        let frame_time_us = frame_clock.frame_time();
        let dt_secs = match imp.last_frame_time_us.replace(Some(frame_time_us)) {
            Some(prev) => ((frame_time_us - prev).max(0) as f64) / 1_000_000.0,
            None => 1.0 / 240.0,
        };

        // 优先对齐帧时钟采样时间，并通过 PLL 消除垂直同步微抖动与 PipeWire 量子阶跃
        let mono_us = glib::monotonic_time();
        let clock_us = if (frame_time_us - mono_us).abs() < 50_000 {
            frame_time_us
        } else {
            mono_us
        };
        let now_pw_ns = (clock_us.max(0) as u64).saturating_mul(1_000);
        let offset_ms = imp.offset_ms.get();

        let (effective_ms_f64, gen_changed) = {
            let reader_opt = imp.clock_reader.borrow();
            if let Some(reader) = reader_opt.as_ref() {
                imp.clock_tracker.borrow_mut().sample_smooth(
                    reader.as_ref(),
                    now_pw_ns,
                    offset_ms,
                    dt_secs,
                )
            } else {
                (imp.last_effective_ms_f64.get(), false)
            }
        };
        let effective_ms = effective_ms_f64.round() as i64;
        let prev_effective_ms = imp.last_effective_ms.replace(effective_ms);
        let prev_effective_ms_f64 = imp.last_effective_ms_f64.replace(effective_ms_f64);
        let jumped_back = gen_changed && effective_ms + 300 < prev_effective_ms;

        let lyrics_opt = imp.lyrics.borrow().clone();
        let is_unsynced = lyrics_opt
            .as_deref()
            .is_some_and(|l| l.timing_mode == LyricsTimingMode::Unsynced);

        let user_scroll_active = !is_unsynced && mono_us < imp.user_scroll_until_us.get();
        let prev_user_scroll = imp.was_user_scroll_active.replace(user_scroll_active);
        let scroll_reacquired = !is_unsynced && prev_user_scroll && !user_scroll_active;
        let in_transition = mono_us < imp.transition_until_us.get();

        // 1. 若处于用户滚轮浏览或无时间戳纯文本阅读模式，先推进弹簧再对齐行坐标，避免反向跳变
        let mut spring = imp.spring.borrow_mut();
        let was_settled = spring.is_settled();
        if !was_settled && (user_scroll_active || is_unsynced) {
            spring.step(dt_secs);
        }
        let scroll_y_now = spring.scroll_y;
        let target_y_before = spring.target_y;
        drop(spring);

        if let Some(lyrics) = lyrics_opt.as_deref()
            && !lyrics.lines.is_empty()
        {
            let mut cache = imp.layout_cache.borrow_mut();
            let width_i = self.width();
            let height_i = self.height();
            if width_i > 0 && height_i > 0 {
                cache.ensure_measured(
                    &self.pango_context(),
                    width_i,
                    height_i,
                    Some(lyrics),
                    imp.immersive_style.get(),
                    imp.show_translations.get(),
                );
                if is_unsynced {
                    imp.line_anims.borrow_mut().update_targets(
                        &cache.metas,
                        LyricsTimingMode::Unsynced,
                        0,
                        scroll_y_now,
                        0,
                        true,
                        false,
                        false,
                        None,
                        false,
                        true,
                    );
                } else {
                    let mut active_buf = imp.scratch_active.borrow_mut();
                    let active_focus =
                        compute_active_lines_into(&lyrics.lines, effective_ms, &mut active_buf);
                    let scroll_focus = compute_scroll_focus_index(&cache.metas, effective_ms)
                        .or(active_focus)
                        .unwrap_or(0);
                    let active_interlude =
                        compute_active_interlude(&cache.interludes, effective_ms);

                    let mut target_scroll_y = target_y_before;
                    if !user_scroll_active {
                        let focus_changed =
                            imp.last_focus_line.replace(Some(scroll_focus)) != Some(scroll_focus);
                        if focus_changed || gen_changed || scroll_reacquired {
                            target_scroll_y = compute_target_scroll_y(
                                &cache.metas,
                                scroll_focus,
                                height_i as f64,
                                cache.total_height,
                            );
                            imp.spring.borrow_mut().set_target(target_scroll_y);
                        }
                    }

                    imp.line_anims.borrow_mut().update_targets(
                        &cache.metas,
                        lyrics.timing_mode,
                        effective_ms,
                        if user_scroll_active {
                            scroll_y_now
                        } else {
                            target_scroll_y
                        },
                        scroll_focus,
                        user_scroll_active,
                        active_interlude.is_some(),
                        imp.pointer_hovering.get(),
                        imp.hovered_line.get(),
                        jumped_back,
                        user_scroll_active || in_transition,
                    );
                }
            }
        }

        let mut spring = imp.spring.borrow_mut();
        if !spring.is_settled() && !(user_scroll_active || is_unsynced) {
            spring.step(dt_secs);
        }
        let is_settled = spring.is_settled();
        drop(spring);

        let mut line_anims = imp.line_anims.borrow_mut();
        let lines_were_settled = line_anims.is_settled();
        if !lines_were_settled {
            line_anims.step(dt_secs);
        }
        let lines_are_settled = line_anims.is_settled();
        drop(line_anims);

        let (fluid_updated, palette_settled) = if imp.render_background.get() {
            let updated =
                imp.fluid_bg
                    .borrow_mut()
                    .step(dt_secs, frame_time_us, imp.is_playing.get());
            let settled = imp.fluid_bg.borrow().is_palette_settled();
            (updated, settled)
        } else {
            (false, true)
        };

        let shared_bg_opt = imp.shared_bg.borrow().as_ref().and_then(|w| w.upgrade());
        let shared_updated = if let Some(ref bg) = shared_bg_opt {
            let bg_gen = bg.texture_generation();
            let prev = imp.last_shared_bg_gen.replace(bg_gen);
            bg_gen != prev && imp.blend_plus_lighter.get()
        } else {
            false
        };
        let shared_settled = shared_bg_opt.is_none_or(|bg| bg.is_palette_settled());

        let has_animated_lyrics = lyrics_opt
            .as_deref()
            .is_some_and(|l| !l.lines.is_empty() && l.timing_mode != LyricsTimingMode::Unsynced);

        let clock_moved = (effective_ms_f64 - prev_effective_ms_f64).abs() >= 0.25;
        let needs_redraw = !was_settled
            || !is_settled
            || !lines_were_settled
            || !lines_are_settled
            || gen_changed
            || fluid_updated
            || shared_updated
            || (imp.is_playing.get() && has_animated_lyrics && clock_moved);

        if needs_redraw {
            self.queue_draw();
        }

        let still_needed = (imp.is_playing.get() && !is_unsynced)
            || !is_settled
            || !lines_are_settled
            || user_scroll_active
            || in_transition
            || !palette_settled
            || !shared_settled;
        if still_needed {
            glib::ControlFlow::Continue
        } else {
            *imp.tick_id.borrow_mut() = None;
            imp.last_frame_time_us.set(None);
            tracing::trace!("Detached GdkFrameClock tick callback (idle)");
            glib::ControlFlow::Break
        }
    }
}
