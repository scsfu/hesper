//! 独立记忆输出设备校准与逐曲歌词偏移。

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
    /// 播放曲目 ID -> 毫秒，叠加到设备校准。旧版本只有 entries。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tracks: BTreeMap<String, i32>,
}

impl LyricsOffsetStore {
    pub fn track_ms(&self, track_id: &str) -> i32 {
        self.tracks
            .get(track_id)
            .copied()
            .unwrap_or_default()
            .clamp(-2000, 2000)
    }

    pub fn set_track_ms(&mut self, track_id: &str, ms: i32) {
        if track_id.is_empty() {
            return;
        }
        if ms == 0 {
            self.tracks.remove(track_id);
        } else {
            self.tracks
                .insert(track_id.to_owned(), ms.clamp(-2000, 2000));
        }
    }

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
    fn per_track_offsets_survive_toml_roundtrip_and_reset_independently() {
        let mut store: LyricsOffsetStore = toml::from_str("[entries]\n").unwrap();
        store.set_ms("dac", OutputRouteMode::PcmStandard, -45);
        store.set_track_ms("i.a", 350);
        store.set_track_ms("42", -8000);
        let mut saved: LyricsOffsetStore =
            toml::from_str(&toml::to_string(&store).unwrap()).unwrap();
        assert_eq!(saved.track_ms("i.a"), 350);
        assert_eq!(saved.track_ms("42"), -2000);
        assert_eq!(saved.track_ms("43"), 0);
        saved.set_track_ms("i.a", 0);
        assert!(!saved.tracks.contains_key("i.a"));
        assert_eq!(saved.resolve_ms("dac", OutputRouteMode::PcmStandard), -45);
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
