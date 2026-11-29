//! `am-lyrics`: 原生 TTML 解析与 240Hz GTK4 歌词渲染组件（M2 骨架锁定契约）。

pub mod fluid;
pub mod fluid_view;
pub mod layout;
pub mod ttml;
pub mod view;

pub use fluid::{FLUID_REGEN_INTERVAL_US, FLUID_TEXTURE_SIZE, FluidBackground};
pub use fluid_view::FluidBackgroundView;

pub use layout::{
    ACTIVE_LINE_SCALE, BASE_MAIN_FONT_PX, BLUR_DOWNGRADE_THRESHOLD_MS, CachedSyllable,
    ClockTracker, FrameLatencyStats, FrameLatencyTracker, HIGHLIGHT_FADEOUT_SECS, HOVER_LINE_SCALE,
    HOVER_TRANSITION_RATE, HitTestResult, INACTIVE_LINE_SCALE, InterludeLayout,
    LYRICS_FOCUS_ANCHOR_RATIO, LineAnimState, LineAnimationBank, MAX_EARLY_ENTRY_MS,
    MeasuredLineMeta, SCALE_SPRING_DAMPING, SCALE_SPRING_MASS, SCALE_SPRING_STIFFNESS,
    SCROLL_SPRING_DAMPING, SCROLL_SPRING_MASS, SCROLL_SPRING_STIFFNESS, SpringScrollState,
    TARGET_FRAME_BUDGET_MS, TARGET_RENDER_MS, WORD_FADE_WIDTH_RATIO, compute_active_interlude,
    compute_active_lines, compute_placeholder_geometry, compute_scroll_focus_index,
    compute_syllable_lift_y, compute_syllable_lift_y_f64, compute_syllable_progress, hit_test_line,
};
pub use ttml::{
    AgentRole, LyricLine, LyricSyllable, LyricsTimingMode, ParsedLyrics, TtmlError,
    clean_lyrics_timeline, parse_ttml, parse_ttml_timestamp,
};
pub use view::LyricsView;
