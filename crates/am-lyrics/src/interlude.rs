//! AMLL 间奏呼吸三点状态机（`breathe` / `fallback-hold` / 退场蓄力缩隐）。
//!
//! 1:1 移植自 `/tmp/amll-ref/packages/core/src/lyric-player/base/interlude-dots.ts`。

use crate::spring::{POS_Y_DEFAULT, Spring};

const DOT3_TRAILING_MS: f64 = 750.0;
const EXIT_PHASE1_MS: f64 = 750.0;
const EXIT_PHASE2_MS: f64 = 250.0;
const EXIT_TOTAL_MS: f64 = EXIT_PHASE1_MS + EXIT_PHASE2_MS;
const EXIT_FADE_MS: f64 = 250.0;
const DISMISS_FADE_MS: f64 = 150.0;

const ENTER_HOLD_MS: f64 = 500.0;
const ENTER_FADE_MS: f64 = 180.0;
const DOT_ENTER_FADE_MS: f64 = 750.0;
const DOT_ENTER_STAGGER_MS: f64 = 80.0;
const DOT_ENTER_TOTAL_MS: f64 = 2.0 * DOT_ENTER_STAGGER_MS + DOT_ENTER_FADE_MS; // 910ms

const BREATHE_BASE_PERIOD_MS: f64 = 4_000.0;
const FALLBACK_HOLD_THRESHOLD_MS: f64 = 3_000.0;
const BREATHE_MAX_SCALE: f64 = 1.25;
const BREATHE_MIN_SCALE: f64 = 0.4;

const DOT_INACTIVE_OPACITY: f64 = 0.2;
const DOT_ACTIVE_OPACITY: f64 = 0.9;

/// 精确的三次贝塞尔缓动求值（牛顿迭代 + 二分兜底，等价于 `bezier-easing`）。
#[must_use]
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }

    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;

    let sample_x = |t: f64| ((ax * t + bx) * t + cx) * t;
    let sample_dx = |t: f64| (3.0 * ax * t + 2.0 * bx) * t + cx;

    let mut t = x;
    for _ in 0..6 {
        let err = sample_x(t) - x;
        if err.abs() < 1e-6 {
            break;
        }
        let d = sample_dx(t);
        if d.abs() < 1e-6 {
            break;
        }
        t = (t - err / d).clamp(0.0, 1.0);
    }

    if (sample_x(t) - x).abs() > 1e-5 {
        let mut lo = 0.0;
        let mut hi = 1.0;
        t = x;
        for _ in 0..16 {
            let v = sample_x(t);
            if (v - x).abs() < 1e-6 {
                break;
            }
            if v < x {
                lo = t;
            } else {
                hi = t;
            }
            t = 0.5 * (lo + hi);
        }
    }

    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;
    ((ay * t + by) * t + cy) * t
}

#[inline]
fn lighting_easing(t: f64) -> f64 {
    cubic_bezier(0.56, 0.01, 0.45, 1.0, t)
}

#[inline]
fn enter_fade_easing(t: f64) -> f64 {
    cubic_bezier(0.59, 0.02, 0.07, 1.0, t)
}

#[inline]
fn exit_phase1_easing(t: f64) -> f64 {
    cubic_bezier(0.14, 0.06, 0.25, 1.0, t)
}

#[inline]
fn exit_phase2_easing(t: f64) -> f64 {
    cubic_bezier(0.29, 0.03, 1.0, 0.38, t)
}

#[inline]
fn exit_fade_easing(t: f64) -> f64 {
    cubic_bezier(0.43, 0.08, 0.83, 0.31, t)
}

/// 间奏点单帧视觉快照（`base/interlude-dots.ts:11-31`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InterludeDotsSnapshot {
    pub is_active: bool,
    pub dot_opacities: [f32; 3],
    pub scale: f32,
    pub opacity: f32,
}

impl Default for InterludeDotsSnapshot {
    fn default() -> Self {
        Self::HIDDEN
    }
}

impl InterludeDotsSnapshot {
    pub const HIDDEN: Self = Self {
        is_active: false,
        dot_opacities: [0.0, 0.0, 0.0],
        scale: 1.0,
        opacity: 0.0,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterludePhase {
    Idle,
    Performing,
    Fading,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PerformingMode {
    Breathe,
    FallbackHold,
}

/// AMLL 间奏呼吸三点状态机。
#[derive(Debug, Clone)]
pub struct InterludeDotsState {
    pub pos_y: Spring,
    left: f64,
    top: f64,
    should_snap_pos_y: bool,
    current_time_ms: f64,
    playing: bool,
    phase: InterludePhase,
    mode: PerformingMode,
    fade_elapsed_ms: f64,
    fade_initial_opacity: f64,
    start_ms: u64,
    end_ms: u64,
    anchor_time_ms: f64,
    delay_end_ms: f64,
    body_end_ms: f64,
    total_end_ms: f64,
    breathe_period_ms: f64,
    segment_ms: f64,
    dot3_duration_ms: f64,
    dot3_target: f64,
    snapshot: InterludeDotsSnapshot,
}

impl Default for InterludeDotsState {
    fn default() -> Self {
        Self {
            pos_y: Spring::new(0.0, POS_Y_DEFAULT),
            left: 0.0,
            top: 0.0,
            should_snap_pos_y: true,
            current_time_ms: 0.0,
            playing: true,
            phase: InterludePhase::Idle,
            mode: PerformingMode::Breathe,
            fade_elapsed_ms: 0.0,
            fade_initial_opacity: 0.0,
            start_ms: 0,
            end_ms: 0,
            anchor_time_ms: 0.0,
            delay_end_ms: 0.0,
            body_end_ms: 0.0,
            total_end_ms: 0.0,
            breathe_period_ms: BREATHE_BASE_PERIOD_MS,
            segment_ms: 0.0,
            dot3_duration_ms: 0.0,
            dot3_target: 0.0,
            snapshot: InterludeDotsSnapshot::HIDDEN,
        }
    }
}

impl InterludeDotsState {
    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.phase != InterludePhase::Idle || self.pos_y.is_moving()
    }

    #[must_use]
    pub fn snapshot(&self) -> InterludeDotsSnapshot {
        self.snapshot
    }

    #[must_use]
    pub fn left(&self) -> f64 {
        self.left
    }

    #[must_use]
    pub fn current_y(&self) -> f64 {
        self.pos_y.position()
    }

    pub fn set_interlude(
        &mut self,
        start_ms: u64,
        end_ms: u64,
        current_time_ms: f64,
        force_reset: bool,
        anchor_line_index: isize,
    ) -> bool {
        let same_interval = self.start_ms == start_ms && self.end_ms == end_ms;
        if !force_reset && same_interval && self.phase != InterludePhase::Fading {
            return self.phase == InterludePhase::Performing;
        }

        if self.phase == InterludePhase::Fading {
            self.phase = InterludePhase::Idle;
        }
        self.start_ms = start_ms;
        self.end_ms = end_ms;
        self.current_time_ms = current_time_ms;

        if force_reset {
            self.anchor_time_ms = current_time_ms;
            self.delay_end_ms = ENTER_HOLD_MS;
        } else {
            self.anchor_time_ms = start_ms as f64;
            self.delay_end_ms = if anchor_line_index == -1 {
                0.0
            } else {
                ENTER_HOLD_MS
            };
        }

        let remaining_ms = ((end_ms as f64) - self.anchor_time_ms).max(0.0);
        let body_ms = remaining_ms - self.delay_end_ms - EXIT_TOTAL_MS;

        if body_ms < DOT_ENTER_TOTAL_MS {
            self.hide_performance();
            return false;
        }

        self.body_end_ms = self.delay_end_ms + body_ms;
        self.total_end_ms = self.body_end_ms + EXIT_TOTAL_MS;

        if body_ms < FALLBACK_HOLD_THRESHOLD_MS {
            self.mode = PerformingMode::FallbackHold;
            self.dot3_target = 1.0;
        } else {
            self.mode = PerformingMode::Breathe;
            let breathe_cycles = (body_ms / BREATHE_BASE_PERIOD_MS).floor().max(1.0);
            self.breathe_period_ms = body_ms / breathe_cycles;
            self.segment_ms = ((body_ms + DOT3_TRAILING_MS) / 3.0).round();
            self.dot3_duration_ms = body_ms - self.segment_ms * 2.0;
            self.dot3_target = if self.segment_ms > 0.0 {
                self.dot3_duration_ms / self.segment_ms
            } else {
                1.0
            };
        }

        self.phase = InterludePhase::Performing;
        self.should_snap_pos_y = true;
        true
    }

    pub fn clear_interlude(&mut self, immediate: bool) {
        self.start_ms = 0;
        self.end_ms = 0;
        self.dismiss(immediate);
    }

    pub fn dismiss(&mut self, immediate: bool) {
        if self.phase == InterludePhase::Idle {
            return;
        }
        if immediate || !self.playing {
            self.hide_performance();
            return;
        }
        if self.phase == InterludePhase::Fading {
            return;
        }
        if self.snapshot.opacity <= 0.0 {
            self.hide_performance();
            return;
        }
        self.fade_elapsed_ms = 0.0;
        self.fade_initial_opacity = f64::from(self.snapshot.opacity);
        self.phase = InterludePhase::Fading;
    }

    pub fn set_transform(&mut self, left: f64, top: f64, immediate: bool) {
        self.left = left;
        self.top = top;

        let should_animate =
            !immediate && self.phase != InterludePhase::Idle && !self.should_snap_pos_y;
        if should_animate {
            self.pos_y.set_target(top, 0.0);
        } else {
            self.should_snap_pos_y = false;
            self.pos_y.set_position(top);
        }
        self.update(0.0);
    }

    pub fn pause(&mut self) {
        self.playing = false;
        if self.phase == InterludePhase::Fading {
            self.hide_performance();
        }
    }

    pub fn resume(&mut self) {
        self.playing = true;
    }

    pub fn sync_clock(&mut self, time_ms: f64) {
        self.current_time_ms = time_ms;
    }

    pub fn update(&mut self, dt_secs: f64) {
        if self.phase == InterludePhase::Idle {
            return;
        }
        let dt_ms = dt_secs * 1_000.0;

        if self.phase == InterludePhase::Fading {
            self.fade_elapsed_ms += dt_ms;
            let progress = (self.fade_elapsed_ms / DISMISS_FADE_MS).clamp(0.0, 1.0);
            if progress >= 1.0 {
                self.hide_performance();
                return;
            }
            self.snapshot.opacity =
                (self.fade_initial_opacity * (1.0 - exit_fade_easing(progress))) as f32;
            self.snapshot.is_active = true;
            self.pos_y.update(dt_secs);
            return;
        }

        if self.playing {
            self.current_time_ms += dt_ms;
        }

        let elapsed_ms = (self.current_time_ms - self.anchor_time_ms).max(0.0);
        self.snapshot = self.resolve_snapshot(elapsed_ms);
        self.pos_y.update(dt_secs);

        if !self.snapshot.is_active {
            self.phase = InterludePhase::Idle;
        }
    }

    fn hide_performance(&mut self) {
        self.phase = InterludePhase::Idle;
        self.snapshot = InterludeDotsSnapshot::HIDDEN;
    }

    fn resolve_snapshot(&self, elapsed_ms: f64) -> InterludeDotsSnapshot {
        if elapsed_ms >= self.total_end_ms {
            return InterludeDotsSnapshot::HIDDEN;
        }
        if elapsed_ms < self.delay_end_ms {
            return InterludeDotsSnapshot {
                is_active: true,
                dot_opacities: [0.0, 0.0, 0.0],
                scale: 1.0,
                opacity: 0.0,
            };
        }

        let internal_ms = elapsed_ms - self.delay_end_ms;
        let enter_op = enter_opacity(internal_ms);

        if elapsed_ms >= self.body_end_ms {
            let exit_elapsed = elapsed_ms - self.body_end_ms;
            let fade_t =
                ((exit_elapsed - (EXIT_TOTAL_MS - EXIT_FADE_MS)) / EXIT_FADE_MS).clamp(0.0, 1.0);
            let opacity = (enter_op * (1.0 - exit_fade_easing(fade_t))) as f32;

            let scale = if exit_elapsed < EXIT_PHASE1_MS {
                1.0 + exit_phase1_easing(exit_elapsed / EXIT_PHASE1_MS) * (BREATHE_MAX_SCALE - 1.0)
            } else {
                let p2 = ((exit_elapsed - EXIT_PHASE1_MS) / EXIT_PHASE2_MS).clamp(0.0, 1.0);
                BREATHE_MAX_SCALE - exit_phase2_easing(p2) * (BREATHE_MAX_SCALE - BREATHE_MIN_SCALE)
            };

            let trailing = (exit_elapsed / DOT3_TRAILING_MS).clamp(0.0, 1.0);
            let f3 = self.dot3_target + (1.0 - self.dot3_target) * trailing;
            return InterludeDotsSnapshot {
                is_active: true,
                dot_opacities: write_dot_opacities(internal_ms, [1.0, 1.0, f3]),
                scale: scale as f32,
                opacity,
            };
        }

        if self.mode == PerformingMode::FallbackHold {
            return InterludeDotsSnapshot {
                is_active: true,
                dot_opacities: write_dot_opacities(internal_ms, [1.0, 1.0, 1.0]),
                scale: 1.0,
                opacity: enter_op as f32,
            };
        }

        let cycle_t = (internal_ms % self.breathe_period_ms) / self.breathe_period_ms;
        let progress = breathing_progress(cycle_t);
        let scale = if progress <= 0.5 {
            1.0 + (progress / 0.5) * (BREATHE_MAX_SCALE - 1.0)
        } else {
            BREATHE_MAX_SCALE - ((progress - 0.5) / 0.5) * (BREATHE_MAX_SCALE - 1.0)
        };

        let f0 = compute_dot_fraction(0.0, self.segment_ms, internal_ms, 1.0);
        let f1 = compute_dot_fraction(self.segment_ms, self.segment_ms, internal_ms, 1.0);
        let f2 = compute_dot_fraction(
            self.segment_ms * 2.0,
            self.dot3_duration_ms,
            internal_ms,
            self.dot3_target,
        );

        InterludeDotsSnapshot {
            is_active: true,
            dot_opacities: write_dot_opacities(internal_ms, [f0, f1, f2]),
            scale: scale as f32,
            opacity: enter_op as f32,
        }
    }
}

#[inline]
fn breathing_progress(t: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let angle = 4.0 * std::f64::consts::PI * t;
    let (s, c) = angle.sin_cos();
    t - 0.084 * s + 0.008 * (1.0 - c) + 0.0046 * s * (c - s)
}

#[inline]
fn dot_opacity(fraction: f64) -> f64 {
    DOT_INACTIVE_OPACITY + (DOT_ACTIVE_OPACITY - DOT_INACTIVE_OPACITY) * fraction.clamp(0.0, 1.0)
}

#[inline]
fn enter_opacity(internal_ms: f64) -> f64 {
    enter_fade_easing((internal_ms / ENTER_FADE_MS).clamp(0.0, 1.0))
}

#[inline]
fn dot_enter_alpha(index: usize, internal_ms: f64) -> f64 {
    let t =
        ((internal_ms - (index as f64) * DOT_ENTER_STAGGER_MS) / DOT_ENTER_FADE_MS).clamp(0.0, 1.0);
    t * t
}

#[inline]
fn write_dot_opacities(internal_ms: f64, fractions: [f64; 3]) -> [f32; 3] {
    [
        (dot_opacity(fractions[0]) * dot_enter_alpha(0, internal_ms)) as f32,
        (dot_opacity(fractions[1]) * dot_enter_alpha(1, internal_ms)) as f32,
        (dot_opacity(fractions[2]) * dot_enter_alpha(2, internal_ms)) as f32,
    ]
}

#[inline]
fn compute_dot_fraction(start_delay: f64, duration: f64, internal_ms: f64, target: f64) -> f64 {
    if internal_ms <= start_delay || duration <= 0.0 {
        return 0.0;
    }
    let local_t = ((internal_ms - start_delay) / duration).clamp(0.0, 1.0);
    lighting_easing(local_t) * target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_when_body_shorter_than_enter_total() {
        let mut dots = InterludeDotsState::default();
        // 1910ms - 500ms hold - 1000ms exit = 410ms < 910ms
        assert!(!dots.set_interlude(10_000, 11_910, 10_000.0, false, 0));
        assert!(!dots.snapshot().is_active);
    }

    #[test]
    fn fallback_hold_keeps_scale_1_and_staggers_dots() {
        let mut dots = InterludeDotsState::default();
        // intro (-1 => 0 hold): 3500ms - 1000ms exit = 2500ms (< 3000ms => fallback-hold)
        assert!(dots.set_interlude(0, 3_500, 0.0, false, -1));
        dots.sync_clock(500.0);
        dots.update(0.0);
        let snap = dots.snapshot();
        assert!(snap.is_active);
        assert!((snap.scale - 1.0).abs() < 1e-5);
        assert!(snap.dot_opacities[0] > snap.dot_opacities[1]);
        assert!(snap.dot_opacities[1] > snap.dot_opacities[2]);
    }

    #[test]
    fn breathe_mode_charges_three_dots_and_executes_exit_phases() {
        let mut dots = InterludeDotsState::default();
        // 8s interlude after line 0 => 500ms hold + 6500ms body + 1000ms exit
        assert!(dots.set_interlude(10_000, 18_000, 10_000.0, false, 0));

        // 10_200ms: still in 500ms enter hold -> opacity 0
        dots.sync_clock(10_200.0);
        dots.update(0.0);
        assert_eq!(dots.snapshot().opacity, 0.0);

        // Midway through body: dot0 charged, dot2 still charging
        dots.sync_clock(13_500.0);
        dots.update(0.0);
        let mid = dots.snapshot();
        assert!(mid.opacity > 0.99);
        assert!(mid.dot_opacities[0] > 0.85);
        assert!(mid.dot_opacities[0] > mid.dot_opacities[2]);
        assert!((1.0..=1.25).contains(&mid.scale));

        // Exit phase 1 peak (~17_700ms): scale approaches 1.25
        dots.sync_clock(17_700.0);
        dots.update(0.0);
        assert!(dots.snapshot().scale > 1.15);

        // Exit phase 2 near end (17_950ms): shrinks below 1.0 and fades
        dots.sync_clock(17_950.0);
        dots.update(0.0);
        assert!(dots.snapshot().scale < 1.0);
        assert!(dots.snapshot().opacity < 0.6);

        // Past end
        dots.sync_clock(18_010.0);
        dots.update(0.0);
        assert!(!dots.snapshot().is_active);
    }

    #[test]
    fn dismiss_fades_out_within_150ms() {
        let mut dots = InterludeDotsState::default();
        assert!(dots.set_interlude(0, 10_000, 0.0, false, -1));
        dots.sync_clock(2_000.0);
        dots.update(0.0);
        assert!(dots.snapshot().opacity > 0.9);

        dots.dismiss(false);
        dots.update(0.075);
        assert!(dots.snapshot().is_active);
        assert!(dots.snapshot().opacity > 0.1 && dots.snapshot().opacity < 0.9);

        dots.update(0.08);
        assert!(!dots.snapshot().is_active);
    }
}
