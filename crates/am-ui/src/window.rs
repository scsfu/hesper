//! Blueprint 复合模板 `HesperWindow` 与 `LyricsView` 挂载窗口。

use std::cell::OnceCell;
use std::sync::Arc;

use adw::subclass::prelude::*;
use am_core::{AudioClockReader, BitPerfectBadge};
use am_lyrics::LyricsView;
use gtk4 as gtk;
use gtk4::{CompositeTemplate, glib, prelude::*};
use libadwaita as adw;

use crate::badges::{BadgeTone, format_badge_presentation};
use crate::palette::{default_palette_for_scheme, sync_window_theme_class};

mod imp {
    use super::*;

    #[derive(Default, CompositeTemplate)]
    #[template(resource = "/io/github/hesper/Hesper/ui/window.ui")]
    pub struct HesperWindow {
        #[template_child]
        pub lyrics_slot: TemplateChild<gtk::Box>,
        #[template_child]
        pub status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub badge_label: TemplateChild<gtk::Label>,
        pub lyrics_view: OnceCell<LyricsView>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperWindow {
        const NAME: &'static str = "HesperWindow";
        type Type = super::HesperWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for HesperWindow {}
    impl WidgetImpl for HesperWindow {}
    impl WindowImpl for HesperWindow {}
    impl ApplicationWindowImpl for HesperWindow {}
    impl AdwApplicationWindowImpl for HesperWindow {}
}

glib::wrapper! {
    /// Hesper 主窗口（加载 Blueprint `.ui` 并直接挂载自管滚动的 [`LyricsView`]）。
    pub struct HesperWindow(ObjectSubclass<imp::HesperWindow>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gtk::gio::ActionGroup, gtk::gio::ActionMap, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl HesperWindow {
    /// 构造主窗口，直接挂载 [`LyricsView`] 并绑定 `AdwStyleManager` 明暗主题与色板同步。
    pub fn new(app: &adw::Application, clock_reader: Arc<dyn AudioClockReader>) -> Self {
        let window: Self = glib::Object::builder().property("application", app).build();

        let lyrics_view = LyricsView::new(clock_reader);
        // 冻结契约：直接加入普通 Box 槽位，严禁外套 GtkScrolledWindow，且保留 hexpand/vexpand/Overflow::Hidden。
        window.imp().lyrics_slot.append(&lyrics_view);
        let _ = window.imp().lyrics_view.set(lyrics_view.clone());

        let style_manager = adw::StyleManager::default();
        let apply_scheme = |win: &Self, lv: &LyricsView, is_dark: bool| {
            sync_window_theme_class(win, is_dark);
            let palette = default_palette_for_scheme(is_dark);
            lv.set_palette(&palette);
        };

        apply_scheme(&window, &lyrics_view, style_manager.is_dark());

        let win_weak = window.downgrade();
        let lv_weak = lyrics_view.downgrade();
        style_manager.connect_dark_notify(move |mgr| {
            if let (Some(win), Some(lv)) = (win_weak.upgrade(), lv_weak.upgrade()) {
                apply_scheme(&win, &lv, mgr.is_dark());
            }
        });

        window
    }

    /// 获取已挂载的 [`LyricsView`] 引用。
    pub fn lyrics_view(&self) -> Option<LyricsView> {
        self.imp().lyrics_view.get().cloned()
    }

    /// 更新底部状态栏文本。
    pub fn set_status_text(&self, text: &str) {
        self.imp().status_label.set_label(text);
    }

    /// 更新底部音质/直通徽章展示。
    pub fn set_badge(&self, badge: &BitPerfectBadge) {
        let label = &self.imp().badge_label;
        for tone in [BadgeTone::Green, BadgeTone::Yellow, BadgeTone::Error] {
            if let Some(cls) = tone.css_class() {
                label.remove_css_class(cls);
            }
        }
        let (tone, text) = format_badge_presentation(badge);
        if let Some(cls) = tone.css_class() {
            label.add_css_class(cls);
        }
        label.set_label(&text);
    }
}
