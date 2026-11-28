//! M2a 独立 240Hz 歌词压测二进制占位入口（M2 骨架锁定阶段用于校验独立挂载与编译）。

use std::sync::Arc;
use std::time::Duration;

use am_core::{AtomicClockStore, DynamicPalette};
use am_lyrics::LyricsView;
use gtk4 as gtk;
use gtk4::{glib, prelude::*};

fn main() -> glib::ExitCode {
    let app = gtk::Application::builder()
        .application_id("io.github.hesper.LyricsDemo")
        .build();

    app.connect_activate(|app| {
        let clock = Arc::new(AtomicClockStore::new());
        let lyrics_view = LyricsView::new(clock);
        lyrics_view.set_palette(&DynamicPalette::default_dark());
        lyrics_view.set_lyrics(None);

        // 严禁外套 GtkScrolledWindow：LyricsView 直接作为窗口内容并自管滚动
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Hesper Lyrics Demo (M2 Skeleton)")
            .default_width(720)
            .default_height(540)
            .child(&lyrics_view)
            .build();
        window.present();

        if let Ok(ms_raw) = std::env::var("HESPER_SMOKE_EXIT_MS")
            && let Ok(ms) = ms_raw.parse::<u64>()
        {
            let win_weak = window.downgrade();
            glib::timeout_add_local_once(Duration::from_millis(ms), move || {
                if let Some(win) = win_weak.upgrade() {
                    win.close();
                }
            });
        }
    });

    app.run_with_args::<&str>(&[])
}
