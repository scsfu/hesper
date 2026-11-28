//! `LyricsView` 自定义 GTK4 控件：240Hz `GdkFrameClock` 驱动、逐字掩码渐变与自管弹性滚动。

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
use crate::layout::{
    CachedMeasuredLine, ClockTracker, FrameLatencyStats, FrameLatencyTracker, LyricsLayoutCache,
    SpringScrollState, SyllableByteSpan, VisualLineFill, VisualLineMetrics, compute_active_lines,
    compute_target_scroll_y, compute_visual_line_sweep_x, hit_test_line,
};
use crate::ttml::{LyricsTimingMode, ParsedLyrics};

const USER_SCROLL_COOLDOWN_US: i64 = 1_500_000;
const WHEEL_SCROLL_STEP_PX: f64 = 56.0;
const SWEEP_FEATHER_PX: f32 = 14.0;

fn depth_blur_params(distance_from_focus: usize) -> Option<(f64, f32)> {
    match distance_from_focus {
        0 | 1 => None,
        2 => Some((1.2, 6.0)),
        3 => Some((2.0, 8.0)),
        _ => Some((2.8, 10.0)),
    }
}

fn to_gdk_rgba(c: RgbaColor) -> gdk::RGBA {
    gdk::RGBA::new(c.r, c.g, c.b, c.a)
}

fn with_alpha(c: RgbaColor, alpha_scale: f32) -> gdk::RGBA {
    gdk::RGBA::new(c.r, c.g, c.b, (c.a * alpha_scale).clamp(0.0, 1.0))
}

mod imp {
    use super::*;

    type SeekCallback = Box<dyn Fn(u64) + 'static>;

    pub struct LyricsView {
        pub(super) clock_reader: RefCell<Option<Arc<dyn AudioClockReader>>>,
        pub(super) lyrics: RefCell<Option<Arc<ParsedLyrics>>>,
        pub(super) palette: RefCell<DynamicPalette>,
        pub(super) fluid_bg: RefCell<FluidBackground>,
        pub(super) offset_ms: Cell<i32>,
        pub(super) is_playing: Cell<bool>,
        pub(super) render_background: Cell<bool>,
        pub(super) immersive_style: Cell<bool>,
        pub(super) seek_callbacks: RefCell<Vec<SeekCallback>>,
        pub(super) spring: RefCell<SpringScrollState>,
        pub(super) layout_cache: RefCell<LyricsLayoutCache>,
        pub(super) clock_tracker: RefCell<ClockTracker>,
        pub(super) latency_tracker: RefCell<FrameLatencyTracker>,
        pub(super) tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) last_frame_time_us: Cell<Option<i64>>,
        pub(super) user_scroll_until_us: Cell<i64>,
        pub(super) last_focus_line: Cell<Option<usize>>,
        pub(super) last_effective_ms: Cell<i64>,
    }

    impl Default for LyricsView {
        fn default() -> Self {
            Self {
                clock_reader: RefCell::new(None),
                lyrics: RefCell::new(None),
                palette: RefCell::new(DynamicPalette::default_dark()),
                fluid_bg: RefCell::new(FluidBackground::default()),
                offset_ms: Cell::new(0),
                is_playing: Cell::new(false),
                render_background: Cell::new(true),
                immersive_style: Cell::new(false),
                seek_callbacks: RefCell::new(Vec::new()),
                spring: RefCell::new(SpringScrollState::default()),
                layout_cache: RefCell::new(LyricsLayoutCache::default()),
                clock_tracker: RefCell::new(ClockTracker::default()),
                latency_tracker: RefCell::new(FrameLatencyTracker::default()),
                tick_id: RefCell::new(None),
                last_frame_time_us: Cell::new(None),
                user_scroll_until_us: Cell::new(0),
                last_focus_line: Cell::new(None),
                last_effective_ms: Cell::new(0),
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
            if self.render_background.get() {
                let mut fluid = self.fluid_bg.borrow_mut();
                let tex = fluid.ensure_texture();
                let bounds = graphene::Rect::new(0.0, 0.0, width, height);
                snapshot.append_scaled_texture(tex, gsk::ScalingFilter::Linear, &bounds);
            }

            let lyrics_opt = self.lyrics.borrow().clone();
            let mut cache = self.layout_cache.borrow_mut();

            let Some(lyrics) = lyrics_opt.as_deref().filter(|l| !l.lines.is_empty()) else {
                let placeholder = cache.ensure_placeholder(&widget.pango_context(), width_i);
                let (_, logical) = placeholder.pixel_extents();
                let x = ((width - logical.width() as f32) * 0.5).max(16.0);
                let y = ((height - logical.height() as f32) * 0.5).max(16.0);
                snapshot.save();
                snapshot.translate(&graphene::Point::new(x, y));
                snapshot.append_layout(placeholder, &to_gdk_rgba(palette.lyric_inactive));
                snapshot.restore();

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
            );
            if remeasured {
                // 窗口缩放后立即对齐目标滚动位置，避免闪烁
                let metas = cache.metadata_slice();
                if let Some(focus_idx) = self.last_focus_line.get() {
                    let target = compute_target_scroll_y(
                        &metas,
                        focus_idx,
                        height as f64,
                        cache.total_height,
                    );
                    self.spring.borrow_mut().jump_to(target);
                }
            }

            let scroll_y = self.spring.borrow().scroll_y;
            let effective_ms = self.last_effective_ms.get();
            let active = compute_active_lines(&lyrics.lines, effective_ms);
            let focus_idx = active.focus_index.unwrap_or(0);
            let h_pad = cache.horizontal_padding;
            let blur_allowed = !self.latency_tracker.borrow().is_blur_downgraded();

            let active_rgba = to_gdk_rgba(palette.lyric_active);
            let inactive_rgba = to_gdk_rgba(palette.lyric_inactive);
            let bg_inactive_rgba = to_gdk_rgba(palette.lyric_bg_vocal);
            let bg_active_rgba = to_gdk_rgba(palette.lyric_active);
            let sub_rgba = with_alpha(palette.lyric_inactive, 0.88);

            let view_top = -64.0f64;
            let view_bottom = (height as f64) + 64.0;

            for line in &cache.lines {
                let draw_y = line.meta.y_top - scroll_y;
                if draw_y + line.meta.height < view_top || draw_y > view_bottom {
                    continue;
                }

                let is_active = if lyrics.timing_mode == LyricsTimingMode::Unsynced {
                    true
                } else {
                    active.active_indices.contains(&line.meta.line_index)
                };
                let distance_from_focus = line.meta.line_index.abs_diff(focus_idx);
                let blur_params = if blur_allowed
                    && lyrics.timing_mode != LyricsTimingMode::Unsynced
                    && !is_active
                {
                    depth_blur_params(distance_from_focus)
                } else {
                    None
                };

                snapshot.save();
                snapshot.translate(&graphene::Point::new(h_pad, draw_y as f32));

                if let Some((blur_radius, clip_pad)) = blur_params {
                    let blur_bounds = graphene::Rect::new(
                        -clip_pad,
                        -clip_pad,
                        cache.content_width + clip_pad * 2.0,
                        (line.meta.height as f32) + clip_pad * 2.0,
                    );
                    snapshot.push_clip(&blur_bounds);
                    snapshot.push_blur(blur_radius);
                }

                draw_cached_line(
                    snapshot,
                    line,
                    lyrics.timing_mode,
                    effective_ms,
                    is_active,
                    &active_rgba,
                    &inactive_rgba,
                    &bg_active_rgba,
                    &bg_inactive_rgba,
                    &sub_rgba,
                );

                if blur_params.is_some() {
                    snapshot.pop();
                    snapshot.pop();
                }

                snapshot.restore();
            }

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
fn draw_cached_line(
    snapshot: &gtk::Snapshot,
    line: &CachedMeasuredLine,
    timing_mode: LyricsTimingMode,
    effective_ms: i64,
    is_active: bool,
    active_rgba: &gdk::RGBA,
    inactive_rgba: &gdk::RGBA,
    bg_active_rgba: &gdk::RGBA,
    bg_inactive_rgba: &gdk::RGBA,
    sub_rgba: &gdk::RGBA,
) {
    // 1. 主唱文本（Word 模式活跃行使用 push_mask(Alpha) + 线性渐变扫光）
    if is_active && timing_mode == LyricsTimingMode::Word && !line.main_syllables.is_empty() {
        draw_masked_sweep_layout(
            snapshot,
            &line.main_layout,
            &line.main_visual_lines,
            &line.main_syllables,
            effective_ms,
            timing_mode,
            line.meta.begin_ms,
            line.meta.end_ms,
            active_rgba,
            inactive_rgba,
        );
    } else {
        let color = if is_active {
            active_rgba
        } else {
            inactive_rgba
        };
        snapshot.append_layout(&line.main_layout, color);
    }

    // 2. 背景人声 (x-bg)
    if let Some(bg_layout) = line.bg_layout.as_ref() {
        snapshot.save();
        snapshot.translate(&graphene::Point::new(0.0, line.bg_y_offset));
        if is_active && timing_mode == LyricsTimingMode::Word && !line.bg_syllables.is_empty() {
            draw_masked_sweep_layout(
                snapshot,
                bg_layout,
                &line.bg_visual_lines,
                &line.bg_syllables,
                effective_ms,
                timing_mode,
                line.meta.begin_ms,
                line.meta.end_ms,
                bg_active_rgba,
                bg_inactive_rgba,
            );
        } else {
            snapshot.append_layout(bg_layout, bg_inactive_rgba);
        }
        snapshot.restore();
    }

    // 3. 音译与翻译副行
    for (sub_layout, y_off) in &line.sub_layouts {
        snapshot.save();
        snapshot.translate(&graphene::Point::new(0.0, *y_off));
        snapshot.append_layout(sub_layout, sub_rgba);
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
        ) {
            VisualLineFill::SolidActive => snapshot.append_color(active_rgba, &rect),
            VisualLineFill::SolidInactive => snapshot.append_color(inactive_rgba, &rect),
            VisualLineFill::SweepAt(sweep_x) => {
                let left = vline.x_left;
                let right = vline.x_left + vline.width;
                let span = (right - left).max(1.0);
                let half_feather = SWEEP_FEATHER_PX * 0.5;
                let s0 = ((sweep_x - half_feather - left) / span).clamp(0.0, 1.0);
                let s1 = ((sweep_x + half_feather - left) / span).clamp(s0, 1.0);
                let stops = [
                    gsk::ColorStop::new(0.0, *active_rgba),
                    gsk::ColorStop::new(s0, *active_rgba),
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
    /// 240Hz 原生歌词视图控件（`PLAN.md` §3.6 冻结挂载契约）。
    ///
    /// # 挂载与渲染契约（严禁违反）
    /// - **自管滚动，禁止外套 `GtkScrolledWindow`**：`LyricsView` 内部直接管理行坐标、物理弹簧阻尼滚动与点击 Seek 热区。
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
        imp.clock_tracker.borrow_mut().reset();
        imp.spring.borrow_mut().jump_to(0.0);
        imp.last_focus_line.set(None);
        imp.last_effective_ms.set(0);
        imp.user_scroll_until_us.set(0);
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
        self.queue_draw();
    }

    /// 通知歌词视图当前播放态（仅在播放中或弹簧滚动未收敛时挂载 `GdkFrameClock` Tick）。
    pub fn set_playing(&self, playing: bool) {
        self.imp().is_playing.set(playing);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 控制是否在 `LyricsView::snapshot` 内部绘制 64×64 流体渐变背景（当由外层 `FluidBackgroundView` 承担全页背景时可关闭以消除重复绘制）。
    pub fn set_render_background(&self, enabled: bool) {
        self.imp().render_background.set(enabled);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 切换 SPlayer-Next 沉浸大字号排版模式。
    pub fn set_immersive_style(&self, enabled: bool) {
        if self.imp().immersive_style.replace(enabled) != enabled {
            self.imp().layout_cache.borrow_mut().invalidate();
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

    fn handle_wheel_scroll(&self, dy: f64) {
        let imp = self.imp();
        if !self.has_lyrics() {
            return;
        }
        let max_scroll = {
            let cache = imp.layout_cache.borrow();
            (cache.total_height - (self.height() as f64)).max(0.0)
        };
        {
            let mut spring = imp.spring.borrow_mut();
            let next_target = (spring.target_y + dy * WHEEL_SCROLL_STEP_PX).clamp(0.0, max_scroll);
            spring.set_target(next_target);
        }
        imp.user_scroll_until_us
            .set(glib::monotonic_time() + USER_SCROLL_COOLDOWN_US);
        self.sync_tick_state();
        self.queue_draw();
    }

    fn handle_click_at(&self, viewport_y: f64) {
        let imp = self.imp();
        let scroll_y = imp.spring.borrow().scroll_y;
        let hit = {
            let cache = imp.layout_cache.borrow();
            let metas = cache.metadata_slice();
            hit_test_line(&metas, viewport_y, scroll_y)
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
        let palette_animating =
            imp.render_background.get() && !imp.fluid_bg.borrow().is_palette_settled();
        let needs_tick =
            imp.is_playing.get() || spring_active || user_scroll_active || palette_animating;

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
                );
                let active = compute_active_lines(&lyrics.lines, effective_ms);
                if !user_scroll_active && let Some(focus_idx) = active.focus_index {
                    let focus_changed =
                        imp.last_focus_line.replace(Some(focus_idx)) != Some(focus_idx);
                    if focus_changed || gen_changed {
                        let metas = cache.metadata_slice();
                        let target_y = compute_target_scroll_y(
                            &metas,
                            focus_idx,
                            height_i as f64,
                            cache.total_height,
                        );
                        if gen_changed && imp.last_focus_line.get().is_some() {
                            // Seek/切歌时如距离很大仍平滑滚动，首帧可直接使用弹簧趋近
                            imp.spring.borrow_mut().set_target(target_y);
                        } else {
                            imp.spring.borrow_mut().set_target(target_y);
                        }
                    }
                }
            }
        }

        let mut spring = imp.spring.borrow_mut();
        let was_settled = spring.is_settled();
        if !was_settled {
            spring.step(dt_secs);
        }
        let is_settled = spring.is_settled();
        drop(spring);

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

        let has_animated_lyrics = lyrics_opt
            .as_deref()
            .is_some_and(|l| !l.lines.is_empty() && l.timing_mode != LyricsTimingMode::Unsynced);

        let needs_redraw = !was_settled
            || !is_settled
            || gen_changed
            || fluid_updated
            || (imp.is_playing.get() && has_animated_lyrics && effective_ms != prev_effective_ms);

        if needs_redraw {
            self.queue_draw();
        }

        let still_needed =
            imp.is_playing.get() || !is_settled || user_scroll_active || !palette_settled;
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
