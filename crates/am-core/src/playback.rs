//! 播放状态机、Bit-Perfect 徽章判定与跨线程控制面契约。

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};

use crate::offset::OutputRouteMode;

/// 曲目基础元数据（M1a 本地无损与后续 M1b 在线流通用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackMetadata {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub codec: String,
    pub sample_rate_hz: u32,
    pub bit_depth: u8,
    pub channels: u16,
    pub duration_ms: u64,
}

impl TrackMetadata {
    pub fn is_live(&self) -> bool {
        crate::is_live_track_id(&self.track_id)
    }
}

/// 播放器生命周期状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackState {
    Idle,
    PreBuffering {
        track_id: String,
        buffered_bytes: u64,
        target_bytes: u64,
    },
    Playing,
    Paused,
    DrainingForRateSwitch {
        from_hz: u32,
        to_hz: u32,
        next_track_id: String,
    },
    Seeking {
        target_ms: u64,
    },
    Error(PlaybackError),
}

/// 非 Bit-Perfect 输出的具体可观测原因，供 UI 黄标与用户引导使用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NonBitPerfectReason {
    /// 软件音量 < 100%，发生了浮点缩放。
    SoftwareVolumeActive,
    /// PipeWire `default.clock.allowed-rates` 未配置或未放行目标采样率。
    AllowedRatesNotConfigured,
    /// Driver 时钟被其他活跃流（如浏览器/系统音效）锁定在其他采样率。
    ClockLockedByOtherStream,
    /// 目标 Sink 硬件枚举格式不支持曲目原生采样率。
    SinkFormatUnsupported,
    /// Atmos/E-AC-3 降级为 5.1 Core 或立体声 PCM 混缩。
    AtmosDownmixed,
}

/// 实时音质/直通状态徽章。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BitPerfectBadge {
    /// 绿标：以 Driver 真实 `clock.rate == 曲目采样率` + 无重采样 + 软件音量 100% 为准；
    /// 严禁把 `pw_buffered_frames == 0` 当作 Bit-Perfect 硬条件。
    BitPerfect { rate_hz: u32, bit_depth: u8 },
    /// 黄标：非 Strict 模式下发生重采样、被占频或软件音量缩放。
    NonBitPerfect {
        track_hz: u32,
        output_hz: u32,
        reason: NonBitPerfectReason,
    },
    /// M3 HDMI IEC 61937 硬件直通。
    PassthroughIec61937 { carrier_hz: u32 },
    /// M3 Omniphony/harletty 独立子进程空间渲染。
    AtmosRendered { renderer: String },
    /// 当前未处于活跃播放。
    Inactive,
}

/// 统一播放错误类型。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlaybackError {
    #[error(
        "Strict Bit-Perfect 模式阻止播放：请求 {requested_hz} Hz，实际硬件时钟 {actual_hz} Hz ({reason:?})"
    )]
    ClockMismatch {
        requested_hz: u32,
        actual_hz: u32,
        reason: NonBitPerfectReason,
    },
    #[error("认证失效，需要重新登录：{0}")]
    AuthExpired(String),
    #[error("DRM/解密错误：{0}")]
    DrmFailure(String),
    #[error(
        "{}",
        crate::tr("Encrypted Apple Music live radio stations are not supported yet.")
    )]
    UnsupportedLiveDrm,
    #[error("音频设备或解码错误：{0}")]
    AudioFailure(String),
}

/// UI / CLI 发往播放引擎的控制指令。
#[derive(Debug, Clone, PartialEq)]
pub enum PlaybackCommand {
    PlayLocalFiles { paths: Vec<std::path::PathBuf> },
    Pause,
    Resume,
    SeekMs(u64),
    SetVolume(f32),
    SetStrictBitPerfect(bool),
    Next,
    Previous,
    Stop,
}

/// 通过 `watch` 通道发布给 UI / CLI 的离散状态快照。
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackSnapshot {
    pub state: PlaybackState,
    pub current_track: Option<TrackMetadata>,
    pub badge: BitPerfectBadge,
    pub volume: f32,
    pub strict_bit_perfect: bool,
    pub route_mode: OutputRouteMode,
    pub active_sink_name: String,
    pub allowed_rates_hz: Vec<u32>,
    pub driver_rate_hz: u32,
}

impl Default for PlaybackSnapshot {
    fn default() -> Self {
        Self {
            state: PlaybackState::Idle,
            current_track: None,
            badge: BitPerfectBadge::Inactive,
            volume: 1.0,
            strict_bit_perfect: false,
            route_mode: OutputRouteMode::PcmStandard,
            active_sink_name: String::new(),
            allowed_rates_hz: Vec::new(),
            driver_rate_hz: 0,
        }
    }
}

/// 为 M2b MPRIS2、`hypridle` 防休眠与音频热插拔通知预留的离散事件通道。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackEvent {
    TrackChanged(Option<TrackMetadata>),
    StateChanged {
        is_playing: bool,
    },
    Seeked {
        position_ms: u64,
    },
    BadgeChanged(BitPerfectBadge),
    RateSwitched {
        from_hz: u32,
        to_hz: u32,
    },
    AudioDeviceChanged {
        previous_sink: String,
        current_sink: String,
        reconnected: bool,
    },
}

/// 跨线程播放控制器句柄（命令走 `mpsc`，离散状态走 `watch`，事件走 `broadcast`）。
#[derive(Clone)]
pub struct PlaybackController {
    command_tx: mpsc::Sender<PlaybackCommand>,
    snapshot_rx: watch::Receiver<PlaybackSnapshot>,
    event_tx: broadcast::Sender<PlaybackEvent>,
}

impl PlaybackController {
    /// 创建控制器句柄及后端消费端通道。
    pub fn channel(
        initial: PlaybackSnapshot,
    ) -> (
        Self,
        mpsc::Receiver<PlaybackCommand>,
        watch::Sender<PlaybackSnapshot>,
        broadcast::Sender<PlaybackEvent>,
    ) {
        let (command_tx, command_rx) = mpsc::channel(64);
        let (snapshot_tx, snapshot_rx) = watch::channel(initial);
        let (event_tx, _) = broadcast::channel(64);
        let controller = Self {
            command_tx,
            snapshot_rx,
            event_tx: event_tx.clone(),
        };
        (controller, command_rx, snapshot_tx, event_tx)
    }

    pub async fn send(
        &self,
        cmd: PlaybackCommand,
    ) -> Result<(), mpsc::error::SendError<PlaybackCommand>> {
        self.command_tx.send(cmd).await
    }

    pub fn try_send(
        &self,
        cmd: PlaybackCommand,
    ) -> Result<(), mpsc::error::TrySendError<PlaybackCommand>> {
        self.command_tx.try_send(cmd)
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        self.snapshot_rx.borrow().clone()
    }

    pub fn subscribe_snapshots(&self) -> watch::Receiver<PlaybackSnapshot> {
        self.snapshot_rx.clone()
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<PlaybackEvent> {
        self.event_tx.subscribe()
    }
}

/// 根据真实 Driver 硬件时钟、PipeWire `allowed-rates`、Sink 能力与软件音量判定徽章。
///
/// 注意：不将 `pw_buffered_frames == 0` 作为 Bit-Perfect 前提，避免正常音频队列缓冲误报黄标。
pub fn evaluate_bit_perfect_badge(
    track_hz: u32,
    bit_depth: u8,
    driver_rate_hz: u32,
    is_resampling: bool,
    volume: f32,
    allowed_rates: &[u32],
    sink_supports_rate: bool,
) -> BitPerfectBadge {
    if track_hz == 0 || driver_rate_hz == 0 {
        return BitPerfectBadge::Inactive;
    }

    if (volume - 1.0).abs() > 1e-4 {
        return BitPerfectBadge::NonBitPerfect {
            track_hz,
            output_hz: driver_rate_hz,
            reason: NonBitPerfectReason::SoftwareVolumeActive,
        };
    }

    if !sink_supports_rate {
        return BitPerfectBadge::NonBitPerfect {
            track_hz,
            output_hz: driver_rate_hz,
            reason: NonBitPerfectReason::SinkFormatUnsupported,
        };
    }

    if driver_rate_hz == track_hz && !is_resampling {
        return BitPerfectBadge::BitPerfect {
            rate_hz: driver_rate_hz,
            bit_depth,
        };
    }

    let allowed_contains_track = allowed_rates.contains(&track_hz);
    let reason = if !allowed_rates.is_empty() && !allowed_contains_track {
        NonBitPerfectReason::AllowedRatesNotConfigured
    } else {
        NonBitPerfectReason::ClockLockedByOtherStream
    };

    BitPerfectBadge::NonBitPerfect {
        track_hz,
        output_hz: driver_rate_hz,
        reason,
    }
}

/// 在 Strict Bit-Perfect 模式下校验徽章；任何非直通状态立即返回 `ClockMismatch`。
pub fn check_strict_bit_perfect(badge: &BitPerfectBadge) -> Result<(), PlaybackError> {
    match badge {
        BitPerfectBadge::BitPerfect { .. } | BitPerfectBadge::PassthroughIec61937 { .. } => Ok(()),
        BitPerfectBadge::NonBitPerfect {
            track_hz,
            output_hz,
            reason,
        } => Err(PlaybackError::ClockMismatch {
            requested_hz: *track_hz,
            actual_hz: *output_hz,
            reason: reason.clone(),
        }),
        BitPerfectBadge::AtmosRendered { .. } => Err(PlaybackError::ClockMismatch {
            requested_hz: 48_000,
            actual_hz: 48_000,
            reason: NonBitPerfectReason::AtmosDownmixed,
        }),
        BitPerfectBadge::Inactive => Err(PlaybackError::AudioFailure(
            "Strict Bit-Perfect 校验失败：音频流未处于激活状态".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_perfect_green_when_driver_matches_and_volume_unity() {
        let badge = evaluate_bit_perfect_badge(
            96_000,
            24,
            96_000,
            false,
            1.0,
            &[44_100, 48_000, 96_000, 192_000],
            true,
        );
        assert_eq!(
            badge,
            BitPerfectBadge::BitPerfect {
                rate_hz: 96_000,
                bit_depth: 24
            }
        );
        assert!(check_strict_bit_perfect(&badge).is_ok());
    }

    #[test]
    fn non_bit_perfect_when_software_volume_reduced() {
        let badge = evaluate_bit_perfect_badge(48_000, 16, 48_000, false, 0.75, &[48_000], true);
        assert_eq!(
            badge,
            BitPerfectBadge::NonBitPerfect {
                track_hz: 48_000,
                output_hz: 48_000,
                reason: NonBitPerfectReason::SoftwareVolumeActive,
            }
        );
        assert!(matches!(
            check_strict_bit_perfect(&badge),
            Err(PlaybackError::ClockMismatch {
                reason: NonBitPerfectReason::SoftwareVolumeActive,
                ..
            })
        ));
    }

    #[test]
    fn non_bit_perfect_distinguishes_allowed_rates_vs_busy_clock() {
        let missing_cfg =
            evaluate_bit_perfect_badge(96_000, 24, 48_000, true, 1.0, &[48_000], true);
        assert_eq!(
            missing_cfg,
            BitPerfectBadge::NonBitPerfect {
                track_hz: 96_000,
                output_hz: 48_000,
                reason: NonBitPerfectReason::AllowedRatesNotConfigured,
            }
        );

        let busy_clock = evaluate_bit_perfect_badge(
            96_000,
            24,
            48_000,
            true,
            1.0,
            &[44_100, 48_000, 96_000],
            true,
        );
        assert_eq!(
            busy_clock,
            BitPerfectBadge::NonBitPerfect {
                track_hz: 96_000,
                output_hz: 48_000,
                reason: NonBitPerfectReason::ClockLockedByOtherStream,
            }
        );
    }

    #[tokio::test]
    async fn controller_command_and_watch_roundtrip() {
        let (ctrl, mut cmd_rx, snap_tx, event_tx) =
            PlaybackController::channel(PlaybackSnapshot::default());
        let mut ev_rx = ctrl.subscribe_events();

        ctrl.send(PlaybackCommand::SetStrictBitPerfect(true))
            .await
            .expect("send command");
        assert_eq!(
            cmd_rx.recv().await,
            Some(PlaybackCommand::SetStrictBitPerfect(true))
        );

        let snap = PlaybackSnapshot {
            strict_bit_perfect: true,
            driver_rate_hz: 192_000,
            ..Default::default()
        };
        snap_tx.send(snap).expect("send snapshot");
        assert_eq!(ctrl.snapshot().driver_rate_hz, 192_000);

        event_tx
            .send(PlaybackEvent::RateSwitched {
                from_hz: 44_100,
                to_hz: 192_000,
            })
            .expect("send event");
        assert_eq!(
            ev_rx.recv().await.expect("recv event"),
            PlaybackEvent::RateSwitched {
                from_hz: 44_100,
                to_hz: 192_000
            }
        );
    }
}
