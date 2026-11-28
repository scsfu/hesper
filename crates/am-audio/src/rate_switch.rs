//! 确定性动态切率规划器与 Driver 真实时钟核验状态机（纯逻辑，便于完整单测）。

use am_core::{
    BitPerfectBadge, NonBitPerfectReason, PlaybackError, check_strict_bit_perfect,
    evaluate_bit_perfect_badge,
};

/// 切歌时对现有 PipeWire 流的动作决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateSwitchAction {
    /// 尚未建流，直接建立目标采样率流。
    CreateFreshStream,
    /// 同采样率、同声道：Gapless 复用当前流，禁止销毁重连。
    ReuseGapless,
    /// 跨采样率：必须经 `DrainingForRateSwitch` 排空后再销毁重连目标采样率流。
    DrainAndRecreate { from_hz: u32, to_hz: u32 },
}

/// 切率决策规划器。
#[derive(Debug, Clone, Default)]
pub struct RateSwitchPlanner {
    pub active_rate_hz: Option<u32>,
    pub active_channels: Option<u16>,
}

impl RateSwitchPlanner {
    pub fn plan_next(&self, next_rate_hz: u32, next_channels: u16) -> RateSwitchAction {
        match (self.active_rate_hz, self.active_channels) {
            (None, _) | (_, None) => RateSwitchAction::CreateFreshStream,
            (Some(cur_rate), Some(cur_ch))
                if cur_rate == next_rate_hz && cur_ch == next_channels =>
            {
                RateSwitchAction::ReuseGapless
            }
            (Some(cur_rate), _) => RateSwitchAction::DrainAndRecreate {
                from_hz: cur_rate,
                to_hz: next_rate_hz,
            },
        }
    }

    pub fn record_active(&mut self, rate_hz: u32, channels: u16) {
        self.active_rate_hz = Some(rate_hz);
        self.active_channels = Some(channels);
    }

    pub fn clear(&mut self) {
        self.active_rate_hz = None;
        self.active_channels = None;
    }
}

/// `Streaming` 后对真实 Driver 硬件时钟的核验输入。
#[derive(Debug, Clone)]
pub struct DriverClockObservation {
    pub track_rate_hz: u32,
    pub track_bit_depth: u8,
    /// 通过 Registry 核对的真实硬件/Driver 输出速率（优先 Sink `ParamType::Format` 实测值，其次 `settings.clock.rate`）。
    pub driver_rate_hz: u32,
    /// `pw_time.rate.denom`（当前流所在图周期时钟分母）。
    pub stream_graph_rate_hz: u32,
    /// PipeWire `settings` 中的 `clock.allowed-rates`。
    pub allowed_rates_hz: Vec<u32>,
    /// 目标 Sink `EnumFormat` 是否支持该曲目原生采样率。
    pub sink_supports_rate: bool,
    /// 当前软件音量（1.0 == 100%）。
    pub volume: f32,
    pub strict_bit_perfect: bool,
}

/// 时钟核验裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockVerdict {
    pub badge: BitPerfectBadge,
    pub strict_result: Result<(), PlaybackError>,
}

/// 在流进入 `Streaming` 并获取真实 Driver 硬件时钟后执行裁决。
///
/// 注意：不把 `pw_buffered_frames == 0` 作为 Bit-Perfect 硬条件；
/// 仅核对真实 Driver 时钟率 == 曲目率、无重采样（图时钟与 Driver 均匹配）及音量 == 100%。
pub fn verify_driver_clock(obs: &DriverClockObservation) -> ClockVerdict {
    let effective_driver_rate = if obs.driver_rate_hz > 0 {
        obs.driver_rate_hz
    } else {
        obs.stream_graph_rate_hz
    };

    let is_resampling = effective_driver_rate != obs.track_rate_hz
        || (obs.stream_graph_rate_hz > 0 && obs.stream_graph_rate_hz != obs.track_rate_hz);

    let badge = evaluate_bit_perfect_badge(
        obs.track_rate_hz,
        obs.track_bit_depth,
        effective_driver_rate,
        is_resampling,
        obs.volume,
        &obs.allowed_rates_hz,
        obs.sink_supports_rate,
    );

    let strict_result = if obs.strict_bit_perfect {
        check_strict_bit_perfect(&badge)
    } else {
        Ok(())
    };

    ClockVerdict {
        badge,
        strict_result,
    }
}

/// 便捷构造仅由占频导致的说明字符串。
pub fn describe_non_bit_perfect_reason(reason: &NonBitPerfectReason) -> &'static str {
    match reason {
        NonBitPerfectReason::SoftwareVolumeActive => "软件音量 < 100%，正在执行浮点音量缩放",
        NonBitPerfectReason::AllowedRatesNotConfigured => {
            "PipeWire default.clock.allowed-rates 未包含目标采样率，正在被重采样"
        }
        NonBitPerfectReason::ClockLockedByOtherStream => {
            "PipeWire Driver 时钟当前被其他播放流占用，无法切换到目标采样率"
        }
        NonBitPerfectReason::SinkFormatUnsupported => {
            "当前音频输出设备（Sink）不支持曲目原生采样率"
        }
        NonBitPerfectReason::AtmosDownmixed => "空间音频已降级为 PCM 输出",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planner_reuses_same_rate_and_drains_cross_rate() {
        let mut planner = RateSwitchPlanner::default();
        assert_eq!(
            planner.plan_next(44_100, 2),
            RateSwitchAction::CreateFreshStream
        );

        planner.record_active(44_100, 2);
        assert_eq!(planner.plan_next(44_100, 2), RateSwitchAction::ReuseGapless);
        assert_eq!(
            planner.plan_next(96_000, 2),
            RateSwitchAction::DrainAndRecreate {
                from_hz: 44_100,
                to_hz: 96_000
            }
        );
    }

    #[test]
    fn verify_driver_clock_handles_strict_and_non_strict() {
        let locked_obs = DriverClockObservation {
            track_rate_hz: 192_000,
            track_bit_depth: 24,
            driver_rate_hz: 48_000,
            stream_graph_rate_hz: 48_000,
            allowed_rates_hz: vec![48_000],
            sink_supports_rate: true,
            volume: 1.0,
            strict_bit_perfect: false,
        };
        let non_strict = verify_driver_clock(&locked_obs);
        assert!(non_strict.strict_result.is_ok());
        assert_eq!(
            non_strict.badge,
            BitPerfectBadge::NonBitPerfect {
                track_hz: 192_000,
                output_hz: 48_000,
                reason: NonBitPerfectReason::AllowedRatesNotConfigured,
            }
        );

        let strict = verify_driver_clock(&DriverClockObservation {
            strict_bit_perfect: true,
            ..locked_obs
        });
        assert!(matches!(
            strict.strict_result,
            Err(PlaybackError::ClockMismatch {
                requested_hz: 192_000,
                actual_hz: 48_000,
                reason: NonBitPerfectReason::AllowedRatesNotConfigured,
            })
        ));
    }
}
