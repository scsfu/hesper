//! Bit-Perfect / 硬件直通徽章表现层与 PipeWire Hi-Res 配置引导辅助模块。

use am_core::{BitPerfectBadge, HiresPipewireConfigGuide, NonBitPerfectReason, PlaybackError};

/// 徽章语义色调。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    Green,
    Yellow,
    Error,
    Neutral,
}

impl BadgeTone {
    /// 对应 `style.css` 的 pill 样式类名。
    pub fn css_class(self) -> Option<&'static str> {
        match self {
            Self::Green => Some("hesper-badge-green"),
            Self::Yellow => Some("hesper-badge-yellow"),
            Self::Error => Some("hesper-badge-error"),
            Self::Neutral => Some("hesper-badge-neutral"),
        }
    }
}

/// 徽章与错误弹窗的完整 UI 展示详情。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeDetails {
    pub tone: BadgeTone,
    pub pill_text: String,
    pub headline: String,
    pub explanation: String,
    pub action_hint: Option<String>,
    pub recommends_hires_guide: bool,
}

/// `99-hesper-hires.conf` 配置引导文本包。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiresGuidePresentation {
    pub conf_path: &'static str,
    pub conf_content: &'static str,
    pub shell_command: String,
}

/// 构造 `99-hesper-hires.conf` 的格式化引导说明（复用 `am_core::HiresPipewireConfigGuide`）。
pub fn format_hires_pipewire_guide() -> HiresGuidePresentation {
    let conf_path = HiresPipewireConfigGuide::RELATIVE_CONF_PATH;
    let conf_content = HiresPipewireConfigGuide::recommended_conf_content();
    let shell_command = format!(
        "mkdir -p ~/.config/pipewire/pipewire.conf.d\ncat <<'EOF' > {conf_path}\n{conf_content}EOF\nsystemctl --user restart pipewire wireplumber"
    );
    HiresGuidePresentation {
        conf_path,
        conf_content,
        shell_command,
    }
}

/// 将 `am-core` 的 [`BitPerfectBadge`] 映射为 UI 展示色调与文本。
pub fn format_badge_presentation(badge: &BitPerfectBadge) -> (BadgeTone, String) {
    let details = describe_badge(badge);
    (details.tone, details.pill_text)
}

/// 为底部播放栏紧凑状态芯片生成短文本标签（如 `24/96`、`44.1→48`、`Vol`、`Mismatch`）。
pub fn format_compact_badge_label(
    badge: &BitPerfectBadge,
    playback_error: Option<&PlaybackError>,
) -> String {
    if let Some(err) = playback_error {
        return match err {
            PlaybackError::ClockMismatch { .. } => "Mismatch".to_string(),
            _ => "Error".to_string(),
        };
    }
    match badge {
        BitPerfectBadge::BitPerfect { rate_hz, bit_depth } => {
            format!("{bit_depth}/{}", format_khz(*rate_hz))
        }
        BitPerfectBadge::NonBitPerfect {
            reason: NonBitPerfectReason::SoftwareVolumeActive,
            ..
        } => "Vol".to_string(),
        BitPerfectBadge::NonBitPerfect {
            track_hz,
            output_hz,
            ..
        } => format!("{}→{}", format_khz(*track_hz), format_khz(*output_hz)),
        BitPerfectBadge::PassthroughIec61937 { carrier_hz } => {
            format!("IEC {}k", format_khz(*carrier_hz))
        }
        BitPerfectBadge::AtmosRendered { .. } => "Atmos".to_string(),
        BitPerfectBadge::Inactive => "Audio".to_string(),
    }
}

/// 生成包含可操作诊断与 PipeWire 指引建议的完整徽章描述。
pub fn describe_badge(badge: &BitPerfectBadge) -> BadgeDetails {
    match badge {
        BitPerfectBadge::BitPerfect { rate_hz, bit_depth } => {
            let rate_str = format_khz(*rate_hz);
            BadgeDetails {
                tone: BadgeTone::Green,
                pill_text: format!("Bit-Perfect · {bit_depth}bit / {rate_str} kHz"),
                headline: format!("Bit-Perfect Direct Output ({bit_depth}-bit / {rate_str} kHz)"),
                explanation: "PipeWire driver clock matches the track sample rate with zero resampling and 100% unity software volume.".to_string(),
                action_hint: None,
                recommends_hires_guide: false,
            }
        }
        BitPerfectBadge::NonBitPerfect {
            track_hz,
            output_hz,
            reason,
        } => {
            let track_str = format_khz(*track_hz);
            let output_str = format_khz(*output_hz);
            let (reason_tag, explanation, action_hint, recommends_hires_guide) =
                describe_non_bit_perfect_reason(reason, *track_hz, *output_hz);
            BadgeDetails {
                tone: BadgeTone::Yellow,
                pill_text: format!("Non-Bit-Perfect ({track_str} -> {output_str} kHz · {reason_tag})"),
                headline: format!("Non-Bit-Perfect Output ({track_str} -> {output_str} kHz)"),
                explanation,
                action_hint: Some(action_hint),
                recommends_hires_guide,
            }
        }
        BitPerfectBadge::PassthroughIec61937 { carrier_hz } => {
            let rate_str = format_khz(*carrier_hz);
            BadgeDetails {
                tone: BadgeTone::Green,
                pill_text: format!("IEC61937 直通 · {rate_str} kHz"),
                headline: format!("HDMI IEC 61937 Passthrough ({rate_str} kHz carrier)"),
                explanation: "Encoded bitstream is passed directly to the AVR over IEC 61937 at unity volume.".to_string(),
                action_hint: None,
                recommends_hires_guide: false,
            }
        }
        BitPerfectBadge::AtmosRendered { renderer } => BadgeDetails {
            tone: BadgeTone::Green,
            pill_text: format!("Atmos · {renderer}"),
            headline: format!("Spatial Audio Rendered via {renderer}"),
            explanation: "Dolby Atmos E-AC-3 JOC stream is decoded and rendered through the isolated spatial subprocess.".to_string(),
            action_hint: None,
            recommends_hires_guide: false,
        },
        BitPerfectBadge::Inactive => BadgeDetails {
            tone: BadgeTone::Neutral,
            pill_text: "Idle".to_string(),
            headline: "Audio Output Idle".to_string(),
            explanation: "No active PipeWire stream is currently playing.".to_string(),
            action_hint: None,
            recommends_hires_guide: false,
        },
    }
}

/// 为 Strict 模式触发的 `ClockMismatch` 生成明确的红色错误状态展示。
pub fn describe_clock_mismatch(
    requested_hz: u32,
    actual_hz: u32,
    reason: &NonBitPerfectReason,
) -> BadgeDetails {
    let req_str = format_khz(requested_hz);
    let act_str = format_khz(actual_hz);
    let (reason_tag, explanation, action_hint, recommends_hires_guide) =
        describe_non_bit_perfect_reason(reason, requested_hz, actual_hz);
    BadgeDetails {
        tone: BadgeTone::Error,
        pill_text: format!("Clock Mismatch · {req_str} -> {act_str} kHz ({reason_tag})"),
        headline: format!(
            "Strict Bit-Perfect Halted ({req_str} kHz requested, driver at {act_str} kHz)"
        ),
        explanation,
        action_hint: Some(action_hint),
        recommends_hires_guide,
    }
}

/// 将任意 [`PlaybackError`] 映射为徽章与错误详情展示。
pub fn describe_playback_error(err: &PlaybackError) -> BadgeDetails {
    match err {
        PlaybackError::ClockMismatch {
            requested_hz,
            actual_hz,
            reason,
        } => describe_clock_mismatch(*requested_hz, *actual_hz, reason),
        PlaybackError::AuthExpired(detail) => BadgeDetails {
            tone: BadgeTone::Error,
            pill_text: "Auth Expired".to_string(),
            headline: "Apple Music Session Expired".to_string(),
            explanation: detail.clone(),
            action_hint: Some(
                "Open Account & Wrapper settings to re-import cookies.txt or media-user-token."
                    .to_string(),
            ),
            recommends_hires_guide: false,
        },
        PlaybackError::DrmFailure(detail) => BadgeDetails {
            tone: BadgeTone::Error,
            pill_text: "DRM / Wrapper Error".to_string(),
            headline: "FairPlay Decryption or Wrapper Error".to_string(),
            explanation: detail.clone(),
            action_hint: Some(
                "Verify Wrapper v2 is running on 127.0.0.1 and complete any pending 2FA challenge."
                    .to_string(),
            ),
            recommends_hires_guide: false,
        },
        PlaybackError::AudioFailure(detail) => BadgeDetails {
            tone: BadgeTone::Error,
            pill_text: "Audio Error".to_string(),
            headline: "Audio Device or Decoder Error".to_string(),
            explanation: detail.clone(),
            action_hint: Some(
                "Check the active PipeWire output sink and retry playback.".to_string(),
            ),
            recommends_hires_guide: false,
        },
    }
}

fn describe_non_bit_perfect_reason(
    reason: &NonBitPerfectReason,
    track_hz: u32,
    output_hz: u32,
) -> (&'static str, String, String, bool) {
    let track_str = format_khz(track_hz);
    let output_str = format_khz(output_hz);
    match reason {
        NonBitPerfectReason::SoftwareVolumeActive => (
            "SoftwareVolumeActive",
            "Software volume is below 100%, so PipeWire/Hesper applies floating-point gain scaling."
                .to_string(),
            "Raise software volume to 100% or enable Strict Bit-Perfect mode to lock unity gain."
                .to_string(),
            false,
        ),
        NonBitPerfectReason::AllowedRatesNotConfigured => (
            "AllowedRatesNotConfigured",
            format!(
                "PipeWire default.clock.allowed-rates does not permit {track_str} kHz (driver locked at {output_str} kHz)."
            ),
            format!(
                "Install {} with [ 44100 48000 88200 96000 176400 192000 ] and restart PipeWire.",
                HiresPipewireConfigGuide::RELATIVE_CONF_PATH
            ),
            true,
        ),
        NonBitPerfectReason::ClockLockedByOtherStream => (
            "ClockLockedByOtherStream",
            format!(
                "Another active audio stream (e.g., browser or desktop audio) is holding the hardware clock at {output_str} kHz instead of {track_str} kHz."
            ),
            "Pause or close other applications outputting to the same DAC so PipeWire can switch clock rates."
                .to_string(),
            true,
        ),
        NonBitPerfectReason::SinkFormatUnsupported => (
            "SinkFormatUnsupported",
            format!(
                "The selected output sink does not advertise native hardware support for {track_str} kHz (operating at {output_str} kHz)."
            ),
            "Select a Hi-Res capable USB/optical/HDMI DAC sink or disable Strict mode to allow resampling."
                .to_string(),
            false,
        ),
        NonBitPerfectReason::AtmosDownmixed => (
            "AtmosDownmixed",
            "Dolby Atmos E-AC-3 JOC fell back to 5.1 Core / stereo PCM downmix.".to_string(),
            "Check spatial renderer configuration or disable Strict Bit-Perfect for Atmos fallback."
                .to_string(),
            false,
        ),
    }
}

fn format_khz(hz: u32) -> String {
    if hz.is_multiple_of(1000) {
        format!("{}", hz / 1000)
    } else {
        format!("{:.1}", hz as f64 / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_green_yellow_and_idle_badges() {
        let (tone, text) = format_badge_presentation(&BitPerfectBadge::BitPerfect {
            rate_hz: 96_000,
            bit_depth: 24,
        });
        assert_eq!(tone, BadgeTone::Green);
        assert!(text.contains("96 kHz"));
        assert!(text.contains("24bit"));

        let (tone, text) = format_badge_presentation(&BitPerfectBadge::NonBitPerfect {
            track_hz: 44_100,
            output_hz: 48_000,
            reason: NonBitPerfectReason::AllowedRatesNotConfigured,
        });
        assert_eq!(tone, BadgeTone::Yellow);
        assert!(text.contains("44.1 -> 48 kHz"));
        assert!(text.contains("AllowedRatesNotConfigured"));

        assert_eq!(
            format_badge_presentation(&BitPerfectBadge::Inactive).0,
            BadgeTone::Neutral
        );
    }

    #[test]
    fn describes_all_non_bit_perfect_reasons_with_actionable_hints() {
        let cases = [
            (NonBitPerfectReason::SoftwareVolumeActive, false, "100%"),
            (
                NonBitPerfectReason::AllowedRatesNotConfigured,
                true,
                "99-hesper-hires.conf",
            ),
            (
                NonBitPerfectReason::ClockLockedByOtherStream,
                true,
                "Pause or close",
            ),
            (
                NonBitPerfectReason::SinkFormatUnsupported,
                false,
                "Hi-Res capable",
            ),
            (NonBitPerfectReason::AtmosDownmixed, false, "downmix"),
        ];

        for (reason, expects_guide, expected_fragment) in cases {
            let details = describe_badge(&BitPerfectBadge::NonBitPerfect {
                track_hz: 192_000,
                output_hz: 48_000,
                reason: reason.clone(),
            });
            assert_eq!(details.tone, BadgeTone::Yellow);
            assert_eq!(details.recommends_hires_guide, expects_guide);
            let combined = format!(
                "{} {}",
                details.explanation,
                details.action_hint.as_deref().unwrap_or("")
            );
            assert!(
                combined.contains(expected_fragment),
                "missing `{expected_fragment}` for {reason:?}: {combined}"
            );
        }
    }

    #[test]
    fn describes_passthrough_atmos_and_strict_clock_mismatch_error() {
        let passthrough = describe_badge(&BitPerfectBadge::PassthroughIec61937 {
            carrier_hz: 192_000,
        });
        assert_eq!(passthrough.tone, BadgeTone::Green);
        assert!(passthrough.pill_text.contains("192 kHz"));

        let atmos = describe_badge(&BitPerfectBadge::AtmosRendered {
            renderer: "orender".to_string(),
        });
        assert_eq!(atmos.tone, BadgeTone::Green);
        assert!(atmos.pill_text.contains("orender"));

        let err = PlaybackError::ClockMismatch {
            requested_hz: 96_000,
            actual_hz: 48_000,
            reason: NonBitPerfectReason::AllowedRatesNotConfigured,
        };
        let details = describe_playback_error(&err);
        assert_eq!(details.tone, BadgeTone::Error);
        assert_eq!(details.tone.css_class(), Some("hesper-badge-error"));
        assert!(details.recommends_hires_guide);
        assert!(details.pill_text.contains("Clock Mismatch"));
        assert!(details.headline.contains("96 kHz"));
        assert!(details.headline.contains("48 kHz"));
    }

    #[test]
    fn formats_hires_pipewire_guide_using_am_core_contract() {
        let guide = format_hires_pipewire_guide();
        assert_eq!(
            guide.conf_path,
            HiresPipewireConfigGuide::RELATIVE_CONF_PATH
        );
        assert_eq!(
            guide.conf_content,
            HiresPipewireConfigGuide::recommended_conf_content()
        );
        assert!(guide.shell_command.contains("default.clock.allowed-rates"));
        assert!(
            guide
                .shell_command
                .contains("systemctl --user restart pipewire wireplumber")
        );
    }

    #[test]
    fn formats_compact_badge_labels() {
        assert_eq!(
            format_compact_badge_label(&BitPerfectBadge::Inactive, None),
            "Audio"
        );
        assert_eq!(
            format_compact_badge_label(
                &BitPerfectBadge::BitPerfect {
                    rate_hz: 96_000,
                    bit_depth: 24
                },
                None
            ),
            "24/96"
        );
        assert_eq!(
            format_compact_badge_label(
                &BitPerfectBadge::NonBitPerfect {
                    track_hz: 44_100,
                    output_hz: 48_000,
                    reason: NonBitPerfectReason::SoftwareVolumeActive,
                },
                None
            ),
            "Vol"
        );
        assert_eq!(
            format_compact_badge_label(
                &BitPerfectBadge::NonBitPerfect {
                    track_hz: 44_100,
                    output_hz: 48_000,
                    reason: NonBitPerfectReason::AllowedRatesNotConfigured,
                },
                None
            ),
            "44.1→48"
        );
        assert_eq!(
            format_compact_badge_label(
                &BitPerfectBadge::Inactive,
                Some(&PlaybackError::ClockMismatch {
                    requested_hz: 96_000,
                    actual_hz: 48_000,
                    reason: NonBitPerfectReason::AllowedRatesNotConfigured,
                })
            ),
            "Mismatch"
        );
    }
}
