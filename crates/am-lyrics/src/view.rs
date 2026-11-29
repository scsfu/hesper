//! `LyricsView` 自定义 GTK4 AMLL 原生歌词引擎：
//! 240Hz `GdkFrameClock` 驱动、逐行交错阻尼弹簧、420ms 平滑淡出（零唱完突变灰）、
//! 间奏呼吸三点、悬停去模糊以及 SPlayer-Next `Plus-Lighter` 风格 Vulkan `Screen` 背景融合。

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
    CachedMeasuredLine, ClockTracker, FrameLatencyStats, FrameLatencyTracker, InterludeLayout,
    LineAnimationBank, LyricsLayoutCache, SpringScrollState, SyllableByteSpan, VisualLineFill,
    VisualLineMetrics, compute_active_interlude, compute_active_lines, compute_target_scroll_y,
    compute_visual_line_sweep_x, hit_test_animated_lines,
};
use crate::ttml::{AgentRole, LyricsTimingMode, ParsedLyrics};

const USER_SCROLL_COOLDOWN_US: i64 = 1_500_000;
const WHEEL_SCROLL_STEP_PX: f64 = 56.0;
const SWEEP_FEATHER_PX: f32 = 20.0;

/// 基于距当前焦点的行数计算渐进景深模糊与透明度衰减（结合悬停去模糊平滑因子）。
fn progressive_depth_params(
    distance_from_focus: usize,
    highlight_alpha: f32,
    blur_suppress: f32,
) -> (Option<(f64, f32)>, f32) {
    let (base_blur, pad, base_opacity) = match distance_from_focus {
        0 => (0.0, 0.0f32, 1.0f32),
        1 => (1.1, 6.0, 0.66),
        2 => (2.0, 8.0, 0.46),
        3 => (2.9, 10.0, 0.32),
        _ => (3.6, 12.0, 0.22),
    };

    // 淡出中的刚唱完行或被鼠标悬停时平顺减弱景深模糊
    let active_keep = (1.0 - highlight_alpha * 1.15).clamp(0.0, 1.0);
    let hover_keep = (1.0 - blur_suppress).clamp(0.0, 1.0);
    let radius = base_blur * f64::from(active_keep * hover_keep);
    let opacity = lerp_f32(base_opacity, 0.92, blur_suppress * 0.7).max(highlight_alpha * 0.95);

    if radius > 0.28 {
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
                active: gdk::RGBA::new(0.95, 0.97, 1.0, 0.96),
                inactive: gdk::RGBA::new(0.84, 0.88, 0.96, 0.44),
                bg_active: gdk::RGBA::new(0.90, 0.93, 1.0, 0.84),
                bg_inactive: gdk::RGBA::new(0.78, 0.83, 0.92, 0.34),
                sub_active: gdk::RGBA::new(0.90, 0.93, 0.98, 0.82),
                sub_inactive: gdk::RGBA::new(0.82, 0.86, 0.94, 0.38),
                glow: gdk::RGBA::new(
                    lerp_f32(1.0, palette.accent.r, 0.25),
                    lerp_f32(1.0, palette.accent.g, 0.25),
                    lerp_f32(1.0, palette.accent.b, 0.25),
                    0.34,
                ),
                hover_pill: gdk::RGBA::new(1.0, 1.0, 1.0, 0.08),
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
                0.28,
            ),
            hover_pill: if palette.is_dark {
                gdk::RGBA::new(1.0, 1.0, 1.0, 0.07)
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
        pub(super) last_focus_line: Cell<Option<usize>>,
        pub(super) last_effective_ms: Cell<i64>,
        pub(super) pointer_hovering: Cell<bool>,
        pub(super) hovered_line: Cell<Option<usize>>,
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
                immersive_style: Cell::new(false),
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
                last_focus_line: Cell::new(None),
                last_effective_ms: Cell::new(0),
                pointer_hovering: Cell::new(false),
                hovered_line: Cell::new(None),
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

            // 鼠标滚轮浏览歌词（独立自管滚动，暂停自动居中 1.5s）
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

            // 指针悬停：平滑消退周边景深模糊、显示当前行高亮胶囊与手型光标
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

            // 点击歌词行跳转 Seek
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
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (160, 320, -1, -1),
                gtk::Orientation::Vertical => (120, 240, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            // 240Hz 渲染热路径约束：零 CSS 查找/解析，仅读取显式推送的 DynamicPalette。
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

            let shared_tex_and_rect = if let Some(ref bg_widget) = shared_bg {
                let tex = bg_widget.ensure_texture_clone();
                let bg_w = bg_widget.width() as f32;
                let bg_h = bg_widget.height() as f32;
                let rect =
                    if let Some(pt) = widget.compute_point(bg_widget, &graphene::Point::zero()) {
                        graphene::Rect::new(-pt.x(), -pt.y(), bg_w.max(width), bg_h.max(height))
                    } else {
                        graphene::Rect::new(0.0, 0.0, width, height)
                    };
                Some((tex, rect))
            } else {
                None
            };

            let viewport_bounds = graphene::Rect::new(0.0, 0.0, width, height);
            let use_screen_blend = blend_plus_lighter
                && (shared_tex_and_rect.is_some() || self.render_background.get());

            if use_screen_blend {
                snapshot.push_clip(&viewport_bounds);
                let mode = if palette.is_dark {
                    gsk::BlendMode::Screen
                } else {
                    gsk::BlendMode::Multiply
                };
                snapshot.push_blend(mode);
                if let Some((ref tex, ref rect)) = shared_tex_and_rect {
                    snapshot.append_scaled_texture(tex, gsk::ScalingFilter::Linear, rect);
                } else {
                    let mut fluid = self.fluid_bg.borrow_mut();
                    let tex = fluid.ensure_texture();
                    snapshot.append_scaled_texture(
                        tex,
                        gsk::ScalingFilter::Linear,
                        &viewport_bounds,
                    );
                }
                snapshot.pop();
            } else if self.render_background.get() {
                let mut fluid = self.fluid_bg.borrow_mut();
                let tex = fluid.ensure_texture();
                snapshot.append_scaled_texture(tex, gsk::ScalingFilter::Linear, &viewport_bounds);
            }

            let lyrics_opt = self.lyrics.borrow().clone();
            let mut cache = self.layout_cache.borrow_mut();
            let colors = build_lyrics_color_set(&palette, use_screen_blend);

            let Some(lyrics) = lyrics_opt.as_deref().filter(|l| !l.lines.is_empty()) else {
                let placeholder = cache.ensure_placeholder(&widget.pango_context(), width_i);
                let (_, logical) = placeholder.pixel_extents();
                let x = ((width - logical.width() as f32) * 0.5).max(16.0);
                let y = ((height - logical.height() as f32) * 0.5).max(16.0);
                snapshot.save();
                snapshot.translate(&graphene::Point::new(x, y));
                snapshot.append_layout(placeholder, &colors.inactive);
                snapshot.restore();

                if use_screen_blend {
                    snapshot.pop();
                    snapshot.pop();
                }

                drop(cache);
                drop(palette);
                self.record_frame_time(frame_start);
                return;
            };

            let remeasured = cache.ensure_measured(
                &widget.pango_context(),
                width_i,
                height_i,
                Some(lyrics),
                self.immersive_style.get(),
                self.show_translations.get(),
            );
            let metas = cache.metadata_slice();
            let effective_ms = self.last_effective_ms.get();
            let active_interlude = compute_active_interlude(&cache.interludes, effective_ms);

            if remeasured || self.line_anims.borrow().lines.len() != metas.len() {
                let focus_idx = self.last_focus_line.get().unwrap_or(0);
                let target =
                    compute_target_scroll_y(&metas, focus_idx, height as f64, cache.total_height);
                self.spring.borrow_mut().jump_to(target);
                let mut anims = self.line_anims.borrow_mut();
                anims.jump_all_y(&metas, target);
                anims.update_targets(
                    &metas,
                    lyrics.timing_mode,
                    effective_ms,
                    target,
                    false,
                    active_interlude.is_some(),
                    self.pointer_hovering.get(),
                    true,
                );
            }

            let scroll_y = self.spring.borrow().scroll_y;
            let anims = self.line_anims.borrow();
            let active = compute_active_lines(&lyrics.lines, effective_ms);
            let focus_idx = active.focus_index.unwrap_or(0);
            let h_pad = cache.horizontal_padding;
            let content_w = cache.content_width;
            let blur_allowed = !self.latency_tracker.borrow().is_blur_downgraded();
            let hovered_line = self.hovered_line.get();

            let view_top = -96.0f64;
            let view_bottom = (height as f64) + 96.0;

            // 1. 间奏呼吸三点（位于活跃长间奏插槽中）
            if let Some((slot_idx, progress, alpha)) = active_interlude
                && let Some(slot) = cache.interludes.get(slot_idx)
            {
                let slot_y = if let Some(next_meta) = metas.get(slot.insert_before_line) {
                    let next_screen_y =
                        anims.screen_y_for(next_meta.line_index, next_meta.y_top - scroll_y);
                    next_screen_y - (slot.height + 12.0)
                } else {
                    slot.y_top - scroll_y
                };
                if slot_y + slot.height >= view_top && slot_y <= view_bottom {
                    draw_interlude_dots(
                        snapshot,
                        slot,
                        h_pad,
                        content_w,
                        slot_y as f32,
                        progress,
                        alpha,
                        effective_ms,
                        &colors,
                    );
                }
            }

            // 2. 逐行渲染（各自独立阻尼弹簧位置 + 平滑亮度包络 + 渐进景深裁剪模糊）
            for line in &cache.lines {
                let idx = line.meta.line_index;
                let anim = anims.lines.get(idx).copied().unwrap_or_default();
                let draw_y = anim.y_screen;
                if draw_y + line.meta.height < view_top || draw_y > view_bottom {
                    continue;
                }

                let hl = if lyrics.timing_mode == LyricsTimingMode::Unsynced {
                    1.0
                } else {
                    anim.highlight_alpha
                };
                let is_singing_now = lyrics.timing_mode == LyricsTimingMode::Unsynced
                    || active.active_indices.contains(&idx);
                let hold_or_fading = !is_singing_now && hl > 0.004;

                let distance_from_focus = idx.abs_diff(focus_idx);
                let (blur_params, dist_opacity) =
                    if lyrics.timing_mode != LyricsTimingMode::Unsynced {
                        progressive_depth_params(distance_from_focus, hl, anim.blur_suppress)
                    } else {
                        (None, 1.0)
                    };
                let blur_params = if blur_allowed { blur_params } else { None };
                let is_hovered = hovered_line == Some(idx);

                snapshot.save();
                snapshot.translate(&graphene::Point::new(h_pad, draw_y as f32));

                if is_hovered {
                    let hover_rect = graphene::Rect::new(
                        -12.0,
                        -6.0,
                        content_w + 24.0,
                        (line.meta.height as f32) + 12.0,
                    );
                    let rounded = gsk::RoundedRect::from_rect(hover_rect, 12.0);
                    snapshot.push_rounded_clip(&rounded);
                    snapshot.append_color(&colors.hover_pill, &hover_rect);
                    snapshot.pop();
                }

                // 聚焦放大微浮动（左对齐锚定左侧，对唱右对齐锚定右侧，防出界）
                let scale = 1.0 + 0.032 * hl;
                let lift_y = -2.2 * hl;
                let anchor_x = match line.meta.agent_role {
                    AgentRole::Secondary => content_w,
                    AgentRole::Primary | AgentRole::Other(_) => 0.0,
                };
                let anchor_y = (line.meta.height as f32) * 0.45;
                if (scale - 1.0).abs() > 0.001 || lift_y.abs() > 0.05 {
                    snapshot.translate(&graphene::Point::new(anchor_x, anchor_y + lift_y));
                    snapshot.scale(scale, scale);
                    snapshot.translate(&graphene::Point::new(-anchor_x, -anchor_y));
                }

                if let Some((blur_radius, clip_pad)) = blur_params {
                    let blur_bounds = graphene::Rect::new(
                        -clip_pad,
                        -clip_pad,
                        content_w + clip_pad * 2.0,
                        (line.meta.height as f32) + clip_pad * 2.0,
                    );
                    snapshot.push_clip(&blur_bounds);
                    snapshot.push_blur(blur_radius);
                }

                draw_amll_line(
                    snapshot,
                    line,
                    content_w,
                    lyrics.timing_mode,
                    effective_ms,
                    hl,
                    is_singing_now,
                    hold_or_fading,
                    dist_opacity,
                    blur_allowed,
                    &colors,
                );

                if blur_params.is_some() {
                    snapshot.pop();
                    snapshot.pop();
                }

                snapshot.restore();
            }

            if use_screen_blend {
                snapshot.pop();
                snapshot.pop();
            }

            drop(anims);
            drop(cache);
            drop(palette);
            self.record_frame_time(frame_start);
        }
    }

    impl LyricsView {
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
    let dot_spacing = 18.0f32;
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
        let radius = (4.8 + 1.4 * fill) * breath;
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
    content_w: f32,
    timing_mode: LyricsTimingMode,
    effective_ms: i64,
    hl: f32,
    is_singing_now: bool,
    hold_or_fading: bool,
    dist_opacity: f32,
    blur_allowed: bool,
    colors: &LyricsColorSet,
) {
    let base_inactive = scale_alpha(colors.inactive, dist_opacity);
    let lit_color = scale_alpha(lerp_rgba(colors.inactive, colors.active, hl), 1.0);

    // 1. 主唱文本
    if line.has_main_text {
        if (is_singing_now || hold_or_fading)
            && timing_mode == LyricsTimingMode::Word
            && !line.main_syllables.is_empty()
        {
            // 活跃/保持行轻微发光光晕（单个小半径裁剪 push_blur，开销 < 0.15ms）
            if hl > 0.25 && blur_allowed {
                let glow_bounds =
                    graphene::Rect::new(-10.0, -8.0, content_w + 20.0, line.main_height + 16.0);
                let glow_color = scale_alpha(colors.glow, hl);
                snapshot.push_clip(&glow_bounds);
                snapshot.push_blur(4.2);
                draw_masked_sweep_layout(
                    snapshot,
                    &line.main_layout,
                    &line.main_visual_lines,
                    &line.main_syllables,
                    effective_ms,
                    timing_mode,
                    line.meta.begin_ms,
                    line.meta.end_ms,
                    hold_or_fading,
                    &glow_color,
                    &gdk::RGBA::new(0.0, 0.0, 0.0, 0.0),
                );
                snapshot.pop();
                snapshot.pop();
            }

            draw_masked_sweep_layout(
                snapshot,
                &line.main_layout,
                &line.main_visual_lines,
                &line.main_syllables,
                effective_ms,
                timing_mode,
                line.meta.begin_ms,
                line.meta.end_ms,
                hold_or_fading,
                &lit_color,
                &base_inactive,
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
            && !line.bg_syllables.is_empty()
        {
            draw_masked_sweep_layout(
                snapshot,
                bg_layout,
                &line.bg_visual_lines,
                &line.bg_syllables,
                effective_ms,
                timing_mode,
                line.meta.begin_ms,
                line.meta.end_ms,
                hold_or_fading,
                &bg_lit,
                &bg_inactive,
            );
        } else {
            snapshot.append_layout(bg_layout, &lerp_rgba(bg_inactive, colors.bg_active, hl));
        }
        snapshot.restore();
    }

    // 3. 音译与翻译副行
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
fn draw_masked_sweep_layout(
    snapshot: &gtk::Snapshot,
    layout: &gtk4::pango::Layout,
    visual_lines: &[VisualLineMetrics],
    syllables: &[SyllableByteSpan],
    effective_ms: i64,
    timing_mode: LyricsTimingMode,
    line_begin_ms: u64,
    line_end_ms: u64,
    hold_or_fading: bool,
    active_rgba: &gdk::RGBA,
    inactive_rgba: &gdk::RGBA,
) {
    // GTK4 push_mask 语义：第一个子节点为 source（渐变填充），第二个子节点为 mask（白色字形 Alpha）。
    snapshot.push_mask(gsk::MaskMode::Alpha);

    for vline in visual_lines {
        let rect = graphene::Rect::new(vline.x_left, vline.y_top, vline.width, vline.height);
        match compute_visual_line_sweep_x(
            layout,
            vline,
            syllables,
            effective_ms,
            timing_mode,
            line_begin_ms,
            line_end_ms,
            hold_or_fading,
        ) {
            VisualLineFill::SolidActive => snapshot.append_color(active_rgba, &rect),
            VisualLineFill::SolidInactive => snapshot.append_color(inactive_rgba, &rect),
            VisualLineFill::SweepAt(sweep_x) => {
                let left = vline.x_left;
                let right = vline.x_left + vline.width;
                let span = (right - left).max(1.0);
                let half_feather = SWEEP_FEATHER_PX * 0.5;
                let s0 = ((sweep_x - half_feather - left) / span).clamp(0.0, 1.0);
                let s_mid = ((sweep_x - left) / span).clamp(s0, 1.0);
                let s1 = ((sweep_x + half_feather - left) / span).clamp(s_mid, 1.0);
                // 波前微提亮形成细腻透光高光带
                let crest = gdk::RGBA::new(
                    (active_rgba.red() + 0.05).min(1.0),
                    (active_rgba.green() + 0.05).min(1.0),
                    (active_rgba.blue() + 0.05).min(1.0),
                    (active_rgba.alpha() + 0.04).min(1.0),
                );
                let stops = [
                    gsk::ColorStop::new(0.0, *active_rgba),
                    gsk::ColorStop::new(s0, *active_rgba),
                    gsk::ColorStop::new(s_mid, crest),
                    gsk::ColorStop::new(s1, *inactive_rgba),
                    gsk::ColorStop::new(1.0, *inactive_rgba),
                ];
                snapshot.append_linear_gradient(
                    &rect,
                    &graphene::Point::new(left, vline.y_top),
                    &graphene::Point::new(right, vline.y_top),
                    &stops,
                );
            }
        }
    }

    snapshot.pop();
    snapshot.append_layout(layout, &gdk::RGBA::WHITE);
    snapshot.pop();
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
        imp.user_scroll_until_us.set(0);
        imp.hovered_line.set(None);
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

    /// 通知歌词视图当前播放态（仅在播放、物理动画未收敛或流体色板缓动时挂载 `GdkFrameClock` Tick）。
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
        let next_hovering = viewport_y.is_some();
        let prev_hovering = imp.pointer_hovering.replace(next_hovering);

        let next_hovered_line = viewport_y.and_then(|y| {
            let cache = imp.layout_cache.borrow();
            let metas = cache.metadata_slice();
            let anims = imp.line_anims.borrow();
            let scroll_y = imp.spring.borrow().scroll_y;
            hit_test_animated_lines(&metas, &anims, y, scroll_y).map(|h| h.line_index)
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
            let metas = imp.layout_cache.borrow().metadata_slice();
            let timing_mode = imp
                .lyrics
                .borrow()
                .as_ref()
                .map(|l| l.timing_mode)
                .unwrap_or_default();
            let effective_ms = imp.last_effective_ms.get();
            let target_y = imp.spring.borrow().target_y;
            let in_interlude =
                compute_active_interlude(&imp.layout_cache.borrow().interludes, effective_ms)
                    .is_some();
            imp.line_anims.borrow_mut().update_targets(
                &metas,
                timing_mode,
                effective_ms,
                target_y,
                false,
                in_interlude,
                next_hovering,
                false,
            );
            self.sync_tick_state();
            self.queue_draw();
        }
    }

    fn handle_wheel_scroll(&self, dy: f64) {
        let imp = self.imp();
        if !self.has_lyrics() {
            return;
        }
        let max_scroll = {
            let cache = imp.layout_cache.borrow();
            (cache.total_height - (self.height() as f64)).max(0.0)
        };
        let next_target = {
            let mut spring = imp.spring.borrow_mut();
            let t = (spring.target_y + dy * WHEEL_SCROLL_STEP_PX).clamp(0.0, max_scroll);
            spring.set_target(t);
            t
        };
        imp.user_scroll_until_us
            .set(glib::monotonic_time() + USER_SCROLL_COOLDOWN_US);

        let metas = imp.layout_cache.borrow().metadata_slice();
        let timing_mode = imp
            .lyrics
            .borrow()
            .as_ref()
            .map(|l| l.timing_mode)
            .unwrap_or_default();
        let effective_ms = imp.last_effective_ms.get();
        let in_interlude =
            compute_active_interlude(&imp.layout_cache.borrow().interludes, effective_ms).is_some();
        imp.line_anims.borrow_mut().update_targets(
            &metas,
            timing_mode,
            effective_ms,
            next_target,
            true,
            in_interlude,
            imp.pointer_hovering.get(),
            false,
        );
        self.sync_tick_state();
        self.queue_draw();
    }

    fn handle_click_at(&self, viewport_y: f64) {
        let imp = self.imp();
        let scroll_y = imp.spring.borrow().scroll_y;
        let hit = {
            let cache = imp.layout_cache.borrow();
            let metas = cache.metadata_slice();
            let anims = imp.line_anims.borrow();
            hit_test_animated_lines(&metas, &anims, viewport_y, scroll_y)
        };
        if let Some(hit) = hit {
            imp.user_scroll_until_us.set(0);
            self.emit_seek_requested(hit.begin_ms);
        }
    }

    fn sync_tick_state(&self) {
        let imp = self.imp();
        let now_us = glib::monotonic_time();
        let user_scroll_active = imp.user_scroll_until_us.get() > now_us;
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
        let needs_tick = imp.is_playing.get()
            || spring_active
            || line_anims_active
            || user_scroll_active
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
        let imp = self.imp();
        let frame_time_us = frame_clock.frame_time();
        let dt_secs = match imp.last_frame_time_us.replace(Some(frame_time_us)) {
            Some(prev) => ((frame_time_us - prev).max(0) as f64) / 1_000_000.0,
            None => 1.0 / 240.0,
        };

        let now_pw_ns = (glib::monotonic_time().max(0) as u64).saturating_mul(1_000);
        let offset_ms = imp.offset_ms.get();

        let (effective_ms, gen_changed) = {
            let reader_opt = imp.clock_reader.borrow();
            if let Some(reader) = reader_opt.as_ref() {
                imp.clock_tracker
                    .borrow_mut()
                    .sample(reader.as_ref(), now_pw_ns, offset_ms)
            } else {
                (imp.last_effective_ms.get(), false)
            }
        };
        let prev_effective_ms = imp.last_effective_ms.replace(effective_ms);
        let jumped_back = gen_changed && effective_ms + 300 < prev_effective_ms;

        let user_scroll_active = glib::monotonic_time() < imp.user_scroll_until_us.get();
        let lyrics_opt = imp.lyrics.borrow().clone();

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
                let metas = cache.metadata_slice();
                let active = compute_active_lines(&lyrics.lines, effective_ms);
                let active_interlude = compute_active_interlude(&cache.interludes, effective_ms);

                if !user_scroll_active && let Some(focus_idx) = active.focus_index {
                    let focus_changed =
                        imp.last_focus_line.replace(Some(focus_idx)) != Some(focus_idx);
                    if focus_changed || gen_changed {
                        let target_y = compute_target_scroll_y(
                            &metas,
                            focus_idx,
                            height_i as f64,
                            cache.total_height,
                        );
                        imp.spring.borrow_mut().set_target(target_y);
                    }
                }

                let target_scroll_y = imp.spring.borrow().target_y;
                imp.line_anims.borrow_mut().update_targets(
                    &metas,
                    lyrics.timing_mode,
                    effective_ms,
                    if user_scroll_active {
                        imp.spring.borrow().scroll_y
                    } else {
                        target_scroll_y
                    },
                    user_scroll_active,
                    active_interlude.is_some(),
                    imp.pointer_hovering.get(),
                    jumped_back,
                );
            }
        }

        let mut spring = imp.spring.borrow_mut();
        let was_settled = spring.is_settled();
        if !was_settled {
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

        let needs_redraw = !was_settled
            || !is_settled
            || !lines_were_settled
            || !lines_are_settled
            || gen_changed
            || fluid_updated
            || shared_updated
            || (imp.is_playing.get() && has_animated_lyrics && effective_ms != prev_effective_ms);

        if needs_redraw {
            self.queue_draw();
        }

        let still_needed = imp.is_playing.get()
            || !is_settled
            || !lines_are_settled
            || user_scroll_active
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
