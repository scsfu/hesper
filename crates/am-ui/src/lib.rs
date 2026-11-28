//! `am-ui`: Blueprint 视图、动态主题与 Hesper 原生 GTK4/libadwaita 界面层。

pub mod badges;
pub mod dialogs;
pub mod palette;
pub mod window;

use std::sync::Once;

use gtk4::gdk;
use gtk4::gio;

pub use badges::{BadgeTone, format_badge_presentation};
pub use dialogs::DialogKind;
pub use palette::{
    THEME_CLASS_DARK, THEME_CLASS_LIGHT, default_palette_for_scheme, generate_palette_css,
    sync_window_theme_class,
};
pub use window::HesperWindow;

pub const RESOURCE_PREFIX: &str = "/io/github/hesper/Hesper";
pub const APP_ID: &str = "io.github.hesper.Hesper";

static RESOURCE_INIT: Once = Once::new();

/// 注册由 `am-ui/build.rs` 打包生成的内嵌 `.gresource`（幂等）。
pub fn init_resources() {
    RESOURCE_INIT.call_once(|| {
        gio::resources_register_include!("hesper.gresource")
            .expect("注册内置 Hesper GResource 失败");
    });
}

/// 加载 `/io/github/hesper/Hesper/style.css` 到默认显示设备（在 `activate` 阶段调用）。
pub fn load_base_stylesheet() {
    init_resources();
    if let Some(display) = gdk::Display::default() {
        let provider = gtk4::CssProvider::new();
        provider.load_from_resource("/io/github/hesper/Hesper/style.css");
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}
