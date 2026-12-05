//! `am-lyrics`: 原生 TTML 解析与 240Hz GTK4 AMLL 歌词渲染引擎。

pub mod fluid;
pub mod fluid_view;
pub mod interlude;
pub mod layout_engine;
pub mod metrics;
pub mod render;
pub mod spring;
pub mod timeline;
pub mod ttml;
pub mod view;
pub mod word_anim;

pub use fluid::{FLUID_REGEN_INTERVAL_US, FLUID_TEXTURE_SIZE, FluidBackground};
pub use fluid_view::FluidBackgroundView;
pub use interlude::{InterludeDotsSnapshot, InterludeDotsState};
pub use layout_engine::NARROW_FULLSCREEN_LYRICS_INSET_PX;
pub use metrics::{
    BLUR_DOWNGRADE_THRESHOLD_MS, ClockSample, ClockTracker, FrameLatencyStats, FrameLatencyTracker,
    MAX_FRAME_DT_SECS, RESUME_SNAP_GAP_SECS, TARGET_FRAME_BUDGET_MS, TARGET_RENDER_MS,
};
pub use spring::{POS_Y_DEFAULT, SCALE_BG_DEFAULT, SCALE_MAIN_DEFAULT, Spring, SpringParams};
pub use timeline::{
    MIN_INTERLUDE_GAP_MS, PlayerInterlude, ProcessedLine, ProcessedLyrics, TimelineController,
    TimelineSnapshot,
};
pub use ttml::{
    AgentRole, LyricLine, LyricSyllable, LyricsTimingMode, ParsedLyrics, TtmlError,
    clean_lyrics_timeline, parse_ttml, parse_ttml_timestamp,
};
pub use view::LyricsView;
