//! ALAC/PCM 与 Dolby Atmos 严格分流边界及显式音频回退状态机。

use crate::offset::OutputRouteMode;

/// 解复用识别出的音频媒体流分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamMediaKind {
    /// ALAC / FLAC / AAC 常规立体声流（严禁进入 `orender`）。
    LosslessOrStandardPcm,
    /// E-AC-3 JOC 杜比全景声流（严禁走 Hi-Res 多采样率切率路径）。
    DolbyAtmosEac3Joc,
}

/// 路由选路目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioRouteTarget {
    HiResPcm { rate_hz: u32 },
    HdmiIec61937Passthrough,
    AtmosOrenderSubprocess,
    CoreEac3PcmFallback,
}

/// 显式音频回退状态机状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioFallbackState {
    DetectingCapabilities,
    HiResPcmDirect { rate_hz: u32 },
    PassthroughIec61937,
    AtmosSubprocessOrender,
    CoreEac3PcmFallback { reason: String },
}

/// 触发状态转移的外部事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioFallbackEvent {
    StartStream {
        kind: StreamMediaKind,
        track_rate_hz: u32,
        passthrough_enabled: bool,
        sink_supports_iec958_eac3: bool,
        orender_available: bool,
    },
    PassthroughDeviceLost {
        orender_available: bool,
    },
    OrenderSubprocessFailed {
        reason: String,
    },
}

impl AudioFallbackState {
    /// 根据媒体类型、设备直通能力与子进程可用性确定性计算下一状态。
    pub fn transition(&self, event: AudioFallbackEvent) -> Self {
        match event {
            AudioFallbackEvent::StartStream {
                kind: StreamMediaKind::LosslessOrStandardPcm,
                track_rate_hz,
                ..
            } => {
                // 强制路由红线：ALAC/FLAC/AAC 永不进入空间渲染器或 IEC 61937 Atmos 管线。
                Self::HiResPcmDirect {
                    rate_hz: track_rate_hz,
                }
            }
            AudioFallbackEvent::StartStream {
                kind: StreamMediaKind::DolbyAtmosEac3Joc,
                passthrough_enabled,
                sink_supports_iec958_eac3,
                orender_available,
                ..
            } => {
                if passthrough_enabled && sink_supports_iec958_eac3 {
                    Self::PassthroughIec61937
                } else if orender_available {
                    Self::AtmosSubprocessOrender
                } else {
                    Self::CoreEac3PcmFallback {
                        reason: "orender/harletty-bridge 未就绪，显式降级为 E-AC-3 5.1 Core PCM"
                            .to_string(),
                    }
                }
            }
            AudioFallbackEvent::PassthroughDeviceLost { orender_available } => {
                if orender_available {
                    Self::AtmosSubprocessOrender
                } else {
                    Self::CoreEac3PcmFallback {
                        reason: "HDMI 直通设备丢失且 orender 不可用，降级为 E-AC-3 5.1 Core PCM"
                            .to_string(),
                    }
                }
            }
            AudioFallbackEvent::OrenderSubprocessFailed { reason } => {
                Self::CoreEac3PcmFallback { reason }
            }
        }
    }

    pub fn route_mode(&self, is_bit_perfect: bool) -> OutputRouteMode {
        match self {
            Self::HiResPcmDirect { .. } | Self::DetectingCapabilities => {
                if is_bit_perfect {
                    OutputRouteMode::PcmBitPerfect
                } else {
                    OutputRouteMode::PcmStandard
                }
            }
            Self::PassthroughIec61937 => OutputRouteMode::HdmiPassthrough,
            Self::AtmosSubprocessOrender => OutputRouteMode::AtmosBinaural,
            Self::CoreEac3PcmFallback { .. } => OutputRouteMode::PcmStandard,
        }
    }

    pub fn target(&self) -> Option<AudioRouteTarget> {
        match self {
            Self::DetectingCapabilities => None,
            Self::HiResPcmDirect { rate_hz } => {
                Some(AudioRouteTarget::HiResPcm { rate_hz: *rate_hz })
            }
            Self::PassthroughIec61937 => Some(AudioRouteTarget::HdmiIec61937Passthrough),
            Self::AtmosSubprocessOrender => Some(AudioRouteTarget::AtmosOrenderSubprocess),
            Self::CoreEac3PcmFallback { .. } => Some(AudioRouteTarget::CoreEac3PcmFallback),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alac_never_enters_atmos_pipeline_even_if_passthrough_enabled() {
        let s =
            AudioFallbackState::DetectingCapabilities.transition(AudioFallbackEvent::StartStream {
                kind: StreamMediaKind::LosslessOrStandardPcm,
                track_rate_hz: 192_000,
                passthrough_enabled: true,
                sink_supports_iec958_eac3: true,
                orender_available: true,
            });
        assert_eq!(s, AudioFallbackState::HiResPcmDirect { rate_hz: 192_000 });
        assert_eq!(
            s.target(),
            Some(AudioRouteTarget::HiResPcm { rate_hz: 192_000 })
        );
    }

    #[test]
    fn atmos_explicitly_falls_back_from_hdmi_to_orender_to_core_pcm() {
        let init = AudioFallbackState::DetectingCapabilities;
        let hdmi = init.transition(AudioFallbackEvent::StartStream {
            kind: StreamMediaKind::DolbyAtmosEac3Joc,
            track_rate_hz: 48_000,
            passthrough_enabled: true,
            sink_supports_iec958_eac3: true,
            orender_available: true,
        });
        assert_eq!(hdmi, AudioFallbackState::PassthroughIec61937);

        let sub = hdmi.transition(AudioFallbackEvent::PassthroughDeviceLost {
            orender_available: true,
        });
        assert_eq!(sub, AudioFallbackState::AtmosSubprocessOrender);

        let core = sub.transition(AudioFallbackEvent::OrenderSubprocessFailed {
            reason: "orender EOF".to_string(),
        });
        assert!(matches!(
            core,
            AudioFallbackState::CoreEac3PcmFallback { .. }
        ));
    }
}
