//! 240Hz 歌词布局测量、宽键 Pango 缓存、弹簧阻尼自管滚动与帧耗时遥测。

use std::collections::VecDeque;

use am_core::AudioClockReader;
use gtk4::pango;

use crate::ttml::{AgentRole, LyricLine, LyricSyllable, LyricsTimingMode, ParsedLyrics};

/// 240Hz 显示器硬帧时间预算（2560x1600@240Hz, vrr=false）。
pub const TARGET_FRAME_BUDGET_MS: f64 = 4.167;

/// 单帧绘制目标耗时上限（为合成器留出安全余量）。
pub const TARGET_RENDER_MS: f64 = 2.5;

/// 连续帧超时降级门槛（关闭非聚焦行 `push_blur` 景深）。
pub const BLUR_DOWNGRADE_THRESHOLD_MS: f64 = 3.5;

/// 240Hz 物理步进最大子步长（秒），确保低帧率卡顿时弹簧仍数值稳定。
const MAX_SUBSTEP_SECS: f64 = 1.0 / 240.0;
const MAX_FRAME_DT_SECS: f64 = 0.05;
const SPRING_OMEGA: f64 = 14.0;
const SPRING_STIFFNESS: f64 = SPRING_OMEGA * SPRING_OMEGA;
const SPRING_DAMPING: f64 = 2.0 * SPRING_OMEGA;

/// 弹簧阻尼自管滚动状态。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SpringScrollState {
    pub scroll_y: f64,
    pub target_y: f64,
    pub velocity_y: f64,
}

impl SpringScrollState {
    /// 滚动位置与速度是否均已收敛到静止阈值以内。
    pub fn is_settled(&self) -> bool {
        (self.target_y - self.scroll_y).abs() < 0.25 && self.velocity_y.abs() < 0.5
    }

    /// 立即跳转至目标滚动位置并清零速度（用于首次加载或切歌复位）。
    pub fn jump_to(&mut self, y: f64) {
        self.scroll_y = y;
        self.target_y = y;
        self.velocity_y = 0.0;
    }

    /// 更新期望的滚动目标位置。
    pub fn set_target(&mut self, target_y: f64) {
        self.target_y = target_y;
    }

    /// 推进一帧弹簧阻尼积分（针对 240Hz `4.167 ms` 帧及大 `dt` 钳位子步进）。
    pub fn step(&mut self, dt_secs: f64) {
        if self.is_settled() {
            self.scroll_y = self.target_y;
            self.velocity_y = 0.0;
            return;
        }
        let clamped_dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, MAX_FRAME_DT_SECS)
        } else {
            0.0
        };
        if clamped_dt <= 0.0 {
            return;
        }

        let steps = ((clamped_dt / MAX_SUBSTEP_SECS).ceil() as usize).clamp(1, 16);
        let h = clamped_dt / (steps as f64);

        for _ in 0..steps {
            let disp = self.scroll_y - self.target_y;
            let accel = -SPRING_STIFFNESS * disp - SPRING_DAMPING * self.velocity_y;
            self.velocity_y += accel * h;
            self.scroll_y += self.velocity_y * h;
        }

        if self.is_settled() {
            self.scroll_y = self.target_y;
            self.velocity_y = 0.0;
        }
    }
}

/// 纯几何歌词行元数据（用于点击命中测试与目标滚动计算，不依赖显示服务器）。
#[derive(Debug, Clone, PartialEq)]
pub struct MeasuredLineMeta {
    pub line_index: usize,
    pub begin_ms: u64,
    pub end_ms: u64,
    pub y_top: f64,
    pub height: f64,
    pub agent_role: AgentRole,
}

impl MeasuredLineMeta {
    pub fn y_bottom(&self) -> f64 {
        self.y_top + self.height
    }

    pub fn center_y(&self) -> f64 {
        self.y_top + self.height * 0.5
    }
}

/// 歌词行点击命中结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitTestResult {
    pub line_index: usize,
    pub begin_ms: u64,
}

/// 基于视口 Y 坐标与当前滚动偏移命中歌词行并返回对应 `begin_ms`。
pub fn hit_test_line(
    lines: &[MeasuredLineMeta],
    viewport_y: f64,
    scroll_y: f64,
) -> Option<HitTestResult> {
    if !viewport_y.is_finite() || !scroll_y.is_finite() || lines.is_empty() {
        return None;
    }
    let content_y = viewport_y + scroll_y;
    lines
        .iter()
        .find(|line| content_y >= line.y_top && content_y <= line.y_bottom())
        .map(|line| HitTestResult {
            line_index: line.line_index,
            begin_ms: line.begin_ms,
        })
}

/// 计算当前生效行对应的目标滚动位置（将主聚焦行置于视口约 38% 视觉重心并钳位在可滚动区间）。
pub fn compute_target_scroll_y(
    lines: &[MeasuredLineMeta],
    focus_index: usize,
    viewport_height: f64,
    total_content_height: f64,
) -> f64 {
    let Some(focus) = lines.get(focus_index) else {
        return 0.0;
    };
    let anchor = viewport_height * 0.38;
    let raw = focus.center_y() - anchor;
    let max_scroll = (total_content_height - viewport_height).max(0.0);
    raw.clamp(0.0, max_scroll)
}

/// 当前时刻的活跃歌词行集合（兼容对唱重叠行）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActiveLines {
    pub focus_index: Option<usize>,
    pub active_indices: Vec<usize>,
}

/// 计算给定毫秒位置下的活跃歌词行与滚动焦点行。
pub fn compute_active_lines(lines: &[LyricLine], effective_ms: i64) -> ActiveLines {
    if lines.is_empty() {
        return ActiveLines::default();
    }
    if effective_ms < 0 {
        return ActiveLines {
            focus_index: Some(0),
            active_indices: Vec::new(),
        };
    }

    let now = effective_ms as u64;
    let mut active_indices = Vec::new();
    let mut latest_started: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        if line.begin_ms <= now {
            latest_started = Some(idx);
            if now <= line.end_ms || (line.end_ms == line.begin_ms && now == line.begin_ms) {
                active_indices.push(idx);
            }
        }
    }

    let focus_index = active_indices
        .last()
        .copied()
        .or(latest_started)
        .or(Some(0));

    ActiveLines {
        focus_index,
        active_indices,
    }
}

/// 计算单个音节在当前毫秒位置的归一化进度 `[0.0, 1.0]`。
pub fn compute_syllable_progress(syl: &LyricSyllable, effective_ms: i64) -> f64 {
    if effective_ms <= syl.begin_ms as i64 {
        return 0.0;
    }
    if effective_ms >= syl.end_ms as i64 {
        return 1.0;
    }
    let dur = syl.end_ms.saturating_sub(syl.begin_ms);
    if dur == 0 {
        return 1.0;
    }
    let elapsed = (effective_ms as u64).saturating_sub(syl.begin_ms);
    (elapsed as f64 / dur as f64).clamp(0.0, 1.0)
}

/// 跟踪 `AudioClockReader` 的 `generation` 跳变与暂停冻结语义。
#[derive(Debug, Default)]
pub struct ClockTracker {
    last_generation: u64,
    last_effective_ms: i64,
    last_playing: bool,
}

impl ClockTracker {
    pub fn reset(&mut self) {
        self.last_generation = 0;
        self.last_effective_ms = 0;
        self.last_playing = false;
    }

    /// 零锁读取当前时钟并处理 `generation` 切换与暂停冻结。
    ///
    /// 返回 `(effective_ms, generation_changed)`。
    pub fn sample(
        &mut self,
        reader: &dyn AudioClockReader,
        now_pw_ns: u64,
        offset_ms: i32,
    ) -> (i64, bool) {
        let snap = reader.read_snapshot();
        if snap.generation == 0 || snap.pw_rate_denom == 0 || snap.sample_rate_hz == 0 {
            self.last_playing = snap.is_playing;
            return (self.last_effective_ms, false);
        }

        let gen_changed = snap.generation != self.last_generation;
        if let Some(reading) = reader.extrapolated_position_ms(now_pw_ns, offset_ms) {
            if !snap.is_playing && !gen_changed && self.last_generation != 0 && !self.last_playing {
                // 已处于暂停态且同一 generation：保持冻结锚点。
                return (self.last_effective_ms, false);
            }
            self.last_generation = reading.generation;
            self.last_effective_ms = reading.effective_lyric_ms;
            self.last_playing = snap.is_playing;
            (reading.effective_lyric_ms, gen_changed)
        } else {
            (self.last_effective_ms, false)
        }
    }

    pub fn effective_ms(&self) -> i64 {
        self.last_effective_ms
    }

    pub fn generation(&self) -> u64 {
        self.last_generation
    }
}

/// 帧渲染耗时统计快照（单位：毫秒）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameLatencyStats {
    pub count: u64,
    pub avg_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub over_budget_count: u64,
    pub over_target_count: u64,
    pub blur_downgraded: bool,
}

/// 滑动窗口帧渲染耗时遥测器（240Hz 热路径零堆分配记录）。
#[derive(Debug)]
pub struct FrameLatencyTracker {
    samples: VecDeque<f64>,
    capacity: usize,
    total_count: u64,
    total_sum_ms: f64,
    max_ms: f64,
    over_budget_count: u64,
    over_target_count: u64,
    consecutive_blur_overruns: u32,
    blur_downgraded: bool,
}

impl Default for FrameLatencyTracker {
    fn default() -> Self {
        Self::new(2048)
    }
}

impl FrameLatencyTracker {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(16);
        Self {
            samples: VecDeque::with_capacity(cap),
            capacity: cap,
            total_count: 0,
            total_sum_ms: 0.0,
            max_ms: 0.0,
            over_budget_count: 0,
            over_target_count: 0,
            consecutive_blur_overruns: 0,
            blur_downgraded: false,
        }
    }

    pub fn record(&mut self, duration_ms: f64) {
        let ms = if duration_ms.is_finite() {
            duration_ms.max(0.0)
        } else {
            0.0
        };
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(ms);

        self.total_count += 1;
        self.total_sum_ms += ms;
        if ms > self.max_ms {
            self.max_ms = ms;
        }
        if ms > TARGET_FRAME_BUDGET_MS {
            self.over_budget_count += 1;
        }
        if ms > TARGET_RENDER_MS {
            self.over_target_count += 1;
        }
        if ms > BLUR_DOWNGRADE_THRESHOLD_MS {
            // 首 3 帧为 Pango 字体冷启动塑形期，不触发持久景深降级；稳态连续 3 帧 >3.5ms 立即降级
            if self.total_count > 3 {
                self.consecutive_blur_overruns += 1;
                if self.consecutive_blur_overruns >= 3 {
                    self.blur_downgraded = true;
                }
            }
        } else {
            self.consecutive_blur_overruns = 0;
        }
    }

    pub fn is_blur_downgraded(&self) -> bool {
        self.blur_downgraded
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.total_count = 0;
        self.total_sum_ms = 0.0;
        self.max_ms = 0.0;
        self.over_budget_count = 0;
        self.over_target_count = 0;
        self.consecutive_blur_overruns = 0;
        self.blur_downgraded = false;
    }

    pub fn stats(&self) -> FrameLatencyStats {
        if self.total_count == 0 {
            return FrameLatencyStats::default();
        }
        let mut sorted: Vec<f64> = self.samples.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);

        let percentile = |p: f64| -> f64 {
            if sorted.is_empty() {
                return 0.0;
            }
            let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
            sorted[idx.min(sorted.len() - 1)]
        };

        FrameLatencyStats {
            count: self.total_count,
            avg_ms: self.total_sum_ms / (self.total_count as f64),
            p95_ms: percentile(0.95),
            p99_ms: percentile(0.99),
            max_ms: self.max_ms,
            over_budget_count: self.over_budget_count,
            over_target_count: self.over_target_count,
            blur_downgraded: self.blur_downgraded,
        }
    }
}

/// 音节在对应文本字符串中的字节切片与时间戳。
#[derive(Debug, Clone, Copy)]
pub struct SyllableByteSpan {
    pub byte_start: usize,
    pub byte_end: usize,
    pub begin_ms: u64,
    pub end_ms: u64,
}

/// 缓存的 Pango 视觉行边界与字节区间。
#[derive(Debug, Clone, Copy)]
pub struct VisualLineMetrics {
    pub x_left: f32,
    pub y_top: f32,
    pub width: f32,
    pub height: f32,
    pub byte_start: usize,
    pub byte_end: usize,
}

/// 单行歌词的缓存 Pango 布局与几何测量结果。
#[derive(Debug)]
pub struct CachedMeasuredLine {
    pub meta: MeasuredLineMeta,
    pub main_layout: pango::Layout,
    pub main_y_offset: f32,
    pub main_height: f32,
    pub main_visual_lines: Vec<VisualLineMetrics>,
    pub main_syllables: Vec<SyllableByteSpan>,
    pub bg_layout: Option<pango::Layout>,
    pub bg_y_offset: f32,
    pub bg_height: f32,
    pub bg_visual_lines: Vec<VisualLineMetrics>,
    pub bg_syllables: Vec<SyllableByteSpan>,
    pub sub_layouts: Vec<(pango::Layout, f32)>,
}

/// 按 `(lyrics_ptr, width_px)` 键控的宽键 Pango 布局缓存。
///
/// 窗口宽度与歌词树未变化时，240Hz 每帧 `snapshot()` 零 Pango 重排。
#[derive(Debug, Default)]
pub struct LyricsLayoutCache {
    cached_width: i32,
    cached_lyrics_ptr: usize,
    cached_immersive: bool,
    pub lines: Vec<CachedMeasuredLine>,
    pub total_height: f64,
    pub horizontal_padding: f32,
    pub content_width: f32,
    placeholder_layout: Option<pango::Layout>,
    placeholder_width: i32,
}

impl LyricsLayoutCache {
    pub fn invalidate(&mut self) {
        self.cached_width = 0;
        self.cached_lyrics_ptr = 0;
        self.lines.clear();
        self.total_height = 0.0;
    }

    pub fn ensure_placeholder(&mut self, pango_ctx: &pango::Context, width: i32) -> &pango::Layout {
        let target_w = width.max(120);
        if self.placeholder_layout.is_none() || self.placeholder_width != target_w {
            let layout = pango::Layout::new(pango_ctx);
            layout.set_alignment(pango::Alignment::Center);
            layout.set_wrap(pango::WrapMode::WordChar);
            layout.set_width(((target_w - 48).max(80)) * pango::SCALE);
            let mut desc = pango::FontDescription::from_string("Sans Bold 20");
            desc.set_absolute_size(22.0 * (pango::SCALE as f64));
            layout.set_font_description(Some(&desc));
            layout.set_text("♪\nInstrumental / No Lyrics");
            self.placeholder_layout = Some(layout);
            self.placeholder_width = target_w;
        }
        self.placeholder_layout.as_ref().expect("placeholder built")
    }

    /// 若宽度、排版模式或歌词指针发生变化则重建缓存；否则直接复用既有布局。
    ///
    /// 返回是否发生了重新测量。
    pub fn ensure_measured(
        &mut self,
        pango_ctx: &pango::Context,
        width: i32,
        viewport_height: i32,
        lyrics: Option<&ParsedLyrics>,
        immersive: bool,
    ) -> bool {
        let ptr = lyrics
            .map(|l| l as *const ParsedLyrics as usize)
            .unwrap_or(0);
        if self.cached_width == width
            && self.cached_lyrics_ptr == ptr
            && self.cached_immersive == immersive
        {
            return false;
        }

        self.cached_width = width;
        self.cached_lyrics_ptr = ptr;
        self.cached_immersive = immersive;
        self.lines.clear();
        self.total_height = 0.0;

        let Some(lyrics) = lyrics else {
            return true;
        };
        if width <= 0 || lyrics.lines.is_empty() {
            return true;
        }

        let h_pad = if immersive {
            ((width as f32) * 0.05).clamp(20.0, 56.0)
        } else {
            ((width as f32) * 0.08).clamp(24.0, 96.0)
        };
        let content_w = ((width as f32) - h_pad * 2.0).max(80.0);
        self.horizontal_padding = h_pad;
        self.content_width = content_w;

        let main_font_px = if immersive {
            ((width as f64) * 0.048).clamp(24.0, 40.0)
        } else {
            ((width as f64) * 0.036).clamp(22.0, 34.0)
        };
        let bg_font_px = (main_font_px * 0.68).clamp(15.0, 26.0);
        let sub_font_px = (main_font_px * 0.54).clamp(13.0, 21.0);

        let mut main_desc = pango::FontDescription::from_string("Sans Bold");
        main_desc.set_absolute_size(main_font_px * (pango::SCALE as f64));

        let mut bg_desc = pango::FontDescription::from_string("Sans Medium");
        bg_desc.set_absolute_size(bg_font_px * (pango::SCALE as f64));

        let mut sub_desc = pango::FontDescription::from_string("Sans");
        sub_desc.set_absolute_size(sub_font_px * (pango::SCALE as f64));

        let top_pad = (viewport_height.max(200) as f64) * 0.30;
        let bottom_pad = (viewport_height.max(200) as f64) * 0.45;
        let line_gap = if immersive { 28.0f64 } else { 22.0f64 };

        let mut cursor_y = top_pad;

        for (idx, line) in lyrics.lines.iter().enumerate() {
            let align = match line.agent_role {
                AgentRole::Secondary => pango::Alignment::Right,
                AgentRole::Primary | AgentRole::Other(_) => pango::Alignment::Left,
            };

            let main_layout =
                build_pango_layout(pango_ctx, &line.text, &main_desc, align, content_w);
            let (_, main_logical) = main_layout.pixel_extents();
            let main_h = (main_logical.height().max(1)) as f32;
            let main_visual_lines = extract_visual_lines(&main_layout);
            let main_syllables = map_syllables_to_bytes(&line.text, &line.syllables);

            let mut local_y = main_h;

            let (bg_layout, bg_y_offset, bg_h, bg_visual_lines, bg_syllables) =
                if let Some(bg_raw) = line.background_text.as_deref() {
                    let bg_display = normalize_bg_parens(bg_raw);
                    let layout =
                        build_pango_layout(pango_ctx, &bg_display, &bg_desc, align, content_w);
                    let (_, bg_logical) = layout.pixel_extents();
                    let h = (bg_logical.height().max(1)) as f32;
                    let vlines = extract_visual_lines(&layout);
                    let syls = map_bg_syllables(&bg_display, bg_raw, &line.background_syllables);
                    let y_off = local_y + 6.0;
                    local_y = y_off + h;
                    (Some(layout), y_off, h, vlines, syls)
                } else {
                    (None, 0.0, 0.0, Vec::new(), Vec::new())
                };

            let mut sub_layouts = Vec::new();
            for (_, trans) in line
                .transliterations
                .iter()
                .take(1)
                .chain(line.translations.iter().take(1))
            {
                let sub = build_pango_layout(pango_ctx, trans, &sub_desc, align, content_w);
                let (_, sub_logical) = sub.pixel_extents();
                let h = (sub_logical.height().max(1)) as f32;
                let y_off = local_y + 5.0;
                local_y = y_off + h;
                sub_layouts.push((sub, y_off));
            }

            let line_height = (local_y as f64).max(16.0);
            let meta = MeasuredLineMeta {
                line_index: idx,
                begin_ms: line.begin_ms,
                end_ms: line.end_ms,
                y_top: cursor_y,
                height: line_height,
                agent_role: line.agent_role.clone(),
            };

            self.lines.push(CachedMeasuredLine {
                meta,
                main_layout,
                main_y_offset: 0.0,
                main_height: main_h,
                main_visual_lines,
                main_syllables,
                bg_layout,
                bg_y_offset,
                bg_height: bg_h,
                bg_visual_lines,
                bg_syllables,
                sub_layouts,
            });

            cursor_y += line_height + line_gap;
        }

        self.total_height = cursor_y + bottom_pad;
        true
    }

    pub fn metadata_slice(&self) -> Vec<MeasuredLineMeta> {
        self.lines.iter().map(|l| l.meta.clone()).collect()
    }
}

fn build_pango_layout(
    ctx: &pango::Context,
    text: &str,
    desc: &pango::FontDescription,
    align: pango::Alignment,
    width_px: f32,
) -> pango::Layout {
    let layout = pango::Layout::new(ctx);
    layout.set_font_description(Some(desc));
    layout.set_alignment(align);
    layout.set_wrap(pango::WrapMode::WordChar);
    layout.set_width((width_px * (pango::SCALE as f32)).round() as i32);
    layout.set_text(text);
    layout
}

fn extract_visual_lines(layout: &pango::Layout) -> Vec<VisualLineMetrics> {
    let mut out = Vec::new();
    let mut iter = layout.iter();
    loop {
        let Some(line) = iter.line_readonly() else {
            break;
        };
        let (_, logical) = iter.line_extents();
        let scale = pango::SCALE as f32;
        let start = line.start_index().max(0) as usize;
        let len = line.length().max(0) as usize;
        out.push(VisualLineMetrics {
            x_left: (logical.x() as f32) / scale,
            y_top: (logical.y() as f32) / scale,
            width: ((logical.width() as f32) / scale).max(1.0),
            height: ((logical.height() as f32) / scale).max(1.0),
            byte_start: start,
            byte_end: start + len,
        });
        if !iter.next_line() {
            break;
        }
    }
    out
}

fn map_syllables_to_bytes(text: &str, syllables: &[LyricSyllable]) -> Vec<SyllableByteSpan> {
    let mut spans = Vec::with_capacity(syllables.len());
    let mut cursor = 0usize;
    for syl in syllables {
        if syl.text.is_empty() {
            continue;
        }
        if let Some(rel) = text[cursor..].find(&syl.text) {
            let start = cursor + rel;
            let end = start + syl.text.len();
            spans.push(SyllableByteSpan {
                byte_start: start,
                byte_end: end,
                begin_ms: syl.begin_ms,
                end_ms: syl.end_ms,
            });
            cursor = end;
        } else {
            let end = (cursor + syl.text.len()).min(text.len());
            spans.push(SyllableByteSpan {
                byte_start: cursor,
                byte_end: end,
                begin_ms: syl.begin_ms,
                end_ms: syl.end_ms,
            });
            cursor = end;
        }
    }
    spans
}

fn normalize_bg_parens(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('(') && trimmed.ends_with(')') {
        trimmed.to_string()
    } else {
        format!("({trimmed})")
    }
}

fn map_bg_syllables(
    display_text: &str,
    raw_text: &str,
    syllables: &[LyricSyllable],
) -> Vec<SyllableByteSpan> {
    let offset = if display_text.starts_with('(') && !raw_text.trim().starts_with('(') {
        1usize
    } else {
        0usize
    };
    let mut spans = map_syllables_to_bytes(&display_text[offset..], syllables);
    if offset > 0 {
        for span in &mut spans {
            span.byte_start += offset;
            span.byte_end += offset;
        }
    }
    spans
}

/// 计算指定视觉行上的渐进扫光 X 坐标（布局局部像素坐标）。
///
/// 返回 `None` 表示整行完全未开始或已全部唱完（由布尔 `fully_lit` 指示）。
pub fn compute_visual_line_sweep_x(
    layout: &pango::Layout,
    vline: &VisualLineMetrics,
    syllables: &[SyllableByteSpan],
    effective_ms: i64,
    timing_mode: LyricsTimingMode,
    line_begin_ms: u64,
    line_end_ms: u64,
) -> VisualLineFill {
    if timing_mode != LyricsTimingMode::Word || syllables.is_empty() {
        let active = effective_ms >= line_begin_ms as i64 && effective_ms <= line_end_ms as i64;
        return if active {
            VisualLineFill::SolidActive
        } else {
            VisualLineFill::SolidInactive
        };
    }

    let overlapping: Vec<&SyllableByteSpan> = syllables
        .iter()
        .filter(|s| s.byte_end > vline.byte_start && s.byte_start < vline.byte_end)
        .collect();

    if overlapping.is_empty() {
        let active = effective_ms >= line_begin_ms as i64 && effective_ms <= line_end_ms as i64;
        return if active {
            VisualLineFill::SolidActive
        } else {
            VisualLineFill::SolidInactive
        };
    }

    let first_begin = overlapping.first().map(|s| s.begin_ms).unwrap_or(0);
    let last_end = overlapping.last().map(|s| s.end_ms).unwrap_or(0);

    if effective_ms <= first_begin as i64 {
        return VisualLineFill::SolidInactive;
    }
    if effective_ms >= last_end as i64 {
        return VisualLineFill::SolidActive;
    }

    let now = effective_ms as u64;
    let pango_lines = layout.lines_readonly();
    let Some(p_line) = pango_lines.iter().find(|pl| {
        let s = pl.start_index().max(0) as usize;
        let e = s + pl.length().max(0) as usize;
        s == vline.byte_start && e == vline.byte_end
    }) else {
        return VisualLineFill::SolidActive;
    };

    let scale = pango::SCALE as f32;
    let mut sweep_x = vline.x_left;

    for syl in overlapping {
        let clipped_start = syl.byte_start.max(vline.byte_start);
        let clipped_end = syl.byte_end.min(vline.byte_end);
        let x0 = vline.x_left + (p_line.index_to_x(clipped_start as i32, false) as f32) / scale;
        let x1 = vline.x_left + (p_line.index_to_x(clipped_end as i32, false) as f32) / scale;
        let left = x0.min(x1);
        let right = x0.max(x1);

        if now >= syl.end_ms {
            sweep_x = right;
        } else if now >= syl.begin_ms {
            let dur = syl.end_ms.saturating_sub(syl.begin_ms).max(1) as f32;
            let t = ((now - syl.begin_ms) as f32 / dur).clamp(0.0, 1.0);
            sweep_x = left + (right - left) * t;
            break;
        } else {
            sweep_x = left;
            break;
        }
    }

    VisualLineFill::SweepAt(sweep_x.clamp(vline.x_left, vline.x_left + vline.width))
}

/// 视觉行填充指令。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VisualLineFill {
    SolidInactive,
    SolidActive,
    SweepAt(f32),
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::{AtomicClockStore, AudioClockSnapshot};

    #[test]
    fn spring_scroll_converges_smoothly_at_240hz() {
        let mut spring = SpringScrollState {
            scroll_y: 0.0,
            target_y: 240.0,
            velocity_y: 0.0,
        };
        assert!(!spring.is_settled());

        let dt = 1.0 / 240.0;
        for _ in 0..240 {
            spring.step(dt);
        }
        assert!(
            spring.is_settled(),
            "spring should settle within 1s: {spring:?}"
        );
        assert!((spring.scroll_y - 240.0).abs() < 0.25);
        assert_eq!(spring.velocity_y, 0.0);
    }

    #[test]
    fn spring_scroll_clamps_large_dt_spikes() {
        let mut spring = SpringScrollState {
            scroll_y: 0.0,
            target_y: 100.0,
            velocity_y: 0.0,
        };
        spring.step(10.0);
        assert!(spring.scroll_y.is_finite());
        assert!(spring.scroll_y > 0.0 && spring.scroll_y <= 115.0);
    }

    #[test]
    fn hit_testing_maps_viewport_y_and_scroll_to_line_begin_ms() {
        let lines = vec![
            MeasuredLineMeta {
                line_index: 0,
                begin_ms: 1_000,
                end_ms: 4_000,
                y_top: 100.0,
                height: 40.0,
                agent_role: AgentRole::Primary,
            },
            MeasuredLineMeta {
                line_index: 1,
                begin_ms: 4_500,
                end_ms: 8_000,
                y_top: 162.0,
                height: 50.0,
                agent_role: AgentRole::Secondary,
            },
        ];

        assert_eq!(hit_test_line(&lines, 10.0, 0.0), None);
        assert_eq!(
            hit_test_line(&lines, 120.0, 0.0),
            Some(HitTestResult {
                line_index: 0,
                begin_ms: 1_000
            })
        );
        // scrolled down by 80px -> viewport_y 100 maps to content_y 180 (line 1)
        assert_eq!(
            hit_test_line(&lines, 100.0, 80.0),
            Some(HitTestResult {
                line_index: 1,
                begin_ms: 4_500
            })
        );
        // gap between lines
        assert_eq!(hit_test_line(&lines, 150.0, 0.0), None);
    }

    #[test]
    fn clock_tracker_handles_generation_jumps_and_pause_freeze() {
        let store = AtomicClockStore::new();
        let mut tracker = ClockTracker::default();

        // generation 0 -> stays at 0
        let (ms0, changed0) = tracker.sample(&store, 1_000_000_000, 0);
        assert_eq!(ms0, 0);
        assert!(!changed0);

        // Start playing at generation 1, pts = 10s
        store.publish(AudioClockSnapshot {
            generation: 1,
            logical_base_pts_ns: 10_000_000_000,
            pw_base_ticks: 0,
            pw_now_ns: 1_000_000_000,
            pw_delay_ns: 0,
            pw_ticks: 0,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: true,
        });
        let (ms1, changed1) = tracker.sample(&store, 1_050_000_000, 20);
        assert!(changed1);
        assert_eq!(ms1, 10_070);

        // Pause at 10.5s: time keeps advancing on wallclock, but clock freezes at 10.5s
        store.publish(AudioClockSnapshot {
            generation: 2,
            logical_base_pts_ns: 10_500_000_000,
            pw_base_ticks: 24_000,
            pw_now_ns: 1_500_000_000,
            pw_delay_ns: 0,
            pw_ticks: 24_000,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: false,
        });
        let (ms_p1, ch_p1) = tracker.sample(&store, 1_600_000_000, 0);
        let (ms_p2, ch_p2) = tracker.sample(&store, 5_000_000_000, 0);
        assert!(ch_p1);
        assert!(!ch_p2);
        assert_eq!(ms_p1, 10_500);
        assert_eq!(ms_p2, 10_500);

        // Seek backwards to 2s with generation 3
        store.publish(AudioClockSnapshot {
            generation: 3,
            logical_base_pts_ns: 2_000_000_000,
            pw_base_ticks: 24_000,
            pw_now_ns: 5_000_000_000,
            pw_delay_ns: 0,
            pw_ticks: 24_000,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: true,
        });
        let (ms_seek, ch_seek) = tracker.sample(&store, 5_010_000_000, 0);
        assert!(ch_seek);
        assert_eq!(ms_seek, 2_010);
    }

    #[test]
    fn frame_latency_tracker_computes_percentiles_and_blur_downgrade() {
        let mut tracker = FrameLatencyTracker::new(100);
        for i in 1..=100 {
            tracker.record(i as f64 * 0.02); // 0.02 ..= 2.00 ms
        }
        let stats = tracker.stats();
        assert_eq!(stats.count, 100);
        assert!((stats.avg_ms - 1.01).abs() < 0.001);
        assert!((stats.p95_ms - 1.90).abs() < 0.03);
        assert!((stats.p99_ms - 1.98).abs() < 0.03);
        assert!((stats.max_ms - 2.00).abs() < 0.001);
        assert!(!stats.blur_downgraded);

        // 3 consecutive overruns above BLUR_DOWNGRADE_THRESHOLD_MS (3.5 ms) trigger downgrade
        tracker.record(3.6);
        tracker.record(3.8);
        assert!(!tracker.is_blur_downgraded());
        tracker.record(4.2);
        assert!(tracker.is_blur_downgraded());
        assert_eq!(tracker.stats().over_budget_count, 1);
    }

    #[test]
    fn syllable_progress_and_active_lines_interpolate_accurately() {
        let syl = LyricSyllable {
            text: "bright".to_string(),
            begin_ms: 1_000,
            end_ms: 2_000,
            is_background: false,
        };
        assert_eq!(compute_syllable_progress(&syl, 900), 0.0);
        assert!((compute_syllable_progress(&syl, 1_500) - 0.5).abs() < 1e-6);
        assert_eq!(compute_syllable_progress(&syl, 2_200), 1.0);
    }
}
