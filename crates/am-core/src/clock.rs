//! 无锁 PipeWire 实时时钟快照与 `i128` 歌词/UI 外推接口。

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering, fence};

/// 单调时钟外推上限（200 ms），防止系统挂起/唤醒瞬时突跳。
pub const MAX_EXTRAPOLATION_DELTA_NS: i128 = 200_000_000;

/// PipeWire 实时音频线程发布的时钟快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioClockSnapshot {
    /// 每次切歌、Seek、`DrainingForRateSwitch` 重建流或恢复播放重锚定时严格单调递增。
    pub generation: u64,
    /// 本 `generation` 锚点处的曲目逻辑播放起点（纳秒）。
    pub logical_base_pts_ns: u64,
    /// 本 `generation` 锚点处的已提交帧基准（`pw_stream_get_time_n().ticks`）。
    pub pw_base_ticks: u64,
    /// `pw_stream_get_time_n().now`（单调纳秒时间戳）。
    pub pw_now_ns: i64,
    /// `pw_stream_get_time_n().delay` 折算后的下游硬件队列延迟（纳秒）。
    pub pw_delay_ns: i64,
    /// `pw_stream_get_time_n().ticks`（当前累计提交帧）。
    pub pw_ticks: u64,
    pub pw_rate_num: u32,
    pub pw_rate_denom: u32,
    /// `v0_3_50` 新增的缓冲帧数（仅用于扣除缓冲延迟，严禁作为 Bit-Perfect 硬条件）。
    pub pw_buffered_frames: u64,
    pub sample_rate_hz: u32,
    pub is_playing: bool,
}

/// 经外推并叠加设备偏移后的可读播放位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockReading {
    pub generation: u64,
    pub position_ms: u64,
    pub effective_lyric_ms: i64,
}

/// 供 `am-lyrics` / UI / CLI 零锁只读获取播放进度的契约接口。
pub trait AudioClockReader: Send + Sync {
    /// 零锁读取 PipeWire RT 线程发布的最新快照。
    fn read_snapshot(&self) -> AudioClockSnapshot;

    /// 结合 `pw_stream_get_nsec()` 当前纳秒时钟与设备/模式毫秒偏移计算外推位置。
    /// 若 `generation == 0`、`pw_rate_denom == 0` 或 `sample_rate_hz == 0` 返回 `None`。
    fn extrapolated_position_ms(&self, now_pw_ns: u64, offset_ms: i32) -> Option<ClockReading>;
}

/// 使用 `i128` 精度执行时钟外推：
/// - `is_playing == false` 时停止时间外推（`delta_ns = 0`），返回暂停锚点冻结位置；
/// - `is_playing == true` 时将 `delta_ns` 钳位在 `[0, 200_000_000]`，扣除 `pw_delay_ns` 与
///   `pw_buffered_frames` 折算延迟后钳位 `>= 0`。
pub fn compute_extrapolated_position(
    snap: &AudioClockSnapshot,
    now_pw_ns: u64,
    offset_ms: i32,
) -> Option<ClockReading> {
    if snap.generation == 0 || snap.pw_rate_denom == 0 || snap.sample_rate_hz == 0 {
        return None;
    }

    let played_ticks = (snap.pw_ticks as i128 - snap.pw_base_ticks as i128).max(0);
    let played_ns = played_ticks * (snap.pw_rate_num.max(1) as i128) * 1_000_000_000
        / (snap.pw_rate_denom as i128);

    let delta_ns = if snap.is_playing {
        (now_pw_ns as i128 - snap.pw_now_ns as i128).clamp(0, MAX_EXTRAPOLATION_DELTA_NS)
    } else {
        0
    };

    let buffered_ns =
        (snap.pw_buffered_frames as i128) * 1_000_000_000 / (snap.sample_rate_hz as i128);

    let audible_pts_ns = (snap.logical_base_pts_ns as i128 + played_ns + delta_ns
        - snap.pw_delay_ns as i128
        - buffered_ns)
        .max(0);

    let position_ms = (audible_pts_ns / 1_000_000) as u64;
    let effective_lyric_ms = position_ms as i64 + offset_ms as i64;

    Some(ClockReading {
        generation: snap.generation,
        position_ms,
        effective_lyric_ms,
    })
}

/// 基于纯原子 SeqLock 的零锁时钟存储（供 PipeWire RT 回调写入，UI 240Hz Tick 零锁读取）。
///
/// 遵循单写入者（PipeWire 回调/控制器串行写入）多读取者设计，无任何互斥锁或内存分配。
pub struct AtomicClockStore {
    seq: AtomicU64,
    generation: AtomicU64,
    logical_base_pts_ns: AtomicU64,
    pw_base_ticks: AtomicU64,
    pw_now_ns: AtomicI64,
    pw_delay_ns: AtomicI64,
    pw_ticks: AtomicU64,
    pw_rate_num: AtomicU32,
    pw_rate_denom: AtomicU32,
    pw_buffered_frames: AtomicU64,
    sample_rate_hz: AtomicU32,
    is_playing: AtomicBool,
}

impl Default for AtomicClockStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicClockStore {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            logical_base_pts_ns: AtomicU64::new(0),
            pw_base_ticks: AtomicU64::new(0),
            pw_now_ns: AtomicI64::new(0),
            pw_delay_ns: AtomicI64::new(0),
            pw_ticks: AtomicU64::new(0),
            pw_rate_num: AtomicU32::new(1),
            pw_rate_denom: AtomicU32::new(0),
            pw_buffered_frames: AtomicU64::new(0),
            sample_rate_hz: AtomicU32::new(0),
            is_playing: AtomicBool::new(false),
        }
    }

    /// 发布一份新的实时时钟快照（RT-safe：仅原子操作）。
    pub fn publish(&self, snap: AudioClockSnapshot) {
        let s = self.seq.load(Ordering::Relaxed);
        // 奇数表示正在写入，先提交写屏障。
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        fence(Ordering::SeqCst);

        self.generation.store(snap.generation, Ordering::Relaxed);
        self.logical_base_pts_ns
            .store(snap.logical_base_pts_ns, Ordering::Relaxed);
        self.pw_base_ticks
            .store(snap.pw_base_ticks, Ordering::Relaxed);
        self.pw_now_ns.store(snap.pw_now_ns, Ordering::Relaxed);
        self.pw_delay_ns.store(snap.pw_delay_ns, Ordering::Relaxed);
        self.pw_ticks.store(snap.pw_ticks, Ordering::Relaxed);
        self.pw_rate_num.store(snap.pw_rate_num, Ordering::Relaxed);
        self.pw_rate_denom
            .store(snap.pw_rate_denom, Ordering::Relaxed);
        self.pw_buffered_frames
            .store(snap.pw_buffered_frames, Ordering::Relaxed);
        self.sample_rate_hz
            .store(snap.sample_rate_hz, Ordering::Relaxed);
        self.is_playing.store(snap.is_playing, Ordering::Relaxed);

        fence(Ordering::Release);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }
}

impl AudioClockReader for AtomicClockStore {
    fn read_snapshot(&self) -> AudioClockSnapshot {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let snap = AudioClockSnapshot {
                generation: self.generation.load(Ordering::Relaxed),
                logical_base_pts_ns: self.logical_base_pts_ns.load(Ordering::Relaxed),
                pw_base_ticks: self.pw_base_ticks.load(Ordering::Relaxed),
                pw_now_ns: self.pw_now_ns.load(Ordering::Relaxed),
                pw_delay_ns: self.pw_delay_ns.load(Ordering::Relaxed),
                pw_ticks: self.pw_ticks.load(Ordering::Relaxed),
                pw_rate_num: self.pw_rate_num.load(Ordering::Relaxed),
                pw_rate_denom: self.pw_rate_denom.load(Ordering::Relaxed),
                pw_buffered_frames: self.pw_buffered_frames.load(Ordering::Relaxed),
                sample_rate_hz: self.sample_rate_hz.load(Ordering::Relaxed),
                is_playing: self.is_playing.load(Ordering::Relaxed),
            };
            fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Acquire);
            if s1 == s2 {
                return snap;
            }
        }
    }

    fn extrapolated_position_ms(&self, now_pw_ns: u64, offset_ms: i32) -> Option<ClockReading> {
        let snap = self.read_snapshot();
        compute_extrapolated_position(&snap, now_pw_ns, offset_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extrapolation_accounts_for_base_ticks_delay_and_buffered() {
        let snap = AudioClockSnapshot {
            generation: 2,
            logical_base_pts_ns: 10_000_000_000, // 10.000 s
            pw_base_ticks: 480_000,
            pw_now_ns: 1_000_000_000,
            pw_delay_ns: 20_000_000,    // 20 ms
            pw_ticks: 480_000 + 96_000, // +1.000 s @ 96kHz
            pw_rate_num: 1,
            pw_rate_denom: 96_000,
            pw_buffered_frames: 960, // 10 ms @ 96kHz
            sample_rate_hz: 96_000,
            is_playing: true,
        };
        // delta_ns = +50 ms
        let reading =
            compute_extrapolated_position(&snap, 1_050_000_000, -15).expect("valid clock reading");
        // 10_000 + 1_000 + 50 - 20 - 10 = 11_020 ms
        assert_eq!(reading.generation, 2);
        assert_eq!(reading.position_ms, 11_020);
        assert_eq!(reading.effective_lyric_ms, 11_005);
    }

    #[test]
    fn extrapolation_clamps_delta_to_200ms_and_non_negative() {
        let snap = AudioClockSnapshot {
            generation: 1,
            logical_base_pts_ns: 0,
            pw_base_ticks: 0,
            pw_now_ns: 100_000_000,
            pw_delay_ns: 500_000_000, // 大于当前已播，验证钳位 >= 0
            pw_ticks: 0,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 480,
            sample_rate_hz: 48_000,
            is_playing: true,
        };
        let clamped_zero =
            compute_extrapolated_position(&snap, 10_000_000_000, 0).expect("reading");
        assert_eq!(clamped_zero.position_ms, 0);

        let snap_played = AudioClockSnapshot {
            logical_base_pts_ns: 1_000_000_000,
            pw_delay_ns: 0,
            pw_buffered_frames: 0,
            ..snap
        };
        // now_pw_ns 超前 5 秒，delta_ns 应被钳位至 200ms
        let clamped_delta =
            compute_extrapolated_position(&snap_played, 5_100_000_000, 0).expect("reading");
        assert_eq!(clamped_delta.position_ms, 1_200);
    }

    #[test]
    fn paused_clock_freezes_extrapolation_until_reanchored() {
        let paused = AudioClockSnapshot {
            generation: 3,
            logical_base_pts_ns: 5_500_000_000,
            pw_base_ticks: 100_000,
            pw_now_ns: 2_000_000_000,
            pw_delay_ns: 0,
            pw_ticks: 100_000,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: false,
        };
        let r1 = compute_extrapolated_position(&paused, 2_100_000_000, 0).expect("paused");
        let r2 = compute_extrapolated_position(&paused, 8_000_000_000, 0).expect("still paused");
        assert_eq!(r1.position_ms, 5_500);
        assert_eq!(r2.position_ms, 5_500);

        // 恢复播放时重新锚定 generation/logical_base_pts_ns/pw_base_ticks
        let resumed = AudioClockSnapshot {
            generation: 4,
            logical_base_pts_ns: 5_500_000_000,
            pw_base_ticks: 250_000,
            pw_now_ns: 8_000_000_000,
            pw_ticks: 250_000 + 24_000, // +500ms
            is_playing: true,
            ..paused
        };
        let r3 = compute_extrapolated_position(&resumed, 8_040_000_000, 0).expect("resumed");
        assert_eq!(r3.generation, 4);
        assert_eq!(r3.position_ms, 6_040);
    }

    #[test]
    fn atomic_clock_store_concurrent_publish_and_read() {
        use std::sync::Arc;
        let store = Arc::new(AtomicClockStore::new());
        let writer = Arc::clone(&store);
        let t = std::thread::spawn(move || {
            for g in 1..=2_000u64 {
                writer.publish(AudioClockSnapshot {
                    generation: g,
                    logical_base_pts_ns: g * 1_000_000,
                    pw_base_ticks: g * 10,
                    pw_now_ns: (g as i64) * 1_000_000,
                    pw_delay_ns: 0,
                    pw_ticks: g * 10,
                    pw_rate_num: 1,
                    pw_rate_denom: 48_000,
                    pw_buffered_frames: 0,
                    sample_rate_hz: 48_000,
                    is_playing: true,
                });
            }
        });

        for _ in 0..2_000 {
            let s = store.read_snapshot();
            // SeqLock 保证读到的一定是同一代的一致字段
            assert_eq!(s.logical_base_pts_ns, s.generation * 1_000_000);
            assert_eq!(s.pw_base_ticks, s.generation * 10);
        }
        t.join().expect("writer finished");
        assert_eq!(store.read_snapshot().generation, 2_000);
    }
}
