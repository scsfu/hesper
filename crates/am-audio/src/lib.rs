//! Hesper 音频解码与 PipeWire Hi-Res 动态采样率直出引擎（M1a）。

pub mod atmos_ipc;
pub mod decoder;
pub mod ffi_pw;
pub mod pipewire_engine;
pub mod rate_switch;

pub use atmos_ipc::{
    AtmosPacketPipeline, AtmosPipelineMode, AtmosPumpOutput, IEC61937_EAC3_BURST_BYTES,
    IEC61937_EAC3_CARRIER_HZ, Iec61937Packer, OrenderDiscovery, OrenderIoError, OrenderLaunchPlan,
    OrenderSubprocess, SpeakerCoordSpec, badge_for_atmos_fallback, build_orender_launch_plan,
    builtin_speaker_preset, count_yaml_layout_channels, f32_to_s32le, find_system_speaker_layout,
    format_omniphony_layout_yaml, iec61937_burst_to_s32le_slots,
    resolve_or_materialize_speaker_layout,
};
pub use decoder::{
    AudioDecoder, AudioStreamInfo, DecodedPcmChunk, DecoderError, EncodedAudioPacket, FfmpegDecoder,
};
pub use pipewire_engine::{
    DecoderTrackSource, InteractiveTrackControl, LocalPlaybackEngine, OpenDecoderFn,
    PlayLocalOutcome, TrackEndReason, TrackPlaybackReport,
};
pub use rate_switch::{ClockVerdict, RateSwitchAction, RateSwitchPlanner};
