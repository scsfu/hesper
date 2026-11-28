//! Hesper 音频解码与 PipeWire Hi-Res 动态采样率直出引擎（M1a）。

pub mod decoder;
pub mod ffi_pw;
pub mod pipewire_engine;
pub mod rate_switch;

pub use decoder::{AudioDecoder, AudioStreamInfo, DecodedPcmChunk, DecoderError, FfmpegDecoder};
pub use pipewire_engine::{
    DecoderTrackSource, InteractiveTrackControl, LocalPlaybackEngine, OpenDecoderFn,
    PlayLocalOutcome, TrackEndReason, TrackPlaybackReport,
};
pub use rate_switch::{ClockVerdict, RateSwitchAction, RateSwitchPlanner};
