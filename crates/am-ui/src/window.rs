//! Blueprint 复合模板 `HesperWindow`、导航视图模型、`UiAction` 通道与 `LyricsView` 挂载窗口。

use std::cell::{Cell, OnceCell, RefCell};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use am_core::{
    AudioClockReader, BitPerfectBadge, DynamicPalette, NonBitPerfectReason, OutputRouteMode,
    PlaybackError, PlaybackSnapshot, PlaybackState,
};
use am_lyrics::LyricsView;
use gtk4 as gtk;
use gtk4::{CompositeTemplate, gdk, glib};
use libadwaita as adw;
use tracing::warn;
use uuid::Uuid;

use crate::dialogs::{
    AuthStatus, HesperAuthDialog, HesperSettingsDialog, OFFSET_STEP_MS, OffsetState, WrapperHealth,
    present_badge_details_dialog, present_clock_mismatch_dialog,
};
use crate::palette::{
    DynamicCssManager, PalettePair, default_palette_for_scheme, sync_window_opaque_class,
    sync_window_theme_class,
};
use crate::player_bar::{HesperPlayerBar, format_duration_ms};

/// 侧边栏主导航页标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarPage {
    Search,
    Library,
    Collection,
    Queue,
    Account,
    Settings,
}

/// 个人资料库分栏页签。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibraryTab {
    #[default]
    Songs,
    Albums,
    Playlists,
}

/// 个人资料库页面视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryViewModel {
    pub tab: LibraryTab,
    pub signed_in: bool,
    pub items: Vec<SearchResultItem>,
    pub total: Option<u64>,
    pub has_more: bool,
    pub status_message: String,
}

/// 搜索结果条目类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchResultKind {
    Song,
    Album,
    Playlist,
    Artist,
}

/// 搜索结果列表项视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResultItem {
    pub id: String,
    pub kind: SearchResultKind,
    pub title: String,
    pub subtitle: String,
    pub artwork_url: Option<String>,
    pub audio_traits: Vec<String>,
    pub duration_ms: Option<u64>,
    pub preview_only: bool,
}

/// 专辑/歌单或队列曲目视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackListItem {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub codec: String,
    pub sample_rate_hz: u32,
    pub bit_depth: u8,
    pub is_playing: bool,
    pub is_current: bool,
}

/// 专辑/歌单详情视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionViewModel {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub description: Option<String>,
    pub artwork_url: Option<String>,
    pub tracks: Vec<TrackListItem>,
}

/// UI 发往阶段二 `src/app.rs` 异步调度层的动作事件（绝不在 `Debug` 输出中泄露凭据明文）。
#[derive(Clone, PartialEq)]
pub enum UiAction {
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
    Stop,
    SeekMs(u64),
    SetVolume(f32),
    SetStrictBitPerfect(bool),
    PlayTrack {
        track_id: String,
    },
    EnqueueTrack {
        track_id: String,
    },
    PlayCollection {
        collection_id: String,
    },
    EnqueueCollection {
        collection_id: String,
    },
    ClearQueue,
    SearchSubmitted {
        query: String,
        request_id: Uuid,
    },
    OpenSearchResult(SearchResultItem),
    LoadLibrary {
        tab: LibraryTab,
        reset: bool,
    },
    OpenLibraryItem(SearchResultItem),
    OpenCollection {
        collection_id: String,
    },
    ImportCookieFile(PathBuf),
    ImportCookieText(String),
    ImportManualToken(String),
    SaveWrapperUrl(String),
    CheckWrapperHealth(String),
    WrapperLogin {
        url: String,
        apple_id: String,
        password: String,
    },
    SubmitTwoFactorCode(String),
    CancelTwoFactor,
    RefreshAccountStatus,
    SetLyricsOffset {
        sink_node_name: String,
        mode: OutputRouteMode,
        offset_ms: i32,
    },
    SelectOffsetRouteMode {
        mode: OutputRouteMode,
    },
    SetWindowOpaque(bool),
    SetIdleInhibitEnabled(bool),
    RefreshCacheStats,
    ClearDiskCache,
    RotateDeviceId,
    OpenAuthDialog,
    OpenSettingsDialog,
    OpenHiresGuide,
    CopyTextToClipboard {
        label: String,
        text: String,
    },
    ToggleLyricsSheet(bool),
}

impl fmt::Debug for UiAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlayPause => f.write_str("PlayPause"),
            Self::Play => f.write_str("Play"),
            Self::Pause => f.write_str("Pause"),
            Self::Next => f.write_str("Next"),
            Self::Previous => f.write_str("Previous"),
            Self::Stop => f.write_str("Stop"),
            Self::SeekMs(ms) => f.debug_tuple("SeekMs").field(ms).finish(),
            Self::SetVolume(vol) => f.debug_tuple("SetVolume").field(vol).finish(),
            Self::SetStrictBitPerfect(b) => f.debug_tuple("SetStrictBitPerfect").field(b).finish(),
            Self::PlayTrack { track_id } => f
                .debug_struct("PlayTrack")
                .field("track_id", track_id)
                .finish(),
            Self::EnqueueTrack { track_id } => f
                .debug_struct("EnqueueTrack")
                .field("track_id", track_id)
                .finish(),
            Self::PlayCollection { collection_id } => f
                .debug_struct("PlayCollection")
                .field("collection_id", collection_id)
                .finish(),
            Self::EnqueueCollection { collection_id } => f
                .debug_struct("EnqueueCollection")
                .field("collection_id", collection_id)
                .finish(),
            Self::ClearQueue => f.write_str("ClearQueue"),
            Self::SearchSubmitted { query, request_id } => f
                .debug_struct("SearchSubmitted")
                .field("query", query)
                .field("request_id", request_id)
                .finish(),
            Self::OpenSearchResult(item) => {
                f.debug_tuple("OpenSearchResult").field(&item.id).finish()
            }
            Self::LoadLibrary { tab, reset } => f
                .debug_struct("LoadLibrary")
                .field("tab", tab)
                .field("reset", reset)
                .finish(),
            Self::OpenLibraryItem(item) => {
                f.debug_tuple("OpenLibraryItem").field(&item.id).finish()
            }
            Self::OpenCollection { collection_id } => f
                .debug_struct("OpenCollection")
                .field("collection_id", collection_id)
                .finish(),
            Self::ImportCookieFile(path) => f.debug_tuple("ImportCookieFile").field(path).finish(),
            Self::ImportCookieText(_) => f.write_str("ImportCookieText(<redacted>)"),
            Self::ImportManualToken(_) => f.write_str("ImportManualToken(<redacted>)"),
            Self::SaveWrapperUrl(url) => f.debug_tuple("SaveWrapperUrl").field(url).finish(),
            Self::CheckWrapperHealth(url) => {
                f.debug_tuple("CheckWrapperHealth").field(url).finish()
            }
            Self::WrapperLogin { url, .. } => f
                .debug_struct("WrapperLogin")
                .field("url", url)
                .field("apple_id", &"<redacted>")
                .field("password", &"<redacted>")
                .finish(),
            Self::SubmitTwoFactorCode(_) => f.write_str("SubmitTwoFactorCode(<redacted>)"),
            Self::CancelTwoFactor => f.write_str("CancelTwoFactor"),
            Self::RefreshAccountStatus => f.write_str("RefreshAccountStatus"),
            Self::SetLyricsOffset {
                sink_node_name,
                mode,
                offset_ms,
            } => f
                .debug_struct("SetLyricsOffset")
                .field("sink_node_name", sink_node_name)
                .field("mode", mode)
                .field("offset_ms", offset_ms)
                .finish(),
            Self::SelectOffsetRouteMode { mode } => f
                .debug_struct("SelectOffsetRouteMode")
                .field("mode", mode)
                .finish(),
            Self::SetWindowOpaque(v) => f.debug_tuple("SetWindowOpaque").field(v).finish(),
            Self::SetIdleInhibitEnabled(v) => {
                f.debug_tuple("SetIdleInhibitEnabled").field(v).finish()
            }
            Self::RefreshCacheStats => f.write_str("RefreshCacheStats"),
            Self::ClearDiskCache => f.write_str("ClearDiskCache"),
            Self::RotateDeviceId => f.write_str("RotateDeviceId"),
            Self::OpenAuthDialog => f.write_str("OpenAuthDialog"),
            Self::OpenSettingsDialog => f.write_str("OpenSettingsDialog"),
            Self::OpenHiresGuide => f.write_str("OpenHiresGuide"),
            Self::CopyTextToClipboard { label, .. } => f
                .debug_struct("CopyTextToClipboard")
                .field("label", label)
                .finish(),
            Self::ToggleLyricsSheet(open) => {
                f.debug_tuple("ToggleLyricsSheet").field(open).finish()
            }
        }
    }
}

mod imp {
    use super::*;

    #[derive(CompositeTemplate)]
    #[template(resource = "/io/github/hesper/Hesper/ui/window.ui")]
    pub struct HesperWindow {
        #[template_child]
        pub narrow_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub compact_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub lyrics_bottom_sheet: TemplateChild<adw::BottomSheet>,
        #[template_child]
        pub split_view: TemplateChild<adw::NavigationSplitView>,
        #[template_child]
        pub nav_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_search_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_collection_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_queue_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_account_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_settings_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub sidebar_account_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub sidebar_wrapper_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub sidebar_auth_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub content_nav_page: TemplateChild<adw::NavigationPage>,
        #[template_child]
        pub header_title: TemplateChild<adw::WindowTitle>,
        #[template_child]
        pub open_settings_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub open_auth_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub content_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub search_submit_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub search_results_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub search_results_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub library_tab_songs: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub library_tab_albums: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub library_tab_playlists: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub library_summary_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_sign_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_items_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub library_load_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub collection_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_play_all_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_queue_all_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_tracks_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub queue_summary_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub clear_queue_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub queue_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub queue_tracks_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub player_bar: TemplateChild<HesperPlayerBar>,
        #[template_child]
        pub collapse_lyrics_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub sheet_track_title: TemplateChild<gtk::Label>,
        #[template_child]
        pub sheet_track_subtitle: TemplateChild<gtk::Label>,
        #[template_child]
        pub sheet_offset_minus_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub sheet_offset_indicator_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub sheet_offset_plus_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub lyrics_slot: TemplateChild<gtk::Box>,

        pub lyrics_view: OnceCell<LyricsView>,
        pub css_manager: OnceCell<DynamicCssManager>,
        pub action_tx: async_channel::Sender<UiAction>,
        pub action_rx: async_channel::Receiver<UiAction>,
        pub active_badge: RefCell<BitPerfectBadge>,
        pub active_error: RefCell<Option<PlaybackError>>,
        pub auth_status: RefCell<AuthStatus>,
        pub wrapper_health: RefCell<WrapperHealth>,
        pub offset_state: RefCell<OffsetState>,
        pub current_collection_id: RefCell<Option<String>>,
        pub active_library_tab: Cell<LibraryTab>,
        pub strict_bit_perfect: Cell<bool>,
        pub is_opaque: Cell<bool>,
        pub idle_inhibit_enabled: Cell<bool>,
        pub cache_summary_text: RefCell<String>,
        pub cache_has_data: Cell<bool>,
        pub suppress_library_tab_sync: Cell<bool>,
        pub device_id: RefCell<String>,
        pub active_auth_dialog: RefCell<Option<glib::WeakRef<HesperAuthDialog>>>,
        pub cached_settings_dialog: OnceCell<HesperSettingsDialog>,
        pub settings_dialog_open: Cell<bool>,
        pub active_palette_pair: RefCell<Option<PalettePair>>,
        pub suppress_sheet_sync: Cell<bool>,
    }

    impl Default for HesperWindow {
        fn default() -> Self {
            let (action_tx, action_rx) = async_channel::unbounded();
            Self {
                narrow_breakpoint: Default::default(),
                compact_breakpoint: Default::default(),
                toast_overlay: Default::default(),
                lyrics_bottom_sheet: Default::default(),
                split_view: Default::default(),
                nav_list: Default::default(),
                nav_search_row: Default::default(),
                nav_library_row: Default::default(),
                nav_collection_row: Default::default(),
                nav_queue_row: Default::default(),
                nav_account_row: Default::default(),
                nav_settings_row: Default::default(),
                sidebar_account_label: Default::default(),
                sidebar_wrapper_label: Default::default(),
                sidebar_auth_button: Default::default(),
                content_nav_page: Default::default(),
                header_title: Default::default(),
                open_settings_button: Default::default(),
                open_auth_button: Default::default(),
                content_stack: Default::default(),
                search_entry: Default::default(),
                search_submit_button: Default::default(),
                search_results_stack: Default::default(),
                search_results_list: Default::default(),
                library_tab_songs: Default::default(),
                library_tab_albums: Default::default(),
                library_tab_playlists: Default::default(),
                library_summary_label: Default::default(),
                library_refresh_btn: Default::default(),
                library_stack: Default::default(),
                library_sign_in_btn: Default::default(),
                library_items_list: Default::default(),
                library_load_more_btn: Default::default(),
                collection_stack: Default::default(),
                collection_title_label: Default::default(),
                collection_subtitle_label: Default::default(),
                collection_play_all_btn: Default::default(),
                collection_queue_all_btn: Default::default(),
                collection_tracks_list: Default::default(),
                queue_summary_label: Default::default(),
                clear_queue_button: Default::default(),
                queue_stack: Default::default(),
                queue_tracks_list: Default::default(),
                status_label: Default::default(),
                player_bar: Default::default(),
                collapse_lyrics_button: Default::default(),
                sheet_track_title: Default::default(),
                sheet_track_subtitle: Default::default(),
                sheet_offset_minus_btn: Default::default(),
                sheet_offset_indicator_btn: Default::default(),
                sheet_offset_plus_btn: Default::default(),
                lyrics_slot: Default::default(),
                lyrics_view: OnceCell::new(),
                css_manager: OnceCell::new(),
                action_tx,
                action_rx,
                active_badge: RefCell::new(BitPerfectBadge::Inactive),
                active_error: RefCell::new(None),
                auth_status: RefCell::new(AuthStatus::default()),
                wrapper_health: RefCell::new(WrapperHealth::default()),
                offset_state: RefCell::new(OffsetState::default()),
                current_collection_id: RefCell::new(None),
                active_library_tab: Cell::new(LibraryTab::Songs),
                strict_bit_perfect: Cell::new(false),
                is_opaque: Cell::new(true),
                idle_inhibit_enabled: Cell::new(false),
                cache_summary_text: RefCell::new("0 B (0 files)".to_string()),
                cache_has_data: Cell::new(false),
                suppress_library_tab_sync: Cell::new(false),
                device_id: RefCell::new(String::new()),
                active_auth_dialog: RefCell::new(None),
                cached_settings_dialog: OnceCell::new(),
                settings_dialog_open: Cell::new(false),
                active_palette_pair: RefCell::new(None),
                suppress_sheet_sync: Cell::new(false),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperWindow {
        const NAME: &'static str = "HesperWindow";
        type Type = super::HesperWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            HesperPlayerBar::ensure_type();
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

        let css_manager = DynamicCssManager::new();
        let _ = window.imp().css_manager.set(css_manager.clone());

        let lyrics_view = LyricsView::new(clock_reader);
        // 冻结契约：直接加入普通 Box 槽位，严禁外套 GtkScrolledWindow，且保留 hexpand/vexpand/Overflow::Hidden。
        window.imp().lyrics_slot.append(&lyrics_view);
        let _ = window.imp().lyrics_view.set(lyrics_view.clone());

        window
            .imp()
            .player_bar
            .set_action_sender(window.imp().action_tx.clone());
        window.wire_signals(&lyrics_view);

        let style_manager = adw::StyleManager::default();
        let apply_scheme =
            |win: &Self, mgr_css: &DynamicCssManager, lv: &LyricsView, is_dark: bool| {
                sync_window_theme_class(win, is_dark);
                let palette = win
                    .imp()
                    .active_palette_pair
                    .borrow()
                    .as_ref()
                    .map(|pair| pair.for_scheme(is_dark).clone())
                    .unwrap_or_else(|| default_palette_for_scheme(is_dark));
                mgr_css.apply_to_window_and_lyrics(win, Some(lv), &palette);
            };

        apply_scheme(&window, &css_manager, &lyrics_view, style_manager.is_dark());
        sync_window_opaque_class(&window, true);

        let win_weak = window.downgrade();
        let lv_weak = lyrics_view.downgrade();
        style_manager.connect_dark_notify(move |mgr| {
            if let (Some(win), Some(lv)) = (win_weak.upgrade(), lv_weak.upgrade())
                && let Some(mgr_css) = win.imp().css_manager.get()
            {
                apply_scheme(&win, mgr_css, &lv, mgr.is_dark());
            }
        });

        window
            .imp()
            .nav_list
            .select_row(Some(&*window.imp().nav_search_row));

        // 空闲时预热可复用的 SettingsDialog，避免首次/多次打开时在 240Hz 主线程集中构造模板树
        let win_weak_prewarm = window.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(win) = win_weak_prewarm.upgrade() {
                let _ = win.get_or_create_settings_dialog();
            }
        });

        window
    }

    fn emit_action(&self, action: UiAction) {
        let _ = self.imp().action_tx.try_send(action);
    }

    fn wire_signals(&self, lyrics_view: &LyricsView) {
        let imp = self.imp();

        // 窄屏断点同步控制栏紧凑态（隐藏内联音量滑块以防 1/2 屏平铺右侧裁切）
        let win_weak = self.downgrade();
        imp.compact_breakpoint.connect_apply(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.imp().player_bar.set_compact(true);
            }
        });
        let win_weak = self.downgrade();
        imp.compact_breakpoint.connect_unapply(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.imp().player_bar.set_compact(false);
            }
        });

        // LyricsView 点击行触发 Seek -> UiAction::SeekMs
        let win_weak = self.downgrade();
        lyrics_view.connect_seek_requested(move |ms| {
            if let Some(win) = win_weak.upgrade() {
                win.emit_action(UiAction::SeekMs(ms));
            }
        });

        // 侧边栏导航切换
        let win_weak = self.downgrade();
        imp.nav_list.connect_row_activated(move |_, row| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            match row.widget_name().as_str() {
                "search" => win.navigate_to(SidebarPage::Search),
                "library" => {
                    win.navigate_to(SidebarPage::Library);
                    let tab = win.imp().active_library_tab.get();
                    win.emit_action(UiAction::LoadLibrary { tab, reset: true });
                }
                "collection" => win.navigate_to(SidebarPage::Collection),
                "queue" => win.navigate_to(SidebarPage::Queue),
                "account" => win.present_auth_dialog(),
                "settings" => win.present_settings_dialog(),
                _ => {}
            }
        });

        let wire_lib_tab = |btn: &gtk::ToggleButton, tab: LibraryTab| {
            let win_weak = self.downgrade();
            btn.connect_toggled(move |b| {
                if let Some(win) = win_weak.upgrade()
                    && b.is_active()
                    && !win.imp().suppress_library_tab_sync.get()
                {
                    win.imp().active_library_tab.set(tab);
                    win.emit_action(UiAction::LoadLibrary { tab, reset: true });
                }
            });
        };
        wire_lib_tab(&imp.library_tab_songs, LibraryTab::Songs);
        wire_lib_tab(&imp.library_tab_albums, LibraryTab::Albums);
        wire_lib_tab(&imp.library_tab_playlists, LibraryTab::Playlists);

        let win_weak = self.downgrade();
        imp.library_refresh_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                let tab = win.imp().active_library_tab.get();
                win.emit_action(UiAction::LoadLibrary { tab, reset: true });
            }
        });

        let win_weak = self.downgrade();
        imp.library_load_more_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                let tab = win.imp().active_library_tab.get();
                win.emit_action(UiAction::LoadLibrary { tab, reset: false });
            }
        });

        let win_weak = self.downgrade();
        imp.library_sign_in_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.present_auth_dialog();
            }
        });

        let win_weak = self.downgrade();
        imp.sidebar_auth_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.present_auth_dialog();
            }
        });

        let win_weak = self.downgrade();
        imp.open_auth_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.present_auth_dialog();
            }
        });

        let win_weak = self.downgrade();
        imp.open_settings_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.present_settings_dialog();
            }
        });

        // 搜索提交
        let win_weak = self.downgrade();
        imp.search_entry.connect_activate(move |entry| {
            if let Some(win) = win_weak.upgrade() {
                let query = entry.text().trim().to_string();
                if !query.is_empty() {
                    win.emit_action(UiAction::SearchSubmitted {
                        query,
                        request_id: Uuid::new_v4(),
                    });
                }
            }
        });

        let win_weak = self.downgrade();
        imp.search_submit_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                let query = win.imp().search_entry.text().trim().to_string();
                if !query.is_empty() {
                    win.emit_action(UiAction::SearchSubmitted {
                        query,
                        request_id: Uuid::new_v4(),
                    });
                }
            }
        });

        // 专辑/歌单批量播放/入队
        let win_weak = self.downgrade();
        imp.collection_play_all_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(id) = win.imp().current_collection_id.borrow().clone()
            {
                win.emit_action(UiAction::PlayCollection { collection_id: id });
            }
        });

        let win_weak = self.downgrade();
        imp.collection_queue_all_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(id) = win.imp().current_collection_id.borrow().clone()
            {
                win.emit_action(UiAction::EnqueueCollection { collection_id: id });
            }
        });

        let win_weak = self.downgrade();
        imp.clear_queue_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.emit_action(UiAction::ClearQueue);
            }
        });

        // 交互式音质徽章按钮
        let win_weak = self.downgrade();
        imp.player_bar.badge_button().connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                let badge = win.imp().active_badge.borrow().clone();
                let err = win.imp().active_error.borrow().clone();
                present_badge_details_dialog(
                    &win,
                    &badge,
                    err.as_ref(),
                    Some(win.imp().action_tx.clone()),
                );
            }
        });

        // 歌词 BottomSheet 与播放栏开关同步
        let win_weak = self.downgrade();
        imp.player_bar
            .lyrics_toggle_button()
            .connect_toggled(move |btn| {
                if let Some(win) = win_weak.upgrade()
                    && !win.imp().suppress_sheet_sync.get()
                {
                    let open = btn.is_active();
                    win.set_lyrics_open(open);
                    win.emit_action(UiAction::ToggleLyricsSheet(open));
                }
            });

        let win_weak = self.downgrade();
        imp.lyrics_bottom_sheet.connect_open_notify(move |sheet| {
            if let Some(win) = win_weak.upgrade() {
                let prev = win.imp().suppress_sheet_sync.replace(true);
                win.imp().player_bar.set_lyrics_open(sheet.is_open());
                win.imp().suppress_sheet_sync.set(prev);
            }
        });

        let win_weak = self.downgrade();
        imp.collapse_lyrics_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.set_lyrics_open(false);
                win.emit_action(UiAction::ToggleLyricsSheet(false));
            }
        });

        // 歌词面板顶部快捷偏移校准
        let win_weak = self.downgrade();
        imp.sheet_offset_minus_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.adjust_lyrics_offset_by(-OFFSET_STEP_MS);
            }
        });

        let win_weak = self.downgrade();
        imp.sheet_offset_plus_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.adjust_lyrics_offset_by(OFFSET_STEP_MS);
            }
        });

        let win_weak = self.downgrade();
        imp.sheet_offset_indicator_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.present_settings_dialog();
            }
        });
    }

    fn adjust_lyrics_offset_by(&self, delta_ms: i32) {
        let (sink_node_name, mode, offset_ms) = {
            let mut st = self.imp().offset_state.borrow_mut();
            let next = st.adjust_active_by(delta_ms);
            (st.sink_node_name.clone(), st.route_mode, next)
        };
        self.apply_offset_visuals(offset_ms);
        self.emit_action(UiAction::SetLyricsOffset {
            sink_node_name,
            mode,
            offset_ms,
        });
    }

    fn apply_offset_visuals(&self, offset_ms: i32) {
        self.imp()
            .sheet_offset_indicator_btn
            .set_label(&format!("{offset_ms:+} ms"));
        if let Some(lv) = self.lyrics_view() {
            lv.set_offset_ms(offset_ms);
        }
        if let Some(dlg) = self.imp().cached_settings_dialog.get() {
            dlg.apply_offset_state(&self.imp().offset_state.borrow());
        }
    }

    /// 获取已挂载的 [`LyricsView`] 引用。
    pub fn lyrics_view(&self) -> Option<LyricsView> {
        self.imp().lyrics_view.get().cloned()
    }

    /// 获取阶段二 `src/app.rs` 消费的 `UiAction` 接收端。
    pub fn action_receiver(&self) -> async_channel::Receiver<UiAction> {
        self.imp().action_rx.clone()
    }

    /// 获取 `UiAction` 发送端（供外部组件复用）。
    pub fn action_sender(&self) -> async_channel::Sender<UiAction> {
        self.imp().action_tx.clone()
    }

    /// 更新底部状态栏文本。
    pub fn set_status_text(&self, text: &str) {
        self.imp().status_label.set_label(text);
    }

    /// 更新底部音质/直通徽章展示。
    pub fn set_badge(&self, badge: &BitPerfectBadge) {
        *self.imp().active_badge.borrow_mut() = badge.clone();
        *self.imp().active_error.borrow_mut() = None;
        self.imp().player_bar.set_badge(badge);
    }

    /// 将完整 [`PlaybackSnapshot`] 绑定到播放栏、歌词播放态与活跃徽章/错误态。
    pub fn bind_playback_snapshot(&self, snapshot: &PlaybackSnapshot) {
        let imp = self.imp();
        imp.strict_bit_perfect.set(snapshot.strict_bit_perfect);
        *imp.active_badge.borrow_mut() = snapshot.badge.clone();
        if let PlaybackState::Error(err) = &snapshot.state {
            *imp.active_error.borrow_mut() = Some(err.clone());
        } else {
            *imp.active_error.borrow_mut() = None;
        }

        imp.player_bar.bind_snapshot(snapshot);

        if let Some(track) = &snapshot.current_track {
            imp.sheet_track_title.set_label(&track.title);
            imp.sheet_track_subtitle
                .set_label(&format!("{} — {}", track.artist, track.album));
        } else {
            imp.sheet_track_title.set_label("Lyrics");
            imp.sheet_track_subtitle.set_label("240Hz Native TTML View");
        }

        if let Some(lv) = self.lyrics_view() {
            lv.set_playing(matches!(snapshot.state, PlaybackState::Playing));
        }

        if let Some(dlg) = imp.cached_settings_dialog.get() {
            dlg.set_strict_bit_perfect(snapshot.strict_bit_perfect);
        }
    }

    /// 刷新播放条当前时间与总时长（ms）。
    pub fn set_playback_position_ms(&self, position_ms: u64, duration_ms: u64) {
        self.imp()
            .player_bar
            .set_position_ms(position_ms, duration_ms);
    }

    /// 应用动态色板：同步窗口明暗类、刷新单个 `CssProvider` 并推送至 `LyricsView`。
    pub fn set_palette(&self, palette: &DynamicPalette) {
        if let Some(css_mgr) = self.imp().css_manager.get() {
            css_mgr.apply_to_window_and_lyrics(self, self.lyrics_view().as_ref(), palette);
        } else {
            sync_window_theme_class(self, palette.is_dark);
            if let Some(lv) = self.lyrics_view() {
                lv.set_palette(palette);
            }
        }
    }

    /// 缓存暗/亮双模式封面取色对，按当前系统主题应用并在系统明暗切换时自动保持一致。
    pub fn set_palette_pair(&self, pair: Option<PalettePair>) {
        let is_dark = adw::StyleManager::default().is_dark();
        let palette = pair
            .as_ref()
            .map(|p| p.for_scheme(is_dark).clone())
            .unwrap_or_else(|| default_palette_for_scheme(is_dark));
        *self.imp().active_palette_pair.borrow_mut() = pair;
        self.set_palette(&palette);
    }

    /// 设置封面纹理预览。
    pub fn set_artwork_texture(&self, texture: Option<&gdk::Texture>) {
        self.imp().player_bar.set_artwork_texture(texture);
    }

    /// 更新搜索结果列表。
    pub fn set_search_results(&self, items: &[SearchResultItem]) {
        let imp = self.imp();
        clear_list_box(&imp.search_results_list);
        if items.is_empty() {
            imp.search_results_stack.set_visible_child_name("empty");
            return;
        }

        append_catalog_result_rows(
            &imp.search_results_list,
            items,
            &imp.action_tx,
            UiAction::OpenSearchResult,
        );
        imp.search_results_stack.set_visible_child_name("list");
    }

    /// 更新个人资料库视图（支持未登录引导、三类分栏与分页加载）。
    pub fn set_library(&self, vm: &LibraryViewModel) {
        let imp = self.imp();
        imp.active_library_tab.set(vm.tab);
        let prev_sync = imp.suppress_library_tab_sync.replace(true);
        match vm.tab {
            LibraryTab::Songs => imp.library_tab_songs.set_active(true),
            LibraryTab::Albums => imp.library_tab_albums.set_active(true),
            LibraryTab::Playlists => imp.library_tab_playlists.set_active(true),
        }
        imp.suppress_library_tab_sync.set(prev_sync);

        let summary = if !vm.status_message.is_empty() {
            vm.status_message.clone()
        } else if let Some(total) = vm.total {
            format!("Loaded {} of {total}", vm.items.len())
        } else {
            format!("{} items", vm.items.len())
        };
        imp.library_summary_label.set_label(&summary);

        clear_list_box(&imp.library_items_list);
        if !vm.signed_in {
            imp.library_load_more_btn.set_visible(false);
            imp.library_stack.set_visible_child_name("signed_out");
            return;
        }
        if vm.items.is_empty() {
            imp.library_load_more_btn.set_visible(false);
            imp.library_stack.set_visible_child_name("empty");
            return;
        }

        append_catalog_result_rows(
            &imp.library_items_list,
            &vm.items,
            &imp.action_tx,
            UiAction::OpenLibraryItem,
        );
        imp.library_load_more_btn.set_visible(vm.has_more);
        imp.library_stack.set_visible_child_name("list");
    }

    /// 更新专辑/歌单详情视图。
    pub fn set_collection(&self, collection: Option<&CollectionViewModel>) {
        let imp = self.imp();
        clear_list_box(&imp.collection_tracks_list);

        let Some(col) = collection else {
            *imp.current_collection_id.borrow_mut() = None;
            imp.collection_stack.set_visible_child_name("empty");
            return;
        };

        *imp.current_collection_id.borrow_mut() = Some(col.id.clone());
        imp.collection_title_label.set_label(&col.title);
        imp.collection_subtitle_label.set_label(&col.subtitle);

        for track in &col.tracks {
            let row = build_track_row(track, imp.action_tx.clone(), true);
            imp.collection_tracks_list.append(&row);
        }
        imp.collection_stack.set_visible_child_name("loaded");
    }

    /// 更新播放队列列表。
    pub fn set_queue(&self, tracks: &[TrackListItem]) {
        let imp = self.imp();
        clear_list_box(&imp.queue_tracks_list);
        imp.queue_summary_label
            .set_label(&format!("Playback Queue ({} tracks)", tracks.len()));

        if tracks.is_empty() {
            imp.queue_stack.set_visible_child_name("empty");
            return;
        }

        for track in tracks {
            let row = build_track_row(track, imp.action_tx.clone(), false);
            imp.queue_tracks_list.append(&row);
        }
        imp.queue_stack.set_visible_child_name("list");
    }

    /// 绑定账号认证状态到侧边栏卡片与已打开的 AuthDialog。
    pub fn set_auth_status(&self, status: &AuthStatus) {
        let imp = self.imp();
        *imp.auth_status.borrow_mut() = status.clone();
        imp.sidebar_account_label
            .set_label(&format!("Account: {}", status.status_summary));
        if let Some(weak) = imp.active_auth_dialog.borrow().as_ref()
            && let Some(dlg) = weak.upgrade()
        {
            dlg.apply_auth_status(status);
        }
    }

    /// 绑定 Wrapper v2 健康状态到侧边栏卡片与已打开的 AuthDialog。
    pub fn set_wrapper_health(&self, health: &WrapperHealth) {
        let imp = self.imp();
        *imp.wrapper_health.borrow_mut() = health.clone();
        imp.sidebar_wrapper_label
            .set_label(&format!("Wrapper v2: {}", health.detail));
        if let Some(weak) = imp.active_auth_dialog.borrow().as_ref()
            && let Some(dlg) = weak.upgrade()
        {
            dlg.apply_wrapper_health(health);
        }
    }

    /// 绑定当前输出设备与模式的歌词延迟偏移。
    pub fn set_offset_state(&self, state: &OffsetState) {
        let resolved = state.offset_ms;
        *self.imp().offset_state.borrow_mut() = state.clone();
        self.apply_offset_visuals(resolved);
    }

    /// 设置当前展示的持久化随机 `device_id`。
    pub fn set_device_id(&self, device_id: &str) {
        *self.imp().device_id.borrow_mut() = device_id.to_string();
        if let Some(dlg) = self.imp().cached_settings_dialog.get() {
            dlg.set_device_id(device_id);
        }
    }

    /// 切换窗口级透明模糊开关（`.hesper-opaque`）。
    pub fn set_window_opaque(&self, opaque: bool) {
        self.imp().is_opaque.set(opaque);
        sync_window_opaque_class(self, opaque);
        if let Some(dlg) = self.imp().cached_settings_dialog.get() {
            dlg.set_opaque_window(opaque);
        }
    }

    pub fn is_window_opaque(&self) -> bool {
        self.imp().is_opaque.get()
    }

    /// 同步 Wayland `zwp_idle_inhibit_manager_v1` 防休眠开关。
    pub fn set_idle_inhibit_enabled(&self, enabled: bool) {
        self.imp().idle_inhibit_enabled.set(enabled);
        if let Some(dlg) = self.imp().cached_settings_dialog.get() {
            dlg.set_idle_inhibit_enabled(enabled);
        }
    }

    /// 更新设置面板的磁盘缓存体积与可清理状态。
    pub fn set_cache_summary(&self, summary: &str, can_clear: bool) {
        let imp = self.imp();
        *imp.cache_summary_text.borrow_mut() = summary.to_string();
        imp.cache_has_data.set(can_clear);
        if let Some(dlg) = imp.cached_settings_dialog.get() {
            dlg.set_cache_summary(summary, can_clear);
        }
    }

    /// 展开或收起底部歌词抽屉 (`AdwBottomSheet`)。
    pub fn set_lyrics_open(&self, open: bool) {
        let imp = self.imp();
        let prev = imp.suppress_sheet_sync.replace(true);
        imp.lyrics_bottom_sheet.set_open(open);
        imp.player_bar.set_lyrics_open(open);
        imp.suppress_sheet_sync.set(prev);
    }

    pub fn is_lyrics_open(&self) -> bool {
        self.imp().lyrics_bottom_sheet.is_open()
    }

    /// 切换主内容区页面。
    pub fn navigate_to(&self, page: SidebarPage) {
        let imp = self.imp();
        match page {
            SidebarPage::Search => {
                imp.content_stack.set_visible_child_name("search");
                imp.content_nav_page.set_title("Search");
                imp.header_title.set_subtitle("Search Catalog");
                imp.nav_list.select_row(Some(&*imp.nav_search_row));
                imp.split_view.set_show_content(true);
            }
            SidebarPage::Library => {
                imp.content_stack.set_visible_child_name("library");
                imp.content_nav_page.set_title("Library");
                imp.header_title.set_subtitle("Personal Library");
                imp.nav_list.select_row(Some(&*imp.nav_library_row));
                imp.split_view.set_show_content(true);
            }
            SidebarPage::Collection => {
                imp.content_stack.set_visible_child_name("collection");
                imp.content_nav_page.set_title("Album / Playlist");
                imp.header_title.set_subtitle("Collection");
                imp.nav_list.select_row(Some(&*imp.nav_collection_row));
                imp.split_view.set_show_content(true);
            }
            SidebarPage::Queue => {
                imp.content_stack.set_visible_child_name("queue");
                imp.content_nav_page.set_title("Queue");
                imp.header_title.set_subtitle("Up Next");
                imp.nav_list.select_row(Some(&*imp.nav_queue_row));
                imp.split_view.set_show_content(true);
            }
            SidebarPage::Account => self.present_auth_dialog(),
            SidebarPage::Settings => self.present_settings_dialog(),
        }
    }

    /// 是否存在已打开的认证对话框（用于防止重复弹出）。
    pub fn has_open_auth_dialog(&self) -> bool {
        self.imp()
            .active_auth_dialog
            .borrow()
            .as_ref()
            .and_then(glib::WeakRef::upgrade)
            .is_some()
    }

    /// 是否存在已打开的设置对话框（用于防止从警报弹窗跳转设置时重入）。
    pub fn has_open_settings_dialog(&self) -> bool {
        self.imp().settings_dialog_open.get()
    }

    fn get_or_create_settings_dialog(&self) -> HesperSettingsDialog {
        let imp = self.imp();
        imp.cached_settings_dialog
            .get_or_init(|| {
                let dlg = HesperSettingsDialog::new(imp.action_tx.clone());
                let win_weak = self.downgrade();
                dlg.connect_closed(move |_| {
                    if let Some(win) = win_weak.upgrade() {
                        win.imp().settings_dialog_open.set(false);
                    }
                });
                dlg
            })
            .clone()
    }

    /// 弹出账号认证与 Wrapper v2 设置对话框。
    pub fn present_auth_dialog(&self) {
        if self.has_open_auth_dialog() {
            return;
        }
        let imp = self.imp();
        let dialog = HesperAuthDialog::new(imp.action_tx.clone());
        dialog.apply_auth_status(&imp.auth_status.borrow());
        dialog.apply_wrapper_health(&imp.wrapper_health.borrow());
        *imp.active_auth_dialog.borrow_mut() = Some(dialog.downgrade());
        dialog.present(Some(self));
        self.emit_action(UiAction::OpenAuthDialog);
    }

    /// 弹出音频、PipeWire Hi-Res、歌词偏移与外观设置对话框（复用缓存实例并延迟磁盘统计，保持 240Hz 开合顺滑）。
    pub fn present_settings_dialog(&self) {
        if self.has_open_settings_dialog() {
            return;
        }
        let imp = self.imp();
        let dialog = self.get_or_create_settings_dialog();
        dialog.set_strict_bit_perfect(imp.strict_bit_perfect.get());
        dialog.set_opaque_window(imp.is_opaque.get());
        dialog.set_idle_inhibit_enabled(imp.idle_inhibit_enabled.get());
        dialog.set_cache_summary(&imp.cache_summary_text.borrow(), imp.cache_has_data.get());
        dialog.set_device_id(&imp.device_id.borrow());
        dialog.apply_offset_state(&imp.offset_state.borrow());

        imp.settings_dialog_open.set(true);
        dialog.present(Some(self));
        self.emit_action(UiAction::OpenSettingsDialog);

        // 将磁盘缓存扫描延后至 240Hz 弹窗打开弹簧动画落定之后，避免动画中段重排
        let win_weak = self.downgrade();
        glib::timeout_add_local_once(std::time::Duration::from_millis(320), move || {
            if let Some(win) = win_weak.upgrade()
                && win.has_open_settings_dialog()
            {
                win.emit_action(UiAction::RefreshCacheStats);
            }
        });
    }

    /// 弹出 Strict Bit-Perfect `ClockMismatch` 错误及 `99-hesper-hires.conf` 配置引导弹窗。
    pub fn present_clock_mismatch_error(
        &self,
        requested_hz: u32,
        actual_hz: u32,
        reason: &NonBitPerfectReason,
    ) {
        let err = PlaybackError::ClockMismatch {
            requested_hz,
            actual_hz,
            reason: reason.clone(),
        };
        warn!(
            requested_hz,
            actual_hz,
            ?reason,
            "Strict Bit-Perfect ClockMismatch surfaced in UI"
        );
        *self.imp().active_error.borrow_mut() = Some(err.clone());
        self.imp().player_bar.set_playback_error_badge(&err);
        present_clock_mismatch_dialog(
            self,
            requested_hz,
            actual_hz,
            reason,
            Some(self.imp().action_tx.clone()),
        );
    }

    /// 显示非阻塞底部 Toast 通知。
    pub fn show_toast(&self, message: &str) {
        self.imp().toast_overlay.add_toast(adw::Toast::new(message));
    }

    pub fn player_bar(&self) -> &HesperPlayerBar {
        &self.imp().player_bar
    }
}

fn clear_list_box(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn append_catalog_result_rows(
    list: &gtk::ListBox,
    items: &[SearchResultItem],
    tx: &async_channel::Sender<UiAction>,
    make_action: fn(SearchResultItem) -> UiAction,
) {
    for item in items {
        // 必须先关闭 use_markup 再设置 title/subtitle，防止含 `&` 的艺人/曲目名触发 Pango 解析错误并变空白
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&item.title);
        row.set_subtitle(&item.subtitle);
        row.set_activatable(true);

        let icon_name = match item.kind {
            SearchResultKind::Song => "audio-x-generic-symbolic",
            SearchResultKind::Album => "media-optical-symbolic",
            SearchResultKind::Playlist => "view-list-symbolic",
            SearchResultKind::Artist => "avatar-default-symbolic",
        };
        row.add_prefix(&gtk::Image::from_icon_name(icon_name));

        if let Some(dur) = item.duration_ms {
            let dur_label = gtk::Label::new(Some(&format_duration_ms(dur)));
            dur_label.add_css_class("caption");
            dur_label.add_css_class("dim-label");
            row.add_suffix(&dur_label);
        }
        if item.preview_only {
            let badge = gtk::Label::new(Some("Preview"));
            badge.add_css_class("hesper-badge-pill");
            badge.add_css_class("hesper-badge-yellow");
            row.add_suffix(&badge);
        }

        let action_btn = gtk::Button::builder()
            .icon_name(if item.kind == SearchResultKind::Song {
                "media-playback-start-symbolic"
            } else {
                "go-next-symbolic"
            })
            .valign(gtk::Align::Center)
            .build();
        action_btn.add_css_class("flat");
        row.add_suffix(&action_btn);

        let tx_row = tx.clone();
        let item_row = item.clone();
        row.connect_activated(move |_| {
            let _ = tx_row.try_send(make_action(item_row.clone()));
        });

        let tx_btn = tx.clone();
        let item_btn = item.clone();
        action_btn.connect_clicked(move |_| {
            let _ = tx_btn.try_send(make_action(item_btn.clone()));
        });

        list.append(&row);
    }
}

fn build_track_row(
    track: &TrackListItem,
    tx: async_channel::Sender<UiAction>,
    allow_enqueue: bool,
) -> adw::ActionRow {
    let rate_khz = if track.sample_rate_hz == 0 {
        String::new()
    } else if track.sample_rate_hz.is_multiple_of(1000) {
        format!(
            " · {} {}bit/{} kHz",
            track.codec,
            track.bit_depth,
            track.sample_rate_hz / 1000
        )
    } else {
        format!(
            " · {} {}bit/{:.1} kHz",
            track.codec,
            track.bit_depth,
            track.sample_rate_hz as f64 / 1000.0
        )
    };
    let subtitle = format!("{} — {}{}", track.artist, track.album, rate_khz);

    // 必须先关闭 use_markup 再设置 title/subtitle，防止 `&` 被当作 Pango 实体解析
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(&track.title);
    row.set_subtitle(&subtitle);
    row.set_activatable(true);

    if track.is_current {
        let playing_icon = gtk::Image::from_icon_name(if track.is_playing {
            "media-playback-start-symbolic"
        } else {
            "media-playback-pause-symbolic"
        });
        row.add_prefix(&playing_icon);
    }

    let dur_label = gtk::Label::new(Some(&format_duration_ms(track.duration_ms)));
    dur_label.add_css_class("caption");
    dur_label.add_css_class("dim-label");
    row.add_suffix(&dur_label);

    if allow_enqueue {
        let queue_btn = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add to Queue")
            .valign(gtk::Align::Center)
            .build();
        queue_btn.add_css_class("flat");
        let tx_q = tx.clone();
        let id_q = track.track_id.clone();
        queue_btn.connect_clicked(move |_| {
            let _ = tx_q.try_send(UiAction::EnqueueTrack {
                track_id: id_q.clone(),
            });
        });
        row.add_suffix(&queue_btn);
    }

    let id_play = track.track_id.clone();
    row.connect_activated(move |_| {
        let _ = tx.try_send(UiAction::PlayTrack {
            track_id: id_play.clone(),
        });
    });

    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::AtomicClockStore;

    #[test]
    fn ui_action_debug_redacts_secrets() {
        let cookie_action = UiAction::ImportCookieText("secret-cookie-line".to_string());
        let token_action = UiAction::ImportManualToken("super-secret-mut".to_string());
        let two_fa_action = UiAction::SubmitTwoFactorCode("123456".to_string());
        let login_action = UiAction::WrapperLogin {
            url: "http://127.0.0.1:8080".to_string(),
            apple_id: "user@example.com".to_string(),
            password: "ultra-secret-password".to_string(),
        };

        let cookie_dbg = format!("{cookie_action:?}");
        let token_dbg = format!("{token_action:?}");
        let two_fa_dbg = format!("{two_fa_action:?}");
        let login_dbg = format!("{login_action:?}");

        assert!(!cookie_dbg.contains("secret-cookie-line"));
        assert!(!token_dbg.contains("super-secret-mut"));
        assert!(!two_fa_dbg.contains("123456"));
        assert!(!login_dbg.contains("user@example.com"));
        assert!(!login_dbg.contains("ultra-secret-password"));
        assert!(cookie_dbg.contains("<redacted>"));
        assert!(token_dbg.contains("<redacted>"));
        assert!(two_fa_dbg.contains("<redacted>"));
        assert!(login_dbg.contains("<redacted>"));
    }

    #[test]
    fn window_and_dialogs_preserve_mount_contract_and_bindings_when_display_available() {
        if gtk::init().is_err() {
            eprintln!("跳过 window GTK 测试：当前环境无可用图形显示会话");
            return;
        }
        crate::init_resources();
        let app = adw::Application::builder()
            .application_id("io.github.hesper.HesperTest")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();

        let ran = std::rc::Rc::new(Cell::new(false));
        let ran_clone = std::rc::Rc::clone(&ran);

        app.connect_activate(move |app| {
            crate::load_base_stylesheet();
            let clock = Arc::new(AtomicClockStore::new());
            let win = HesperWindow::new(app, clock);

            // 1. 冻结 LyricsView 挂载契约
            let lv = win.lyrics_view().expect("lyrics view mounted");
            assert!(lv.hexpands());
            assert!(lv.vexpands());
            assert_eq!(lv.overflow(), gtk::Overflow::Hidden);

            // 2. Strict Bit-Perfect 锁音量 100%、收拢开关状态并设置紧凑绿标 (`24/96`)
            let snap = PlaybackSnapshot {
                strict_bit_perfect: true,
                volume: 0.42,
                badge: BitPerfectBadge::BitPerfect {
                    rate_hz: 96_000,
                    bit_depth: 24,
                },
                ..PlaybackSnapshot::default()
            };
            win.bind_playback_snapshot(&snap);
            assert!(win.player_bar().is_volume_locked());
            assert!((win.player_bar().volume_value() - 1.0).abs() < f64::EPSILON);
            assert!(win.player_bar().strict_switch().is_active());
            assert_eq!(win.player_bar().compact_badge_text(), "24/96");
            assert!(win.player_bar().seek_scale().hexpands());
            assert!((100..=120).contains(&win.player_bar().seek_scale().width_request()));
            assert!(
                win.player_bar()
                    .play_pause_button()
                    .has_css_class("hesper-play-paused")
            );
            assert!(win.imp().lyrics_bottom_sheet.bottom_bar().is_none());

            let playing_snap = PlaybackSnapshot {
                state: am_core::PlaybackState::Playing,
                ..snap
            };
            win.bind_playback_snapshot(&playing_snap);
            assert!(
                !win.player_bar()
                    .play_pause_button()
                    .has_css_class("hesper-play-paused")
            );

            win.player_bar().set_compact(true);
            assert!(!win.player_bar().volume_scale().property::<bool>("visible"));
            win.player_bar().set_compact(false);
            assert!(win.player_bar().volume_scale().property::<bool>("visible"));

            let (min_width, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
            assert!(
                min_width <= 500,
                "window min width {min_width}px exceeds 500px narrow tiling budget"
            );

            // 3. 窗口默认不透明实色与可选透明切换 + 歌词 BottomSheet 切换
            assert!(win.is_window_opaque());
            assert!(win.has_css_class(crate::THEME_CLASS_OPAQUE));
            win.set_window_opaque(false);
            assert!(!win.is_window_opaque());
            assert!(!win.has_css_class(crate::THEME_CLASS_OPAQUE));
            win.set_window_opaque(true);
            assert!(win.is_window_opaque());
            assert!(win.has_css_class(crate::THEME_CLASS_OPAQUE));

            win.set_lyrics_open(true);
            assert!(win.is_lyrics_open());
            win.set_lyrics_open(false);
            assert!(!win.is_lyrics_open());

            // 4. 列表（含 `&` 字符防腐）与对话框模板/复用实例化校验
            win.set_search_results(&[
                SearchResultItem {
                    id: "123".to_string(),
                    kind: SearchResultKind::Song,
                    title: "Test Track & Echo".to_string(),
                    subtitle: "HOYO-MiX & 黄霄雲 — Original".to_string(),
                    artwork_url: None,
                    audio_traits: vec!["lossless".to_string()],
                    duration_ms: Some(180_000),
                    preview_only: false,
                },
                SearchResultItem {
                    id: "124".to_string(),
                    kind: SearchResultKind::Album,
                    title: "JANE DOE & Friends".to_string(),
                    subtitle: "米津玄师 & Utada".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                },
            ]);
            let search_row = win
                .imp()
                .search_results_list
                .row_at_index(0)
                .expect("first search row")
                .downcast::<adw::ActionRow>()
                .expect("ActionRow");
            assert!(!search_row.uses_markup());
            assert_eq!(search_row.title(), "Test Track & Echo");
            assert_eq!(
                search_row.subtitle().as_deref(),
                Some("HOYO-MiX & 黄霄雲 — Original")
            );

            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Songs,
                signed_in: true,
                items: vec![SearchResultItem {
                    id: "456".to_string(),
                    kind: SearchResultKind::Song,
                    title: "Library & Track".to_string(),
                    subtitle: "Artist A & Artist B".to_string(),
                    artwork_url: None,
                    audio_traits: vec!["lossless".to_string()],
                    duration_ms: Some(200_000),
                    preview_only: false,
                }],
                total: Some(10),
                has_more: true,
                status_message: "Loaded 1 of 10".to_string(),
            });
            assert!(win.imp().library_load_more_btn.property::<bool>("visible"));
            let lib_row = win
                .imp()
                .library_items_list
                .row_at_index(0)
                .expect("first library row")
                .downcast::<adw::ActionRow>()
                .expect("ActionRow");
            assert!(!lib_row.uses_markup());
            assert_eq!(lib_row.subtitle().as_deref(), Some("Artist A & Artist B"));

            win.set_queue(&[TrackListItem {
                track_id: "123".to_string(),
                title: "Test & Track".to_string(),
                artist: "HOYO-MiX & 黄霄雲".to_string(),
                album: "Test & Album".to_string(),
                duration_ms: 180_000,
                codec: "ALAC".to_string(),
                sample_rate_hz: 96_000,
                bit_depth: 24,
                is_playing: true,
                is_current: true,
            }]);
            let queue_row = win
                .imp()
                .queue_tracks_list
                .row_at_index(0)
                .expect("first queue row")
                .downcast::<adw::ActionRow>()
                .expect("ActionRow");
            assert!(!queue_row.uses_markup());
            assert_eq!(queue_row.title(), "Test & Track");

            let auth_dlg = HesperAuthDialog::new(win.action_sender());
            auth_dlg.apply_auth_status(&AuthStatus::default());
            auth_dlg.apply_wrapper_health(&WrapperHealth::default());
            assert!(auth_dlg.validate_current_wrapper_url().is_ok());

            let settings_dlg = HesperSettingsDialog::new(win.action_sender());
            settings_dlg.set_strict_bit_perfect(true);
            settings_dlg.set_opaque_window(true);
            settings_dlg.set_idle_inhibit_enabled(true);
            settings_dlg.set_cache_summary("1.20 MiB (12 files)", true);
            settings_dlg.set_device_id("0123456789abcdef");
            settings_dlg.apply_offset_state(&OffsetState::default());

            // 测试可复用 SettingsDialog 弹出与关闭重入
            assert!(!win.has_open_settings_dialog());
            win.present_settings_dialog();
            assert!(win.has_open_settings_dialog());
            win.get_or_create_settings_dialog().close();

            ran_clone.set(true);
            win.close();
            app.quit();
        });

        let code = app.run_with_args::<&str>(&[]);
        assert_eq!(code, glib::ExitCode::SUCCESS);
        assert!(ran.get());
    }
}
