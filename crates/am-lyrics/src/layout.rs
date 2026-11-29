//! 240Hz AMLL 原生歌词布局测量、宽键 Pango 缓存、逐行阻尼弹簧交错滚动、平滑高亮淡出与间奏点状态机。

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

/// 单帧物理 `dt` 钳位上限（33ms = `0.033`s），避免切工作区或偶发卡顿导致弹簧过冲掉帧。
pub const MAX_FRAME_DT_SECS: f64 = 0.033;

/// 长时间未渲染恢复阈值（秒）：超过 `0.5s` 且目标行/位置跨度大时首帧直接 snap 对齐当前播放行。
pub const RESUME_SNAP_GAP_SECS: f64 = 0.5;

/// 长时间未渲染恢复时触发直接 snap 的最小行数跳变阈值。
pub const RESUME_SNAP_LINE_DELTA: usize = 2;

/// 长时间未渲染恢复时触发直接 snap 的最小滚动位移跨度（px）。
pub const RESUME_SNAP_SCROLL_DELTA_PX: f64 = 120.0;

/// 将单帧 `dt` 钳位至 `[0.0, MAX_FRAME_DT_SECS]`（`<= 33ms`）。
#[inline]
pub fn clamp_frame_dt(raw_dt_secs: f64) -> f64 {
    if raw_dt_secs.is_finite() {
        raw_dt_secs.clamp(0.0, MAX_FRAME_DT_SECS)
    } else {
        0.0
    }
}

/// 判定长时间未渲染（如 Hyprland 切工作区返回，`raw_dt > 0.5s`）且位置/行数跨度大时是否应首帧直接 snap。
#[inline]
pub fn should_snap_on_resume(
    raw_dt_secs: f64,
    prev_focus_line: Option<usize>,
    new_focus_line: usize,
    current_scroll_y: f64,
    target_scroll_y: f64,
) -> bool {
    if !raw_dt_secs.is_finite() || raw_dt_secs <= RESUME_SNAP_GAP_SECS {
        return false;
    }
    let line_jump = prev_focus_line
        .map(|prev| prev.abs_diff(new_focus_line) >= RESUME_SNAP_LINE_DELTA)
        .unwrap_or(false);
    let scroll_jump = (target_scroll_y - current_scroll_y).abs() >= RESUME_SNAP_SCROLL_DELTA_PX;
    line_jump || scroll_jump
}

/// 精确无分配三次贝塞尔缓动求解器（对齐 AMLL `bezier-easing`：`cubic-bezier(x1, y1, x2, y2)`）。
#[inline]
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    if !x.is_finite() || x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }

    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;

    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;

    let sample_x = |t: f64| ((ax * t + bx) * t + cx) * t;
    let sample_dx = |t: f64| (3.0 * ax * t + 2.0 * bx) * t + cx;
    let sample_y = |t: f64| ((ay * t + by) * t + cy) * t;

    let mut t = x;
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;

    for _ in 0..8 {
        let err = sample_x(t) - x;
        if err.abs() < 1e-6 {
            return sample_y(t);
        }
        if err < 0.0 {
            lo = t;
        } else {
            hi = t;
        }
        let d = sample_dx(t);
        if d.abs() >= 1e-6 {
            let next = t - err / d;
            if next > lo && next < hi {
                t = next;
                continue;
            }
        }
        t = 0.5 * (lo + hi);
    }

    for _ in 0..16 {
        let err = sample_x(t) - x;
        if err.abs() < 1e-6 || (hi - lo) < 1e-7 {
            break;
        }
        if err < 0.0 {
            lo = t;
        } else {
            hi = t;
        }
        t = 0.5 * (lo + hi);
    }

    sample_y(t)
}

/// SPlayer-Next AMLL 垂直滚动弹簧物理参数（关闭强制软弹簧，保留自然弹性回弹）。
pub const SCROLL_SPRING_MASS: f64 = 1.0;
pub const SCROLL_SPRING_DAMPING: f64 = 15.0;
pub const SCROLL_SPRING_STIFFNESS: f64 = 100.0;

/// SPlayer-Next AMLL 聚焦行缩放弹簧物理参数（开启歌词缩放：聚焦当前行，非激活行轻微缩小）。
pub const SCALE_SPRING_MASS: f64 = 1.0;
pub const SCALE_SPRING_DAMPING: f64 = 20.0;
pub const SCALE_SPRING_STIFFNESS: f64 = 100.0;

/// 当前行垂直视觉重心位置比例（0.35 = 视觉偏上三分之一）。
pub const LYRICS_FOCUS_ANCHOR_RATIO: f64 = 0.35;

/// 逐字高亮掩码渐变羽化宽度比例（0.5 × 主字号）。
pub const WORD_FADE_WIDTH_RATIO: f32 = 0.5;

/// 切行提前入场动画最大提前量（ms）。
pub const MAX_EARLY_ENTRY_MS: u64 = 1_000;

/// 默认基准主行字号（px，自适应缩放，字重 700，翻译副行严格 0.5 倍）。
pub const BASE_MAIN_FONT_PX: f64 = 48.0;

/// 鼠标悬停圆角底色与清晰度恢复平滑过渡速率（~180ms 95% ease-out）。
pub const HOVER_TRANSITION_RATE: f32 = 16.6;

/// 聚焦行 / 悬停非活跃行 / 非聚焦行缩放比例。
pub const ACTIVE_LINE_SCALE: f64 = 1.0;
pub const HOVER_LINE_SCALE: f64 = 0.985;
pub const INACTIVE_LINE_SCALE: f64 = 0.94;

/// 歌词行结束或切行后的确定性高亮淡出时长（固定 350ms，不随帧率或偶发状态抖动）。
pub const HIGHLIGHT_FADEOUT_SECS: f32 = 0.35;
const HIGHLIGHT_ATTACK_RATE: f32 = 24.0;

// AMLL `packages/core/src/lyric-player/base/interlude-dots.ts` 原生常量
const INTRO_INTERLUDE_MIN_MS: u64 = 4_000;
const MID_INTERLUDE_MIN_GAP_MS: u64 = 4_500;
const INTERLUDE_SLOT_HEIGHT: f64 = 34.0;
const INTERLUDE_FADE_MS: f64 = 350.0;

const AMLL_DOT3_TRAILING_MS: f64 = 750.0;
const AMLL_EXIT_PHASE1_MS: f64 = 750.0;
const AMLL_EXIT_PHASE2_MS: f64 = 250.0;
const AMLL_EXIT_TOTAL_MS: f64 = AMLL_EXIT_PHASE1_MS + AMLL_EXIT_PHASE2_MS;
const AMLL_EXIT_FADE_MS: f64 = 250.0;
const AMLL_ENTER_HOLD_MS: f64 = 500.0;
const AMLL_ENTER_FADE_MS: f64 = 180.0;
const AMLL_DOT_ENTER_FADE_MS: f64 = 750.0;
const AMLL_DOT_ENTER_STAGGER_MS: f64 = 80.0;
const AMLL_DOT_ENTER_TOTAL_MS: f64 = 2.0 * AMLL_DOT_ENTER_STAGGER_MS + AMLL_DOT_ENTER_FADE_MS;
const AMLL_BREATHE_BASE_PERIOD_MS: f64 = 4_000.0;
const AMLL_FALLBACK_HOLD_THRESHOLD_MS: f64 = 3_000.0;
const AMLL_BREATHE_MAX_SCALE: f64 = 1.25;
const AMLL_BREATHE_MIN_SCALE: f64 = 0.4;
const AMLL_DOT_INACTIVE_OPACITY: f64 = 0.2;
const AMLL_DOT_ACTIVE_OPACITY: f64 = 0.9;

/// 弹簧阻尼自管滚动状态（全局滚动基准，用于用户滚轮浏览与首次定位）。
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
        let clamped_dt = clamp_frame_dt(dt_secs);
        if clamped_dt <= 0.0 {
            return;
        }

        let steps = ((clamped_dt / MAX_SUBSTEP_SECS).ceil() as usize).clamp(1, 16);
        let h = clamped_dt / (steps as f64);
        let k_over_m = SCROLL_SPRING_STIFFNESS / SCROLL_SPRING_MASS;
        let c_over_m = SCROLL_SPRING_DAMPING / SCROLL_SPRING_MASS;

        for _ in 0..steps {
            let disp = self.scroll_y - self.target_y;
            let accel = -k_over_m * disp - c_over_m * self.velocity_y;
            self.velocity_y += accel * h;
            self.scroll_y += self.velocity_y * h;
        }

        if self.is_settled() {
            self.scroll_y = self.target_y;
            self.velocity_y = 0.0;
        }
    }
}

/// 纯几何歌词行元数据（用于点击命中测试、提前入场与目标滚动计算，不依赖显示服务器）。
#[derive(Debug, Clone, PartialEq)]
pub struct MeasuredLineMeta {
    pub line_index: usize,
    pub begin_ms: u64,
    /// 切行提前滚动入场时间点（最多提前 `MAX_EARLY_ENTRY_MS` = 1000ms，不越过上一行结束时刻）。
    pub enter_ms: u64,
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

/// 长间奏呼吸三点插槽几何与时间范围。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InterludeLayout {
    pub begin_ms: u64,
    pub end_ms: u64,
    pub y_top: f64,
    pub height: f64,
    pub insert_before_line: usize,
    pub agent_role_right: bool,
}

/// AMLL `InterludeDotsBase` 间奏呼吸三点单帧渲染快照（整体呼吸缩放 + 三点按间奏进度依次充能 + 结束前弹性缩放淡出）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InterludeDotsSnapshot {
    pub is_active: bool,
    pub dot_opacities: [f32; 3],
    pub scale: f32,
    pub opacity: f32,
}

impl Default for InterludeDotsSnapshot {
    fn default() -> Self {
        Self {
            is_active: false,
            dot_opacities: [0.0, 0.0, 0.0],
            scale: 1.0,
            opacity: 0.0,
        }
    }
}

/// AMLL `breathingProgress(t)` 容器呼吸缩放曲线。
#[inline]
fn amll_breathing_progress(t: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let angle = 4.0 * std::f64::consts::PI * t;
    let s = angle.sin();
    let c = angle.cos();
    t - 0.084 * s + 0.008 * (1.0 - c) + 0.0046 * s * (c - s)
}

#[inline]
fn amll_dot_opacity(fraction: f64) -> f64 {
    AMLL_DOT_INACTIVE_OPACITY
        + (AMLL_DOT_ACTIVE_OPACITY - AMLL_DOT_INACTIVE_OPACITY) * fraction.clamp(0.0, 1.0)
}

#[inline]
fn amll_enter_opacity(internal_ms: f64) -> f64 {
    cubic_bezier(
        0.59,
        0.02,
        0.07,
        1.0,
        (internal_ms / AMLL_ENTER_FADE_MS).clamp(0.0, 1.0),
    )
}

#[inline]
fn amll_dot_enter_alpha(index: usize, internal_ms: f64) -> f64 {
    let t = ((internal_ms - (index as f64) * AMLL_DOT_ENTER_STAGGER_MS) / AMLL_DOT_ENTER_FADE_MS)
        .clamp(0.0, 1.0);
    t * t
}

#[inline]
fn amll_compute_dot_fraction(
    start_delay: f64,
    duration: f64,
    internal_ms: f64,
    target: f64,
) -> f64 {
    if internal_ms <= start_delay || duration <= 0.0 {
        return 0.0;
    }
    let local_t = ((internal_ms - start_delay) / duration).clamp(0.0, 1.0);
    cubic_bezier(0.56, 0.01, 0.45, 1.0, local_t) * target
}

/// 完整移植 AMLL `packages/core/src/lyric-player/base/interlude-dots.ts` 状态机：
/// - 入场：`180ms` 容器淡入 + 三点 `80ms` 错峰 `750ms` 二次曲线淡入（非前奏保留 `500ms` 缓冲）；
/// - 主阶段：按 `~4000ms` 基准周期自适应整数呼吸循环（`1.0 <-> 1.25` 缩放）+ 三点按间奏进度依次 `lightingEasing` 平滑充能；
/// - 退场（最后 `1000ms`）：前 `750ms` 放大蓄力（`1.0 -> 1.25`）并补满第 3 点剩余亮度，最后 `250ms` 弹性缩小（`1.25 -> 0.4`）同步缓出淡隐。
pub fn compute_interlude_dots_snapshot(
    slot: &InterludeLayout,
    effective_ms: f64,
) -> InterludeDotsSnapshot {
    if !effective_ms.is_finite() {
        return InterludeDotsSnapshot::default();
    }
    let begin_ms = slot.begin_ms as f64;
    let end_ms = slot.end_ms as f64;
    let remaining_ms = (end_ms - begin_ms).max(0.0);
    let elapsed_ms = effective_ms - begin_ms;

    if elapsed_ms < 0.0 || elapsed_ms >= remaining_ms {
        return InterludeDotsSnapshot::default();
    }

    let delay_end_ms = if slot.insert_before_line == 0 {
        0.0
    } else {
        AMLL_ENTER_HOLD_MS
    };
    let body_ms = remaining_ms - delay_end_ms - AMLL_EXIT_TOTAL_MS;
    if body_ms < AMLL_DOT_ENTER_TOTAL_MS {
        return InterludeDotsSnapshot::default();
    }

    let body_end_ms = delay_end_ms + body_ms;
    let total_end_ms = body_end_ms + AMLL_EXIT_TOTAL_MS;
    if elapsed_ms >= total_end_ms {
        return InterludeDotsSnapshot::default();
    }

    if elapsed_ms < delay_end_ms {
        return InterludeDotsSnapshot {
            is_active: true,
            dot_opacities: [0.0, 0.0, 0.0],
            scale: 1.0,
            opacity: 0.0,
        };
    }

    let internal_ms = elapsed_ms - delay_end_ms;
    let fallback_hold = body_ms < AMLL_FALLBACK_HOLD_THRESHOLD_MS;

    let (breathe_period_ms, segment_ms, dot3_duration_ms, dot3_target) = if fallback_hold {
        (
            AMLL_BREATHE_BASE_PERIOD_MS,
            body_ms / 3.0,
            body_ms / 3.0,
            1.0,
        )
    } else {
        let breathe_cycles = (body_ms / AMLL_BREATHE_BASE_PERIOD_MS).floor().max(1.0);
        let breathe_period_ms = body_ms / breathe_cycles;
        let segment_ms = ((body_ms + AMLL_DOT3_TRAILING_MS) / 3.0).round().max(1.0);
        let dot3_duration_ms = (body_ms - segment_ms * 2.0).max(1.0);
        let dot3_target = (dot3_duration_ms / segment_ms).clamp(0.0, 1.0);
        (breathe_period_ms, segment_ms, dot3_duration_ms, dot3_target)
    };

    let write_dots = |fractions: [f64; 3]| -> [f32; 3] {
        [
            (amll_dot_opacity(fractions[0]) * amll_dot_enter_alpha(0, internal_ms)) as f32,
            (amll_dot_opacity(fractions[1]) * amll_dot_enter_alpha(1, internal_ms)) as f32,
            (amll_dot_opacity(fractions[2]) * amll_dot_enter_alpha(2, internal_ms)) as f32,
        ]
    };

    // 退场阶段 [body_end_ms, total_end_ms)
    if elapsed_ms >= body_end_ms {
        let exit_elapsed_ms = elapsed_ms - body_end_ms;
        let fade_t = ((exit_elapsed_ms - (AMLL_EXIT_TOTAL_MS - AMLL_EXIT_FADE_MS))
            / AMLL_EXIT_FADE_MS)
            .clamp(0.0, 1.0);
        let exit_fade = cubic_bezier(0.43, 0.08, 0.83, 0.31, fade_t);
        let opacity = (amll_enter_opacity(internal_ms) * (1.0 - exit_fade)).clamp(0.0, 1.0);

        let scale = if exit_elapsed_ms < AMLL_EXIT_PHASE1_MS {
            let p1 = cubic_bezier(
                0.14,
                0.06,
                0.25,
                1.0,
                (exit_elapsed_ms / AMLL_EXIT_PHASE1_MS).clamp(0.0, 1.0),
            );
            1.0 + p1 * (AMLL_BREATHE_MAX_SCALE - 1.0)
        } else {
            let p2_t =
                ((exit_elapsed_ms - AMLL_EXIT_PHASE1_MS) / AMLL_EXIT_PHASE2_MS).clamp(0.0, 1.0);
            let p2 = cubic_bezier(0.29, 0.03, 1.0, 0.38, p2_t);
            AMLL_BREATHE_MAX_SCALE - p2 * (AMLL_BREATHE_MAX_SCALE - AMLL_BREATHE_MIN_SCALE)
        };

        let trailing = (exit_elapsed_ms / AMLL_DOT3_TRAILING_MS).clamp(0.0, 1.0);
        let dot_opacities = write_dots([1.0, 1.0, dot3_target + (1.0 - dot3_target) * trailing]);

        return InterludeDotsSnapshot {
            is_active: true,
            dot_opacities,
            scale: scale as f32,
            opacity: opacity as f32,
        };
    }

    // 主演出阶段 [delay_end_ms, body_end_ms)
    let opacity = amll_enter_opacity(internal_ms).clamp(0.0, 1.0);
    if fallback_hold {
        return InterludeDotsSnapshot {
            is_active: true,
            dot_opacities: write_dots([1.0, 1.0, 1.0]),
            scale: 1.0,
            opacity: opacity as f32,
        };
    }

    let cycle_t = (internal_ms % breathe_period_ms) / breathe_period_ms;
    let progress = amll_breathing_progress(cycle_t);
    let scale = if progress <= 0.5 {
        1.0 + (progress / 0.5) * (AMLL_BREATHE_MAX_SCALE - 1.0)
    } else {
        AMLL_BREATHE_MAX_SCALE - ((progress - 0.5) / 0.5) * (AMLL_BREATHE_MAX_SCALE - 1.0)
    };

    let fractions = [
        amll_compute_dot_fraction(0.0, segment_ms, internal_ms, 1.0),
        amll_compute_dot_fraction(segment_ms, segment_ms, internal_ms, 1.0),
        amll_compute_dot_fraction(segment_ms * 2.0, dot3_duration_ms, internal_ms, dot3_target),
    ];

    InterludeDotsSnapshot {
        is_active: true,
        dot_opacities: write_dots(fractions),
        scale: scale as f32,
        opacity: opacity as f32,
    }
}

/// 计算当前时刻命中的长间奏槽位：返回 `(slot_idx, progress_0_1, visibility_alpha_0_1)`。
pub fn compute_active_interlude(
    interludes: &[InterludeLayout],
    effective_ms: i64,
) -> Option<(usize, f32, f32)> {
    if interludes.is_empty() || effective_ms < 0 {
        return None;
    }
    let now = effective_ms as u64;
    for (idx, slot) in interludes.iter().enumerate() {
        if now >= slot.begin_ms && now <= slot.end_ms {
            let dur = (slot.end_ms.saturating_sub(slot.begin_ms)).max(1) as f64;
            let elapsed = now.saturating_sub(slot.begin_ms) as f64;
            let remaining = slot.end_ms.saturating_sub(now) as f64;
            let progress = (elapsed / dur).clamp(0.0, 1.0) as f32;
            let fade_in = (elapsed / INTERLUDE_FADE_MS).clamp(0.0, 1.0);
            let fade_out = (remaining / INTERLUDE_FADE_MS).clamp(0.0, 1.0);
            let alpha = fade_in.min(fade_out) as f32;
            return Some((idx, progress, alpha));
        }
    }
    None
}

/// 单行歌词在 AMLL 物理系统中的实时动画状态（独立位置弹簧 + 独立缩放弹簧 + 确定性 350ms 高亮淡出 + 悬停 180ms 过渡）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineAnimState {
    pub y_screen: f64,
    pub target_y: f64,
    pub vel_y: f64,
    pub stagger_delay_secs: f64,
    /// 歌词行独立缩放（`SCALE_SPRING_*`: mass=1.0, damping=20.0, stiffness=100.0）。
    pub scale: f64,
    pub target_scale: f64,
    pub scale_vel: f64,
    /// `[0.0, 1.0]` 平滑高亮强度（行结束或切行后严格按 `350ms` 确定性缓动淡出）。
    pub highlight_alpha: f32,
    pub target_highlight: f32,
    highlight_fading: bool,
    highlight_fade_start: f32,
    highlight_fade_elapsed: f32,
    /// `[0.0, 1.0]` 悬停去模糊平滑因子（~180ms ease-out）。
    pub blur_suppress: f32,
    pub target_blur_suppress: f32,
    /// `[0.0, 1.0]` 单行悬停圆角底色透明度（~180ms ease-out，消除拖动闪烁）。
    pub hover_alpha: f32,
    pub target_hover_alpha: f32,
}

impl Default for LineAnimState {
    fn default() -> Self {
        Self {
            y_screen: 0.0,
            target_y: 0.0,
            vel_y: 0.0,
            stagger_delay_secs: 0.0,
            scale: INACTIVE_LINE_SCALE,
            target_scale: INACTIVE_LINE_SCALE,
            scale_vel: 0.0,
            highlight_alpha: 0.0,
            target_highlight: 0.0,
            highlight_fading: false,
            highlight_fade_start: 0.0,
            highlight_fade_elapsed: 0.0,
            blur_suppress: 0.0,
            target_blur_suppress: 0.0,
            hover_alpha: 0.0,
            target_hover_alpha: 0.0,
        }
    }
}

impl LineAnimState {
    pub fn is_settled(&self) -> bool {
        !self.highlight_fading
            && (self.target_y - self.y_screen).abs() < 0.25
            && self.vel_y.abs() < 0.5
            && (self.target_scale - self.scale).abs() < 0.001
            && self.scale_vel.abs() < 0.01
            && (self.target_highlight - self.highlight_alpha).abs() < 0.004
            && (self.target_blur_suppress - self.blur_suppress).abs() < 0.004
            && (self.target_hover_alpha - self.hover_alpha).abs() < 0.004
    }

    pub fn jump_y(&mut self, y: f64) {
        self.y_screen = y;
        self.target_y = y;
        self.vel_y = 0.0;
        self.stagger_delay_secs = 0.0;
    }

    /// 设定本行高亮目标：从活跃转为非活跃时启动一次不可重复重置的确定性 `350ms` 淡出。
    pub fn set_target_highlight(&mut self, tgt_hl: f32, hard_reset: bool) {
        let clamped = tgt_hl.clamp(0.0, 1.0);
        self.target_highlight = clamped;
        if hard_reset {
            self.highlight_alpha = clamped;
            self.highlight_fading = false;
            self.highlight_fade_start = clamped;
            self.highlight_fade_elapsed = 0.0;
            return;
        }
        if clamped >= 0.5 {
            self.highlight_fading = false;
            self.highlight_fade_elapsed = 0.0;
        } else if !self.highlight_fading && self.highlight_alpha > 0.004 {
            self.highlight_fading = true;
            self.highlight_fade_start = self.highlight_alpha;
            self.highlight_fade_elapsed = 0.0;
        }
    }

    pub fn step(&mut self, dt_secs: f64) {
        let dt = clamp_frame_dt(dt_secs);
        if dt <= 0.0 {
            return;
        }

        let scroll_k = SCROLL_SPRING_STIFFNESS / SCROLL_SPRING_MASS;
        let scroll_c = SCROLL_SPRING_DAMPING / SCROLL_SPRING_MASS;
        let scale_k = SCALE_SPRING_STIFFNESS / SCALE_SPRING_MASS;
        let scale_c = SCALE_SPRING_DAMPING / SCALE_SPRING_MASS;

        // 1. 逐行交错阻尼弹簧位置积分（mass=1.0, damping=15.0, stiffness=100.0）
        if (self.target_y - self.y_screen).abs() >= 0.25 || self.vel_y.abs() >= 0.5 {
            let mut move_dt = dt;
            if self.stagger_delay_secs > 0.0 {
                if move_dt <= self.stagger_delay_secs {
                    self.stagger_delay_secs -= move_dt;
                    move_dt = 0.0;
                } else {
                    move_dt -= self.stagger_delay_secs;
                    self.stagger_delay_secs = 0.0;
                }
            }
            if move_dt > 0.0 {
                let steps = ((move_dt / MAX_SUBSTEP_SECS).ceil() as usize).clamp(1, 16);
                let h = move_dt / (steps as f64);
                for _ in 0..steps {
                    let disp = self.y_screen - self.target_y;
                    let accel = -scroll_k * disp - scroll_c * self.velocity_or_vel_y();
                    self.vel_y += accel * h;
                    self.y_screen += self.vel_y * h;
                }
                if (self.target_y - self.y_screen).abs() < 0.25 && self.vel_y.abs() < 0.5 {
                    self.y_screen = self.target_y;
                    self.vel_y = 0.0;
                }
            }
        } else {
            self.y_screen = self.target_y;
            self.vel_y = 0.0;
            self.stagger_delay_secs = 0.0;
        }

        // 2. 独立缩放阻尼弹簧积分（mass=1.0, damping=20.0, stiffness=100.0）
        if (self.target_scale - self.scale).abs() >= 0.001 || self.scale_vel.abs() >= 0.01 {
            let steps = ((dt / MAX_SUBSTEP_SECS).ceil() as usize).clamp(1, 16);
            let h = dt / (steps as f64);
            for _ in 0..steps {
                let disp = self.scale - self.target_scale;
                let accel = -scale_k * disp - scale_c * self.scale_vel;
                self.scale_vel += accel * h;
                self.scale += self.scale_vel * h;
            }
            if (self.target_scale - self.scale).abs() < 0.001 && self.scale_vel.abs() < 0.01 {
                self.scale = self.target_scale;
                self.scale_vel = 0.0;
            }
        } else {
            self.scale = self.target_scale;
            self.scale_vel = 0.0;
        }

        // 3. 高亮包络：快速点亮 + 结束/切行后固定 350ms 确定性 cubic-bezier ease-out 淡出（帧率无关）
        let dt_f = dt as f32;
        if self.target_highlight >= 0.5 {
            self.highlight_fading = false;
            if (self.target_highlight - self.highlight_alpha).abs() < 0.004 {
                self.highlight_alpha = self.target_highlight;
            } else {
                let k = 1.0 - (-dt_f * HIGHLIGHT_ATTACK_RATE).exp();
                self.highlight_alpha = (self.highlight_alpha
                    + (self.target_highlight - self.highlight_alpha) * k)
                    .clamp(0.0, 1.0);
            }
        } else if self.highlight_fading {
            self.highlight_fade_elapsed =
                (self.highlight_fade_elapsed + dt_f).min(HIGHLIGHT_FADEOUT_SECS);
            let t = (self.highlight_fade_elapsed / HIGHLIGHT_FADEOUT_SECS).clamp(0.0, 1.0);
            let ease = cubic_bezier(0.0, 0.0, 0.58, 1.0, f64::from(t)) as f32;
            self.highlight_alpha = (self.highlight_fade_start * (1.0 - ease)).clamp(0.0, 1.0);
            if self.highlight_fade_elapsed >= HIGHLIGHT_FADEOUT_SECS || self.highlight_alpha < 0.004
            {
                self.highlight_alpha = 0.0;
                self.highlight_fading = false;
            }
        } else if self.highlight_alpha > 0.004 {
            self.highlight_fading = true;
            self.highlight_fade_start = self.highlight_alpha;
            self.highlight_fade_elapsed = dt_f.min(HIGHLIGHT_FADEOUT_SECS);
            let t = (self.highlight_fade_elapsed / HIGHLIGHT_FADEOUT_SECS).clamp(0.0, 1.0);
            let ease = cubic_bezier(0.0, 0.0, 0.58, 1.0, f64::from(t)) as f32;
            self.highlight_alpha = (self.highlight_fade_start * (1.0 - ease)).clamp(0.0, 1.0);
            if self.highlight_fade_elapsed >= HIGHLIGHT_FADEOUT_SECS || self.highlight_alpha < 0.004
            {
                self.highlight_alpha = 0.0;
                self.highlight_fading = false;
            }
        } else {
            self.highlight_alpha = 0.0;
        }

        // 4. 鼠标悬停去模糊与悬停底色平滑渐显/渐隐（~180ms ease-out）
        let hover_k = 1.0 - (-dt_f * HOVER_TRANSITION_RATE).exp();
        if (self.target_blur_suppress - self.blur_suppress).abs() < 0.004 {
            self.blur_suppress = self.target_blur_suppress;
        } else {
            self.blur_suppress = (self.blur_suppress
                + (self.target_blur_suppress - self.blur_suppress) * hover_k)
                .clamp(0.0, 1.0);
        }

        if (self.target_hover_alpha - self.hover_alpha).abs() < 0.004 {
            self.hover_alpha = self.target_hover_alpha;
        } else {
            self.hover_alpha = (self.hover_alpha
                + (self.target_hover_alpha - self.hover_alpha) * hover_k)
                .clamp(0.0, 1.0);
        }
    }

    #[inline(always)]
    fn velocity_or_vel_y(&self) -> f64 {
        self.vel_y
    }
}

/// 整首曲目每行动画状态池（支持 stagger、Seek 重置、确定性 350ms 淡出、独立缩放与悬停平滑过渡）。
#[derive(Debug, Default)]
pub struct LineAnimationBank {
    pub lines: Vec<LineAnimState>,
    last_scroll_focus_idx: Option<usize>,
    initialized: bool,
}

impl LineAnimationBank {
    pub fn reset(&mut self) {
        self.lines.clear();
        self.last_scroll_focus_idx = None;
        self.initialized = false;
    }

    pub fn is_settled(&self) -> bool {
        self.lines.iter().all(LineAnimState::is_settled)
    }

    pub fn ensure_len(&mut self, metas: &[MeasuredLineMeta], base_scroll_y: f64) {
        if self.lines.len() == metas.len() {
            return;
        }
        self.lines = metas
            .iter()
            .map(|m| {
                let y = m.y_top - base_scroll_y;
                LineAnimState {
                    y_screen: y,
                    target_y: y,
                    ..LineAnimState::default()
                }
            })
            .collect();
        self.initialized = !metas.is_empty();
    }

    pub fn jump_all_y(&mut self, metas: &[MeasuredLineMeta], base_scroll_y: f64) {
        self.ensure_len(metas, base_scroll_y);
        for (state, meta) in self.lines.iter_mut().zip(metas.iter()) {
            state.jump_y(meta.y_top - base_scroll_y);
        }
    }

    /// 仅更新鼠标悬停相关目标（去模糊因子、悬停胶囊与非活跃行缩放），绝不扰动滚动弹簧、stagger 或高亮淡出状态。
    pub fn update_hover_targets(
        &mut self,
        is_unsynced: bool,
        is_pointer_hovering: bool,
        hovered_line: Option<usize>,
        suppress_all_blur: bool,
    ) {
        if is_unsynced || self.lines.is_empty() {
            return;
        }
        for (idx, state) in self.lines.iter_mut().enumerate() {
            let line_hovered = hovered_line == Some(idx);
            state.target_hover_alpha = if line_hovered { 1.0 } else { 0.0 };
            state.target_blur_suppress = if suppress_all_blur || line_hovered {
                1.0
            } else if is_pointer_hovering {
                0.58
            } else {
                0.0
            };
            if state.target_highlight <= 0.5 {
                state.target_scale = if line_hovered {
                    HOVER_LINE_SCALE
                } else {
                    INACTIVE_LINE_SCALE
                };
            }
        }
    }

    /// 刷新每行的目标屏幕 Y、交错 stagger、独立缩放目标、确定性 350ms 高亮淡出与悬停过渡目标。
    #[allow(clippy::too_many_arguments)]
    pub fn update_targets(
        &mut self,
        metas: &[MeasuredLineMeta],
        timing_mode: LyricsTimingMode,
        effective_ms: i64,
        target_scroll_y: f64,
        scroll_focus_idx: usize,
        immediate_y: bool,
        _in_interlude: bool,
        is_pointer_hovering: bool,
        hovered_line: Option<usize>,
        hard_reset_highlights: bool,
        suppress_all_blur: bool,
    ) {
        self.ensure_len(metas, target_scroll_y);
        if metas.is_empty() {
            return;
        }

        let is_unsynced = timing_mode == LyricsTimingMode::Unsynced;
        let mut active_indices = Vec::new();
        if !is_unsynced {
            let _ = compute_active_lines_from_metas_into(metas, effective_ms, &mut active_indices);
        }
        let focus_changed = !is_unsynced
            && self.initialized
            && self.last_scroll_focus_idx != Some(scroll_focus_idx);
        self.last_scroll_focus_idx = Some(scroll_focus_idx);
        self.initialized = true;

        for (idx, (state, meta)) in self.lines.iter_mut().zip(metas.iter()).enumerate() {
            let next_y = meta.y_top - target_scroll_y;
            if immediate_y || is_unsynced {
                state.target_y = next_y;
                state.stagger_delay_secs = 0.0;
                state.y_screen = next_y;
                state.vel_y = 0.0;
            } else {
                if (state.target_y - next_y).abs() > 0.25 && focus_changed {
                    // AMLL 标志性 stagger 波浪交错延迟
                    state.stagger_delay_secs =
                        ((idx.abs_diff(scroll_focus_idx) as f64) * 0.038).min(0.26);
                }
                state.target_y = next_y;
            }

            if is_unsynced {
                state.set_target_highlight(1.0, hard_reset_highlights || !self.initialized);
                state.target_scale = ACTIVE_LINE_SCALE;
                state.target_hover_alpha = 0.0;
                state.target_blur_suppress = 1.0;
                if hard_reset_highlights || !self.initialized {
                    state.scale = ACTIVE_LINE_SCALE;
                    state.scale_vel = 0.0;
                    state.hover_alpha = 0.0;
                    state.blur_suppress = 1.0;
                }
                continue;
            }

            // 确定性高亮规则：仅在当前行实际演唱区间 [begin_ms, end_ms] 内保持高亮；
            // 行结束或切行瞬间立即触发固定 350ms 平滑缓出，不再因句间空隙长短或间奏阈值产生偶发滞留。
            let is_singing_now = active_indices.contains(&idx);
            let tgt_hl = if is_singing_now { 1.0 } else { 0.0 };
            state.set_target_highlight(tgt_hl, hard_reset_highlights);

            let line_hovered = hovered_line == Some(idx);
            let tgt_scale = if tgt_hl > 0.5 {
                ACTIVE_LINE_SCALE
            } else if line_hovered {
                HOVER_LINE_SCALE
            } else {
                INACTIVE_LINE_SCALE
            };
            state.target_scale = tgt_scale;

            state.target_hover_alpha = if line_hovered { 1.0 } else { 0.0 };
            state.target_blur_suppress = if suppress_all_blur || line_hovered {
                1.0
            } else if is_pointer_hovering {
                0.58
            } else {
                0.0
            };

            if hard_reset_highlights {
                state.scale = tgt_scale;
                state.scale_vel = 0.0;
                state.hover_alpha = state.target_hover_alpha;
                state.blur_suppress = state.target_blur_suppress;
            }
        }
    }

    pub fn step(&mut self, dt_secs: f64) {
        for state in &mut self.lines {
            state.step(dt_secs);
        }
    }

    pub fn screen_y_for(&self, line_index: usize, fallback_y: f64) -> f64 {
        self.lines
            .get(line_index)
            .map(|s| s.y_screen)
            .unwrap_or(fallback_y)
    }
}

/// 歌词行点击命中结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitTestResult {
    pub line_index: usize,
    pub begin_ms: u64,
}

/// 基于视口 Y 坐标与全局滚动偏移命中歌词行（兼容测试与静态几何）。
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

/// 基于每行实时弹簧屏幕 Y 坐标执行精确点击命中测试。
pub fn hit_test_animated_lines(
    lines: &[MeasuredLineMeta],
    anims: &LineAnimationBank,
    viewport_y: f64,
    fallback_scroll_y: f64,
) -> Option<HitTestResult> {
    if !viewport_y.is_finite() || lines.is_empty() {
        return None;
    }
    for (idx, line) in lines.iter().enumerate() {
        let top = anims.screen_y_for(idx, line.y_top - fallback_scroll_y);
        let pad = 8.0;
        if viewport_y >= top - pad && viewport_y <= top + line.height + pad {
            return Some(HitTestResult {
                line_index: line.line_index,
                begin_ms: line.begin_ms,
            });
        }
    }
    None
}

/// 计算当前生效行对应的目标滚动位置（将主聚焦行置于视口 `0.35` 视觉重心并钳位在可滚动区间）。
pub fn compute_target_scroll_y(
    lines: &[MeasuredLineMeta],
    focus_index: usize,
    viewport_height: f64,
    total_content_height: f64,
) -> f64 {
    let Some(focus) = lines.get(focus_index) else {
        return 0.0;
    };
    let anchor = viewport_height * LYRICS_FOCUS_ANCHOR_RATIO;
    let raw = focus.center_y() - anchor;
    let max_scroll = (total_content_height - viewport_height).max(0.0);
    raw.clamp(0.0, max_scroll)
}

/// 计算带“最多 1s 提前入场 (`enter_ms`)”的滚屏焦点索引，令切行位移动画预先顺滑起跳。
pub fn compute_scroll_focus_index(metas: &[MeasuredLineMeta], effective_ms: i64) -> Option<usize> {
    if metas.is_empty() {
        return None;
    }
    if effective_ms < 0 {
        return Some(0);
    }
    let now = effective_ms as u64;
    let mut latest_entered: Option<usize> = None;
    let mut active_last: Option<usize> = None;
    for (idx, meta) in metas.iter().enumerate() {
        if meta.enter_ms <= now {
            latest_entered = Some(idx);
        }
        if meta.begin_ms <= now
            && (now <= meta.end_ms || (meta.end_ms == meta.begin_ms && now == meta.begin_ms))
        {
            active_last = Some(idx);
        }
    }
    latest_entered.or(active_last).or(Some(0))
}

/// Zero-alloc variant of active line computation reusing caller scratch buffer.
pub fn compute_active_lines_into(
    lines: &[LyricLine],
    effective_ms: i64,
    active_out: &mut Vec<usize>,
) -> Option<usize> {
    active_out.clear();
    if lines.is_empty() {
        return None;
    }
    if effective_ms < 0 {
        return Some(0);
    }
    let now = effective_ms as u64;
    let mut latest_started: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate() {
        if line.begin_ms <= now {
            latest_started = Some(idx);
            if now <= line.end_ms || (line.end_ms == line.begin_ms && now == line.begin_ms) {
                active_out.push(idx);
            }
        }
    }
    active_out.last().copied().or(latest_started).or(Some(0))
}

pub fn compute_active_lines_from_metas_into(
    metas: &[MeasuredLineMeta],
    effective_ms: i64,
    active_out: &mut Vec<usize>,
) -> Option<usize> {
    active_out.clear();
    if metas.is_empty() {
        return None;
    }
    if effective_ms < 0 {
        return Some(0);
    }
    let now = effective_ms as u64;
    let mut latest_started: Option<usize> = None;
    for (idx, meta) in metas.iter().enumerate() {
        if meta.begin_ms <= now {
            latest_started = Some(idx);
            if now <= meta.end_ms || (meta.end_ms == meta.begin_ms && now == meta.begin_ms) {
                active_out.push(idx);
            }
        }
    }
    active_out.last().copied().or(latest_started).or(Some(0))
}

/// 当前时刻的活跃歌词行集合（兼容对唱重叠行）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActiveLines {
    pub focus_index: Option<usize>,
    pub active_indices: Vec<usize>,
}

/// 计算给定毫秒位置下的活跃歌词行与滚动焦点行。
pub fn compute_active_lines(lines: &[LyricLine], effective_ms: i64) -> ActiveLines {
    let mut active_indices = Vec::new();
    let focus_index = compute_active_lines_into(lines, effective_ms, &mut active_indices);
    ActiveLines {
        focus_index,
        active_indices,
    }
}

/// AMLL 逐字上浮与强调动效单帧采样（移植自 `dom/animation/float/index.ts` 与 `emphasize/index.ts`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WordFloatMotion {
    /// 亚像素垂直上浮位移（px，`<= 0.0` 表示向上浮起）。
    pub lift_y_px: f32,
    /// 强调词脉冲缩放因子（常规词恒为 `1.0`，强调词平滑浮至 `~1.01..1.07`）。
    pub scale: f32,
    /// 强调词辉光增益 `[0.0, 0.8]`。
    pub glow_boost: f32,
}

impl Default for WordFloatMotion {
    fn default() -> Self {
        Self {
            lift_y_px: 0.0,
            scale: 1.0,
            glow_boost: 0.0,
        }
    }
}

/// 判定字符串是否包含 CJK 字符（对齐 AMLL `utils/is-cjk.ts`）。
#[inline]
pub fn is_cjk_text(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '\u{3040}'..='\u{30FF}'
                | '\u{3400}'..='\u{4DBF}'
                | '\u{4E00}'..='\u{9FFF}'
                | '\u{AC00}'..='\u{D7AF}'
                | '\u{F900}'..='\u{FAFF}'
        )
    })
}

/// 判定单个音节/词是否应启用 AMLL 强调上浮与辉光动效（对齐 `LyricLineBase.shouldEmphasize`）。
///
/// - CJK 文本：持续时长 `>= 1000ms`；
/// - 非 CJK 文本：持续时长 `>= 1000ms` 且去空白后字符数在 `2..=7` 之间。
#[inline]
pub fn should_emphasize_syllable(text: &str, duration_ms: u64) -> bool {
    if duration_ms < 1_000 {
        return false;
    }
    if is_cjk_text(text) {
        return true;
    }
    let len = text.trim().chars().count();
    (2..=7).contains(&len)
}

/// 完整移植 AMLL `createFloatAnimation` + `createEmphasizeAnimation` 逐字上浮关键帧与缓动曲线：
/// - 常规词：`duration = max(1000ms, dur)`，CSS `ease-out` (`cubic-bezier(0, 0, 0.58, 1)`)，
///   上浮幅度 `-0.05em`（背景人声 `2× = -0.10em`）；
/// - 强调词（`dur >= 1000ms` 且满足 `shouldEmphasize`）：
///   - `float` 关键帧（时长 `du * 1.4`）：`-(sin(x * π) * 0.05 + x * 0.05) * bg_mul` em；
///   - `glow/scale` 关键帧（时长 `du`，`bezIn(0.2, 0.4, 0.58, 1)` / `1 - bezOut(0.3, 0, 0.58, 1)`）：
///     附加 `-emp * 0.025 * amount` em 抬升、轻微脉冲缩放与辉光增益；
/// - 当整行 `hl` 处于 350ms 淡出阶段时，通过 `ease-out(hl)` 柔顺归零。
#[allow(clippy::too_many_arguments)]
pub fn compute_amll_word_float(
    begin_ms: u64,
    end_ms: u64,
    effective_ms: f64,
    font_px: f32,
    hl: f32,
    is_bg: bool,
    is_emphasized: bool,
    is_last_word: bool,
) -> WordFloatMotion {
    if hl <= 0.004 || !effective_ms.is_finite() || effective_ms < begin_ms as f64 {
        return WordFloatMotion::default();
    }

    let elapsed = effective_ms - begin_ms as f64;
    let raw_dur = end_ms.saturating_sub(begin_ms) as f64;
    let hl_clamped = f64::from(hl.clamp(0.0, 1.0));
    let hl_ease = cubic_bezier(0.0, 0.0, 0.58, 1.0, hl_clamped) as f32;
    let bg_mul = if is_bg { 2.0_f64 } else { 1.0_f64 };

    if !is_emphasized {
        let duration = raw_dur.max(1_000.0);
        let t = (elapsed / duration).clamp(0.0, 1.0);
        let eased = cubic_bezier(0.0, 0.0, 0.58, 1.0, t);
        let up_em = 0.05 * bg_mul;
        return WordFloatMotion {
            lift_y_px: -(up_em * eased) as f32 * font_px * hl_ease,
            scale: 1.0,
            glow_boost: 0.0,
        };
    }

    let mut du = raw_dur.max(1_000.0);
    let mut amount = du / 2_000.0;
    amount = if amount > 1.0 {
        amount.sqrt()
    } else {
        amount.powi(3)
    } * 0.6;

    let mut blur = du / 3_000.0;
    blur = if blur > 1.0 {
        blur.sqrt()
    } else {
        blur.powi(3)
    } * 0.5;

    if is_last_word {
        amount *= 1.6;
        blur *= 1.5;
        du *= 1.2;
    }
    amount = amount.min(1.2);
    blur = blur.min(0.8);

    // emphasize/index.ts `generateFloatKeyframes`: duration = animateDu * 1.4
    let float_dur = (du * 1.4).max(1.0);
    let x_float = (elapsed / float_dur).clamp(0.0, 1.0);
    let arc_y = (x_float * std::f64::consts::PI).sin() * bg_mul;
    let up_em = 0.05 * bg_mul;
    let float_em = -(arc_y * 0.05 + x_float * up_em);

    // emphasize/index.ts `generateGlowKeyframes`: duration = animateDu
    let x_glow = (elapsed / du.max(1.0)).clamp(0.0, 1.0);
    let emp_t = if x_glow < 0.5 {
        cubic_bezier(0.2, 0.4, 0.58, 1.0, (x_glow / 0.5).clamp(0.0, 1.0))
    } else {
        1.0 - cubic_bezier(0.3, 0.0, 0.58, 1.0, ((x_glow - 0.5) / 0.5).clamp(0.0, 1.0))
    };
    let emp_offset_y_em = -emp_t * 0.025 * amount;

    WordFloatMotion {
        lift_y_px: ((float_em + emp_offset_y_em) as f32) * font_px * hl_ease,
        scale: 1.0 + (emp_t * 0.08 * amount) as f32 * hl_ease,
        glow_boost: (emp_t * blur) as f32 * hl_ease,
    }
}

/// 计算正在演唱音节的平滑 Y 轴 AMLL 弹性上浮位移（向后兼容入口，内部委托至 `compute_amll_word_float`）。
pub fn compute_syllable_lift_y_f64(
    begin_ms: u64,
    end_ms: u64,
    effective_ms: f64,
    font_px: f32,
    hl: f32,
) -> f32 {
    let is_emphasized = end_ms.saturating_sub(begin_ms) >= 1_000;
    compute_amll_word_float(
        begin_ms,
        end_ms,
        effective_ms,
        font_px,
        hl,
        false,
        is_emphasized,
        false,
    )
    .lift_y_px
}

/// 兼容整数毫秒调用的音节 Y 轴平滑上浮位移接口。
pub fn compute_syllable_lift_y(
    begin_ms: u64,
    end_ms: u64,
    effective_ms: i64,
    font_px: f32,
    hl: f32,
    _hold_or_fading: bool,
) -> f32 {
    compute_syllable_lift_y_f64(begin_ms, end_ms, effective_ms as f64, font_px, hl)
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

/// 跟踪 `AudioClockReader` 的 `generation` 跳变、暂停冻结与 240Hz 亚毫秒平滑锁相 (`PLL`)。
#[derive(Debug, Default)]
pub struct ClockTracker {
    last_generation: u64,
    last_effective_ms: i64,
    last_playing: bool,
    smooth_ms: f64,
    has_smooth: bool,
}

impl ClockTracker {
    pub fn reset(&mut self) {
        self.last_generation = 0;
        self.last_effective_ms = 0;
        self.last_playing = false;
        self.smooth_ms = 0.0;
        self.has_smooth = false;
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
                return (self.last_effective_ms, false);
            }
            self.last_generation = reading.generation;
            self.last_effective_ms = reading.effective_lyric_ms;
            self.smooth_ms = reading.effective_lyric_ms as f64;
            self.has_smooth = true;
            self.last_playing = snap.is_playing;
            (reading.effective_lyric_ms, gen_changed)
        } else {
            (self.last_effective_ms, false)
        }
    }

    /// 针对 240Hz 渲染的亚毫秒锁相平滑时钟采样，消除 PipeWire 量子跳变与单调时钟抖动，
    /// 同时在 Seek / 切歌 (`generation` 切换) 与暂停/恢复瞬间保持精确对齐。
    pub fn sample_smooth(
        &mut self,
        reader: &dyn AudioClockReader,
        now_pw_ns: u64,
        offset_ms: i32,
        dt_secs: f64,
    ) -> (f64, bool) {
        let snap = reader.read_snapshot();
        if snap.generation == 0 || snap.pw_rate_denom == 0 || snap.sample_rate_hz == 0 {
            self.last_playing = snap.is_playing;
            return (self.smooth_ms, false);
        }

        let gen_changed = snap.generation != self.last_generation;
        let Some(reading) = reader.extrapolated_position_ms(now_pw_ns, offset_ms) else {
            return (self.smooth_ms, false);
        };
        let raw_ms = reading.effective_lyric_ms as f64;

        if !snap.is_playing {
            self.last_generation = reading.generation;
            self.last_effective_ms = reading.effective_lyric_ms;
            self.smooth_ms = raw_ms;
            self.has_smooth = true;
            self.last_playing = false;
            return (self.smooth_ms, gen_changed);
        }

        if gen_changed
            || !self.has_smooth
            || !self.last_playing
            || (raw_ms - self.smooth_ms).abs() > 180.0
        {
            self.smooth_ms = raw_ms;
            self.has_smooth = true;
        } else {
            let dt = clamp_frame_dt(dt_secs);
            let predicted = self.smooth_ms + dt * 1_000.0;
            let err = raw_ms - predicted;
            let corr = err * (1.0 - (-dt * 8.0).exp());
            self.smooth_ms = (predicted + corr).max(self.smooth_ms);
        }

        self.last_generation = reading.generation;
        self.last_effective_ms = self.smooth_ms.round() as i64;
        self.last_playing = true;
        (self.smooth_ms, gen_changed)
    }

    pub fn effective_ms(&self) -> i64 {
        self.last_effective_ms
    }

    pub fn smooth_ms(&self) -> f64 {
        self.smooth_ms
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

/// 预测量并缓存的单音节 Pango 布局与精确亚像素基线坐标（用于零重排 240Hz 逐字上浮 + 羽化扫光）。
#[derive(Debug)]
pub struct CachedSyllable {
    pub layout: pango::Layout,
    pub x_left: f32,
    pub y_top: f32,
    pub width: f32,
    pub height: f32,
    pub begin_ms: u64,
    pub end_ms: u64,
    pub is_emphasized: bool,
    pub is_last_in_line: bool,
}

/// 缓存的 Pango 视觉行边界与字节区间。
#[derive(Debug, Clone, Copy)]
pub struct VisualLineMetrics {
    pub x_left: f32,
    pub y_top: f32,
    pub width: f32,
    pub height: f32,
    pub baseline_y: f32,
    pub byte_start: usize,
    pub byte_end: usize,
}

/// 单行歌词的缓存 Pango 布局与几何测量结果（单音节布局按需懒构建，消除切歌/开页首帧尖峰）。
#[derive(Debug)]
pub struct CachedMeasuredLine {
    pub meta: MeasuredLineMeta,
    pub has_main_text: bool,
    pub main_text: String,
    pub main_layout: pango::Layout,
    pub main_y_offset: f32,
    pub main_height: f32,
    pub main_visual_lines: Vec<VisualLineMetrics>,
    pub main_syllables: Vec<SyllableByteSpan>,
    pub main_cached_syllables: Vec<CachedSyllable>,
    pub main_syllables_built: bool,
    pub bg_layout: Option<pango::Layout>,
    pub bg_display_text: Option<String>,
    pub bg_y_offset: f32,
    pub bg_height: f32,
    pub bg_visual_lines: Vec<VisualLineMetrics>,
    pub bg_syllables: Vec<SyllableByteSpan>,
    pub bg_cached_syllables: Vec<CachedSyllable>,
    pub bg_syllables_built: bool,
    pub sub_layouts: Vec<(pango::Layout, f32)>,
    /// 本行所有墨迹（主词/背景/翻译）精确水平包络，用于严密裁剪 `push_blur` 区域。
    pub ink_x_left: f32,
    pub ink_width: f32,
}

/// 按 `(lyrics_ptr, width_px, viewport_height, immersive, show_translations)` 键控的宽键 Pango 布局缓存。
///
/// 窗口尺寸、配置与歌词树未变化时，240Hz 每帧 `snapshot()` 零 Pango 重排与零 `Vec` 堆分配。
#[derive(Debug, Default)]
pub struct LyricsLayoutCache {
    cached_width: i32,
    cached_height: i32,
    cached_lyrics_ptr: usize,
    cached_immersive: bool,
    cached_show_translations: bool,
    cached_word_mode: bool,
    main_desc: Option<pango::FontDescription>,
    bg_desc: Option<pango::FontDescription>,
    pub lines: Vec<CachedMeasuredLine>,
    pub metas: Vec<MeasuredLineMeta>,
    pub interludes: Vec<InterludeLayout>,
    pub total_height: f64,
    pub horizontal_padding: f32,
    pub content_width: f32,
    pub main_font_px: f32,
    pub bg_font_px: f32,
    pub placeholder_layout: Option<pango::Layout>,
    placeholder_width: i32,
    pub placeholder_wrap_width: f32,
}

impl LyricsLayoutCache {
    pub fn invalidate(&mut self) {
        self.cached_width = 0;
        self.cached_height = 0;
        self.cached_lyrics_ptr = 0;
        self.cached_word_mode = false;
        self.main_desc = None;
        self.bg_desc = None;
        self.lines.clear();
        self.metas.clear();
        self.interludes.clear();
        self.total_height = 0.0;
    }

    pub fn ensure_placeholder(&mut self, pango_ctx: &pango::Context, width: i32) -> &pango::Layout {
        pango_ctx.set_round_glyph_positions(false);
        let target_w = width.max(120);
        if self.placeholder_layout.is_none() || self.placeholder_width != target_w {
            let wrap_w = (target_w - 48).max(80);
            let layout = pango::Layout::new(pango_ctx);
            layout.set_alignment(pango::Alignment::Center);
            layout.set_wrap(pango::WrapMode::WordChar);
            layout.set_width(wrap_w * pango::SCALE);
            layout.set_spacing(8 * pango::SCALE);
            let mut desc = pango::FontDescription::from_string("Sans Bold 22");
            desc.set_absolute_size(24.0 * (pango::SCALE as f64));
            layout.set_font_description(Some(&desc));
            layout.set_text("♪\nInstrumental / No Lyrics");
            self.placeholder_layout = Some(layout);
            self.placeholder_width = target_w;
            self.placeholder_wrap_width = wrap_w as f32;
        }
        self.placeholder_layout.as_ref().expect("placeholder built")
    }

    /// 若宽高、排版模式、翻译开关或歌词指针发生变化则重建缓存；否则直接复用既有布局。
    ///
    /// 返回是否发生了重新测量。
    pub fn ensure_measured(
        &mut self,
        pango_ctx: &pango::Context,
        width: i32,
        viewport_height: i32,
        lyrics: Option<&ParsedLyrics>,
        immersive: bool,
        show_translations: bool,
    ) -> bool {
        let ptr = lyrics
            .map(|l| l as *const ParsedLyrics as usize)
            .unwrap_or(0);
        // 根治 3–5px 阶梯跳动感：对歌词 Pango Context 禁用整数像素字形取整，启用亚像素定位。
        pango_ctx.set_round_glyph_positions(false);
        if self.cached_width == width
            && self.cached_height == viewport_height
            && self.cached_lyrics_ptr == ptr
            && self.cached_immersive == immersive
            && self.cached_show_translations == show_translations
        {
            return false;
        }

        self.cached_width = width;
        self.cached_height = viewport_height;
        self.cached_lyrics_ptr = ptr;
        self.cached_immersive = immersive;
        self.cached_show_translations = show_translations;
        self.cached_word_mode = lyrics.is_some_and(|l| l.timing_mode == LyricsTimingMode::Word);
        self.lines.clear();
        self.metas.clear();
        self.interludes.clear();
        self.total_height = 0.0;

        let Some(lyrics) = lyrics else {
            return true;
        };
        if width <= 0 || lyrics.lines.is_empty() {
            return true;
        }

        let h_pad = if immersive {
            ((width as f32) * 0.055).clamp(24.0, 64.0)
        } else {
            ((width as f32) * 0.08).clamp(24.0, 96.0)
        };
        let content_w = ((width as f32) - h_pad * 2.0).max(80.0);
        self.horizontal_padding = h_pad;
        self.content_width = content_w;

        // SPlayer-Next AMLL 自适应字号：按窗口高度比例缩放，基准主行 48px / 700，翻译副行严格一半 24px
        let h_scale = ((viewport_height.max(360) as f64) / 860.0).clamp(0.62, 1.25);
        let w_cap = ((width.max(240) as f64) / 10.5).clamp(26.0, 62.0);
        let main_font_px = if immersive {
            (BASE_MAIN_FONT_PX * h_scale).clamp(30.0, 60.0).min(w_cap)
        } else {
            (36.0 * h_scale).clamp(24.0, 44.0).min(w_cap)
        };
        let bg_font_px = (main_font_px * 0.62).clamp(16.0, 36.0);
        let sub_font_px = main_font_px * 0.5;
        self.main_font_px = main_font_px as f32;
        self.bg_font_px = bg_font_px as f32;

        let mut main_desc = pango::FontDescription::new();
        main_desc.set_family("Sans");
        main_desc.set_weight(pango::Weight::Bold); // 700
        main_desc.set_absolute_size(main_font_px * (pango::SCALE as f64));

        let mut bg_desc = pango::FontDescription::new();
        bg_desc.set_family("Sans");
        bg_desc.set_weight(pango::Weight::Semibold);
        bg_desc.set_absolute_size(bg_font_px * (pango::SCALE as f64));

        let mut sub_desc = pango::FontDescription::new();
        sub_desc.set_family("Sans");
        sub_desc.set_weight(pango::Weight::Medium);
        sub_desc.set_absolute_size(sub_font_px * (pango::SCALE as f64));

        let is_unsynced = lyrics.timing_mode == LyricsTimingMode::Unsynced;
        let vp_h = viewport_height.max(200) as f64;
        let (top_pad, bottom_pad, line_gap) = if is_unsynced {
            (36.0, 64.0, (main_font_px * 0.56).clamp(18.0, 34.0))
        } else {
            (
                vp_h * LYRICS_FOCUS_ANCHOR_RATIO,
                vp_h * 0.55,
                (main_font_px * 0.88).clamp(28.0, 54.0),
            )
        };
        let section_extra_gap = (main_font_px * 0.60).clamp(18.0, 36.0);

        self.main_desc = Some(main_desc.clone());
        self.bg_desc = Some(bg_desc.clone());

        let detected_interludes = if is_unsynced {
            Vec::new()
        } else {
            detect_interludes(&lyrics.lines)
        };
        let mut interlude_cursor = 0usize;
        let mut cursor_y = top_pad;
        let mut prev_song_part: Option<&str> = None;

        for (idx, line) in lyrics.lines.iter().enumerate() {
            let cur_part = line.song_part.as_deref();
            if idx > 0
                && cur_part != prev_song_part
                && (cur_part.is_some() || prev_song_part.is_some())
            {
                cursor_y += section_extra_gap;
            }
            prev_song_part = cur_part;

            if let Some(&(b_ms, e_ms, before_idx, right_align)) =
                detected_interludes.get(interlude_cursor)
                && before_idx == idx
            {
                self.interludes.push(InterludeLayout {
                    begin_ms: b_ms,
                    end_ms: e_ms,
                    y_top: cursor_y,
                    height: INTERLUDE_SLOT_HEIGHT,
                    insert_before_line: before_idx,
                    agent_role_right: right_align,
                });
                cursor_y += INTERLUDE_SLOT_HEIGHT + line_gap * 0.5;
                interlude_cursor += 1;
            }

            let align = match line.agent_role {
                AgentRole::Secondary => pango::Alignment::Right,
                AgentRole::Primary | AgentRole::Other(_) => pango::Alignment::Left,
            };

            let has_main_text = !line.text.trim().is_empty();
            let main_layout =
                build_pango_layout(pango_ctx, &line.text, &main_desc, align, content_w);
            let main_h = if has_main_text {
                let (_, main_logical) = main_layout.pixel_extents();
                (main_logical.height().max(1)) as f32
            } else {
                0.0
            };
            let main_visual_lines = if has_main_text {
                extract_visual_lines(&main_layout)
            } else {
                Vec::new()
            };
            let main_syllables = if has_main_text && !is_unsynced {
                map_syllables_to_bytes(&line.text, &line.syllables)
            } else {
                Vec::new()
            };

            let mut local_y = main_h;

            let (bg_layout, bg_display_text, bg_y_offset, bg_h, bg_visual_lines, bg_syllables) =
                if let Some(bg_raw) = line.background_text.as_deref() {
                    let bg_display = normalize_bg_parens(bg_raw);
                    let layout =
                        build_pango_layout(pango_ctx, &bg_display, &bg_desc, align, content_w);
                    let (_, bg_logical) = layout.pixel_extents();
                    let h = (bg_logical.height().max(1)) as f32;
                    let vlines = extract_visual_lines(&layout);
                    let syls = if is_unsynced {
                        Vec::new()
                    } else {
                        map_bg_syllables(&bg_display, bg_raw, &line.background_syllables)
                    };
                    let y_off = if has_main_text { local_y + 8.0 } else { 0.0 };
                    local_y = y_off + h;
                    (Some(layout), Some(bg_display), y_off, h, vlines, syls)
                } else {
                    (None, None, 0.0, 0.0, Vec::new(), Vec::new())
                };

            let mut ink_min_x = content_w;
            let mut ink_max_x = 0.0f32;
            for vl in main_visual_lines.iter().chain(bg_visual_lines.iter()) {
                ink_min_x = ink_min_x.min(vl.x_left);
                ink_max_x = ink_max_x.max(vl.x_left + vl.width);
            }

            let mut sub_layouts = Vec::new();
            if show_translations {
                let sub_gap = (sub_font_px as f32 * 0.38).clamp(6.0, 12.0);
                for (_, trans) in line
                    .transliterations
                    .iter()
                    .take(1)
                    .chain(line.translations.iter().take(1))
                {
                    let sub = build_pango_layout(pango_ctx, trans, &sub_desc, align, content_w);
                    let (_, sub_logical) = sub.pixel_extents();
                    let h = (sub_logical.height().max(1)) as f32;
                    let sub_vlines = extract_visual_lines(&sub);
                    for vl in &sub_vlines {
                        ink_min_x = ink_min_x.min(vl.x_left);
                        ink_max_x = ink_max_x.max(vl.x_left + vl.width);
                    }
                    let y_off = local_y + sub_gap;
                    local_y = y_off + h;
                    sub_layouts.push((sub, y_off));
                }
            }

            let (ink_x_left, ink_width) = if ink_max_x > ink_min_x {
                (
                    ink_min_x.max(0.0),
                    (ink_max_x - ink_min_x.max(0.0)).min(content_w),
                )
            } else {
                (0.0, content_w)
            };

            let prev_end_ms = idx
                .checked_sub(1)
                .map(|p| lyrics.lines[p].end_ms)
                .unwrap_or(0);
            let enter_ms = if is_unsynced {
                line.begin_ms
            } else {
                line.begin_ms
                    .saturating_sub(MAX_EARLY_ENTRY_MS)
                    .max(prev_end_ms.min(line.begin_ms))
            };

            let line_height = (local_y as f64).max(16.0);
            let meta = MeasuredLineMeta {
                line_index: idx,
                begin_ms: line.begin_ms,
                enter_ms,
                end_ms: line.end_ms,
                y_top: cursor_y,
                height: line_height,
                agent_role: line.agent_role.clone(),
            };
            self.metas.push(meta.clone());

            self.lines.push(CachedMeasuredLine {
                meta,
                has_main_text,
                main_text: line.text.clone(),
                main_layout,
                main_y_offset: 0.0,
                main_height: main_h,
                main_visual_lines,
                main_syllables,
                main_cached_syllables: Vec::new(),
                main_syllables_built: false,
                bg_layout,
                bg_display_text,
                bg_y_offset,
                bg_height: bg_h,
                bg_visual_lines,
                bg_syllables,
                bg_cached_syllables: Vec::new(),
                bg_syllables_built: false,
                sub_layouts,
                ink_x_left,
                ink_width,
            });

            cursor_y += line_height + line_gap;
        }

        self.total_height = cursor_y + bottom_pad;
        true
    }

    /// 懒构建单行逐字 Pango 布局（仅对实际进入演唱/淡出期的行执行，零首帧重排卡顿）。
    pub fn ensure_line_syllables(&mut self, pango_ctx: &pango::Context, line_idx: usize) {
        if !self.cached_word_mode {
            return;
        }
        pango_ctx.set_round_glyph_positions(false);
        let Some(line) = self.lines.get_mut(line_idx) else {
            return;
        };
        if !line.main_syllables_built
            && line.has_main_text
            && !line.main_syllables.is_empty()
            && let Some(ref main_desc) = self.main_desc
        {
            line.main_cached_syllables = build_cached_syllables(
                pango_ctx,
                &line.main_text,
                &line.main_layout,
                &line.main_visual_lines,
                &line.main_syllables,
                main_desc,
            );
            line.main_syllables_built = true;
        }
        if !line.bg_syllables_built
            && let (Some(bg_layout), Some(bg_text), Some(bg_desc)) = (
                line.bg_layout.as_ref(),
                line.bg_display_text.as_deref(),
                self.bg_desc.as_ref(),
            )
            && !line.bg_syllables.is_empty()
        {
            line.bg_cached_syllables = build_cached_syllables(
                pango_ctx,
                bg_text,
                bg_layout,
                &line.bg_visual_lines,
                &line.bg_syllables,
                bg_desc,
            );
            line.bg_syllables_built = true;
        }
    }
}

/// 计算无歌词居中占位布局原点与安全裁剪框（避免居中文本在 `logical.x > 0` 时被二次右偏与截断）。
///
/// 返回 `(origin_x, origin_y, [clip_x, clip_y, clip_w, clip_h])`。
pub fn compute_placeholder_geometry(
    viewport_w: f32,
    viewport_h: f32,
    wrap_w: f32,
    logical_x: f32,
    logical_y: f32,
    logical_w: f32,
    logical_h: f32,
) -> (f32, f32, [f32; 4]) {
    let origin_x = ((viewport_w - wrap_w) * 0.5).max(0.0);
    let origin_y = ((viewport_h - logical_h) * 0.5).max(16.0) - logical_y;
    let vis_x = origin_x + logical_x;
    let vis_y = origin_y + logical_y;
    let pad = 24.0;
    let clip_x = (vis_x - pad).max(0.0);
    let clip_y = (vis_y - pad).max(0.0);
    let clip_r = (vis_x + logical_w + pad).min(viewport_w);
    let clip_b = (vis_y + logical_h + pad).min(viewport_h);
    (
        origin_x,
        origin_y,
        [
            clip_x,
            clip_y,
            (clip_r - clip_x).max(0.0),
            (clip_b - clip_y).max(0.0),
        ],
    )
}

/// 探测前奏及句间长间奏（返回 `(begin_ms, end_ms, insert_before_line, align_right)`）。
pub fn detect_interludes(lines: &[LyricLine]) -> Vec<(u64, u64, usize, bool)> {
    let mut out = Vec::new();
    let Some(first) = lines.first() else {
        return out;
    };
    if first.begin_ms >= INTRO_INTERLUDE_MIN_MS {
        out.push((
            0,
            first.begin_ms,
            0,
            first.agent_role == AgentRole::Secondary,
        ));
    }
    for i in 0..lines.len().saturating_sub(1) {
        let cur_end = lines[i].end_ms;
        let next_begin = lines[i + 1].begin_ms;
        if next_begin.saturating_sub(cur_end) >= MID_INTERLUDE_MIN_GAP_MS {
            out.push((
                cur_end,
                next_begin,
                i + 1,
                lines[i + 1].agent_role == AgentRole::Secondary,
            ));
        }
    }
    out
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
    let scale = pango::SCALE as f32;
    loop {
        let Some(line) = iter.line_readonly() else {
            break;
        };
        let (_, logical) = iter.line_extents();
        let baseline_y = (iter.baseline() as f32) / scale;
        let start = line.start_index().max(0) as usize;
        let len = line.length().max(0) as usize;
        out.push(VisualLineMetrics {
            x_left: (logical.x() as f32) / scale,
            y_top: (logical.y() as f32) / scale,
            width: ((logical.width() as f32) / scale).max(1.0),
            height: ((logical.height() as f32) / scale).max(1.0),
            baseline_y,
            byte_start: start,
            byte_end: start + len,
        });
        if !iter.next_line() {
            break;
        }
    }
    out
}

fn build_cached_syllables(
    pango_ctx: &pango::Context,
    full_text: &str,
    full_layout: &pango::Layout,
    visual_lines: &[VisualLineMetrics],
    syllables: &[SyllableByteSpan],
    font_desc: &pango::FontDescription,
) -> Vec<CachedSyllable> {
    pango_ctx.set_round_glyph_positions(false);
    let mut out = Vec::with_capacity(syllables.len());
    let scale = pango::SCALE as f32;
    let pango_lines = full_layout.lines_readonly();
    let last_syl_idx = syllables
        .iter()
        .rposition(|s| {
            s.byte_end > s.byte_start
                && s.byte_end <= full_text.len()
                && full_text.is_char_boundary(s.byte_start)
                && full_text.is_char_boundary(s.byte_end)
                && !full_text[s.byte_start..s.byte_end].trim().is_empty()
        })
        .unwrap_or(usize::MAX);

    for (syl_idx, syl) in syllables.iter().enumerate() {
        if syl.byte_end <= syl.byte_start || syl.byte_end > full_text.len() {
            continue;
        }
        let is_last_in_line = syl_idx == last_syl_idx;
        let syl_dur_ms = syl.end_ms.saturating_sub(syl.begin_ms);
        let syl_is_emphasized = if full_text.is_char_boundary(syl.byte_start)
            && full_text.is_char_boundary(syl.byte_end)
        {
            should_emphasize_syllable(&full_text[syl.byte_start..syl.byte_end], syl_dur_ms)
        } else {
            false
        };
        for vline in visual_lines {
            if syl.byte_end <= vline.byte_start || syl.byte_start >= vline.byte_end {
                continue;
            }
            let c_start = syl.byte_start.max(vline.byte_start);
            let c_end = syl.byte_end.min(vline.byte_end);
            if c_end <= c_start
                || !full_text.is_char_boundary(c_start)
                || !full_text.is_char_boundary(c_end)
            {
                continue;
            }
            let Some(p_line) = pango_lines.iter().find(|pl| {
                let s = pl.start_index().max(0) as usize;
                let e = s + pl.length().max(0) as usize;
                s == vline.byte_start && e == vline.byte_end
            }) else {
                continue;
            };
            let x0 = vline.x_left + (p_line.index_to_x(c_start as i32, false) as f32) / scale;
            let x1 = vline.x_left + (p_line.index_to_x(c_end as i32, false) as f32) / scale;
            let x_left = x0.min(x1);
            let width = (x1 - x0).abs().max(1.0);

            let syl_layout = pango::Layout::new(pango_ctx);
            syl_layout.set_font_description(Some(font_desc));
            syl_layout.set_width(-1);
            syl_layout.set_text(&full_text[c_start..c_end]);
            let (_, syl_logical) = syl_layout.extents();
            let syl_baseline = (syl_layout.iter().baseline() as f32) / scale;
            let height = ((syl_logical.height() as f32) / scale).max(1.0);
            let y_top = vline.baseline_y - syl_baseline;

            out.push(CachedSyllable {
                layout: syl_layout,
                x_left,
                y_top,
                width,
                height,
                begin_ms: syl.begin_ms,
                end_ms: syl.end_ms,
                is_emphasized: syl_is_emphasized,
                is_last_in_line,
            });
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

/// 计算指定视觉行上的渐进扫光 X 坐标（含唱完保持 & 平滑淡出期全行保持高亮）。
#[allow(clippy::too_many_arguments)]
pub fn compute_visual_line_sweep_x(
    layout: &pango::Layout,
    vline: &VisualLineMetrics,
    syllables: &[SyllableByteSpan],
    effective_ms: i64,
    timing_mode: LyricsTimingMode,
    line_begin_ms: u64,
    line_end_ms: u64,
    hold_or_fading: bool,
) -> VisualLineFill {
    if hold_or_fading && effective_ms >= line_end_ms as i64 {
        return VisualLineFill::SolidActive;
    }

    if timing_mode != LyricsTimingMode::Word || syllables.is_empty() {
        let active = hold_or_fading
            || (effective_ms >= line_begin_ms as i64 && effective_ms <= line_end_ms as i64);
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
        let active = hold_or_fading
            || (effective_ms >= line_begin_ms as i64 && effective_ms <= line_end_ms as i64);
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
        for _ in 0..400 {
            spring.step(dt);
        }
        assert!(
            spring.is_settled(),
            "spring (mass=1, damping=15, stiffness=100) should settle smoothly: {spring:?}"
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
    fn line_animation_fades_deterministically_in_350ms_after_line_end_or_switch() {
        let metas = vec![
            MeasuredLineMeta {
                line_index: 0,
                begin_ms: 1_000,
                enter_ms: 0,
                end_ms: 3_000,
                y_top: 200.0,
                height: 44.0,
                agent_role: AgentRole::Primary,
            },
            MeasuredLineMeta {
                line_index: 1,
                begin_ms: 3_600,
                enter_ms: 3_000,
                end_ms: 6_500,
                y_top: 272.0,
                height: 44.0,
                agent_role: AgentRole::Primary,
            },
        ];
        let mut bank = LineAnimationBank::default();

        // 在第 0 句演唱区间内（2500ms）第 0 句完整高亮，第 1 句未高亮
        bank.update_targets(
            &metas,
            LyricsTimingMode::Word,
            2_500,
            0.0,
            0,
            false,
            false,
            false,
            None,
            true,
            false,
        );
        assert_eq!(bank.lines[0].highlight_alpha, 1.0);
        assert_eq!(bank.lines[0].scale, ACTIVE_LINE_SCALE);
        assert_eq!(bank.lines[1].highlight_alpha, 0.0);
        assert_eq!(bank.lines[1].scale, INACTIVE_LINE_SCALE);

        // 第 0 句结束（3001ms，即使第 1 句尚未到 3600ms）立刻进入确定性 350ms 平滑淡出
        bank.update_targets(
            &metas,
            LyricsTimingMode::Word,
            3_001,
            72.0,
            1,
            false,
            false,
            true,
            Some(0),
            false,
            false,
        );
        assert_eq!(bank.lines[1].stagger_delay_secs, 0.0);
        assert!(bank.lines[0].stagger_delay_secs > 0.03);

        // 推进 175ms（42 帧 @ 240Hz）：第 0 句在 350ms 淡出中段平滑下降，悬停底色平滑渐显
        for _ in 0..42 {
            bank.step(1.0 / 240.0);
        }
        assert!(
            bank.lines[0].highlight_alpha > 0.15 && bank.lines[0].highlight_alpha < 0.55,
            "line 0 should fade smoothly at ~175ms of 350ms ease-out, got {}",
            bank.lines[0].highlight_alpha
        );
        assert!(bank.lines[0].hover_alpha > 0.85 && bank.lines[0].hover_alpha <= 1.0);

        // 推进另外 175ms（总计 350ms）：第 0 句严格归零
        for _ in 0..42 {
            bank.step(1.0 / 240.0);
        }
        assert_eq!(bank.lines[0].highlight_alpha, 0.0);

        // 第 1 句开始（3600ms）后推进至收敛：第 1 句缩放弹簧趋近 1.0
        bank.update_targets(
            &metas,
            LyricsTimingMode::Word,
            3_600,
            72.0,
            1,
            false,
            false,
            true,
            Some(0),
            false,
            false,
        );
        for _ in 0..360 {
            bank.step(1.0 / 240.0);
        }
        assert_eq!(bank.lines[0].highlight_alpha, 0.0);
        assert!((bank.lines[1].scale - ACTIVE_LINE_SCALE).abs() < 0.002);
        assert!(bank.is_settled());
    }

    #[test]
    fn amll_word_float_regular_and_emphasized_curves() {
        // 常规短词（dur=300ms -> AMLL 最小 1000ms，ease-out 升至 -0.05em，背景人声 2x = -0.10em）
        assert!(!should_emphasize_syllable("hi", 300));
        let m0 = compute_amll_word_float(1_000, 1_300, 1_000.0, 48.0, 1.0, false, false, false);
        let m_mid = compute_amll_word_float(1_000, 1_300, 1_400.0, 48.0, 1.0, false, false, false);
        let m_end = compute_amll_word_float(1_000, 1_300, 2_000.0, 48.0, 1.0, false, false, false);
        let m_bg = compute_amll_word_float(1_000, 1_300, 2_000.0, 48.0, 1.0, true, false, false);
        assert_eq!(m0.lift_y_px, 0.0);
        assert_eq!(m0.scale, 1.0);
        assert!(m_mid.lift_y_px < 0.0 && m_mid.lift_y_px > m_end.lift_y_px);
        assert!((m_end.lift_y_px - (-48.0 * 0.05)).abs() < 0.02);
        assert!((m_bg.lift_y_px - (-48.0 * 0.10)).abs() < 0.02);

        // 强调词判定（CJK >= 1000ms，非 CJK 需 >= 1000ms 且 2..=7 字符）
        assert!(should_emphasize_syllable("星", 1_200));
        assert!(should_emphasize_syllable("bright", 1_500));
        assert!(!should_emphasize_syllable("a", 1_500));
        assert!(!should_emphasize_syllable("extraordinary", 1_500));

        // 强调词抛物线上浮 + 脉冲缩放 + 辉光增益，且句末词增强
        let emp_mid = compute_amll_word_float(1_000, 2_600, 1_800.0, 48.0, 1.0, false, true, false);
        let emp_end = compute_amll_word_float(1_000, 2_600, 4_000.0, 48.0, 1.0, false, true, false);
        let emp_last = compute_amll_word_float(1_000, 2_600, 1_800.0, 48.0, 1.0, false, true, true);
        assert!(emp_mid.lift_y_px < emp_end.lift_y_px);
        assert!(emp_mid.scale > 1.0);
        assert!(emp_mid.glow_boost > 0.0);
        assert!(emp_last.glow_boost > emp_mid.glow_boost);
        assert!((emp_end.lift_y_px - (-48.0 * 0.05)).abs() < 0.05);
    }

    #[test]
    fn amll_interlude_dots_breathe_sequential_charge_and_elastic_exit() {
        // 8s 句间间奏：0..500ms 入场缓冲，500..7000ms 主呼吸与三点依次充能，7000..8000ms 弹性退场
        let mid_slot = InterludeLayout {
            begin_ms: 10_000,
            end_ms: 18_000,
            y_top: 100.0,
            height: 34.0,
            insert_before_line: 2,
            agent_role_right: false,
        };

        // 500ms 缓冲期内透明占位
        let hold = compute_interlude_dots_snapshot(&mid_slot, 10_250.0);
        assert!(hold.is_active);
        assert_eq!(hold.opacity, 0.0);

        // 主阶段早期（internal = 1200ms）：第 1 颗点已明显充能，领先第 2、3 颗
        let early = compute_interlude_dots_snapshot(&mid_slot, 11_700.0);
        assert!(early.is_active);
        assert!((early.opacity - 1.0).abs() < 1e-3);
        assert!(early.scale >= 1.0 && early.scale <= 1.251);
        assert!(early.dot_opacities[0] > early.dot_opacities[1]);
        assert!(early.dot_opacities[1] >= early.dot_opacities[2]);

        // 主阶段中段（internal = 3600ms）：第 1 颗接近满亮，第 2 颗超越第 3 颗
        let middle = compute_interlude_dots_snapshot(&mid_slot, 14_100.0);
        assert!(middle.dot_opacities[0] > 0.85);
        assert!(middle.dot_opacities[1] > middle.dot_opacities[2]);

        // 退场阶段 1（exit_elapsed = 600ms）：整体放大蓄力至接近 1.25 且保持不透明，第 3 颗补亮
        let exit1 = compute_interlude_dots_snapshot(&mid_slot, 17_600.0);
        assert!(exit1.is_active);
        assert!((exit1.opacity - 1.0).abs() < 1e-3);
        assert!(exit1.scale > 1.20 && exit1.scale <= 1.251);
        assert!(exit1.dot_opacities[2] > 0.80);

        // 退场阶段 2（exit_elapsed = 900ms -> 980ms）：按 ease-in 曲线先回落再快速弹性缩小至 0.4 并淡隐
        let exit2_mid = compute_interlude_dots_snapshot(&mid_slot, 17_900.0);
        let exit2_late = compute_interlude_dots_snapshot(&mid_slot, 17_980.0);
        assert!(exit2_mid.is_active);
        assert!(exit2_mid.scale < exit1.scale);
        assert!(exit2_late.scale < 0.8 && exit2_late.scale >= 0.4);
        assert!(exit2_mid.opacity > exit2_late.opacity && exit2_late.opacity > 0.0);

        // 结束后自动隐藏
        let done = compute_interlude_dots_snapshot(&mid_slot, 18_000.0);
        assert!(!done.is_active);
        assert_eq!(done.opacity, 0.0);

        // 前奏（insert_before_line == 0）无 500ms 延迟，立即淡入
        let intro_slot = InterludeLayout {
            begin_ms: 0,
            end_ms: 6_000,
            y_top: 100.0,
            height: 34.0,
            insert_before_line: 0,
            agent_role_right: false,
        };
        let intro_start = compute_interlude_dots_snapshot(&intro_slot, 150.0);
        assert!(intro_start.is_active && intro_start.opacity > 0.5);
    }

    #[test]
    fn workspace_resume_clamps_dt_to_33ms_and_snaps_on_large_gap() {
        assert_eq!(clamp_frame_dt(5.0), MAX_FRAME_DT_SECS);
        assert!((MAX_FRAME_DT_SECS - 0.033).abs() < 1e-9);
        assert_eq!(clamp_frame_dt(0.004), 0.004);
        assert_eq!(clamp_frame_dt(-1.0), 0.0);
        assert_eq!(clamp_frame_dt(f64::NAN), 0.0);

        // <= 0.5s 正常帧间隔绝不误触发 snap
        assert!(!should_snap_on_resume(0.25, Some(0), 6, 0.0, 500.0));
        // > 0.5s 但位置与行数几乎未变（例如短暂停顿）不触发 snap
        assert!(!should_snap_on_resume(2.0, Some(3), 3, 200.0, 210.0));
        // > 0.5s 且跨 >= 2 行或滚动跨度 >= 120px：首帧必须直接 snap
        assert!(should_snap_on_resume(1.8, Some(1), 4, 100.0, 150.0));
        assert!(should_snap_on_resume(0.8, Some(1), 2, 100.0, 260.0));

        // 验证 snap 落地后弹簧与所有行状态立即归位且静止
        let metas: Vec<MeasuredLineMeta> = (0..6)
            .map(|i| MeasuredLineMeta {
                line_index: i,
                begin_ms: (i as u64) * 3_000,
                enter_ms: (i as u64) * 3_000,
                end_ms: (i as u64) * 3_000 + 2_500,
                y_top: 200.0 + (i as f64) * 110.0,
                height: 60.0,
                agent_role: AgentRole::Primary,
            })
            .collect();
        let mut spring = SpringScrollState::default();
        let mut bank = LineAnimationBank::default();
        bank.update_targets(
            &metas,
            LyricsTimingMode::Word,
            500,
            0.0,
            0,
            true,
            false,
            false,
            None,
            true,
            false,
        );

        let target_after_switch = 440.0;
        assert!(should_snap_on_resume(
            6.5,
            Some(0),
            4,
            spring.scroll_y,
            target_after_switch
        ));
        spring.jump_to(target_after_switch);
        bank.update_targets(
            &metas,
            LyricsTimingMode::Word,
            12_500,
            target_after_switch,
            4,
            true,
            false,
            false,
            None,
            true,
            false,
        );
        assert!(spring.is_settled());
        assert!(bank.is_settled());
        assert_eq!(bank.lines[0].highlight_alpha, 0.0);
        assert_eq!(bank.lines[4].highlight_alpha, 1.0);
        assert!((bank.lines[4].y_screen - (metas[4].y_top - target_after_switch)).abs() < 1e-6);
    }

    #[test]
    fn deterministic_350ms_fadeout_is_framerate_and_gap_independent() {
        assert!((HIGHLIGHT_FADEOUT_SECS - 0.35).abs() < 1e-6);
        let metas = vec![
            MeasuredLineMeta {
                line_index: 0,
                begin_ms: 0,
                enter_ms: 0,
                end_ms: 3_000,
                y_top: 100.0,
                height: 48.0,
                agent_role: AgentRole::Primary,
            },
            MeasuredLineMeta {
                line_index: 1,
                begin_ms: 5_800, // 2.8s 句间空隙（非间奏）
                enter_ms: 4_800,
                end_ms: 8_000,
                y_top: 180.0,
                height: 48.0,
                agent_role: AgentRole::Primary,
            },
        ];

        let run_at_hz = |hz: usize| -> (f32, f32) {
            let mut bank = LineAnimationBank::default();
            bank.update_targets(
                &metas,
                LyricsTimingMode::Word,
                2_000,
                0.0,
                0,
                true,
                false,
                false,
                None,
                true,
                false,
            );
            assert_eq!(bank.lines[0].highlight_alpha, 1.0);

            let dt = 1.0 / (hz as f64);
            let half_steps = (0.175 * (hz as f64)).round() as usize;
            let full_steps = (0.350 * (hz as f64)).round() as usize;
            let mut mid_alpha = 0.0;
            for step in 1..=full_steps {
                // 每帧都重复刷新 targets，确认不会重置淡出计时器
                bank.update_targets(
                    &metas,
                    LyricsTimingMode::Word,
                    3_010 + (step as i64) * 4,
                    0.0,
                    0,
                    false,
                    false,
                    false,
                    None,
                    false,
                    false,
                );
                bank.step(dt);
                if step == half_steps {
                    mid_alpha = bank.lines[0].highlight_alpha;
                }
            }
            (mid_alpha, bank.lines[0].highlight_alpha)
        };

        let (mid_240, end_240) = run_at_hz(240);
        let (mid_120, end_120) = run_at_hz(120);
        let (mid_60, end_60) = run_at_hz(60);

        assert!((mid_240 - mid_120).abs() < 0.02);
        assert!((mid_240 - mid_60).abs() < 0.04);
        assert_eq!(end_240, 0.0);
        assert_eq!(end_120, 0.0);
        assert_eq!(end_60, 0.0);
    }

    #[test]
    fn rapid_hover_sweep_preserves_scroll_fadeout_and_converges_cleanly() {
        let metas: Vec<MeasuredLineMeta> = (0..6)
            .map(|i| MeasuredLineMeta {
                line_index: i,
                begin_ms: (i as u64) * 3_000,
                enter_ms: (i as u64) * 3_000,
                end_ms: (i as u64) * 3_000 + 2_500,
                y_top: 100.0 + (i as f64) * 90.0,
                height: 52.0,
                agent_role: AgentRole::Primary,
            })
            .collect();

        let mut bank = LineAnimationBank::default();
        bank.update_targets(
            &metas,
            LyricsTimingMode::Word,
            1_000,
            0.0,
            0,
            true,
            false,
            false,
            None,
            true,
            false,
        );
        // 触发第 0 行 350ms 淡出与第 1 行切行滚动
        bank.update_targets(
            &metas,
            LyricsTimingMode::Word,
            3_100,
            90.0,
            1,
            false,
            false,
            false,
            None,
            false,
            false,
        );
        let target_y_snapshot: Vec<f64> = bank.lines.iter().map(|l| l.target_y).collect();

        // 模拟鼠标在多行之间高频快速扫过
        let sweep_seq = [
            Some(0),
            Some(1),
            Some(2),
            Some(3),
            Some(4),
            Some(5),
            Some(3),
            Some(1),
            None,
            Some(4),
            Some(2),
            Some(0),
        ];
        for hovered in sweep_seq {
            bank.update_hover_targets(false, hovered.is_some(), hovered, false);
            bank.step(1.0 / 240.0);
            for (idx, line) in bank.lines.iter().enumerate() {
                assert_eq!(
                    line.target_y, target_y_snapshot[idx],
                    "hover sweep must not perturb scroll targets"
                );
                assert!(line.hover_alpha.is_finite() && (0.0..=1.0).contains(&line.hover_alpha));
                assert!(
                    line.blur_suppress.is_finite() && (0.0..=1.0).contains(&line.blur_suppress)
                );
                assert!(
                    line.highlight_alpha.is_finite() && (0.0..=1.0).contains(&line.highlight_alpha)
                );
            }
        }

        // 鼠标移出后应平稳收敛，无残留 hover/blur
        bank.update_hover_targets(false, false, None, false);
        for _ in 0..400 {
            bank.step(1.0 / 240.0);
        }
        assert!(bank.is_settled());
        for line in &bank.lines {
            assert_eq!(line.hover_alpha, 0.0);
            assert_eq!(line.blur_suppress, 0.0);
        }
    }

    #[test]
    fn syllable_lift_and_early_entry_anchor_behave_smoothly() {
        let lift_start = compute_syllable_lift_y_f64(1_000, 1_200, 1_030.0, 48.0, 1.0);
        let lift_mid = compute_syllable_lift_y_f64(1_000, 1_200, 1_475.0, 48.0, 1.0);
        let lift_peak = compute_syllable_lift_y_f64(1_000, 1_200, 2_000.0, 48.0, 1.0);
        let lift_fading = compute_syllable_lift_y_f64(1_000, 1_200, 2_200.0, 48.0, 0.5);
        let lift_faded = compute_syllable_lift_y_f64(1_000, 1_200, 2_500.0, 48.0, 0.0);
        // 起唱 30ms 内零硬跳，短音节也以 ~950ms AMLL 曲线柔和缓动抬升
        assert!(lift_start < 0.0 && lift_start > -0.3);
        assert!(lift_mid < lift_start && lift_peak <= lift_mid);
        assert!((-3.6..=-1.8).contains(&lift_peak));
        assert!(lift_fading < 0.0 && lift_fading > lift_peak);
        assert_eq!(lift_faded, 0.0);

        let metas = vec![
            MeasuredLineMeta {
                line_index: 0,
                begin_ms: 1_000,
                enter_ms: 0,
                end_ms: 3_000,
                y_top: 100.0,
                height: 60.0,
                agent_role: AgentRole::Primary,
            },
            MeasuredLineMeta {
                line_index: 1,
                begin_ms: 5_000,
                enter_ms: 4_000,
                end_ms: 8_000,
                y_top: 300.0,
                height: 60.0,
                agent_role: AgentRole::Primary,
            },
        ];
        // 4200ms 时提前 <= 1s 进入第 1 行滚动聚焦，同时第 1 行正文高亮仍等待 5000ms
        assert_eq!(compute_scroll_focus_index(&metas, 4_200), Some(1));
        let scroll = compute_target_scroll_y(&metas, 1, 1_000.0, 2_000.0);
        // focus.center_y = 330, anchor = 1000 * 0.35 = 350 -> clamped to 0.0
        assert_eq!(scroll, 0.0);
    }

    #[test]
    fn detects_intro_and_mid_interludes_with_fade_envelope() {
        let dummy_line = |begin_ms: u64, end_ms: u64| LyricLine {
            key: None,
            begin_ms,
            end_ms,
            agent_id: None,
            agent_role: AgentRole::Primary,
            song_part: None,
            text: "line".to_string(),
            syllables: Vec::new(),
            background_text: None,
            background_syllables: Vec::new(),
            translations: Vec::new(),
            transliterations: Vec::new(),
        };
        let lyrics = [
            dummy_line(5_000, 8_000),
            dummy_line(8_300, 11_000),
            dummy_line(17_000, 20_000),
        ];
        let detected = detect_interludes(&lyrics);
        assert_eq!(detected.len(), 2);
        assert_eq!(detected[0], (0, 5_000, 0, false));
        assert_eq!(detected[1], (11_000, 17_000, 2, false));

        let layouts: Vec<InterludeLayout> = detected
            .into_iter()
            .map(|(b, e, idx, r)| InterludeLayout {
                begin_ms: b,
                end_ms: e,
                y_top: 100.0,
                height: 34.0,
                insert_before_line: idx,
                agent_role_right: r,
            })
            .collect();

        let (slot_idx, progress, alpha) =
            compute_active_interlude(&layouts, 14_000).expect("mid interlude active");
        assert_eq!(slot_idx, 1);
        assert!((progress - 0.5).abs() < 1e-4);
        assert!((alpha - 1.0).abs() < 1e-4);
        assert!(compute_active_interlude(&layouts, 9_000).is_none());
    }

    #[test]
    fn hit_testing_maps_viewport_y_and_scroll_to_line_begin_ms() {
        let lines = vec![
            MeasuredLineMeta {
                line_index: 0,
                begin_ms: 1_000,
                enter_ms: 0,
                end_ms: 4_000,
                y_top: 100.0,
                height: 40.0,
                agent_role: AgentRole::Primary,
            },
            MeasuredLineMeta {
                line_index: 1,
                begin_ms: 4_500,
                enter_ms: 4_000,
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
        assert_eq!(
            hit_test_line(&lines, 100.0, 80.0),
            Some(HitTestResult {
                line_index: 1,
                begin_ms: 4_500
            })
        );
        assert_eq!(hit_test_line(&lines, 150.0, 0.0), None);
    }

    #[test]
    fn clock_tracker_handles_generation_jumps_and_pause_freeze() {
        let store = AtomicClockStore::new();
        let mut tracker = ClockTracker::default();

        let (ms0, changed0) = tracker.sample(&store, 1_000_000_000, 0);
        assert_eq!(ms0, 0);
        assert!(!changed0);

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
            tracker.record(i as f64 * 0.02);
        }
        let stats = tracker.stats();
        assert_eq!(stats.count, 100);
        assert!((stats.avg_ms - 1.01).abs() < 0.001);
        assert!((stats.p95_ms - 1.90).abs() < 0.03);
        assert!((stats.p99_ms - 1.98).abs() < 0.03);
        assert!((stats.max_ms - 2.00).abs() < 0.001);
        assert!(!stats.blur_downgraded);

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

    #[test]
    fn clock_tracker_pll_smooths_quantum_steps_and_snaps_on_generation() {
        let store = AtomicClockStore::new();
        let mut tracker = ClockTracker::default();
        store.publish(AudioClockSnapshot {
            generation: 1,
            logical_base_pts_ns: 1_000_000_000,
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
        let (t0, ch0) = tracker.sample_smooth(&store, 1_000_000_000, 0, 1.0 / 240.0);
        assert!(ch0);
        assert!((t0 - 1_000.0).abs() < 0.01);

        // 模拟帧时间略早于 pw_now_ns 导致的负差值抖动：PLL 必须保持 240Hz 单调顺滑前推而非回退卡死
        let (t1, ch1) = tracker.sample_smooth(&store, 998_000_000, 0, 1.0 / 240.0);
        assert!(!ch1);
        assert!(t1 > t0 && t1 <= t0 + 10.0);

        // 模拟 20ms PipeWire 量子跳变，PLL 持续单调递增
        let (t2, _) = tracker.sample_smooth(&store, 1_020_000_000, 0, 1.0 / 240.0);
        assert!(t2 > t1);

        // 模拟新曲目 generation 递增与归零：必须瞬间重置，绝不拖延残余毫秒
        store.publish(AudioClockSnapshot {
            generation: 2,
            logical_base_pts_ns: 0,
            pw_base_ticks: 0,
            pw_now_ns: 1_050_000_000,
            pw_delay_ns: 0,
            pw_ticks: 0,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: false,
        });
        let (t3, ch3) = tracker.sample_smooth(&store, 1_060_000_000, 0, 1.0 / 240.0);
        assert!(ch3);
        assert_eq!(t3, 0.0);
    }

    #[test]
    fn placeholder_geometry_centers_glyphs_without_double_offset_or_clipping() {
        let (origin_x, origin_y, clip) =
            compute_placeholder_geometry(1200.0, 800.0, 1152.0, 420.0, 0.0, 312.0, 64.0);
        let vis_left = origin_x + 420.0;
        let vis_right = vis_left + 312.0;
        let center_x = (vis_left + vis_right) * 0.5;
        assert!((center_x - 600.0).abs() < 0.01);
        assert!(origin_y > 300.0 && origin_y < 400.0);
        assert!(vis_left >= clip[0]);
        assert!(vis_right <= clip[0] + clip[2]);
    }
}
