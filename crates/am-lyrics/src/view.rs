//! `LyricsView` GTK4 原生 240Hz AMLL 歌词控件（薄壳状态调度 + 冻结公开契约）。
//!
//! 职责边界：
//! - 严格自管滚动，禁止外套 `GtkScrolledWindow`；
//! - 仅在 `mapped` 且播放、弹簧、悬停、亮层过渡或间奏/流体未收敛时挂载 `GdkFrameClock::add_tick_callback`；
//! - 单帧步进钳位 `dt <= 33ms`，切工作区/挂起恢复首帧（`unmap -> map` 或 `raw_dt > 0.35s`）直接瞬时吸附；
//! - 零 `GskGLShader`、零热路径 CSS 查找。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use am_core::{AudioClockReader, DynamicPalette};
use gtk4 as gtk;
use gtk4::gdk;
use gtk4::glib;
use gtk4::graphene;
use gtk4::gsk;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::fluid::FluidBackground;
use crate::fluid_view::{FluidBackgroundView, composite_additive};
use crate::interlude::InterludeDotsState;
use crate::layout_engine::{LineAnimEntry, LyricsLayoutEngine};
use crate::metrics::{
    ClockTracker, FrameLatencyStats, FrameLatencyTracker, MAX_FRAME_DT_SECS, RESUME_SNAP_GAP_SECS,
};
use crate::render::{
    LyricsForeground, build_lyrics_color_set, capture_lyrics_foreground,
    prepare_blurred_line_caches, prepare_word_glyph_caches,
};
use crate::spring::pos_y_spring_policy;
use crate::timeline::{
    FocalTarget, FocusController, FocusResolveFlags, LayoutReason, TimelineController,
};
use crate::ttml::ParsedLyrics;

// AMLL base/scroll.ts ends a wheel burst after 150 ms. An explicit
// pointer exit ends browsing immediately and only needs the alignment delay.
const WHEEL_IDLE_TIMEOUT_US: i64 = 150_000;
const AUTO_ALIGN_RESUME_DELAY_US: i64 = 500_000;
const BRIGHTNESS_WINDOW_LINES: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LyricFollow {
    Playback,
    Browsing,
    ReturningAt(i64),
}

impl LyricFollow {
    fn awaiting_return(self) -> bool {
        matches!(self, Self::ReturningAt(_))
    }
}

fn scroll_pixels(unit: gdk::ScrollUnit, dy: f64) -> f64 {
    // Chromium on Linux delivers one detent as 120 DOM_DELTA_PIXEL units
    // (ui/events/event.cc). AMLL consumes that delta as-is. Its ×50 fallback
    // is for DOM line/page events. GDK normalizes wheel detents to 1.0.
    match unit {
        gdk::ScrollUnit::Wheel => dy * 120.0,
        _ => dy,
    }
}

fn sync_line_scale(anim: &mut LineAnimEntry, dynamic_playback: bool, immediate: bool) {
    let (main, bg) = if dynamic_playback && !anim.is_active {
        (97.0, 75.0)
    } else {
        (100.0, 100.0)
    };
    if immediate {
        anim.main_scale.set_position(main);
        anim.bg_scale.set_position(bg);
    } else {
        anim.main_scale.set_target(main, 0.0);
        anim.bg_scale.set_target(bg, 0.0);
    }
}

/// Retained lyrics foreground for the fullscreen page's visibility animation.
#[derive(Clone)]
pub struct LyricsRenderLayer {
    foreground: Rc<LyricsForeground>,
    backdrop: Option<LyricsBlendBackdrop>,
    viewport: graphene::Rect,
}

#[derive(Clone)]
struct LyricsBlendBackdrop {
    texture: gdk::MemoryTexture,
    bounds: graphene::Rect,
    shared: Option<glib::WeakRef<FluidBackgroundView>>,
}

impl LyricsRenderLayer {
    pub fn snapshot(&self, snapshot: &gtk::Snapshot, opacity: f64, fade_blur_px: f64) {
        self.snapshot_layers(
            snapshot,
            opacity,
            fade_blur_px as f32,
            self.backdrop.as_ref(),
        );
    }

    /// Fade the foreground over the page's own backdrop. This retains the line
    /// depth and feather without compositing a second copy of the background.
    pub fn snapshot_foreground_fade(&self, snapshot: &gtk::Snapshot, opacity: f64) {
        self.snapshot_layers(snapshot, opacity, 0.0, None);
    }

    fn snapshot_layers(
        &self,
        snapshot: &gtk::Snapshot,
        opacity: f64,
        fade_blur_px: f32,
        backdrop: Option<&LyricsBlendBackdrop>,
    ) {
        let clip = if opacity < 1.0 {
            let Some(clip) = self
                .foreground
                .bounds()
                .and_then(|bounds| bounds.intersection(&self.viewport))
            else {
                return;
            };
            clip
        } else {
            self.viewport
        };
        let draw = |s: &gtk::Snapshot| self.foreground.snapshot(s, opacity, fade_blur_px);
        if let Some(backdrop) = backdrop {
            // A retained foreground can outlive the live widget on fade-out.
            // Keep its blend sample in sync with the fluid background below.
            let current = if opacity < 1.0 {
                backdrop
                    .shared
                    .as_ref()
                    .and_then(glib::WeakRef::upgrade)
                    .map(|bg| bg.ensure_texture_clone())
            } else {
                None
            };
            let texture = current.as_ref().unwrap_or(&backdrop.texture);
            composite_additive(
                snapshot,
                &clip,
                |s| s.append_texture(texture, &backdrop.bounds),
                draw,
            );
        } else {
            snapshot.push_clip(&clip);
            draw(snapshot);
            snapshot.pop();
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
        pub(super) render_background: Cell<bool>,
        pub(super) blend_plus_lighter: Cell<bool>,
        pub(super) external_blend_mode: Cell<bool>,
        pub(super) show_translations: Cell<bool>,
        pub(super) immersive_style: Cell<bool>,
        pub(super) is_playing: Cell<bool>,
        pub(super) offset_ms: Cell<i32>,

        pub(super) engine: RefCell<LyricsLayoutEngine>,
        pub(super) timeline: RefCell<TimelineController>,
        pub(super) focus_ctrl: RefCell<FocusController>,
        pub(super) interlude_dots: RefCell<InterludeDotsState>,
        pub(super) clock_tracker: RefCell<ClockTracker>,
        pub(super) latency_tracker: RefCell<FrameLatencyTracker>,

        pub(super) scroll_offset: Cell<f64>,
        pub(super) min_scroll: Cell<f64>,
        pub(super) max_scroll: Cell<f64>,
        pub(super) focal_top_y: Cell<f64>,
        pub(super) focal_anchor_offset: Cell<f64>,
        pub(super) follow: Cell<LyricFollow>,

        pub(super) pointer_y: Cell<Option<f64>>,
        pub(super) hover_intensity: Cell<f32>,
        pub(super) hovered_line: Cell<Option<usize>>,
        pub(super) transition_until_us: Cell<i64>,
        pub(super) visibility_transition: Cell<bool>,
        pub(super) needs_resume_snap: Cell<bool>,
        pub(super) last_effective_ms: Cell<f64>,
        pub(super) last_tick_mono_us: Cell<Option<i64>>,
        pub(super) foreground_dirty: Cell<bool>,
        pub(super) static_foreground: RefCell<Option<gsk::RenderNode>>,

        pub(super) tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) seek_callbacks: RefCell<Vec<SeekCallback>>,
        pub(super) scratch_visible: RefCell<Vec<usize>>,
        pub(super) render_layer: RefCell<Option<LyricsRenderLayer>>,
    }

    impl Default for LyricsView {
        fn default() -> Self {
            Self {
                clock_reader: RefCell::new(None),
                lyrics: RefCell::new(None),
                palette: RefCell::new(DynamicPalette::default_dark()),
                fluid_bg: RefCell::new(FluidBackground::default()),
                shared_bg: RefCell::new(None),
                render_background: Cell::new(true),
                blend_plus_lighter: Cell::new(true),
                external_blend_mode: Cell::new(false),
                show_translations: Cell::new(true),
                immersive_style: Cell::new(true),
                is_playing: Cell::new(false),
                offset_ms: Cell::new(0),

                engine: RefCell::new(LyricsLayoutEngine::default()),
                timeline: RefCell::new(TimelineController::new()),
                focus_ctrl: RefCell::new(FocusController::default()),
                interlude_dots: RefCell::new(InterludeDotsState::default()),
                clock_tracker: RefCell::new(ClockTracker::default()),
                latency_tracker: RefCell::new(FrameLatencyTracker::default()),

                scroll_offset: Cell::new(0.0),
                min_scroll: Cell::new(0.0),
                max_scroll: Cell::new(0.0),
                focal_top_y: Cell::new(0.0),
                focal_anchor_offset: Cell::new(0.0),
                follow: Cell::new(LyricFollow::Playback),

                pointer_y: Cell::new(None),
                hover_intensity: Cell::new(0.0),
                hovered_line: Cell::new(None),
                transition_until_us: Cell::new(0),
                visibility_transition: Cell::new(false),
                needs_resume_snap: Cell::new(true),
                last_effective_ms: Cell::new(0.0),
                last_tick_mono_us: Cell::new(None),
                foreground_dirty: Cell::new(true),
                static_foreground: RefCell::new(None),

                tick_id: RefCell::new(None),
                seek_callbacks: RefCell::new(Vec::new()),
                scratch_visible: RefCell::new(Vec::with_capacity(24)),
                render_layer: RefCell::new(None),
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
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_overflow(gtk::Overflow::Hidden);
            // Click and scroll are handled by controllers, with no keyboard actions.
            obj.set_focus_on_click(false);
            if let Ok(mut font_opts) = gtk::cairo::FontOptions::new() {
                font_opts.set_hint_style(gtk::cairo::HintStyle::None);
                font_opts.set_hint_metrics(gtk::cairo::HintMetrics::Off);
                font_opts.set_antialias(gtk::cairo::Antialias::Gray);
                #[allow(deprecated)]
                obj.set_font_options(Some(&font_opts));
            }
            obj.pango_context().set_round_glyph_positions(false);

            let scroll_ctrl =
                gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
            let view_weak = obj.downgrade();
            scroll_ctrl.connect_scroll(move |controller, _dx, dy| {
                if let Some(view) = view_weak.upgrade() {
                    view.handle_scroll_delta(controller.unit(), dy);
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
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
                if let Some(view) = view_weak.upgrade() {
                    view.handle_click(y);
                }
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
        fn state_flags_changed(&self, previous: &gtk::StateFlags) {
            self.parent_state_flags_changed(previous);
            // Paused lyrics retain their foreground even when GTK repaints the widget.
            if self.hovered_line.get().is_some()
                && (*previous ^ self.obj().state_flags()).contains(gtk::StateFlags::ACTIVE)
            {
                self.obj().queue_foreground();
            }
        }

        fn map(&self) {
            self.foreground_dirty.set(true);
            self.parent_map();
            self.needs_resume_snap.set(true);
            self.last_tick_mono_us.set(None);
            self.clock_tracker.borrow_mut().reset_seek_baseline();
            self.obj().sync_tick_state();
        }

        fn unmap(&self) {
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
            // Hiding the slot can remove it from hit testing without a leave
            // event. Clear pointer feedback before the next map.
            self.pointer_y.set(None);
            if self.follow.replace(LyricFollow::Playback) != LyricFollow::Playback {
                self.scroll_offset.set(0.0);
            }
            self.hover_intensity.set(0.0);
            self.hovered_line.set(None);
            self.needs_resume_snap.set(true);
            self.last_tick_mono_us.set(None);
            self.parent_unmap();
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.foreground_dirty.set(true);
            self.parent_size_allocate(width, height, baseline);
            self.obj().ensure_prepared_for_size(width, height);
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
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
            let external_blend = self.external_blend_mode.get();
            let shared_bg = self.shared_bg.borrow().as_ref().and_then(|w| w.upgrade());
            let viewport_bounds = graphene::Rect::new(0.0, 0.0, width, height);

            let shared_tex_and_rect = if blend_plus_lighter
                && !external_blend
                && let Some(ref bg_widget) = shared_bg
            {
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

            // A background-only invalidation reuses the complete foreground
            // node (glyphs, depth textures and masks). No Pango, timeline scan
            // or texture baking, even when motion continues during pause.
            if !self.foreground_dirty.replace(false)
                && (external_blend || shared_tex_and_rect.is_some())
                && let Some(layer) = self.render_layer.borrow().as_ref()
            {
                let mut retained = self.static_foreground.borrow_mut();
                if retained.is_none() {
                    let foreground = gtk::Snapshot::new();
                    layer.foreground.snapshot(&foreground, 1.0, 0.0);
                    *retained = foreground.to_node();
                }
                if let Some(node) = retained.as_ref() {
                    if external_blend {
                        snapshot.append_node(node);
                        return;
                    }
                    if let Some((texture, bounds)) = &shared_tex_and_rect {
                        composite_additive(
                            snapshot,
                            &viewport_bounds,
                            |s| s.append_texture(texture, bounds),
                            |s| s.append_node(node),
                        );
                        return;
                    }
                }
            }
            self.static_foreground.take();

            let use_plus_lighter = blend_plus_lighter
                && (external_blend
                    || shared_tex_and_rect.is_some()
                    || self.render_background.get());
            let colors = build_lyrics_color_set(&palette, use_plus_lighter);

            let lyrics_opt = self.lyrics.borrow().clone();
            let pango_ctx = widget.pango_context();
            pango_ctx.set_round_glyph_positions(false);

            // 纯音乐 / 无歌词居中占位分支（不施加顶底羽化遮罩）
            if !lyrics_opt.as_deref().is_some_and(|l| !l.lines.is_empty()) {
                self.render_layer.take();
                if !use_plus_lighter
                    && !external_blend
                    && shared_bg.is_none()
                    && self.render_background.get()
                {
                    let mut fluid = self.fluid_bg.borrow_mut();
                    let tex = fluid.ensure_texture();
                    snapshot.append_texture(tex, &viewport_bounds);
                }

                let mut engine = self.engine.borrow_mut();
                engine.ensure_placeholder(&pango_ctx, width_i, height_i);
                let (pw, ph) = engine.placeholder_size;
                let ox = ((width - pw) * 0.5).max(16.0);
                let oy = (height * 0.46 - ph * 0.5).max(16.0);

                if let Some(ref placeholder) = engine.placeholder_layout {
                    let draw = |s: &gtk::Snapshot| {
                        s.save();
                        s.translate(&graphene::Point::new(ox, oy));
                        let mut c = colors.active;
                        c.set_alpha(c.alpha() * 0.72);
                        s.append_layout(placeholder, &c);
                        s.restore();
                    };
                    if use_plus_lighter && !external_blend {
                        composite_additive(
                            snapshot,
                            &viewport_bounds,
                            |s| {
                                self.append_blend_backdrop(
                                    s,
                                    &shared_tex_and_rect,
                                    &viewport_bounds,
                                )
                            },
                            draw,
                        );
                    } else {
                        draw(snapshot);
                    }
                }
                drop(engine);
                drop(palette);
                self.record_frame_time(frame_start);
                return;
            }

            let remeasured = {
                let mut engine = self.engine.borrow_mut();
                engine.ensure_measured(
                    &pango_ctx,
                    width_i,
                    height_i,
                    lyrics_opt.as_ref(),
                    self.immersive_style.get(),
                    self.show_translations.get(),
                )
            };

            if remeasured {
                widget.sync_remeasured_layout();
            } else if self.needs_resume_snap.get()
                && (!self.is_playing.get() || self.last_tick_mono_us.get().is_none())
            {
                let now_ms = widget.sample_clock_now_ms();
                self.timeline
                    .borrow_mut()
                    .sync(now_ms.max(0.0) as u64, true);
                widget.sync_timeline_and_layout(LayoutReason::PlaybackTick, true, now_ms);
                self.needs_resume_snap.set(false);
            }

            let is_unsynced = {
                let engine = self.engine.borrow();
                engine.processed.as_ref().is_some_and(|p| p.is_unsynced)
            };
            let is_non_dynamic = {
                let engine = self.engine.borrow();
                engine.processed.as_ref().is_some_and(|p| p.is_non_dynamic)
            };
            let depth_blur_enabled = !is_unsynced;
            let blur_allowed = !self.latency_tracker.borrow().is_blur_downgraded();

            // 预筛选视口可见行并按亮度窗口懒构建 L2 逐词缓存
            let mut visible_buf = self.scratch_visible.borrow_mut();
            visible_buf.clear();
            let (win_from, win_to) = {
                let tl = self.timeline.borrow();
                let snap = tl.snapshot();
                let mut lo = snap.scroll_to_index;
                let mut hi = snap.scroll_to_index;
                for &i in &snap.highlighted_groups {
                    lo = lo.min(i);
                    hi = hi.max(i);
                }
                (
                    lo.saturating_sub(BRIGHTNESS_WINDOW_LINES),
                    hi.saturating_add(BRIGHTNESS_WINDOW_LINES),
                )
            };

            {
                let mut engine = self.engine.borrow_mut();
                let view_top = -48.0f64;
                let view_bot = f64::from(height) + 48.0;
                let count = engine.anims.len();
                for i in 0..count {
                    let y = engine.anims[i].pos_y.position();
                    let h = f64::from(engine.anims[i].current_height);
                    if y + h >= view_top && y <= view_bot {
                        visible_buf.push(i);
                    }
                    let need_words = !is_unsynced
                        && !is_non_dynamic
                        && ((i >= win_from && i <= win_to)
                            || engine.anims[i].main_anim.bright_mix > 0.002
                            || engine.anims[i].main_anim.settling_words);
                    if need_words {
                        engine.ensure_line_words(&pango_ctx, i);
                    }
                }
                engine.trim_far_word_caches(win_from.saturating_sub(2), win_to.saturating_add(2));
                // Cache misses still draw with clipped GPU blur. Keep
                // synchronous texture baking off the visibility animation's
                // frame path, especially on the first frame after remapping.
                if !self.visibility_transition.get()
                    && glib::monotonic_time() >= self.transition_until_us.get()
                    && let Some(renderer) = widget.native().and_then(|n| n.renderer())
                {
                    let word_bakes = prepare_word_glyph_caches(
                        &renderer,
                        &mut engine,
                        win_from,
                        win_to,
                        widget.scale_factor(),
                        is_unsynced,
                        is_non_dynamic,
                        frame_start,
                    );
                    if word_bakes == 0 && depth_blur_enabled && blur_allowed {
                        prepare_blurred_line_caches(
                            &renderer,
                            &mut engine,
                            &visible_buf,
                            &colors,
                            self.hover_intensity.get(),
                            blur_allowed,
                            self.is_playing.get(),
                            is_unsynced,
                            self.show_translations.get(),
                            frame_start,
                        );
                    }
                }
            }

            let interlude_state = self.interlude_dots.borrow();
            let interlude_snap = interlude_state.snapshot();
            let interlude_draw = if !is_unsynced && interlude_snap.is_active {
                Some((
                    &interlude_snap,
                    interlude_state.left() as f32,
                    interlude_state.current_y() as f32,
                ))
            } else {
                None
            };

            let (top_fade_strength, bottom_fade_strength) = if is_unsynced {
                let s = self.scroll_offset.get();
                let max_s = self.max_scroll.get();
                (
                    (s / 48.0).clamp(0.0, 1.0) as f32,
                    ((max_s - s) / 48.0).clamp(0.0, 1.0) as f32,
                )
            } else {
                (1.0, 1.0)
            };

            let backdrop = if use_plus_lighter && !external_blend {
                let (texture, bounds) = shared_tex_and_rect.unwrap_or_else(|| {
                    (
                        self.fluid_bg.borrow_mut().ensure_texture().clone(),
                        viewport_bounds,
                    )
                });
                Some(LyricsBlendBackdrop {
                    texture,
                    bounds,
                    shared: shared_bg.as_ref().map(ObjectExt::downgrade),
                })
            } else {
                if !external_blend && shared_bg.is_none() && self.render_background.get() {
                    let mut fluid = self.fluid_bg.borrow_mut();
                    let tex = fluid.ensure_texture();
                    snapshot.append_texture(tex, &viewport_bounds);
                }
                None
            };

            let foreground = {
                let engine = self.engine.borrow();
                capture_lyrics_foreground(
                    &viewport_bounds,
                    &engine,
                    &colors,
                    &visible_buf,
                    interlude_draw,
                    self.hover_intensity.get(),
                    self.hovered_line
                        .get()
                        .filter(|_| widget.state_flags().contains(gtk::StateFlags::ACTIVE)),
                    depth_blur_enabled,
                    blur_allowed,
                    self.is_playing.get(),
                    is_unsynced,
                    is_non_dynamic,
                    self.show_translations.get(),
                    top_fade_strength,
                    bottom_fade_strength,
                )
            };

            let layer = if let Some(foreground) = foreground {
                let layer = LyricsRenderLayer {
                    foreground: Rc::new(foreground),
                    backdrop,
                    viewport: viewport_bounds,
                };
                layer.snapshot(snapshot, 1.0, 0.0);
                Some(layer)
            } else {
                if let Some(backdrop) = backdrop {
                    snapshot.push_clip(&viewport_bounds);
                    snapshot.append_texture(&backdrop.texture, &backdrop.bounds);
                    snapshot.pop();
                }
                None
            };
            self.render_layer.replace(layer);

            drop(interlude_state);
            drop(visible_buf);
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
                snapshot.append_texture(tex, rect);
            } else {
                let mut fluid = self.fluid_bg.borrow_mut();
                let tex = fluid.ensure_texture();
                snapshot.append_texture(tex, viewport_bounds);
            }
        }

        fn record_frame_time(&self, started: Instant) {
            let ms = started.elapsed().as_secs_f64() * 1_000.0;
            self.latency_tracker.borrow_mut().record(ms);
        }
    }
}

glib::wrapper! {
    /// 240Hz AMLL 原生歌词视图控件（`PLAN.md §3.6` 冻结挂载契约）。
    pub struct LyricsView(ObjectSubclass<imp::LyricsView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl LyricsView {
    #[must_use]
    pub fn new(clock_reader: Arc<dyn AudioClockReader>) -> Self {
        let view: Self = glib::Object::new();
        *view.imp().clock_reader.borrow_mut() = Some(clock_reader);
        view
    }

    fn queue_foreground(&self) {
        self.imp().foreground_dirty.set(true);
        self.queue_draw();
    }

    pub fn render_layer(&self) -> Option<LyricsRenderLayer> {
        self.imp().render_layer.borrow().clone()
    }

    pub fn set_visibility_transition(&self, active: bool) {
        if self.imp().visibility_transition.replace(active) != active {
            self.queue_foreground();
        }
    }

    pub fn set_lyrics(&self, lyrics: Option<Arc<ParsedLyrics>>) {
        let imp = self.imp();
        // A repeated delivery (e.g. a cache hit after resume) must not snap
        // the springs or drop the hovered line and all baked glyphs.
        if *imp.lyrics.borrow() == lyrics {
            return;
        }
        let line_count = lyrics.as_ref().map(|l| l.lines.len()).unwrap_or(0);
        tracing::debug!(line_count, "LyricsView updated lyrics");
        *imp.lyrics.borrow_mut() = lyrics;
        // The parent can request a retained layer before our next snapshot,
        // or while the lyrics slot is hidden and no snapshot will run.
        imp.render_layer.take();
        imp.static_foreground.take();
        imp.engine.borrow_mut().invalidate_lyrics();
        imp.timeline.borrow_mut().reset();
        imp.focus_ctrl.borrow_mut().reset();
        imp.interlude_dots.borrow_mut().clear_interlude(true);
        imp.clock_tracker.borrow_mut().reset();
        imp.scroll_offset.set(0.0);
        imp.follow.set(LyricFollow::Playback);
        imp.hovered_line.set(None);
        imp.hover_intensity.set(0.0);
        imp.last_effective_ms.set(0.0);
        imp.last_tick_mono_us.set(None);
        imp.needs_resume_snap.set(true);
        if self.width() > 0 && self.height() > 0 {
            self.ensure_prepared_for_size(self.width(), self.height());
        }
        self.sync_tick_state();
        self.queue_foreground();
    }

    fn ensure_prepared_for_size(&self, width: i32, height: i32) {
        if width <= 0 || height <= 0 {
            return;
        }
        let imp = self.imp();
        let pango_ctx = self.pango_context();
        pango_ctx.set_round_glyph_positions(false);
        let lyrics_opt = imp.lyrics.borrow().clone();

        if !lyrics_opt.as_deref().is_some_and(|l| !l.lines.is_empty()) {
            imp.engine
                .borrow_mut()
                .ensure_placeholder(&pango_ctx, width, height);
            return;
        }

        let remeasured = imp.engine.borrow_mut().ensure_measured(
            &pango_ctx,
            width,
            height,
            lyrics_opt.as_ref(),
            imp.immersive_style.get(),
            imp.show_translations.get(),
        );
        if remeasured {
            self.sync_remeasured_layout();
        }

        let is_unsynced = imp
            .engine
            .borrow()
            .processed
            .as_ref()
            .is_some_and(|p| p.is_unsynced);
        let is_non_dynamic = imp
            .engine
            .borrow()
            .processed
            .as_ref()
            .is_some_and(|p| p.is_non_dynamic);
        if !is_unsynced && !is_non_dynamic {
            let (win_from, win_to) = {
                let tl = imp.timeline.borrow();
                let snap = tl.snapshot();
                let mut lo = snap.scroll_to_index;
                let mut hi = snap.scroll_to_index;
                for &i in &snap.highlighted_groups {
                    lo = lo.min(i);
                    hi = hi.max(i);
                }
                (
                    lo.saturating_sub(BRIGHTNESS_WINDOW_LINES),
                    hi.saturating_add(BRIGHTNESS_WINDOW_LINES),
                )
            };
            let mut engine = imp.engine.borrow_mut();
            let count = engine.anims.len();
            for i in win_from..=win_to.min(count.saturating_sub(1)) {
                engine.ensure_line_words(&pango_ctx, i);
            }
        }
    }

    fn sample_clock_now_ms(&self) -> f64 {
        let imp = self.imp();
        let reader_ref = imp.clock_reader.borrow();
        if let Some(reader) = reader_ref.as_deref() {
            let now_us = glib::monotonic_time().max(0) as u64;
            let wall_ms = (now_us as f64) / 1_000.0;
            let sample = imp.clock_tracker.borrow_mut().sample(
                reader,
                now_us.saturating_mul(1_000),
                imp.offset_ms.get(),
                wall_ms,
                imp.is_playing.get(),
            );
            imp.last_effective_ms.set(sample.effective_ms_f64);
            sample.effective_ms_f64
        } else {
            imp.last_effective_ms.get()
        }
    }

    fn sync_remeasured_layout(&self) {
        let imp = self.imp();
        let bounds = imp
            .engine
            .borrow()
            .processed
            .as_ref()
            .map(|lyrics| lyrics.time_bounds())
            .unwrap_or_default();
        let now_ms = self.sample_clock_now_ms();
        {
            let mut timeline = imp.timeline.borrow_mut();
            timeline.set_time_bounds(bounds);
            // Restoring the playback position here gives the first resized
            // frame its active line, surrounding blur, and intro dots.
            timeline.sync(now_ms.max(0.0) as u64, true);
        }
        if imp.follow.get() == LyricFollow::Playback {
            imp.focus_ctrl.borrow_mut().reset();
        }
        imp.interlude_dots.borrow_mut().clear_interlude(true);
        self.sync_timeline_and_layout(LayoutReason::RebuildView, true, now_ms);
    }

    pub fn notify_transition_started(&self, duration_ms: u64) {
        let until = glib::monotonic_time()
            .saturating_add((duration_ms.min(600) as i64).saturating_mul(1_000));
        self.imp().transition_until_us.set(until);
        self.sync_tick_state();
        self.queue_foreground();
    }

    pub fn set_palette(&self, palette: &DynamicPalette) {
        *self.imp().palette.borrow_mut() = palette.clone();
        self.imp().fluid_bg.borrow_mut().set_palette(palette);
        self.sync_tick_state();
        self.queue_foreground();
    }

    pub fn set_offset_ms(&self, offset_ms: i32) {
        let imp = self.imp();
        if imp.offset_ms.replace(offset_ms) == offset_ms {
            return;
        }
        // A paused view may have no frame callback. Resample the frozen audio
        // position so both the active line and its sweep update immediately.
        if !imp.is_playing.get()
            && imp
                .engine
                .borrow()
                .processed
                .as_ref()
                .is_some_and(|lyrics| !lyrics.is_unsynced)
        {
            let now_ms = self.sample_clock_now_ms();
            imp.timeline.borrow_mut().sync(now_ms as u64, true);
            self.sync_timeline_and_layout(LayoutReason::ConfigChange, true, now_ms);
        }
        self.sync_tick_state();
        self.queue_foreground();
    }

    /// Refresh a paused seek even if the view has no running tick callback.
    pub fn sync_clock_position(&self) {
        let imp = self.imp();
        if !self.is_mapped() || !self.has_lyrics() {
            imp.needs_resume_snap.set(true);
            return;
        }
        // Snapshot notifications (including volume and badge changes) may
        // repeat while paused. Only a new clock anchor needs a seek layout.
        let Some(reader) = imp.clock_reader.borrow().clone() else {
            return;
        };
        let clock = reader.read_snapshot();
        if clock.is_playing || clock.generation == imp.clock_tracker.borrow().last_generation() {
            return;
        }
        let now_ms = self.sample_clock_now_ms();
        imp.timeline.borrow_mut().sync(now_ms as u64, true);
        self.sync_timeline_and_layout(LayoutReason::Seek, false, now_ms);
        self.sync_tick_state();
        self.queue_foreground();
    }

    pub fn set_playing(&self, playing: bool) {
        let imp = self.imp();
        if imp.is_playing.replace(playing) == playing {
            return;
        }
        {
            // Only retarget the scale springs. Rebuilding the layout here would
            // also retarget the scroll position, background vocals and clock.
            let mut engine = imp.engine.borrow_mut();
            if engine.processed.as_ref().is_some_and(|p| !p.is_unsynced) {
                for anim in &mut engine.anims {
                    sync_line_scale(anim, playing, false);
                }
            }
        }
        if playing {
            imp.interlude_dots.borrow_mut().resume();
        } else {
            imp.interlude_dots.borrow_mut().pause();
        }
        self.sync_tick_state();
        self.queue_foreground();
    }

    pub fn clear_pointer_hover(&self) {
        self.handle_pointer_motion(None);
    }

    pub fn set_render_background(&self, enabled: bool) {
        self.imp().render_background.set(enabled);
        self.sync_tick_state();
        self.queue_foreground();
    }

    pub fn bind_shared_background(&self, bg: &FluidBackgroundView) {
        bg.set_blend_target(self);
        *self.imp().shared_bg.borrow_mut() = Some(bg.downgrade());
        self.imp().render_background.set(false);
        self.sync_tick_state();
        self.queue_foreground();
    }

    pub fn set_blend_plus_lighter(&self, enabled: bool) {
        if self.imp().blend_plus_lighter.replace(enabled) != enabled {
            self.queue_foreground();
        }
    }

    #[must_use]
    pub fn blend_plus_lighter(&self) -> bool {
        self.imp().blend_plus_lighter.get()
    }

    /// 启用由公共父容器驱动的 GSK `plus-lighter` 混合合成（零 CPU 背景纹理拷贝/回读）。
    /// 开启后 `LyricsView` 仅渲染前景歌词（保留 plus-lighter 配色校准与静态前景节点缓存），
    /// 且不再调用 `FluidBackgroundView::ensure_texture_clone()`。
    pub fn set_external_blend_mode(&self, enabled: bool) {
        if self.imp().external_blend_mode.replace(enabled) != enabled {
            self.queue_foreground();
        }
    }

    #[must_use]
    pub fn external_blend_mode(&self) -> bool {
        self.imp().external_blend_mode.get()
    }

    /// Position the first static lyric's ink inside the scrollable content, in logical pixels.
    pub fn set_unsynced_top_padding(&self, padding: f64) {
        let imp = self.imp();
        let mut engine = imp.engine.borrow_mut();
        if engine.calculator.set_unsynced_top_padding(padding)
            && engine.processed.as_ref().is_some_and(|p| p.is_unsynced)
        {
            imp.needs_resume_snap.set(true);
            self.queue_foreground();
        }
    }

    pub fn set_show_translations(&self, show: bool) {
        let imp = self.imp();
        if imp.show_translations.replace(show) != show {
            imp.engine.borrow_mut().invalidate_layout();
            imp.needs_resume_snap.set(true);
            self.queue_resize();
            self.queue_foreground();
        }
    }

    #[must_use]
    pub fn show_translations(&self) -> bool {
        self.imp().show_translations.get()
    }

    pub fn set_immersive_style(&self, enabled: bool) {
        let imp = self.imp();
        if imp.immersive_style.replace(enabled) != enabled {
            imp.engine.borrow_mut().invalidate_layout();
            imp.needs_resume_snap.set(true);
            self.queue_resize();
            self.queue_foreground();
        }
    }

    /// Supply the full player size before allocating its inset lyric viewport.
    pub fn set_fullscreen_size(&self, width: i32, height: i32) {
        if self
            .imp()
            .engine
            .borrow_mut()
            .set_fullscreen_size(width, height)
        {
            self.queue_foreground();
        }
    }

    /// Use the stacked fullscreen layout's symmetric inset and higher focus.
    pub fn set_narrow_fullscreen_layout(&self, enabled: bool) {
        let imp = self.imp();
        let changed = imp
            .engine
            .borrow_mut()
            .set_narrow_fullscreen_layout(enabled);
        if changed {
            imp.needs_resume_snap.set(true);
            self.queue_resize();
            self.queue_foreground();
        }
    }

    pub fn connect_seek_requested<F: Fn(u64) + 'static>(&self, f: F) {
        self.imp().seek_callbacks.borrow_mut().push(Box::new(f));
    }

    #[must_use]
    pub fn main_font_px(&self) -> f32 {
        self.imp().engine.borrow().main_font_px
    }

    #[must_use]
    pub fn offset_ms(&self) -> i32 {
        self.imp().offset_ms.get()
    }

    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.imp().is_playing.get()
    }

    #[must_use]
    pub fn palette(&self) -> DynamicPalette {
        self.imp().palette.borrow().clone()
    }

    #[must_use]
    pub fn has_lyrics(&self) -> bool {
        self.imp().lyrics.borrow().is_some()
    }

    #[must_use]
    pub fn has_translations(&self) -> bool {
        self.imp().lyrics.borrow().as_ref().is_some_and(|lyrics| {
            lyrics.lines.iter().any(|line| {
                [&line.translations, &line.transliterations]
                    .iter()
                    .any(|variants| {
                        variants
                            .first()
                            .is_some_and(|(_, text)| !text.trim().is_empty())
                    })
            })
        })
    }

    #[must_use]
    pub fn has_clock_reader(&self) -> bool {
        self.imp().clock_reader.borrow().is_some()
    }

    pub fn emit_seek_requested(&self, target_ms: u64) {
        tracing::debug!(target_ms, "LyricsView emit_seek_requested");
        let callbacks = self.imp().seek_callbacks.borrow();
        for cb in callbacks.iter() {
            cb(target_ms);
        }
    }

    #[must_use]
    pub fn frame_latency_stats(&self) -> FrameLatencyStats {
        self.imp().latency_tracker.borrow().stats()
    }

    pub fn reset_frame_latency_stats(&self) {
        self.imp().latency_tracker.borrow_mut().reset();
    }

    fn handle_pointer_motion(&self, viewport_y: Option<f64>) {
        let imp = self.imp();
        let hit = viewport_y.and_then(|y| imp.engine.borrow().hit_test(y).map(|(idx, _)| idx));
        let hovering = viewport_y.is_some();
        let entered_or_left = imp.pointer_y.replace(viewport_y).is_some() != hovering;
        if entered_or_left && imp.follow.get() != LyricFollow::Playback {
            imp.follow.set(if hovering {
                LyricFollow::Browsing
            } else {
                LyricFollow::ReturningAt(glib::monotonic_time() + AUTO_ALIGN_RESUME_DELAY_US)
            });
        }
        if imp.hovered_line.replace(hit) != hit || entered_or_left {
            self.sync_tick_state();
            self.queue_foreground();
        }
    }

    fn reading_target(&self) -> f32 {
        // The manual scroll anchor may outlive the pointer. Only actual
        // hover keeps lyrics clear, so leaving starts the fade immediately.
        f32::from(self.imp().pointer_y.get().is_some())
    }

    fn handle_scroll_delta(&self, unit: gdk::ScrollUnit, dy: f64) {
        if dy == 0.0 || !dy.is_finite() {
            return;
        }
        let imp = self.imp();
        let engine = imp.engine.borrow();
        let Some(lyrics) = engine.processed.as_ref().filter(|p| !p.lines.is_empty()) else {
            return;
        };
        if !lyrics.is_unsynced {
            imp.follow.set(if imp.pointer_y.get().is_some() {
                LyricFollow::Browsing
            } else {
                LyricFollow::ReturningAt(
                    glib::monotonic_time() + WHEEL_IDLE_TIMEOUT_US + AUTO_ALIGN_RESUME_DELAY_US,
                )
            });
        }
        drop(engine);

        let step = scroll_pixels(unit, dy);
        let next =
            (imp.scroll_offset.get() + step).clamp(imp.min_scroll.get(), imp.max_scroll.get());
        imp.scroll_offset.set(next);

        self.sync_timeline_and_layout(
            LayoutReason::DiscreteScroll,
            false,
            imp.last_effective_ms.get(),
        );
        self.sync_tick_state();
        self.queue_foreground();
    }

    fn handle_click(&self, viewport_y: f64) {
        let imp = self.imp();
        let hit = imp.engine.borrow().hit_test(viewport_y);
        if let Some((_idx, target_ms)) = hit {
            imp.scroll_offset.set(0.0);
            imp.follow.set(LyricFollow::Playback);
            // The line carries lyric time. The player expects audio time.
            self.emit_seek_requested(
                target_ms.saturating_add_signed(-i64::from(imp.offset_ms.get())),
            );
            self.sync_tick_state();
            self.queue_foreground();
        }
    }

    fn sync_tick_state(&self) {
        let imp = self.imp();
        let has_lyrics = imp
            .lyrics
            .borrow()
            .as_deref()
            .is_some_and(|l| !l.lines.is_empty());
        let hovered = imp.hovered_line.get();
        let anims_moving = imp.engine.borrow().anims.iter().enumerate().any(|(i, a)| {
            a.pos_y.is_moving()
                || a.bg_slide_y.is_moving()
                || a.main_scale.is_moving()
                || a.bg_scale.is_moving()
                || a.main_anim.is_animating()
                || a.bg_anim.is_animating()
                || a.hover_alpha != if hovered == Some(i) { 1.0 } else { 0.0 }
        });
        let hover_target = self.reading_target();
        let hover_moving = imp.hover_intensity.get() != hover_target;
        let interlude_moving = imp.interlude_dots.borrow().is_animating();
        let bg_animating = imp.render_background.get()
            && (!imp.fluid_bg.borrow().is_palette_settled() || imp.is_playing.get());
        let in_transition = glib::monotonic_time() < imp.transition_until_us.get();

        let needs_tick = self.is_mapped()
            && (imp.is_playing.get()
                || (has_lyrics
                    && (anims_moving
                        || hover_moving
                        || interlude_moving
                        || imp.follow.get().awaiting_return()
                        || in_transition))
                || bg_animating);

        if needs_tick && imp.tick_id.borrow().is_none() {
            imp.last_tick_mono_us.set(None);
            let tick_id =
                self.add_tick_callback(|widget, frame_clock| widget.on_frame_tick(frame_clock));
            *imp.tick_id.borrow_mut() = Some(tick_id);
        } else if !needs_tick && let Some(id) = imp.tick_id.borrow_mut().take() {
            id.remove();
            imp.last_tick_mono_us.set(None);
        }
    }

    fn on_frame_tick(&self, frame_clock: &gdk::FrameClock) -> glib::ControlFlow {
        if !self.is_mapped() {
            *self.imp().tick_id.borrow_mut() = None;
            self.imp().last_tick_mono_us.set(None);
            return glib::ControlFlow::Break;
        }

        let imp = self.imp();
        let now_us = frame_clock.frame_time();
        let raw_dt = match imp.last_tick_mono_us.replace(Some(now_us)) {
            Some(prev) => ((now_us - prev).max(0) as f64) / 1_000_000.0,
            None => 1.0 / 240.0,
        };
        let long_gap = imp.needs_resume_snap.take() || raw_dt > RESUME_SNAP_GAP_SECS;
        let dt_secs = raw_dt.clamp(0.0, MAX_FRAME_DT_SECS);
        let wall_ms = (glib::monotonic_time() as f64) / 1_000.0;
        let frame_time_ns = (now_us.max(0) as u64).saturating_mul(1_000);

        // 1. 无锁读取音频时钟（VSync 帧时刻亚毫秒连续外推）
        let (effective_ms_f64, seek_detected, is_playing) = {
            let reader_ref = imp.clock_reader.borrow();
            if let Some(reader) = reader_ref.as_deref() {
                let sample = imp.clock_tracker.borrow_mut().sample(
                    reader,
                    frame_time_ns,
                    imp.offset_ms.get(),
                    wall_ms,
                    imp.is_playing.get(),
                );
                (
                    sample.effective_ms_f64,
                    sample.seek_detected,
                    sample.is_playing,
                )
            } else {
                (imp.last_effective_ms.get(), false, imp.is_playing.get())
            }
        };
        imp.last_effective_ms.set(effective_ms_f64);
        let effective_ms = effective_ms_f64.floor().max(0.0) as u64;

        // The shared background owns its frame callback and invalidation.
        let bg_changed = imp.render_background.get()
            && imp.fluid_bg.borrow_mut().step(dt_secs, now_us, is_playing);

        // Browsing has no deadline. The frame clock only needs to stay
        // awake for a pending return or unfinished animations when paused.
        let resume_follow =
            matches!(imp.follow.get(), LyricFollow::ReturningAt(deadline) if now_us >= deadline);
        if resume_follow {
            imp.follow.set(LyricFollow::Playback);
            imp.scroll_offset.set(0.0);
        }

        // 4. 推进时间线并在状态变化或长间隔恢复时刷新排版目标
        let diff = imp
            .timeline
            .borrow_mut()
            .sync(effective_ms, seek_detected || long_gap);
        imp.interlude_dots.borrow_mut().sync_clock(effective_ms_f64);

        let (is_unsynced, is_non_dynamic) = imp
            .engine
            .borrow()
            .processed
            .as_ref()
            .map(|p| (p.is_unsynced, p.is_non_dynamic))
            .unwrap_or_default();

        if diff.has_changed || long_gap || resume_follow {
            let snap = imp.timeline.borrow().snapshot().clone();
            let snap_immediately = long_gap;

            if diff.is_interlude_changed
                || diff.is_scroll_to_changed
                || diff.is_end_of_song_changed
                || diff.is_time_jumped
                || long_gap
            {
                self.update_pos_y_spring_params(
                    snap.active_interlude.is_some(),
                    diff.is_time_jumped,
                    snap.is_end_of_song,
                    snap.scroll_to_index,
                );
            }

            self.sync_timeline_and_layout(
                if resume_follow {
                    // Retarget the existing springs together, without line stagger.
                    LayoutReason::ConfigChange
                } else if diff.is_time_jumped {
                    LayoutReason::Seek
                } else {
                    LayoutReason::PlaybackTick
                },
                snap_immediately && !resume_follow,
                effective_ms_f64,
            );
        }

        // 5. 推进物理弹簧、逐词动效、间奏三点与悬停状态机
        let hover_target = self.reading_target();
        let hover_rate = (1.0 - (-16.0 * dt_secs).exp()) as f32;
        let prev_hover = imp.hover_intensity.get();
        let next_hover = prev_hover + (hover_target - prev_hover) * hover_rate;
        imp.hover_intensity
            .set(if (hover_target - next_hover).abs() < 0.002 {
                hover_target
            } else {
                next_hover
            });

        let hover_moved = imp.hover_intensity.get() != prev_hover;
        // Rows move under a stationary pointer during scrolling and follow.
        if !is_unsynced && let Some(y) = imp.pointer_y.get() {
            let hit = imp.engine.borrow().hit_test(y).map(|(idx, _)| idx);
            imp.hovered_line.set(hit);
        }
        let hovered_line = imp.hovered_line.get();
        let mut any_anim_moving = false;
        {
            let mut engine = self.imp().engine.borrow_mut();
            let pill_rate = (1.0 - (-18.0 * dt_secs).exp()) as f32;
            for (idx, anim) in engine.anims.iter_mut().enumerate() {
                let pos_mv = anim.pos_y.is_moving();
                let slide_mv = anim.bg_slide_y.is_moving();
                let ms_mv = anim.main_scale.is_moving();
                let bs_mv = anim.bg_scale.is_moving();

                anim.pos_y.update(dt_secs);
                anim.bg_slide_y.update(dt_secs);
                anim.main_scale.update(dt_secs);
                anim.bg_scale.update(dt_secs);

                anim.main_anim.sync_words_active(effective_ms_f64);
                anim.bg_anim.sync_words_active(effective_ms_f64);
                let m_mv = anim.main_anim.step(dt_secs);
                let b_mv = anim.bg_anim.step(dt_secs);

                let target_pill = if hovered_line == Some(idx) { 1.0 } else { 0.0 };
                let prev_pill = anim.hover_alpha;
                let next_pill = prev_pill + (target_pill - prev_pill) * pill_rate;
                anim.hover_alpha = if (target_pill - next_pill).abs() < 0.002 {
                    target_pill
                } else {
                    next_pill
                };

                if pos_mv
                    || anim.pos_y.is_moving()
                    || slide_mv
                    || anim.bg_slide_y.is_moving()
                    || ms_mv
                    || anim.main_scale.is_moving()
                    || bs_mv
                    || anim.bg_scale.is_moving()
                    || m_mv
                    || b_mv
                    || anim.hover_alpha != prev_pill
                    || anim.hover_alpha != target_pill
                {
                    any_anim_moving = true;
                }
            }
        }

        let interlude_moving = {
            let mut dots = imp.interlude_dots.borrow_mut();
            let active = dots.is_animating();
            dots.update(dt_secs);
            active || dots.is_animating()
        };

        let active_playing = is_playing || imp.is_playing.get();
        // The page stack animates a retained foreground. A line-timed
        // document has no sweep to repaint between changes while baking
        // is suspended. Keep sampling the clock for actual line changes.
        let transitioning = imp.visibility_transition.get()
            || glib::monotonic_time() < imp.transition_until_us.get();
        let repaint_clock = active_playing && !is_unsynced && !(is_non_dynamic && transitioning);
        if repaint_clock
            || long_gap
            || any_anim_moving
            || interlude_moving
            || hover_moved
            || bg_changed
            || diff.has_changed
            || resume_follow
        {
            self.queue_foreground();
        }

        let bg_still_animating = imp.render_background.get()
            && (active_playing || !imp.fluid_bg.borrow().is_palette_settled());

        let hover_pending = imp.hover_intensity.get() != hover_target;
        if active_playing
            || any_anim_moving
            || interlude_moving
            || hover_moved
            || hover_pending
            || bg_still_animating
            || imp.follow.get().awaiting_return()
            || glib::monotonic_time() < imp.transition_until_us.get()
        {
            glib::ControlFlow::Continue
        } else {
            *imp.tick_id.borrow_mut() = None;
            imp.last_tick_mono_us.set(None);
            glib::ControlFlow::Break
        }
    }

    fn update_pos_y_spring_params(
        &self,
        is_interlude_active: bool,
        is_seeking: bool,
        is_end_of_song: bool,
        scroll_to_index: usize,
    ) {
        let mut engine = self.imp().engine.borrow_mut();
        let interval_ms = if let Some(ref proc_lyrics) = engine.processed {
            if let (Some(cur), Some(prev)) = (
                proc_lyrics.lines.get(scroll_to_index),
                scroll_to_index
                    .checked_sub(1)
                    .and_then(|p| proc_lyrics.lines.get(p)),
            ) {
                Some(cur.display_start_ms.saturating_sub(prev.display_start_ms) as f64)
            } else {
                None
            }
        } else {
            None
        };

        let policy =
            pos_y_spring_policy(is_seeking, is_interlude_active, interval_ms, is_end_of_song);
        for anim in &mut engine.anims {
            anim.pos_y.update_params(policy, 0.0);
            anim.bg_slide_y.update_params(policy, 0.0);
        }
        self.imp()
            .interlude_dots
            .borrow_mut()
            .pos_y
            .update_params(policy, 0.0);
    }

    fn sync_timeline_and_layout(&self, reason: LayoutReason, snap_immediately: bool, now_ms: f64) {
        let imp = self.imp();
        let container_h = f64::from(self.height().max(1));
        let strategy = reason.strategy();
        let immediate = snap_immediately || strategy.snap_pos_y;

        let tl = imp.timeline.borrow();
        let snap = tl.snapshot().clone();
        drop(tl);

        let is_unsynced = {
            let engine = imp.engine.borrow();
            engine.processed.as_ref().is_some_and(|p| p.is_unsynced)
        };

        // 1. 更新间奏点生命周期
        let can_display_interlude = if !is_unsynced && let Some(inter) = snap.active_interlude {
            imp.interlude_dots.borrow_mut().set_interlude(
                inter.start_ms,
                inter.end_ms,
                now_ms,
                strategy.reset_interlude || snap_immediately,
                inter.anchor_line_index,
            )
        } else {
            imp.interlude_dots
                .borrow_mut()
                .clear_interlude(snap_immediately);
            false
        };

        let line_count = imp.engine.borrow().anims.len();
        if line_count == 0 {
            return;
        }

        // 2. 更新激活状态、背景人声展开高度并同步 LayoutCalculator
        let latest_idx = snap
            .latest_highlighted_index
            .unwrap_or(snap.scroll_to_index);
        let mut win_lo = snap.scroll_to_index;
        let mut win_hi = snap.scroll_to_index;
        for &i in &snap.highlighted_groups {
            win_lo = win_lo.min(i);
            win_hi = win_hi.max(i);
        }
        let bw_from = win_lo.saturating_sub(BRIGHTNESS_WINDOW_LINES);
        let bw_to = win_hi.saturating_add(BRIGHTNESS_WINDOW_LINES);

        {
            let mut engine = imp.engine.borrow_mut();
            for i in 0..line_count {
                // AMLL resolveIsActive keeps the visual span between
                // overlapping singers in focus, even across an expired row.
                let is_active = !is_unsynced
                    && (snap.highlighted_groups.contains(&i)
                        || (snap.scroll_to_index..latest_idx).contains(&i));
                engine.anims[i].is_active = is_active;
                let bg_expanded = engine.cached_lines[i].bg_layout.is_some() && is_active;
                let h = engine.cached_lines[i].base_height
                    + if bg_expanded {
                        engine.cached_lines[i].bg_extra_height
                    } else {
                        0.0
                    };
                engine.anims[i].current_height = h;
                engine.calculator.set_line_height(i, f64::from(h));
            }
        }

        let focal_target = imp.focus_ctrl.borrow_mut().resolve(
            &snap,
            line_count,
            FocusResolveFlags {
                is_auto_align_suspended: imp.follow.get() != LyricFollow::Playback,
                has_bottom_content: false,
                can_display_interlude,
            },
        );

        let interlude_ctx = if !is_unsynced && can_display_interlude {
            snap.active_interlude.map(|inter| {
                let h = f64::from(imp.engine.borrow().interlude_total_height);
                (inter.anchor_line_index, h)
            })
        } else if let FocalTarget::Interlude { anchor_index } = focal_target {
            let h = f64::from(imp.engine.borrow().interlude_total_height);
            Some((anchor_index, h))
        } else {
            None
        };

        let mut engine = imp.engine.borrow_mut();
        let (min_s, max_s, focal_top_y, anchor_off) =
            engine
                .calculator
                .scroll_bounds(container_h, focal_target, interlude_ctx, is_unsynced);
        imp.min_scroll.set(min_s);
        imp.max_scroll.set(max_s);
        imp.focal_top_y.set(focal_top_y);
        imp.focal_anchor_offset.set(anchor_off);

        let clamped_scroll = imp.scroll_offset.get().clamp(min_s, max_s);
        imp.scroll_offset.set(clamped_scroll);

        let (instructions, interlude_y_opt) = engine.calculator.commit(
            container_h,
            clamped_scroll,
            focal_top_y,
            anchor_off,
            interlude_ctx,
            is_unsynced,
        );

        let inst_copy: Vec<_> = instructions.to_vec();
        let has_duet = engine.processed.as_ref().is_some_and(|p| p.has_duet_line);
        let h_pad = f64::from(engine.horizontal_padding);
        let content_w = f64::from(engine.content_width);
        let dots_w = f64::from(engine.interlude_dots_width);
        let dot_margin = f64::from(engine.interlude_margin);
        let blur_scale = if self.width() <= 1024 { 0.8 } else { 1.0 };

        if let (Some(inter_y), Some(inter)) = (interlude_y_opt, snap.active_interlude)
            && can_display_interlude
        {
            let next_idx = (inter.anchor_line_index + 1).max(0) as usize;
            let is_next_duet = has_duet
                && engine
                    .processed
                    .as_ref()
                    .and_then(|p| p.lines.get(next_idx))
                    .is_some_and(|l| l.is_duet_right);
            let target_x = if is_next_duet {
                h_pad + content_w - dots_w
            } else {
                h_pad
            };
            imp.interlude_dots.borrow_mut().set_transform(
                target_x,
                inter_y + dot_margin,
                immediate,
            );
        }

        // 3. 阶梯延迟 `delay`（仅 PlaybackTick 且非瞬间 snap 时开启，base/index.ts:967-998）
        let mut delay_secs = 0.0f64;
        let mut base_delay = if strategy.disable_stagger || immediate {
            0.0
        } else {
            0.05
        };

        for (i, inst) in inst_copy.iter().enumerate() {
            let is_active = engine.anims[i].is_active;
            let is_bg_first = engine
                .processed
                .as_ref()
                .and_then(|p| p.lines.get(i))
                .is_some_and(|l| l.is_bg_first);
            let in_bw = i >= bw_from && i <= bw_to;

            let blur_px = if is_unsynced || is_active {
                0.0
            } else {
                let dist = if i < snap.scroll_to_index {
                    snap.scroll_to_index - i + 1
                } else {
                    i.abs_diff(latest_idx)
                };
                ((1 + dist) as f32 * blur_scale).min(5.0)
            };

            let hidden_slide = if is_bg_first { 80.0 } else { -80.0 };
            let target_bg_slide = if is_active { 0.0 } else { hidden_slide };

            let anim = &mut engine.anims[i];
            sync_line_scale(anim, !is_unsynced && imp.is_playing.get(), immediate);
            anim.blur_px = blur_px;
            anim.in_brightness_window = in_bw;
            // Seek changes the word mask atomically, while the scroll springs
            // can still travel to the target. Never fade the old line over it.
            let snap_highlight = immediate || matches!(reason, LayoutReason::Seek);
            // Only highlighted groups drive word motion. A completed line
            // inside the focused span retains its mask at the last word.
            let highlighted = !is_unsynced && snap.highlighted_groups.contains(&i);
            anim.main_anim
                .set_active(highlighted, now_ms, snap_highlight);
            anim.bg_anim.set_active(highlighted, now_ms, snap_highlight);

            if immediate {
                anim.pos_y.set_position(inst.y);
                anim.bg_slide_y.set_position(target_bg_slide);
            } else {
                anim.pos_y.set_target(inst.y, delay_secs);
                anim.bg_slide_y.set_target(target_bg_slide, delay_secs);
            }

            if !strategy.disable_stagger && !immediate && (inst.y + inst.height) >= 0.0 {
                delay_secs += base_delay;
                if i >= snap.scroll_to_index {
                    base_delay /= 1.05;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMED: &str = "<tt><body><div>\
        <p begin='0s' end='4s'>Active</p>\
        <p begin='4s' end='8s'>Next</p>\
        <p begin='8s' end='12s'>Later</p>\
        </div></body></tt>";

    fn test_lyrics_view(ttml: &str, ms: u64) -> LyricsView {
        let clock = Arc::new(am_core::AtomicClockStore::new());
        clock.publish(am_core::AudioClockSnapshot {
            generation: 1,
            logical_base_pts_ns: ms * 1_000_000,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            sample_rate_hz: 48_000,
            ..Default::default()
        });
        let view = LyricsView::new(clock);
        view.set_render_background(false);
        view.allocate(560, 800, -1, None);
        view.set_lyrics(Some(Arc::new(crate::parse_ttml(ttml).unwrap())));
        view
    }

    // No backdrop or native renderer, so these are exactly the per-line
    // filters and cached textures emitted by the widget.
    #[derive(Default, Debug, PartialEq)]
    struct Depth {
        radii: Vec<f32>,
        opacities: Vec<f32>,
        textures: usize,
    }

    impl Depth {
        fn collect(&mut self, node: gsk::RenderNode) {
            if let Some(blur) = node.downcast_ref::<gsk::BlurNode>() {
                self.radii.push(blur.radius());
            } else if node.is::<gsk::TextureNode>() {
                self.textures += 1;
            } else if let Some(container) = node.downcast_ref::<gsk::ContainerNode>() {
                for idx in 0..container.n_children() {
                    self.collect(container.child(idx));
                }
            } else if let Some(mask) = node.downcast_ref::<gsk::MaskNode>() {
                self.collect(mask.source());
            } else if let Some(opacity) = node.downcast_ref::<gsk::OpacityNode>() {
                self.opacities.push(opacity.opacity());
                self.collect(opacity.child());
            } else if let Some(clip) = node.downcast_ref::<gsk::ClipNode>() {
                self.collect(clip.child());
            } else if let Some(transform) = node.downcast_ref::<gsk::TransformNode>() {
                self.collect(transform.child());
            }
        }
    }

    fn depth(view: &LyricsView) -> Depth {
        let snapshot = gtk::Snapshot::new();
        view.imp().snapshot(&snapshot);
        let mut result = Depth::default();
        result.collect(snapshot.to_node().unwrap());
        result
    }

    fn wait_for_frame(ready: &dyn Fn() -> bool) {
        let start = Instant::now();
        let context = glib::MainContext::default();
        while !ready() {
            assert!(start.elapsed().as_secs() < 3, "no lyrics frame");
            context.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn paused_offset_changes_resync_highlights_and_clicks_seek_in_audio_time() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(TIMED, 3900);
            assert!(!view.is_playing());
            let requested = Rc::new(Cell::new(None));
            let received = Rc::clone(&requested);
            view.connect_seek_requested(move |ms| received.set(Some(ms)));
            let click = |index: usize| {
                let y = view.imp().engine.borrow().anims[index].pos_y.position() + 10.0;
                view.handle_click(y);
                requested.take()
            };
            for (offset, active, audio_ms) in [(250, 1, 3750), (350, 1, 3650), (-250, 0, 4250)] {
                view.set_offset_ms(offset);
                let engine = view.imp().engine.borrow();
                assert!(engine.anims[active].is_active);
                assert_eq!(
                    engine.anims[active].main_anim.frozen_wave_ms,
                    3900.0 + f64::from(offset)
                );
                drop(engine);
                assert_eq!(click(1), Some(audio_ms));
            }
            view.set_offset_ms(250);
            assert_eq!(click(0), Some(0));
        });
    }

    #[test]
    fn inactive_rows_keep_full_group_opacity_and_scale_blur_by_viewport_width() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(
                "<tt><body><div>\
                 <p begin='0s' end='1s'>A</p><p begin='1s' end='2s'>B</p>\
                 <p begin='2s' end='3s'>C</p><p begin='3s' end='4s'>D</p>\
                 <p begin='4s' end='5s'>E</p><p begin='5s' end='6s'>F</p>\
                 <p begin='6s' end='7s'>G</p><p begin='7s' end='8s'>H</p>\
                 <p begin='8s' end='9s'>I</p><p begin='9s' end='10s'>J</p>\
                 </div></body></tt>",
                3500,
            );
            for (width, stacked) in [(500, true), (1024, false), (1025, false)] {
                view.set_narrow_fullscreen_layout(stacked);
                view.allocate(width, 800, -1, None);
                let filters = depth(&view);
                assert_eq!(filters.opacities, [0.85]);
                assert!(!filters.radii.is_empty());
                let expected = if width <= 1024 {
                    [4.0, 3.2, 2.4, 0.0, 1.6, 2.4, 3.2, 4.0, 4.8, 5.0]
                } else {
                    [5.0, 4.0, 3.0, 0.0, 2.0, 3.0, 4.0, 5.0, 5.0, 5.0]
                };
                let engine = view.imp().engine.borrow();
                assert_eq!(engine.anims.len(), expected.len());
                for (anim, radius) in engine.anims.iter().zip(expected) {
                    assert!(
                        (anim.blur_px - radius).abs() < 0.001,
                        "width {width}, expected {radius}, got {}",
                        anim.blur_px
                    );
                }
            }
        });
    }

    #[test]
    fn inactive_depth_fades_across_all_rows_during_hover() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(TIMED, 2000);
            let before = depth(&view);
            assert_eq!(before.radii.len(), 2);
            let imp = view.imp();
            let y = imp.engine.borrow().anims[1].pos_y.position() + 20.0;
            view.handle_pointer_motion(Some(y));
            assert_eq!(imp.hovered_line.get(), Some(1));
            for progress in [0.25, 0.5, 1.0, 0.75, 0.0] {
                imp.hover_intensity.set(progress);
                imp.engine.borrow_mut().anims[1].hover_alpha = progress;
                let expected = before
                    .radii
                    .iter()
                    .map(|r| r * (1.0 - progress))
                    .filter(|r| *r > 0.35)
                    .collect::<Vec<_>>();
                assert_eq!(depth(&view).radii, expected, "hover progress {progress}");
            }
        });
    }

    #[test]
    fn paused_lyric_line_paints_press_and_restores_hover_on_release() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(TIMED, 2000);
            view.set_external_blend_mode(true);
            let imp = view.imp();
            let y = imp.engine.borrow().anims[1].pos_y.position() + 20.0;
            view.handle_pointer_motion(Some(y));
            imp.hover_intensity.set(1.0);
            imp.engine.borrow_mut().anims[1].hover_alpha = 1.0;
            let coverage = || {
                let snap = gtk::Snapshot::new();
                imp.snapshot(&snap);
                let mut mask = gtk::cairo::ImageSurface::create(
                    gtk::cairo::Format::A8,
                    view.width(),
                    view.height(),
                )
                .unwrap();
                snap.to_node()
                    .unwrap()
                    .draw(&gtk::cairo::Context::new(&mask).unwrap());
                mask.data()
                    .unwrap()
                    .iter()
                    .map(|&a| u64::from(a))
                    .sum::<u64>()
            };
            let hover = coverage();
            view.set_state_flags(gtk::StateFlags::ACTIVE, false);
            assert!(coverage() > hover);
            view.unset_state_flags(gtk::StateFlags::ACTIVE);
            assert_eq!(coverage(), hover);
        });
    }

    #[test]
    fn first_click_on_restored_track_preserves_the_rendered_lyrics() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(TIMED, 2_000);
            view.set_external_blend_mode(true);
            assert!(!view.is_focusable());
            assert!(!view.gets_focus_on_click());
            let imp = view.imp();
            let y = imp.engine.borrow().anims[1].pos_y.position() + 10.0;
            view.handle_pointer_motion(Some(y));
            imp.hover_intensity.set(1.0);
            imp.engine.borrow_mut().anims[1].hover_alpha = 1.0;
            depth(&view);
            let requested = Rc::new(Cell::new(None));
            let received = Rc::clone(&requested);
            view.connect_seek_requested(move |ms| received.set(Some(ms)));
            view.handle_click(y);
            assert_eq!(requested.get(), Some(4_000));
            view.set_playing(true);
            imp.timeline.borrow_mut().sync(4_000, true);
            view.sync_timeline_and_layout(LayoutReason::Seek, false, 4_000.0);
            let before = imp.engine.borrow().anims[1].pos_y.position();
            // A freshly parsed copy can arrive as playback resumes.
            view.set_lyrics(Some(Arc::new(crate::parse_ttml(TIMED).unwrap())));
            depth(&view);
            let engine = imp.engine.borrow();
            assert_eq!(engine.anims[1].hover_alpha, 1.0);
            assert_eq!(engine.anims[1].pos_y.position(), before);
            assert!(engine.anims[1].is_active);
            assert!(engine.anims[1].pos_y.is_moving());
        });
    }

    #[test]
    fn browsing_preserves_the_anchor_until_a_line_click_resumes_follow() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(TIMED, 2000);
            let imp = view.imp();
            let requested = Rc::new(Cell::new(None));
            let received = Rc::clone(&requested);
            view.connect_seek_requested(move |ms| received.set(Some(ms)));
            view.handle_pointer_motion(Some(320.0));
            assert_eq!(imp.follow.get(), LyricFollow::Playback);
            view.handle_scroll_delta(gdk::ScrollUnit::Wheel, 1.0);
            let scroll = imp.scroll_offset.get();
            assert!(scroll > 0.0);
            imp.timeline.borrow_mut().sync(5000, true);
            view.sync_timeline_and_layout(LayoutReason::Seek, true, 5000.0);
            let engine = imp.engine.borrow();
            assert!(engine.anims[1].is_active);
            assert_eq!(engine.anims[0].pos_y.position(), 280.0 - scroll);
            let click_y = engine.anims[2].pos_y.position() + 10.0;
            drop(engine);
            view.handle_click(click_y);
            assert_eq!(requested.get(), Some(8000));
            assert_eq!(imp.follow.get(), LyricFollow::Playback);
            assert_eq!(imp.scroll_offset.get(), 0.0);
            imp.timeline.borrow_mut().sync(8000, true);
            view.sync_timeline_and_layout(LayoutReason::Seek, true, 8000.0);
            assert_eq!(imp.engine.borrow().anims[2].pos_y.position(), 280.0);
        });
    }

    #[test]
    fn wheel_units_and_surface_pixels_keep_their_own_scale() {
        for dy in [-5.0, -1.0, -0.25, 0.25, 1.0, 3.99, 4.0, 5.0] {
            assert_eq!(scroll_pixels(gdk::ScrollUnit::Wheel, dy), dy * 120.0);
            assert_eq!(scroll_pixels(gdk::ScrollUnit::Surface, dy), dy);
        }
    }

    fn mapped_paused_view() -> (gtk::Window, LyricsView) {
        // Enough rows for a whole wheel detent without hitting the bottom.
        let view = test_lyrics_view(
            "<tt><body><div>\
             <p begin='0s' end='4s'>Active</p><p begin='4s' end='8s'>Next</p>\
             <p begin='8s' end='12s'>Later</p><p begin='12s' end='16s'>More</p>\
             <p begin='16s' end='20s'>Last</p></div></body></tt>",
            2000,
        );
        view.set_can_target(false);
        let window = gtk::Window::builder()
            .default_width(560)
            .default_height(800)
            .opacity(0.0)
            .child(&view)
            .build();
        window.set_visible(true);
        wait_for_frame(&|| view.is_mapped() && view.width() > 0);
        (window, view)
    }

    #[test]
    fn paused_seek_and_remap_pick_the_new_line_before_the_next_playback_tick() {
        crate::run_gtk_test(|| {
            let (window, view) = mapped_paused_view();
            let clock = Arc::new(am_core::AtomicClockStore::new());
            view.imp().clock_reader.replace(Some(clock.clone()));
            let seek = |generation, seconds| {
                clock.publish(am_core::AudioClockSnapshot {
                    generation,
                    logical_base_pts_ns: seconds * 1_000_000_000u64,
                    pw_rate_num: 1,
                    pw_rate_denom: 48_000,
                    sample_rate_hz: 48_000,
                    ..Default::default()
                });
                view.sync_clock_position();
            };
            let check = |index: usize| {
                depth(&view);
                let engine = view.imp().engine.borrow();
                for (i, anim) in engine.anims.iter().enumerate() {
                    assert_eq!(anim.main_anim.bright_mix, f64::from(i == index));
                }
            };
            seek(2, 6u64);
            check(1);
            view.set_playing(true);
            view.set_playing(false);
            view.sync_clock_position();
            check(1);
            view.set_visible(false);
            seek(3, 10);
            view.set_visible(true);
            wait_for_frame(&|| view.is_mapped() && view.width() > 0);
            check(2);
            window.close();
        });
    }

    #[test]
    fn scrolling_then_leaving_restores_depth_before_follow_resumes() {
        crate::run_gtk_test(|| {
            let (window, view) = mapped_paused_view();
            let imp = view.imp();
            let before = depth(&view);
            let blurred_rows = before.radii.len() + before.textures;
            assert!(blurred_rows >= 2);
            view.handle_pointer_motion(Some(0.0));
            wait_for_frame(&|| imp.hover_intensity.get() == 1.0);
            view.handle_scroll_delta(gdk::ScrollUnit::Wheel, 1.0);
            assert_eq!(imp.scroll_offset.get(), 120.0);
            let hold_until = glib::monotonic_time() + 1_050_000;
            wait_for_frame(&|| {
                glib::monotonic_time() >= hold_until && imp.tick_id.borrow().is_none()
            });
            assert_eq!(imp.follow.get(), LyricFollow::Browsing);
            assert_eq!(
                imp.scroll_offset.get(),
                120.0,
                "hover must hold the manual anchor"
            );
            assert_eq!(imp.hover_intensity.get(), 1.0);
            assert_eq!(
                depth(&view),
                Depth {
                    opacities: vec![0.85],
                    ..Depth::default()
                }
            );
            let before_leave = glib::monotonic_time();
            view.clear_pointer_hover();
            let LyricFollow::ReturningAt(deadline) = imp.follow.get() else {
                panic!("leaving must schedule a return");
            };
            assert!(
                (before_leave + 500_000..=glib::monotonic_time() + 500_000).contains(&deadline)
            );
            assert_eq!(
                view.reading_target(),
                0.0,
                "leave must restore depth even during the return delay"
            );
            wait_for_frame(&|| imp.hover_intensity.get() < 0.8);
            assert!(imp.hover_intensity.get() > 0.0);
            assert!(!depth(&view).radii.is_empty());
            view.clear_pointer_hover();
            assert_eq!(imp.follow.get(), LyricFollow::ReturningAt(deadline));
            assert_eq!(imp.scroll_offset.get(), 120.0);
            wait_for_frame(&|| imp.follow.get() == LyricFollow::Playback);
            wait_for_frame(&|| imp.tick_id.borrow().is_none());
            assert_eq!(imp.scroll_offset.get(), 0.0);
            assert_eq!(imp.hover_intensity.get(), 0.0);
            let restored = depth(&view);
            assert_eq!(restored.radii.len() + restored.textures, blurred_rows);
            window.close();
        });
    }

    #[test]
    fn non_hover_scroll_waits_for_wheel_idle_and_alignment_delay() {
        crate::run_gtk_test(|| {
            let (window, view) = mapped_paused_view();
            let imp = view.imp();
            view.handle_scroll_delta(gdk::ScrollUnit::Wheel, 1.0);
            let LyricFollow::ReturningAt(first_deadline) = imp.follow.get() else {
                panic!("a scroll without hover must schedule a return");
            };
            wait_for_frame(&|| imp.engine.borrow().anims[0].pos_y.position() < 240.0);
            let before_scroll = glib::monotonic_time();
            view.handle_scroll_delta(gdk::ScrollUnit::Surface, -0.5);
            assert_eq!(imp.scroll_offset.get(), 119.5);
            let LyricFollow::ReturningAt(deadline) = imp.follow.get() else {
                panic!("the last scroll must update the return deadline");
            };
            assert!(deadline > first_deadline);
            assert!(
                (before_scroll + 650_000..=glib::monotonic_time() + 650_000).contains(&deadline)
            );
            view.handle_scroll_delta(gdk::ScrollUnit::Surface, 0.0);
            assert_eq!(imp.follow.get(), LyricFollow::ReturningAt(deadline));
            let previous = imp.engine.borrow().anims[0].pos_y.position();
            wait_for_frame(&|| imp.follow.get() == LyricFollow::Playback);
            let engine = imp.engine.borrow();
            assert!(engine.anims[0].pos_y.is_moving());
            assert!(engine.anims[0].pos_y.target() > previous);
            drop(engine);
            assert_eq!(imp.scroll_offset.get(), 0.0);
            assert_eq!(imp.hover_intensity.get(), 0.0);
            window.close();
        });
    }

    #[test]
    fn reentering_before_return_preserves_scroll_and_reverses_the_depth_fade() {
        crate::run_gtk_test(|| {
            let (window, view) = mapped_paused_view();
            let imp = view.imp();
            view.handle_pointer_motion(Some(0.0));
            view.handle_scroll_delta(gdk::ScrollUnit::Wheel, 0.25);
            wait_for_frame(&|| imp.hover_intensity.get() > 0.9);
            view.clear_pointer_hover();
            let LyricFollow::ReturningAt(deadline) = imp.follow.get() else {
                panic!("missing return delay");
            };
            wait_for_frame(&|| imp.hover_intensity.get() < 0.6);
            view.handle_pointer_motion(Some(0.0));
            assert_eq!(imp.follow.get(), LyricFollow::Browsing);
            wait_for_frame(&|| glib::monotonic_time() > deadline && imp.tick_id.borrow().is_none());
            assert_eq!(imp.scroll_offset.get(), 30.0);
            assert_eq!(imp.hover_intensity.get(), 1.0);
            view.clear_pointer_hover();
            wait_for_frame(&|| imp.follow.get() == LyricFollow::Playback);
            wait_for_frame(&|| imp.tick_id.borrow().is_none());
            assert_eq!(imp.hover_intensity.get(), 0.0);
            assert_eq!(imp.scroll_offset.get(), 0.0);
            assert_eq!(imp.last_effective_ms.get(), 2000.0);
            window.close();
        });
    }

    #[test]
    fn wide_focus_holds_the_group_top_with_sublines_and_either_harmony_order() {
        crate::run_gtk_test(|| {
            for bg_start in [None, Some(0), Some(2)] {
                let harmony = bg_start.map_or_else(String::new, |start| {
                    format!(
                        "<span ttm:role='x-bg'><span begin='{start}s' end='4s'>(echo)</span></span>"
                    )
                });
                let ttml = format!(
                    "<tt xmlns:ttm='http://www.w3.org/ns/ttml#metadata'><body><div>\
                     <p begin='0s' end='4s'><span begin='1s' end='4s'>Playing</span>{harmony}\
                     <span ttm:role='x-translation' xml:lang='zh'>中文翻译</span>\
                     <span ttm:role='x-roman' xml:lang='en-Latn'>romanization</span></p>\
                     <p begin='4s' end='8s'>Next</p></div></body></tt>"
                );
                let view = test_lyrics_view(&ttml, 2500);
                for show in [true, false, true] {
                    view.set_show_translations(show);
                    view.ensure_prepared_for_size(560, 800);
                    let engine = view.imp().engine.borrow();
                    let line = &engine.cached_lines[0];
                    let anim = &engine.anims[0];
                    assert!(anim.is_active);
                    assert_eq!(line.trans_layout.is_some(), show);
                    assert_eq!(line.roman_layout.is_some(), show);
                    assert_eq!(line.bg_layout.is_some(), bg_start.is_some());
                    if bg_start.is_some() {
                        let expected = 1.6 * engine.bg_font_px + 0.3 * engine.main_font_px;
                        assert!((line.bg_extra_height - expected).abs() < 0.01);
                    }
                    let first = bg_start == Some(0);
                    assert_eq!(
                        engine.processed.as_ref().unwrap().lines[0].is_bg_first,
                        first
                    );
                    assert!(
                        (anim.pos_y.position() - 280.0).abs() < 0.001,
                        "{bg_start:?} {show} {:?}",
                        anim.pos_y
                    );
                    assert!(
                        (engine.anims[1].pos_y.position()
                            - anim.pos_y.position()
                            - f64::from(anim.current_height))
                        .abs()
                            < 0.001
                    );
                }
            }
        });
    }

    #[test]
    fn finished_lead_lingers_through_harmony_then_fades_on_next_activation() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(
                "<tt xmlns:ttm='http://www.w3.org/ns/ttml#metadata'><body><div>\
                 <p begin='0s' end='6s'><span begin='0s' end='1s'>One </span><span begin='1s' end='2s'>two</span>\
                 <span ttm:role='x-bg'><span begin='2s' end='6s'>echo</span></span></p>\
                 <p begin='4s' end='8s'>Next</p><p begin='9s' end='12s'>Later</p>\
                 </div></body></tt>",
                4500,
            );
            let imp = view.imp();
            assert_eq!(depth(&view).opacities, [0.85, 0.85]);
            let advance = |ms| {
                imp.timeline.borrow_mut().sync(ms, false);
                view.sync_timeline_and_layout(LayoutReason::PlaybackTick, false, ms as f64);
            };
            advance(6500);
            assert_eq!(imp.timeline.borrow().snapshot().playing_groups, [1].into());
            assert!(imp.engine.borrow().anims[0].main_anim.is_active);
            advance(9100);
            let mut engine = imp.engine.borrow_mut();
            let lead = &mut engine.anims[0];
            assert!(!lead.is_active && !lead.main_anim.is_active);
            lead.main_anim.step(0.225);
            assert!((0.0..1.0).contains(&lead.main_anim.bright_mix));
            lead.main_anim.step(0.225);
            assert_eq!(lead.main_anim.bright_mix, 0.0);
        });
    }

    #[test]
    fn overlapping_vocals_keep_the_visual_span_without_restarting_expired_words() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(
                "<tt xmlns:ttm='http://www.w3.org/ns/ttml#metadata'><body><div>\
                 <p begin='0s' end='10s'>Lead</p>\
                 <p begin='1s' end='2s'>Expired<span ttm:role='x-bg'>(echo)</span></p>\
                 <p begin='4s' end='7s'>Harmony</p>\
                 </div></body></tt>",
                5000,
            );
            let imp = view.imp();
            assert_eq!(
                imp.timeline.borrow().snapshot().highlighted_groups,
                [0, 2].into()
            );
            let filters = depth(&view);
            assert!(filters.radii.is_empty());
            assert_eq!(filters.opacities, [0.85, 0.85]);
            let engine = imp.engine.borrow();
            let middle = &engine.anims[1];
            assert!(middle.is_active && middle.blur_px == 0.0);
            assert!(!middle.main_anim.is_active && !middle.bg_anim.is_active);
            assert!(middle.current_height > engine.cached_lines[1].base_height);
            assert!(engine.anims[0].is_active && engine.anims[2].is_active);
        });
    }

    #[test]
    fn first_word_frame_and_seek_use_the_target_time_without_a_stale_highlight() {
        crate::run_gtk_test(|| {
            let xml = "<tt><body><div><p begin='0s' end='4s'><span begin='0s' end='1s'>One </span><span begin='1s' end='4s'>two</span></p><p begin='4s' end='8s'>Next</p></div></body></tt>";
            let view = test_lyrics_view(xml, 1500);
            let imp = view.imp();
            {
                let engine = imp.engine.borrow();
                let active = &engine.anims[0].main_anim;
                assert_eq!(active.frozen_wave_ms, 1500.0);
                assert!(
                    active.floats.iter().any(|f| f.local_ms > 0.0)
                        || active.emp_chars.iter().any(|e| e.float_local_ms > 0.0)
                );
            }
            imp.timeline.borrow_mut().sync(5000, true);
            view.sync_timeline_and_layout(LayoutReason::Seek, false, 5000.0);
            let engine = imp.engine.borrow();
            assert_eq!(engine.anims[0].main_anim.bright_mix, 0.0);
            assert_eq!(engine.anims[1].main_anim.bright_mix, 1.0);
        });
    }

    #[test]
    fn replacing_lyrics_drops_retained_highlights_before_the_first_new_frame() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(TIMED, 5_000);
            view.set_external_blend_mode(true);
            depth(&view);
            depth(&view);
            let imp = view.imp();
            assert!(imp.engine.borrow().anims[1].is_active);
            assert!(view.render_layer().is_some());
            assert!(imp.static_foreground.borrow().is_some());

            view.set_lyrics(None);
            assert!(view.render_layer().is_none());
            assert!(imp.static_foreground.borrow().is_none());
            assert!(
                imp.timeline
                    .borrow()
                    .snapshot()
                    .highlighted_groups
                    .is_empty()
            );

            let next = "<tt><body><div><p begin='8s' end='12s'>Intro</p></div></body></tt>";
            view.set_lyrics(Some(Arc::new(crate::parse_ttml(next).unwrap())));
            depth(&view);
            let engine = imp.engine.borrow();
            assert!(!engine.anims[0].is_active);
            assert_eq!(engine.anims[0].main_anim.bright_mix, 0.0);
        });
    }

    #[test]
    fn shared_motion_reuses_the_paused_foreground_until_a_lyrics_change() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(TIMED, 2000);
            let bg = FluidBackgroundView::new();
            view.bind_shared_background(&bg);
            depth(&view);
            let initial = view.render_layer().unwrap();
            bg.set_mesh(Some(crate::CoverMesh::from_cover(&[255; 4096], 1)));
            depth(&view);
            assert!(Rc::ptr_eq(
                &initial.foreground,
                &view.render_layer().unwrap().foreground
            ));
            assert!(view.imp().static_foreground.borrow().is_some());
            view.set_offset_ms(500);
            depth(&view);
            assert!(!Rc::ptr_eq(
                &initial.foreground,
                &view.render_layer().unwrap().foreground
            ));
            assert!(view.imp().static_foreground.borrow().is_none());
        });
    }

    #[test]
    fn inactive_depth_survives_frame_overrun() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(TIMED, 2000);
            let before = depth(&view);
            assert_eq!(before.radii.len(), 2);
            view.set_playing(true);
            for _ in 0..6 {
                view.imp().latency_tracker.borrow_mut().record(5.0);
            }
            assert!(view.frame_latency_stats().blur_downgraded);
            let reduced = depth(&view);
            assert_eq!(reduced.radii.len(), 2);
            assert!(reduced.radii[0] < reduced.radii[1]);
            for (&radius, &full) in reduced.radii.iter().zip(&before.radii) {
                assert!(radius > 0.0 && radius < full && radius <= 3.0);
            }
            view.set_playing(false);
            assert_eq!(
                depth(&view),
                before,
                "paused lyrics should settle even with no further frames"
            );
            for _ in 0..60 {
                view.imp().latency_tracker.borrow_mut().record(1.0);
            }
            assert!(!view.frame_latency_stats().blur_downgraded);
            assert_eq!(depth(&view), before);
        });
    }

    #[test]
    fn inactive_depth_bypasses_warm_cache_during_scroll_and_reuses_it_at_rest() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(TIMED, 2000);
            let imp = view.imp();
            let before = depth(&view);
            let renderer = gsk::CairoRenderer::new();
            renderer.realize_for_display(&view.display()).unwrap();
            prepare_blurred_line_caches(
                renderer.upcast_ref(),
                &mut imp.engine.borrow_mut(),
                &[2, 1],
                &build_lyrics_color_set(&view.palette(), false),
                0.0,
                true,
                false,
                false,
                true,
                Instant::now(),
            );
            renderer.unrealize();
            let warm = depth(&view);
            assert_eq!(warm.textures, 1, "one texture bake per frame");
            assert_eq!(warm.radii, &before.radii[..1]);
            view.handle_scroll_delta(gdk::ScrollUnit::Wheel, 1.0);
            for _ in 0..6 {
                imp.latency_tracker.borrow_mut().record(5.0);
            }
            imp.hover_intensity.set(0.5);
            let mixed = depth(&view);
            assert_eq!(mixed.textures, 0);
            assert_eq!(
                mixed.radii,
                before.radii.iter().map(|r| r * 0.5).collect::<Vec<_>>()
            );
            imp.hover_intensity.set(1.0);
            assert_eq!(
                depth(&view),
                Depth {
                    opacities: vec![0.85],
                    ..Depth::default()
                }
            );
            imp.hover_intensity.set(0.0);
            assert_eq!(depth(&view), warm);

            // A cached radius from a previous line switch cannot be left
            // on screen when the clock has stopped and rebaking is suspended.
            imp.engine.borrow_mut().anims[2].blur_px *= 0.5;
            let refreshed = depth(&view);
            assert_eq!(refreshed.textures, 0);
            assert_eq!(refreshed.radii, [before.radii[0], before.radii[1] * 0.5]);
        });
    }

    #[test]
    fn static_lyrics_remain_unblurred_during_pointer_and_scroll_interaction() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view("<tt><body><div><p>One</p><p>Two</p></div></body></tt>", 0);
            assert_eq!(depth(&view), Depth::default());
            view.handle_pointer_motion(Some(48.0));
            view.handle_scroll_delta(gdk::ScrollUnit::Wheel, 1.0);
            assert_eq!(view.imp().follow.get(), LyricFollow::Playback);
            assert_eq!(depth(&view), Depth::default());
        });
    }

    #[test]
    fn pause_and_resume_animate_only_the_inactive_line_scales_on_frame_ticks() {
        crate::run_gtk_test(|| {
            let view = test_lyrics_view(
                "<tt xmlns:ttm='http://www.w3.org/ns/ttml#metadata'><body><div>\
                 <p begin='0s' end='4s'>Active</p>\
                 <p begin='4s' end='8s'>Next <span ttm:role='x-bg'>(echo)</span></p>\
                 </div></body></tt>",
                2000,
            );
            view.set_playing(true);
            let window = gtk::Window::builder()
                .default_width(500)
                .default_height(400)
                .opacity(0.0)
                .child(&view)
                .build();
            window.set_visible(true);
            let imp = view.imp();
            wait_for_frame(&|| {
                imp.last_tick_mono_us.get().is_some()
                    && !imp.needs_resume_snap.get()
                    && !imp.engine.borrow().anims.is_empty()
            });
            let initial = imp.engine.borrow().anims[1].clone();
            assert_eq!(initial.main_scale.position(), 97.0);
            assert_eq!(initial.bg_scale.position(), 75.0);
            assert!(initial.blur_px > 0.0);
            assert_eq!(imp.last_effective_ms.get(), 2000.0);
            view.set_playing(false);
            assert!(imp.tick_id.borrow().is_some());
            assert_eq!(imp.engine.borrow().anims[1].main_scale.position(), 97.0);
            wait_for_frame(&|| imp.engine.borrow().anims[1].main_scale.position() > 97.0);
            let mid = imp.engine.borrow().anims[1].clone();
            assert!(mid.main_scale.position() < 100.0);
            assert!(mid.bg_scale.position() > 75.0);
            view.set_playing(false);
            assert_eq!(
                imp.engine.borrow().anims[1].main_scale.position(),
                mid.main_scale.position()
            );
            wait_for_frame(&|| imp.engine.borrow().anims[1].main_scale.position() > 99.0);
            let paused = imp.engine.borrow().anims[1].clone();
            assert_eq!(paused.main_scale.target(), 100.0);
            assert_eq!(paused.bg_scale.target(), 100.0);
            assert_eq!(paused.blur_px, initial.blur_px);
            assert_eq!(paused.pos_y.position(), initial.pos_y.position());
            assert_eq!(paused.bg_slide_y.position(), initial.bg_slide_y.position());
            assert_eq!(paused.current_height, initial.current_height);
            assert_eq!(imp.last_effective_ms.get(), 2000.0);
            assert_eq!(imp.engine.borrow().anims[0].main_scale.position(), 100.0);
            view.set_playing(true);
            wait_for_frame(&|| imp.engine.borrow().anims[1].main_scale.position() < 99.0);
            let resumed = imp.engine.borrow().anims[1].clone();
            assert!(resumed.main_scale.position() > 97.0);
            assert_eq!(resumed.main_scale.target(), 97.0);
            assert_eq!(resumed.bg_scale.target(), 75.0);
            window.close();
        });
    }

    #[test]
    fn external_blend_mode_skips_cpu_texture_clone_and_composites_additively() {
        crate::run_gtk_test(|| {
            let bg = FluidBackgroundView::new();
            let view = test_lyrics_view(
                "<tt><body><div><p begin='0s' end='4s'>Hello plus-lighter</p></div></body></tt>",
                1_000,
            );
            view.bind_shared_background(&bg);
            view.set_blend_plus_lighter(true);
            view.set_external_blend_mode(true);
            assert!(view.external_blend_mode());

            // First full snapshot + retained static foreground snapshot + fade-out layer snapshot.
            let snap1 = gtk::Snapshot::new();
            view.imp().snapshot(&snap1);
            let fg_node = snap1.to_node();
            assert!(fg_node.is_some());
            assert_eq!(bg.texture_clone_count(), 0);
            assert!(
                view.render_layer()
                    .as_ref()
                    .is_some_and(|layer| layer.backdrop.is_none())
            );

            let snap2 = gtk::Snapshot::new();
            view.imp().snapshot(&snap2);
            assert!(snap2.to_node().is_some());
            assert_eq!(bg.texture_clone_count(), 0);

            if let Some(layer) = view.render_layer() {
                let fade_snap = gtk::Snapshot::new();
                layer.snapshot(&fade_snap, 0.5, 0.0);
                assert_eq!(bg.texture_clone_count(), 0);
            }

            // Placeholder (no lyrics) path also avoids ensure_texture_clone().
            view.set_lyrics(None);
            let empty_snap = gtk::Snapshot::new();
            view.imp().snapshot(&empty_snap);
            assert!(empty_snap.to_node().is_some());
            assert_eq!(bg.texture_clone_count(), 0);

            // Common-parent plus-lighter blend composition wraps foreground over background node.
            let bounds = graphene::Rect::new(0.0, 0.0, 560.0, 800.0);
            let bg_only = gtk::Snapshot::new();
            bg_only.append_color(&gdk::RGBA::new(0.1, 0.2, 0.4, 1.0), &bounds);
            let bg_node = bg_only.to_node();

            let composed = gtk::Snapshot::new();
            crate::composite_lyrics_node(&composed, &bounds, bg_node.as_ref(), true, |s| {
                if let Some(fg) = &fg_node {
                    s.append_node(fg);
                }
            });
            let root = composed.to_node().expect("composed render node");
            assert!(String::from_utf8_lossy(root.serialize().as_ref()).contains("cross-fade {"));
        });
    }
}
