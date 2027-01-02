//! `am-lyrics`: 原生 TTML 解析与 240Hz GTK4 AMLL 歌词渲染引擎。

pub mod fluid;
pub mod fluid_gl;
pub mod fluid_view;
pub mod interlude;
pub mod layout_engine;
mod line_break;
mod mesh;
pub mod metrics;
pub mod render;
pub mod spring;
pub mod timeline;
pub mod ttml;
pub mod view;
pub mod word_anim;

pub use fluid::{FLUID_TEXTURE_SIZE, FluidBackground};
pub use fluid_view::{FluidBackgroundView, composite_lyrics, composite_lyrics_node};
pub use interlude::{InterludeDotsSnapshot, InterludeDotsState};
pub use layout_engine::NARROW_FULLSCREEN_LYRICS_INSET_PX;
pub use mesh::Mesh as CoverMesh;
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

#[cfg(test)]
pub(crate) fn run_gtk_test(test: impl FnOnce() + Send + 'static) {
    let has_display = ["WAYLAND_DISPLAY", "DISPLAY", "GDK_BACKEND"]
        .into_iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()));
    if !has_display {
        return;
    }
    static GTK_TEST_THREAD: std::sync::OnceLock<gtk4::glib::ThreadPool> =
        std::sync::OnceLock::new();
    static GTK_AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let thread = GTK_TEST_THREAD.get_or_init(|| gtk4::glib::ThreadPool::exclusive(1).unwrap());
    let result = thread
        .push(move || {
            if *GTK_AVAILABLE.get_or_init(|| gtk4::init().is_ok()) {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(test))
            } else {
                Ok(())
            }
        })
        .unwrap();
    if let Err(payload) = result.join().unwrap() {
        std::panic::resume_unwind(payload);
    }
}
