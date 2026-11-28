//! Hesper GTK4 + libadwaita 桌面入口（M2 骨架锁定冒烟窗口；M2a 阶段二接入三域闭环）。

use std::sync::Arc;
use std::time::Duration;

use am_core::{AtomicClockStore, BitPerfectBadge};
use am_ui::HesperWindow;
use gtk4::{glib, prelude::*};
use libadwaita as adw;

/// 启动 GTK4/Blueprint 冒烟窗口。
pub fn run_gui() -> anyhow::Result<()> {
    am_ui::init_resources();

    let app = adw::Application::builder()
        .application_id(am_ui::APP_ID)
        .build();

    app.connect_activate(|app| {
        am_ui::load_base_stylesheet();
        let clock_store = Arc::new(AtomicClockStore::new());
        let window = HesperWindow::new(app, clock_store);
        window.set_badge(&BitPerfectBadge::Inactive);
        window.set_status_text("M2 Skeleton Lock · Blueprint + LyricsView Contract Ready");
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

    let exit_code = app.run_with_args::<&str>(&[]);
    if exit_code == glib::ExitCode::SUCCESS {
        Ok(())
    } else {
        anyhow::bail!("GTK 应用退出码非零: {:?}", exit_code)
    }
}
