//! 按输出设备与路由模式记忆歌词延迟校准。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// 音频输出路由模式，作为设备延迟记忆的二级维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputRouteMode {
    PcmBitPerfect,
    PcmStandard,
    AtmosBinaural,
    AtmosMultichannel,
    HdmiPassthrough,
}

impl OutputRouteMode {
    pub fn as_key_str(self) -> &'static str {
        match self {
            Self::PcmBitPerfect => "pcm_bit_perfect",
            Self::PcmStandard => "pcm_standard",
            Self::AtmosBinaural => "atmos_binaural",
            Self::AtmosMultichannel => "atmos_multichannel",
            Self::HdmiPassthrough => "hdmi_passthrough",
        }
    }
}

/// 唯一标识某一输出 Sink 与模式的键。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceOffsetKey {
    pub sink_node_name: String,
    pub mode: OutputRouteMode,
}

impl DeviceOffsetKey {
    pub fn new(sink_node_name: impl Into<String>, mode: OutputRouteMode) -> Self {
        Self {
            sink_node_name: sink_node_name.into(),
            mode,
        }
    }

    pub fn format_key(&self) -> String {
        format!("{}::{}", self.sink_node_name, self.mode.as_key_str())
    }
}

/// 持久化在 `$XDG_CONFIG_HOME/hesper/config.toml` 中的毫秒级歌词偏移表。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricsOffsetStore {
    /// 精确键 `<sink_node_name>::<mode>` -> 偏移毫秒（正数提前歌词，负数延后歌词）。
    #[serde(default)]
    pub entries: BTreeMap<String, i32>,
}

impl LyricsOffsetStore {
    /// 按精确 `(sink, mode)` -> 同 `sink` 下的 `PcmStandard` -> `0 ms` 顺序回退查询。
    pub fn resolve_ms(&self, sink_node_name: &str, mode: OutputRouteMode) -> i32 {
        let exact = DeviceOffsetKey::new(sink_node_name, mode).format_key();
        if let Some(&val) = self.entries.get(&exact) {
            return val;
        }
        if mode != OutputRouteMode::PcmStandard {
            let fallback =
                DeviceOffsetKey::new(sink_node_name, OutputRouteMode::PcmStandard).format_key();
            if let Some(&val) = self.entries.get(&fallback) {
                return val;
            }
        }
        0
    }

    pub fn set_ms(
        &mut self,
        sink_node_name: impl Into<String>,
        mode: OutputRouteMode,
        offset_ms: i32,
    ) {
        let key = DeviceOffsetKey::new(sink_node_name, mode).format_key();
        self.entries.insert(key, offset_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_song_offsets_are_ignored_and_device_calibration_survives() {
        let store: LyricsOffsetStore =
            toml::from_str("[entries]\n'dac::pcm_standard' = -45\n[tracks]\n'i.a' = 350").unwrap();
        assert_eq!(store.resolve_ms("dac", OutputRouteMode::PcmStandard), -45);
        assert!(!toml::to_string(&store).unwrap().contains("tracks"));
    }

    #[test]
    fn offset_lookup_uses_exact_then_standard_then_zero() {
        let mut store = LyricsOffsetStore::default();
        store.set_ms("usb-dac", OutputRouteMode::PcmStandard, -25);
        store.set_ms("usb-dac", OutputRouteMode::PcmBitPerfect, 15);
        store.set_ms("hdmi-avr", OutputRouteMode::HdmiPassthrough, -180);

        assert_eq!(
            store.resolve_ms("usb-dac", OutputRouteMode::PcmBitPerfect),
            15
        );
        assert_eq!(
            store.resolve_ms("usb-dac", OutputRouteMode::AtmosBinaural),
            -25
        );
        assert_eq!(
            store.resolve_ms("hdmi-avr", OutputRouteMode::HdmiPassthrough),
            -180
        );
        assert_eq!(
            store.resolve_ms("unknown-sink", OutputRouteMode::PcmBitPerfect),
            0
        );
    }
}
