//! On-demand playback boundary. Network and format-specific state stays with
//! the source. The audio engine owns decoding, routing and the playback clock.
use std::io::{Read, Seek};
use std::pin::Pin;
use std::sync::{Arc, atomic::AtomicBool};

use crate::{AudioQualityPriority, PlaybackError};

pub type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy)]
pub struct TrackRequest<'a> {
    pub id: &'a str,
    pub storefront: &'a str,
    pub quality: AudioQualityPriority,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResolvePurpose {
    Playback,
    Restore,
}

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("No active playback session")]
    SignedOut,
    #[error("Playback session expired")]
    SessionExpired,
    #[error("Playback backend unavailable: {0}")]
    Unavailable(String),
    #[error(transparent)]
    Playback(#[from] PlaybackError),
}

/// Calls may overlap. Speculative work must be safe to drop at any await.
pub trait PlaybackBackend: Send + Sync {
    fn resolve<'a>(
        &'a self,
        request: TrackRequest<'a>,
        purpose: ResolvePurpose,
    ) -> BackendFuture<'a, Result<Arc<PlaybackPlan>, BackendError>>;

    /// A miss leaves the caller free to resolve in the foreground.
    fn prefetch<'a>(
        &'a self,
        request: TrackRequest<'a>,
        remaining_ms: u64,
    ) -> BackendFuture<'a, Option<Arc<PlaybackPlan>>>;

    fn invalidate<'a>(&'a self, id: &'a str) -> BackendFuture<'a, ()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnlineQualityTier {
    HiResAlac { sample_rate_hz: u32, bit_depth: u8 },
    LosslessAlac { sample_rate_hz: u32, bit_depth: u8 },
    Aac256Fallback,
    DolbyAtmosEac3 { channels: u16 },
}

impl OnlineQualityTier {
    pub fn priority(self) -> AudioQualityPriority {
        match self {
            Self::DolbyAtmosEac3 { .. } => AudioQualityPriority::DolbyAtmos,
            Self::HiResAlac { .. } => AudioQualityPriority::HiResLossless,
            Self::LosslessAlac { .. } => AudioQualityPriority::Lossless48k,
            Self::Aac256Fallback => AudioQualityPriority::HighQualityAac,
        }
    }
}

pub struct PlaybackPlan {
    pub id: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub quality_tier: OnlineQualityTier,
    pub variants: Vec<OnlineQualityTier>,
    /// Constructing an input is cheap. Only the blocking worker opens it.
    pub input_at: Box<dyn Fn(u64) -> PlaybackInput + Send + Sync>,
}

/// Forward-only sources report Unsupported for SeekFrom::End. Reads block
/// until bytes, EOF, cancellation or a terminal error.
pub trait PlaybackReader: Read + Seek + Send {}
impl<R: Read + Seek + Send> PlaybackReader for R {}

pub type OpenReader =
    Box<dyn FnOnce(Arc<AtomicBool>) -> Result<Box<dyn PlaybackReader>, PlaybackError> + Send>;

pub struct PlaybackInput {
    pub start_pts_ms: u64,
    /// Absolute target for the decoder after a coarse source seek.
    pub post_open_seek_ms: Option<u64>,
    pub open: OpenReader,
}

impl PlaybackInput {
    pub fn new(start_pts_ms: u64, target_ms: u64, open: OpenReader) -> Self {
        Self {
            start_pts_ms,
            post_open_seek_ms: (target_ms > start_pts_ms).then_some(target_ms),
            open,
        }
    }
}
