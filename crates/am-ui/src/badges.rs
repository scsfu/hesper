//! Bit-Perfect / 硬件直通徽章表现层辅助函数。

use am_core::BitPerfectBadge;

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
            Self::Neutral => None,
        }
    }
}

/// 将 `am-core` 的 [`BitPerfectBadge`] 映射为 UI 展示色调与文本。
pub fn format_badge_presentation(badge: &BitPerfectBadge) -> (BadgeTone, String) {
    match badge {
        BitPerfectBadge::BitPerfect { rate_hz, bit_depth } => (
            BadgeTone::Green,
            format!(
                "Bit-Perfect · {bit_depth}bit / {} kHz",
                format_khz(*rate_hz)
            ),
        ),
        BitPerfectBadge::NonBitPerfect {
            track_hz,
            output_hz,
            reason,
        } => (
            BadgeTone::Yellow,
            format!(
                "Non-Bit-Perfect ({} -> {} kHz · {reason:?})",
                format_khz(*track_hz),
                format_khz(*output_hz)
            ),
        ),
        BitPerfectBadge::PassthroughIec61937 { carrier_hz } => (
            BadgeTone::Green,
            format!("IEC61937 直通 · {} kHz", format_khz(*carrier_hz)),
        ),
        BitPerfectBadge::AtmosRendered { renderer } => {
            (BadgeTone::Green, format!("Atmos · {renderer}"))
        }
        BitPerfectBadge::Inactive => (BadgeTone::Neutral, "Idle".to_string()),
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
    use am_core::NonBitPerfectReason;

    #[test]
    fn formats_green_yellow_and_idle_badges() {
        let (tone, text) = format_badge_presentation(&BitPerfectBadge::BitPerfect {
            rate_hz: 96_000,
            bit_depth: 24,
        });
        assert_eq!(tone, BadgeTone::Green);
        assert!(text.contains("96 kHz"));

        let (tone, text) = format_badge_presentation(&BitPerfectBadge::NonBitPerfect {
            track_hz: 44_100,
            output_hz: 48_000,
            reason: NonBitPerfectReason::AllowedRatesNotConfigured,
        });
        assert_eq!(tone, BadgeTone::Yellow);
        assert!(text.contains("44.1 -> 48 kHz"));

        assert_eq!(
            format_badge_presentation(&BitPerfectBadge::Inactive).0,
            BadgeTone::Neutral
        );
    }
}
