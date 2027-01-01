//! 无锁音频时钟外推追踪器、自动跳转探测与 240Hz 帧耗时遥测看门狗。
//!
//! 整合 `am_core::AudioClockReader`、`SeekDetector`（`/tmp/amll-ref/.../seek-detector.ts`）
//! 与 `FrameLatencyTracker`（`TARGET_RENDER_MS = 2.5ms`、`TARGET_FRAME_BUDGET_MS = 4.167ms`）。

use std::collections::VecDeque;

use am_core::clock::MAX_EXTRAPOLATION_DELTA_NS;
use am_core::{AudioClockReader, AudioClockSnapshot};

/// 240Hz 单帧总预算（1000 ms / 240 ≈ 4.167 ms）。
pub const TARGET_FRAME_BUDGET_MS: f64 = 4.167;
/// `LyricsView::snapshot` 目标渲染耗时（`PLAN.md §3.6`）。
pub const TARGET_RENDER_MS: f64 = 2.5;
/// 连续帧超时降级非聚焦模糊的门槛（`PLAN.md §3.6`）。
pub const BLUR_DOWNGRADE_THRESHOLD_MS: f64 = 3.5;
/// 单帧物理步进时间钳位上限（`<= 33ms`，防止切帧或挂起恢复瞬间弹簧过冲）。
pub const MAX_FRAME_DT_SECS: f64 = 0.033;
/// 切工作区 / 锁屏唤醒后直接瞬时吸附的间隔阈值（350ms）。
pub const RESUME_SNAP_GAP_SECS: f64 = 0.35;

/// 帧渲染耗时统计快照（冻结公开契约结构体）。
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
    consecutive_blur_recoveries: u32,
    blur_downgraded: bool,
}

impl Default for FrameLatencyTracker {
    fn default() -> Self {
        Self::new(2048)
    }
}

impl FrameLatencyTracker {
    #[must_use]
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
            consecutive_blur_recoveries: 0,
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
        self.total_count = self.total_count.saturating_add(1);
        self.total_sum_ms += ms;
        if ms > self.max_ms {
            self.max_ms = ms;
        }
        if ms > TARGET_FRAME_BUDGET_MS {
            self.over_budget_count = self.over_budget_count.saturating_add(1);
        }
        if ms > TARGET_RENDER_MS {
            self.over_target_count = self.over_target_count.saturating_add(1);
        }

        if ms > BLUR_DOWNGRADE_THRESHOLD_MS {
            self.consecutive_blur_overruns = self.consecutive_blur_overruns.saturating_add(1);
            self.consecutive_blur_recoveries = 0;
            if self.consecutive_blur_overruns >= 6 {
                self.blur_downgraded = true;
            }
        } else if ms < 2.0 {
            self.consecutive_blur_overruns = 0;
            if self.blur_downgraded {
                self.consecutive_blur_recoveries =
                    self.consecutive_blur_recoveries.saturating_add(1);
                if self.consecutive_blur_recoveries >= 60 {
                    self.blur_downgraded = false;
                    self.consecutive_blur_recoveries = 0;
                }
            }
        } else {
            self.consecutive_blur_overruns = 0;
            self.consecutive_blur_recoveries = 0;
        }
    }

    #[must_use]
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
        self.consecutive_blur_recoveries = 0;
        self.blur_downgraded = false;
    }

    #[must_use]
    pub fn stats(&self) -> FrameLatencyStats {
        if self.total_count == 0 || self.samples.is_empty() {
            return FrameLatencyStats {
                blur_downgraded: self.blur_downgraded,
                ..FrameLatencyStats::default()
            };
        }

        let mut sorted: Vec<f64> = self.samples.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let len = sorted.len();
        let p95_idx = ((len - 1) as f64 * 0.95).round() as usize;
        let p99_idx = ((len - 1) as f64 * 0.99).round() as usize;

        FrameLatencyStats {
            count: self.total_count,
            avg_ms: self.total_sum_ms / (self.total_count as f64),
            p95_ms: sorted[p95_idx],
            p99_ms: sorted[p99_idx],
            max_ms: self.max_ms,
            over_budget_count: self.over_budget_count,
            over_target_count: self.over_target_count,
            blur_downgraded: self.blur_downgraded,
        }
    }
}

/// AMLL `SeekDetector`（`lyric-player/base/seek-detector.ts`）。
#[derive(Debug, Default)]
pub struct SeekDetector {
    has_baseline: bool,
    last_media_ms: u64,
    last_wall_ms: f64,
}

impl SeekDetector {
    const JITTER_TOLERANCE_MS: f64 = 150.0;
    const DRIFT_SLACK: f64 = 0.5;
    const MAX_TRUSTED_GAP_MS: f64 = 800.0;

    pub fn reset(&mut self) {
        self.has_baseline = false;
        self.last_media_ms = 0;
        self.last_wall_ms = 0.0;
    }

    pub fn detect(&mut self, media_ms: u64, wall_ms: f64, is_playing: bool) -> bool {
        if !self.has_baseline {
            self.has_baseline = true;
            self.last_media_ms = media_ms;
            self.last_wall_ms = wall_ms;
            return false;
        }

        if media_ms < self.last_media_ms {
            self.last_media_ms = media_ms;
            self.last_wall_ms = wall_ms;
            return true;
        }

        let media_delta = (media_ms - self.last_media_ms) as f64;
        let wall_delta = (wall_ms - self.last_wall_ms).clamp(0.0, Self::MAX_TRUSTED_GAP_MS);
        self.last_media_ms = media_ms;
        self.last_wall_ms = wall_ms;

        let expected = if is_playing { wall_delta } else { 0.0 };
        let tolerance = if is_playing {
            Self::JITTER_TOLERANCE_MS.max(wall_delta * Self::DRIFT_SLACK)
        } else {
            Self::JITTER_TOLERANCE_MS
        };
        (media_delta - expected) > tolerance
    }
}

/// 基于 `AudioClockReader` 的无锁音频时钟采样追踪器。
#[derive(Debug, Default)]
pub struct ClockTracker {
    last_generation: u64,
    last_offset_ms: i32,
    last_effective_ms: u64,
    last_effective_ms_f64: f64,
    last_snap_key: (u64, i64, u64),
    snap_observed_mono_ns: u64,
    seek_detector: SeekDetector,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockSample {
    pub generation: u64,
    pub position_ms: u64,
    pub effective_ms: u64,
    pub effective_ms_f64: f64,
    pub is_playing: bool,
    pub generation_jumped: bool,
    pub seek_detected: bool,
}

impl ClockTracker {
    pub fn reset(&mut self) {
        self.last_generation = 0;
        self.last_offset_ms = 0;
        self.last_effective_ms = 0;
        self.last_effective_ms_f64 = 0.0;
        self.last_snap_key = (0, 0, 0);
        self.snap_observed_mono_ns = 0;
        self.seek_detector.reset();
    }

    pub(crate) fn last_generation(&self) -> u64 {
        self.last_generation
    }

    pub fn reset_seek_baseline(&mut self) {
        self.last_snap_key = (0, 0, 0);
        self.snap_observed_mono_ns = 0;
        self.seek_detector.reset();
    }

    #[must_use]
    pub fn last_effective_ms(&self) -> u64 {
        self.last_effective_ms
    }

    #[must_use]
    pub fn sample(
        &mut self,
        reader: &dyn AudioClockReader,
        now_pw_ns: u64,
        offset_ms: i32,
        wall_ms: f64,
        widget_playing: bool,
    ) -> ClockSample {
        let snap: AudioClockSnapshot = reader.read_snapshot();
        if snap.generation == 0 || snap.pw_rate_denom == 0 || snap.sample_rate_hz == 0 {
            return ClockSample {
                generation: self.last_generation,
                position_ms: self.last_effective_ms,
                effective_ms: self.last_effective_ms,
                effective_ms_f64: self.last_effective_ms_f64,
                is_playing: widget_playing,
                generation_jumped: false,
                seek_detected: false,
            };
        }

        let snap_key = (snap.generation, snap.pw_now_ns, snap.pw_ticks);
        if snap_key != self.last_snap_key {
            self.last_snap_key = snap_key;
            self.snap_observed_mono_ns = now_pw_ns;
        }

        let effective_now_pw_ns = if snap.pw_now_ns > 0 {
            let pw_ns = snap.pw_now_ns as u64;
            if now_pw_ns >= pw_ns && now_pw_ns - pw_ns < 5_000_000_000 {
                now_pw_ns
            } else {
                pw_ns.saturating_add(now_pw_ns.saturating_sub(self.snap_observed_mono_ns))
            }
        } else {
            now_pw_ns
        };

        let played_ticks = (snap.pw_ticks as i128 - snap.pw_base_ticks as i128).max(0);
        let played_ns = played_ticks * (snap.pw_rate_num.max(1) as i128) * 1_000_000_000
            / (snap.pw_rate_denom as i128);

        let delta_ns = if snap.is_playing {
            (effective_now_pw_ns as i128 - snap.pw_now_ns as i128)
                .clamp(0, MAX_EXTRAPOLATION_DELTA_NS)
        } else {
            0
        };

        let buffered_ns =
            (snap.pw_buffered_frames as i128) * 1_000_000_000 / (snap.sample_rate_hz as i128);

        let audible_pts_ns = (snap.logical_base_pts_ns as i128 + played_ns + delta_ns
            - snap.pw_delay_ns as i128
            - buffered_ns)
            .max(i128::from(snap.logical_base_pts_ns));

        let position_ms = (audible_pts_ns / 1_000_000) as u64;
        let mut effective_ms_f64 =
            ((audible_pts_ns as f64) / 1_000_000.0 + f64::from(offset_ms)).max(0.0);
        let generation_jumped =
            self.last_generation != 0 && snap.generation != self.last_generation;
        // Graph delay corrections can move the cursor behind the previous
        // VSync. Replaying that line boundary would restart its highlights.
        if !generation_jumped
            && self.last_offset_ms == offset_ms
            && self.last_effective_ms_f64 - effective_ms_f64 <= SeekDetector::JITTER_TOLERANCE_MS
        {
            effective_ms_f64 = effective_ms_f64.max(self.last_effective_ms_f64);
        }
        self.last_offset_ms = offset_ms;
        let eff = effective_ms_f64.floor() as u64;

        self.last_generation = snap.generation;
        self.last_effective_ms = eff;
        self.last_effective_ms_f64 = effective_ms_f64;

        let is_playing = snap.is_playing && widget_playing;
        let seek_detected =
            self.seek_detector.detect(eff, wall_ms, is_playing) || generation_jumped;

        ClockSample {
            generation: snap.generation,
            position_ms,
            effective_ms: eff,
            effective_ms_f64,
            is_playing,
            generation_jumped,
            seek_detected,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::AtomicClockStore;

    #[test]
    fn clock_tracker_respects_generation_and_paused_freeze() {
        let store = AtomicClockStore::new();
        let mut tracker = ClockTracker::default();

        store.publish(AudioClockSnapshot {
            generation: 1,
            logical_base_pts_ns: 2_000_000_000,
            pw_base_ticks: 0,
            pw_now_ns: 1_000_000_000,
            pw_delay_ns: 0,
            pw_ticks: 0,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: false,
        });

        let s1 = tracker.sample(&store, 5_000_000_000, 0, 100.0, false);
        assert_eq!(s1.effective_ms, 2_000);
        assert!((s1.effective_ms_f64 - 2_000.0).abs() < 1e-6);
        assert!(!s1.generation_jumped);

        // 暂停期间即使时钟推进，effective_ms_f64 也必须冻结在 2000.0
        let s1_later = tracker.sample(&store, 5_100_000_000, 0, 200.0, false);
        assert!((s1_later.effective_ms_f64 - 2_000.0).abs() < 1e-6);

        store.publish(AudioClockSnapshot {
            generation: 2,
            logical_base_pts_ns: 45_000_000_000,
            pw_base_ticks: 0,
            pw_now_ns: 6_000_000_000,
            pw_delay_ns: 0,
            pw_ticks: 0,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: true,
        });

        let s2 = tracker.sample(&store, 6_050_000_000, -50, 200.0, true);
        assert!(s2.generation_jumped);
        assert!(s2.seek_detected);
        assert_eq!(s2.effective_ms, 45_000);
        assert!((s2.effective_ms_f64 - 45_000.0).abs() < 1e-6);
    }

    #[test]
    fn clock_tracker_extrapolates_submillisecond_at_240hz_and_bridges_epochs() {
        let store = AtomicClockStore::new();
        let mut tracker = ClockTracker::default();

        // 模拟 PipeWire 使用远离宿主 monotonic 的独立 epoch（相差 > 5s）
        store.publish(AudioClockSnapshot {
            generation: 1,
            logical_base_pts_ns: 10_000_000_000,
            pw_base_ticks: 0,
            pw_now_ns: 50_000_000_000,
            pw_delay_ns: 0,
            pw_ticks: 0,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: true,
        });

        // 100 Hz / 240 Hz 连续 VSync 采样（每次 4.167ms = 4_166_667 ns）
        let base_mono = 1_000_000_000u64;
        let step_ns = 4_166_667u64;
        let f0 = tracker.sample(&store, base_mono, 0, 100.0, true);
        let f1 = tracker.sample(&store, base_mono + step_ns, 0, 104.167, true);
        let f2 = tracker.sample(&store, base_mono + step_ns * 2, 0, 108.333, true);

        assert!((f0.effective_ms_f64 - 10_000.0).abs() < 1e-4);
        assert!((f1.effective_ms_f64 - 10_004.166_667).abs() < 0.01);
        assert!((f2.effective_ms_f64 - 10_008.333_334).abs() < 0.01);
        assert!(f1.effective_ms_f64 > f0.effective_ms_f64 + 4.0);
        assert!(f2.effective_ms_f64 > f1.effective_ms_f64 + 4.0);
        assert!(!f1.seek_detected);
        assert!(!f2.seek_detected);
    }

    #[test]
    fn graph_jitter_cannot_replay_a_highlight_but_seek_and_offset_can_move_back() {
        let store = AtomicClockStore::new();
        let mut tracker = ClockTracker::default();
        let mut read = |generation, base_ms, ticks, delay_ms, offset| {
            store.publish(AudioClockSnapshot {
                generation,
                logical_base_pts_ns: base_ms * 1_000_000u64,
                pw_rate_num: 1,
                pw_rate_denom: 48_000,
                sample_rate_hz: 48_000,
                pw_ticks: ticks,
                pw_delay_ns: delay_ms * 1_000_000i64,
                ..Default::default()
            });
            tracker.sample(&store, 0, offset, 0.0, false)
        };
        assert_eq!(read(1, 0u64, 192_048, 0i64, 0).effective_ms, 4001);
        let jitter = read(1, 0, 192_096, 6, 0);
        assert!(!jitter.seek_detected);
        assert_eq!(jitter.effective_ms, 4001);
        assert_eq!(read(2, 3990, 0, 15, 0).effective_ms, 3990);
        assert_eq!(read(2, 3990, 0, 15, -40).effective_ms, 3950);
    }

    #[test]
    fn latency_tracker_downgrades_and_recovers_blur() {
        let mut t = FrameLatencyTracker::new(128);
        for _ in 0..6 {
            t.record(3.8);
        }
        assert!(t.is_blur_downgraded());

        for _ in 0..59 {
            t.record(1.2);
        }
        assert!(t.is_blur_downgraded());
        t.record(1.2);
        assert!(!t.is_blur_downgraded());
    }
}
