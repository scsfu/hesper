//! `am-lyrics`: 原生 TTML 解析与 240Hz GTK4 歌词渲染组件（M2 骨架锁定契约）。

pub mod layout;
pub mod ttml;
pub mod view;

pub use layout::{
    BLUR_DOWNGRADE_THRESHOLD_MS, SpringScrollState, TARGET_FRAME_BUDGET_MS, TARGET_RENDER_MS,
};
pub use ttml::{
    AgentRole, LyricLine, LyricSyllable, LyricsTimingMode, ParsedLyrics, TtmlError, parse_ttml,
};
pub use view::LyricsView;
