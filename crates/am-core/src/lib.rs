//! Hesper 核心契约、状态机、无锁时钟读接口与配置模型。

pub mod backend;
pub mod cache;
pub mod clock;
pub mod config;
pub mod fallback;
pub mod i18n;
pub mod offset;
pub mod playback;
pub mod queue;
pub mod radio;
pub mod session;
pub mod theme;

pub use backend::PlaybackBackend;
pub use cache::{CacheStats, XdgCacheStore, format_human_size};

pub use clock::{
    AtomicClockStore, AudioClockReader, AudioClockSnapshot, ClockReading,
    compute_extrapolated_position,
};
pub use config::{
    AtmosOutputMode, AudioQualityPriority, FluidEngine, FluidFrameRate, FluidRenderScale,
    FluidSettings, HesperConfig, HiresPipewireConfigGuide, normalize_last_page_key,
    normalize_persisted_page_key,
};
pub use fallback::{AudioFallbackEvent, AudioFallbackState, AudioRouteTarget, StreamMediaKind};
pub use i18n::{
    AppLanguage, CountUnit, ResolvedLanguage, active_language, format_count, format_count_for,
    format_song_count, format_song_count_for, set_active_language, tr, tr_for,
    translate_count_text, translate_song_count_text, translate_ui_markup, translate_ui_text,
};
pub use offset::{DeviceOffsetKey, LyricsOffsetStore, OutputRouteMode};
pub use playback::{
    BitPerfectBadge, NonBitPerfectReason, PlaybackCommand, PlaybackController, PlaybackError,
    PlaybackEvent, PlaybackSnapshot, PlaybackState, TrackMetadata, check_strict_bit_perfect,
    evaluate_bit_perfect_badge,
};
pub use queue::{
    PlaybackControlState, PlaybackQueueEngine, QueueAdvance, QueueEntryOrigin, QueueSource,
    QueueTrackId, RemoveQueueOutcome, RepeatMode,
};
pub use radio::{is_live_track_id, live_station_id, live_track_id};
pub use session::{PlaybackSession, SessionTrack};
pub use theme::{DynamicPalette, RgbaColor};
