//! 集中收拢 PipeWire / SPA 窄范围 `unsafe` FFI 封装。
//!
//! `pipewire 0.10.1` 已封装 `pw_stream_get_time_n`（`v0_3_50`）、`flush` 与 `set_control`，
//! 但 `pw_stream_get_nsec` 仍标注 `TODO`，故集中在此模块安全暴露。

use std::io::Cursor;

use libspa_sys as spa_sys;
use pipewire as pw;
use pw::spa;
use spa::pod::serialize::PodSerializer;

/// RT-safe 读取 PipeWire 流当前单调时钟（纳秒），与 `Stream::time()` 的 `now` 对齐用于 240Hz 外推。
///
/// # Safety
/// `stream.as_raw_ptr()` 由活着的 `pw::stream::Stream` 引用保证非空有效；
/// 根据 `<pipewire/stream.h>` 声明，`pw_stream_get_nsec` 为线程安全 / RT-safe 只读查询。
#[inline]
pub fn stream_get_nsec(stream: &pw::stream::Stream) -> u64 {
    unsafe { pipewire_sys::pw_stream_get_nsec(stream.as_raw_ptr()) }
}

/// 构造 PipeWire `SPA_PARAM_EnumFormat` 的无损 `S32LE` PCM Pod（匹配指定采样率与声道数）。
pub fn build_s32le_format_pod(rate_hz: u32, channels: u32) -> Result<Vec<u8>, String> {
    let mut audio_info = spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(spa::param::audio::AudioFormat::S32LE);
    audio_info.set_rate(rate_hz);
    audio_info.set_channels(channels);

    let mut position = [0u32; spa::param::audio::MAX_CHANNELS];
    if channels == 1 {
        position[0] = spa_sys::SPA_AUDIO_CHANNEL_MONO;
    } else {
        position[0] = spa_sys::SPA_AUDIO_CHANNEL_FL;
        position[1] = spa_sys::SPA_AUDIO_CHANNEL_FR;
        if channels >= 6 {
            position[2] = spa_sys::SPA_AUDIO_CHANNEL_FC;
            position[3] = spa_sys::SPA_AUDIO_CHANNEL_LFE;
            position[4] = spa_sys::SPA_AUDIO_CHANNEL_RL;
            position[5] = spa_sys::SPA_AUDIO_CHANNEL_RR;
        }
    }
    audio_info.set_position(position);

    let (cursor, _) = PodSerializer::serialize(
        Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa_sys::SPA_TYPE_OBJECT_Format,
            id: spa_sys::SPA_PARAM_EnumFormat,
            properties: audio_info.into(),
        }),
    )
    .map_err(|e| format!("序列化 SPA AudioInfoRaw Pod 失败: {e:?}"))?;

    Ok(cursor.into_inner())
}

/// M3：构造 PipeWire `SPA_PARAM_EnumFormat` 的 HDMI IEC 61937 E-AC-3 直通 Pod（严格使用 `libspa_sys`）。
pub fn build_iec958_eac3_format_pod(carrier_rate_hz: u32) -> Result<Vec<u8>, String> {
    let rate = if carrier_rate_hz == 0 {
        crate::atmos_ipc::IEC61937_EAC3_CARRIER_HZ
    } else {
        carrier_rate_hz
    };
    let props = vec![
        spa::pod::Property {
            key: spa_sys::SPA_FORMAT_mediaType,
            flags: spa::pod::PropertyFlags::empty(),
            value: spa::pod::Value::Id(spa::utils::Id(spa_sys::SPA_MEDIA_TYPE_audio)),
        },
        spa::pod::Property {
            key: spa_sys::SPA_FORMAT_mediaSubtype,
            flags: spa::pod::PropertyFlags::empty(),
            value: spa::pod::Value::Id(spa::utils::Id(spa_sys::SPA_MEDIA_SUBTYPE_iec958)),
        },
        spa::pod::Property {
            key: spa_sys::SPA_FORMAT_AUDIO_iec958Codec,
            flags: spa::pod::PropertyFlags::empty(),
            value: spa::pod::Value::Id(spa::utils::Id(spa_sys::SPA_AUDIO_IEC958_CODEC_EAC3)),
        },
        spa::pod::Property {
            key: spa_sys::SPA_FORMAT_AUDIO_rate,
            flags: spa::pod::PropertyFlags::empty(),
            value: spa::pod::Value::Int(rate as i32),
        },
    ];

    let (cursor, _) = PodSerializer::serialize(
        Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa_sys::SPA_TYPE_OBJECT_Format,
            id: spa_sys::SPA_PARAM_EnumFormat,
            properties: props,
        }),
    )
    .map_err(|e| format!("序列化 SPA IEC958 E-AC-3 Pod 失败: {e:?}"))?;

    Ok(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iec958_eac3_format_pod_serializes_valid_pod() {
        let bytes = build_iec958_eac3_format_pod(0).expect("serialize iec958 pod");
        assert!(!bytes.is_empty());
        assert!(spa::pod::Pod::from_bytes(&bytes).is_some());
    }
}
