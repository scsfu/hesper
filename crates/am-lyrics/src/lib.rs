//! `am-lyrics`: 原生 TTML 解析与 240Hz GTK4 歌词渲染组件（M2 骨架锁定契约）。

pub mod fluid;
pub mod fluid_view;
pub mod layout;
pub mod ttml;
pub mod view;

pub use fluid::{FLUID_REGEN_INTERVAL_US, FLUID_TEXTURE_SIZE, FluidBackground};
pub use fluid_view::FluidBackgroundView;

pub use layout::{
    BLUR_DOWNGRADE_THRESHOLD_MS, ClockTracker, FrameLatencyStats, FrameLatencyTracker,
    HIGHLIGHT_FADEOUT_SECS, HitTestResult, InterludeLayout, LineAnimState, LineAnimationBank,
    MeasuredLineMeta, SpringScrollState, TARGET_FRAME_BUDGET_MS, TARGET_RENDER_MS,
    compute_active_interlude, compute_active_lines, compute_syllable_progress, hit_test_line,
};
pub use ttml::{
    AgentRole, LyricLine, LyricSyllable, LyricsTimingMode, ParsedLyrics, TtmlError, parse_ttml,
    parse_ttml_timestamp,
};
pub use view::LyricsView;
