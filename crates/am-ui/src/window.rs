//! Blueprint 复合模板 `HesperWindow`、导航视图模型、`UiAction` 通道与 `LyricsView` 挂载窗口。

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use am_core::{
    AudioClockReader, BitPerfectBadge, DynamicPalette, NonBitPerfectReason, OutputRouteMode,
    PlaybackControlState, PlaybackError, PlaybackSnapshot, PlaybackState, RepeatMode,
};
use am_lyrics::LyricsView;
use gtk4 as gtk;
use gtk4::{CompositeTemplate, gdk, gio, glib};
use libadwaita as adw;
use tracing::warn;
use uuid::Uuid;

use crate::artwork::HesperArtworkFrame;
use crate::dialogs::{
    AuthStatus, HesperSettingsPage, OFFSET_STEP_MS, OffsetState, WrapperHealth,
    present_badge_details_dialog, present_clock_mismatch_dialog,
};
use crate::lyrics_page::{HesperLyricsPage, TrackMenuCapabilities};
use crate::palette::{
    DynamicCssManager, PalettePair, default_palette_for_scheme, sync_window_opaque_class,
    sync_window_theme_class,
};
use crate::player_bar::{
    HesperPlayerBar, format_duration_ms, repeat_mode_icon_name, repeat_mode_tooltip,
};

/// 侧边栏主导航页标识（精简后仅保留 Search / Library / Settings 与详情页 Collection）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarPage {
    Search,
    Library,
    Collection,
    Settings,
}

impl SidebarPage {
    /// 持久化键（排除临时专辑/歌单详情页与全屏歌词页）。
    pub fn persist_key(self) -> Option<&'static str> {
        match self {
            Self::Search => Some("search"),
            Self::Library => Some("library"),
            Self::Settings => Some("settings"),
            Self::Collection => None,
        }
    }

    /// 从持久化配置恢复启动页，非法或不存在键值安全回退默认 `Search`（C1 阶段兼容 Phase C 新路由键）。
    pub fn from_persist_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "library"
            | "library_songs"
            | "library_albums"
            | "library_artists"
            | "library_recently_added"
            | "library_made_for_you"
            | "playlists_all"
            | "playlists_favorites" => Self::Library,
            "settings" => Self::Settings,
            _ => Self::Search,
        }
    }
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

/// 专辑/歌单或队列/历史曲目视图模型。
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
    pub artwork_url: Option<String>,
    pub queue_index: usize,
    pub is_autoplay: bool,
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
    PlayCollectionTrack {
        collection_id: String,
        track_index: usize,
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
    OpenAccountPage,
    OpenSettings,
    OpenHiresGuide,
    CopyTextToClipboard {
        label: String,
        text: String,
    },
    ToggleLyricsPage,
    SetLyricsOpen(bool),
    ToggleQueueDrawer(bool),
    SetShuffle(bool),
    CycleRepeatMode,
    SetRepeatMode(RepeatMode),
    SetAutoplay(bool),
    PlayQueueIndex(usize),
    RemoveQueueIndex(usize),
    ReplayHistoryTrack {
        track_id: String,
    },
    RemoveHistoryIndex(usize),
    ClearHistory,
    PrefetchLibrary,
    LoadLibraryMore {
        tab: LibraryTab,
    },
    PersistLastPage(String),
    SetLyricsBlendPlusLighter(bool),
    SetLyricsShowTranslations(bool),
    RequestArtworkThumbnail {
        url: String,
    },
    SetTrackFavorite {
        track_id: String,
        favorite: bool,
    },
    SetTrackDisliked {
        track_id: String,
        disliked: bool,
    },
    AddTrackToLibrary {
        track_id: String,
    },
    AddTrackToPlaylist {
        track_id: String,
    },
    CopyTrackLink {
        track_id: String,
    },
    OpenTrackInfo {
        track_id: String,
    },
    CreateTrackStation {
        track_id: String,
    },
    OpenSleepTimer,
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
            Self::PlayCollectionTrack {
                collection_id,
                track_index,
            } => f
                .debug_struct("PlayCollectionTrack")
                .field("collection_id", collection_id)
                .field("track_index", track_index)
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
            Self::OpenAccountPage => f.write_str("OpenAccountPage"),
            Self::OpenSettings => f.write_str("OpenSettings"),
            Self::OpenHiresGuide => f.write_str("OpenHiresGuide"),
            Self::CopyTextToClipboard { label, .. } => f
                .debug_struct("CopyTextToClipboard")
                .field("label", label)
                .finish(),
            Self::ToggleLyricsPage => f.write_str("ToggleLyricsPage"),
            Self::SetLyricsOpen(open) => f.debug_tuple("SetLyricsOpen").field(open).finish(),
            Self::ToggleQueueDrawer(open) => {
                f.debug_tuple("ToggleQueueDrawer").field(open).finish()
            }
            Self::SetShuffle(v) => f.debug_tuple("SetShuffle").field(v).finish(),
            Self::CycleRepeatMode => f.write_str("CycleRepeatMode"),
            Self::SetRepeatMode(m) => f.debug_tuple("SetRepeatMode").field(m).finish(),
            Self::SetAutoplay(v) => f.debug_tuple("SetAutoplay").field(v).finish(),
            Self::PlayQueueIndex(idx) => f.debug_tuple("PlayQueueIndex").field(idx).finish(),
            Self::RemoveQueueIndex(idx) => f.debug_tuple("RemoveQueueIndex").field(idx).finish(),
            Self::ReplayHistoryTrack { track_id } => f
                .debug_struct("ReplayHistoryTrack")
                .field("track_id", track_id)
                .finish(),
            Self::RemoveHistoryIndex(idx) => {
                f.debug_tuple("RemoveHistoryIndex").field(idx).finish()
            }
            Self::ClearHistory => f.write_str("ClearHistory"),
            Self::PrefetchLibrary => f.write_str("PrefetchLibrary"),
            Self::LoadLibraryMore { tab } => {
                f.debug_struct("LoadLibraryMore").field("tab", tab).finish()
            }
            Self::PersistLastPage(page) => f.debug_tuple("PersistLastPage").field(page).finish(),
            Self::SetLyricsBlendPlusLighter(v) => {
                f.debug_tuple("SetLyricsBlendPlusLighter").field(v).finish()
            }
            Self::SetLyricsShowTranslations(v) => {
                f.debug_tuple("SetLyricsShowTranslations").field(v).finish()
            }
            Self::RequestArtworkThumbnail { url } => f
                .debug_struct("RequestArtworkThumbnail")
                .field("url", url)
                .finish(),
            Self::SetTrackFavorite { track_id, favorite } => f
                .debug_struct("SetTrackFavorite")
                .field("track_id", track_id)
                .field("favorite", favorite)
                .finish(),
            Self::SetTrackDisliked { track_id, disliked } => f
                .debug_struct("SetTrackDisliked")
                .field("track_id", track_id)
                .field("disliked", disliked)
                .finish(),
            Self::AddTrackToLibrary { track_id } => f
                .debug_struct("AddTrackToLibrary")
                .field("track_id", track_id)
                .finish(),
            Self::AddTrackToPlaylist { track_id } => f
                .debug_struct("AddTrackToPlaylist")
                .field("track_id", track_id)
                .finish(),
            Self::CopyTrackLink { track_id } => f
                .debug_struct("CopyTrackLink")
                .field("track_id", track_id)
                .finish(),
            Self::OpenTrackInfo { track_id } => f
                .debug_struct("OpenTrackInfo")
                .field("track_id", track_id)
                .finish(),
            Self::CreateTrackStation { track_id } => f
                .debug_struct("CreateTrackStation")
                .field("track_id", track_id)
                .finish(),
            Self::OpenSleepTimer => f.write_str("OpenSleepTimer"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DrawerTab {
    #[default]
    UpNext,
    History,
}

#[derive(Debug, Clone, Default)]
pub struct LibraryTabCacheSlot {
    items: Vec<SearchResultItem>,
    summary: String,
}

mod imp {
    use super::*;

    #[derive(CompositeTemplate)]
    #[template(resource = "/io/github/hesper/Hesper/ui/window.ui")]
    pub struct HesperWindow {
        #[template_child]
        pub narrow_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub lyrics_narrow_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub compact_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub queue_drawer_split: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub root_view_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub split_view: TemplateChild<adw::NavigationSplitView>,
        #[template_child]
        pub nav_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_search_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_settings_row: TemplateChild<gtk::ListBoxRow>,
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
        pub library_tabs_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_songs_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_songs_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub library_songs_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_albums_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_albums_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub library_albums_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_playlists_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_playlists_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub library_playlists_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub collection_back_btn: TemplateChild<gtk::Button>,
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
        pub settings_page: TemplateChild<HesperSettingsPage>,
        #[template_child]
        pub status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub player_bar: TemplateChild<HesperPlayerBar>,
        #[template_child]
        pub lyrics_page: TemplateChild<HesperLyricsPage>,
        #[template_child]
        pub drawer_tab_up_next: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub drawer_tab_history: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub drawer_clear_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub drawer_close_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub drawer_shuffle_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub drawer_repeat_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub drawer_repeat_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub drawer_repeat_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_autoplay_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub drawer_source_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub drawer_up_next_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub drawer_up_next_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub drawer_history_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub drawer_history_list: TemplateChild<gtk::ListBox>,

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
        pub library_signed_in: Cell<bool>,
        pub library_tab_caches: RefCell<[LibraryTabCacheSlot; 3]>,
        pub last_browse_page: Cell<SidebarPage>,
        pub is_opaque: Cell<bool>,
        pub suppress_library_tab_sync: Cell<bool>,
        pub active_palette_pair: RefCell<Option<PalettePair>>,
        pub suppress_drawer_sync: Cell<bool>,
        pub suppress_mode_sync: Cell<bool>,
        pub suppress_page_persist: Cell<bool>,
        pub playback_controls: Cell<PlaybackControlState>,
        pub queue_source_header: RefCell<Option<String>>,
        pub active_drawer_tab: Cell<DrawerTab>,
        pub queue_count: Cell<usize>,
        pub history_count: Cell<usize>,
        pub thumbnail_cache: RefCell<HashMap<String, gdk::Texture>>,
        pub thumbnail_order: RefCell<VecDeque<String>>,
        pub pending_thumbs: RefCell<HashSet<String>>,
        pub thumb_slots: RefCell<HashMap<String, Vec<glib::WeakRef<HesperArtworkFrame>>>>,
    }

    impl Default for HesperWindow {
        fn default() -> Self {
            let (action_tx, action_rx) = async_channel::unbounded();
            Self {
                narrow_breakpoint: Default::default(),
                lyrics_narrow_breakpoint: Default::default(),
                compact_breakpoint: Default::default(),
                toast_overlay: Default::default(),
                queue_drawer_split: Default::default(),
                root_view_stack: Default::default(),
                split_view: Default::default(),
                nav_list: Default::default(),
                nav_search_row: Default::default(),
                nav_library_row: Default::default(),
                nav_settings_row: Default::default(),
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
                library_tabs_stack: Default::default(),
                library_songs_stack: Default::default(),
                library_songs_list: Default::default(),
                library_songs_more_btn: Default::default(),
                library_albums_stack: Default::default(),
                library_albums_list: Default::default(),
                library_albums_more_btn: Default::default(),
                library_playlists_stack: Default::default(),
                library_playlists_list: Default::default(),
                library_playlists_more_btn: Default::default(),
                collection_stack: Default::default(),
                collection_back_btn: Default::default(),
                collection_title_label: Default::default(),
                collection_subtitle_label: Default::default(),
                collection_play_all_btn: Default::default(),
                collection_queue_all_btn: Default::default(),
                collection_tracks_list: Default::default(),
                settings_page: Default::default(),
                status_label: Default::default(),
                player_bar: Default::default(),
                lyrics_page: Default::default(),
                drawer_tab_up_next: Default::default(),
                drawer_tab_history: Default::default(),
                drawer_clear_btn: Default::default(),
                drawer_close_btn: Default::default(),
                drawer_shuffle_btn: Default::default(),
                drawer_repeat_btn: Default::default(),
                drawer_repeat_icon: Default::default(),
                drawer_repeat_label: Default::default(),
                drawer_autoplay_btn: Default::default(),
                drawer_source_label: Default::default(),
                drawer_subtitle_label: Default::default(),
                drawer_stack: Default::default(),
                drawer_up_next_stack: Default::default(),
                drawer_up_next_list: Default::default(),
                drawer_history_stack: Default::default(),
                drawer_history_list: Default::default(),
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
                library_signed_in: Cell::new(false),
                library_tab_caches: RefCell::new(Default::default()),
                last_browse_page: Cell::new(SidebarPage::Search),
                is_opaque: Cell::new(true),
                suppress_library_tab_sync: Cell::new(false),
                active_palette_pair: RefCell::new(None),
                suppress_drawer_sync: Cell::new(false),
                suppress_mode_sync: Cell::new(false),
                suppress_page_persist: Cell::new(false),
                playback_controls: Cell::new(PlaybackControlState::default()),
                queue_source_header: RefCell::new(None),
                active_drawer_tab: Cell::new(DrawerTab::UpNext),
                queue_count: Cell::new(0),
                history_count: Cell::new(0),
                thumbnail_cache: RefCell::new(HashMap::new()),
                thumbnail_order: RefCell::new(VecDeque::new()),
                pending_thumbs: RefCell::new(HashSet::new()),
                thumb_slots: RefCell::new(HashMap::new()),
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
            HesperLyricsPage::ensure_type();
            HesperSettingsPage::ensure_type();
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

        let lyrics_view = LyricsView::new(Arc::clone(&clock_reader));
        // 冻结契约：直接加入普通 Box 槽位，严禁外套 GtkScrolledWindow，且保留 hexpand/vexpand/Overflow::Hidden。
        window.imp().lyrics_page.mount_lyrics_view(&lyrics_view);
        let _ = window.imp().lyrics_view.set(lyrics_view.clone());

        window
            .imp()
            .player_bar
            .set_clock_reader(Arc::clone(&clock_reader));
        window.imp().lyrics_page.set_clock_reader(clock_reader);
        window
            .imp()
            .player_bar
            .set_action_sender(window.imp().action_tx.clone());
        window
            .imp()
            .lyrics_page
            .set_action_sender(window.imp().action_tx.clone());
        window
            .imp()
            .settings_page
            .set_action_sender(window.imp().action_tx.clone());
        window.imp().settings_page.set_opaque_window(true);
        window
            .imp()
            .settings_page
            .set_cache_summary("0 B (0 files)", false);
        window.wire_signals(&lyrics_view);

        let open_settings_action = gio::SimpleAction::new("open-settings", None);
        let win_weak_act = window.downgrade();
        open_settings_action.connect_activate(move |_, _| {
            if let Some(win) = win_weak_act.upgrade() {
                win.set_lyrics_open(false);
                win.navigate_to(SidebarPage::Settings);
            }
        });
        window.add_action(&open_settings_action);
        app.set_accels_for_action("win.open-settings", &["<Primary>comma"]);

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
                win.imp().lyrics_page.set_palette(&palette);
                mgr_css.apply_to_window_and_lyrics(win, Some(lv), &palette);
            };

        apply_scheme(&window, &css_manager, &lyrics_view, style_manager.is_dark());
        sync_window_opaque_class(&window, true);
        window.sync_drawer_subtitle();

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

        // 歌词页窄屏断点（< 760sp 回退为单栏竖排防裁切）
        let win_weak = self.downgrade();
        imp.lyrics_narrow_breakpoint.connect_apply(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.imp().lyrics_page.set_narrow(true);
            }
        });
        let win_weak = self.downgrade();
        imp.lyrics_narrow_breakpoint.connect_unapply(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.imp().lyrics_page.set_narrow(false);
            }
        });

        // Esc 快捷键：先关闭右侧抽屉，否则退出全屏沉浸歌词页
        let key_ctrl = gtk::EventControllerKey::new();
        let win_weak = self.downgrade();
        key_ctrl.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == gdk::Key::Escape
                && let Some(win) = win_weak.upgrade()
            {
                if win.is_queue_drawer_open() {
                    win.set_queue_drawer_open(false);
                    return glib::Propagation::Stop;
                }
                if win.is_lyrics_open() {
                    win.set_lyrics_open(false);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        self.add_controller(key_ctrl);

        // LyricsView 点击行触发 Seek -> UiAction::SeekMs
        let win_weak = self.downgrade();
        lyrics_view.connect_seek_requested(move |ms| {
            if let Some(win) = win_weak.upgrade() {
                win.emit_action(UiAction::SeekMs(ms));
            }
        });

        // 侧边栏导航切换（精简后仅 Search / Library / Settings）
        let win_weak = self.downgrade();
        imp.nav_list.connect_row_activated(move |_, row| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            match row.widget_name().as_str() {
                "search" => win.navigate_to(SidebarPage::Search),
                "library" => {
                    win.navigate_to(SidebarPage::Library);
                    win.emit_action(UiAction::PrefetchLibrary);
                }
                "settings" => win.navigate_to(SidebarPage::Settings),
                _ => {}
            }
        });

        let win_weak = self.downgrade();
        imp.collection_back_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                let back = win.imp().last_browse_page.get();
                win.navigate_to(back);
            }
        });

        let wire_lib_tab = |btn: &gtk::ToggleButton, tab: LibraryTab| {
            let win_weak = self.downgrade();
            btn.connect_toggled(move |b| {
                if let Some(win) = win_weak.upgrade()
                    && b.is_active()
                    && !win.imp().suppress_library_tab_sync.get()
                {
                    win.switch_library_tab_immediate(tab);
                    win.emit_action(UiAction::LoadLibrary { tab, reset: false });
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

        let wire_more_btn = |btn: &gtk::Button, tab: LibraryTab| {
            let win_weak = self.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.emit_action(UiAction::LoadLibraryMore { tab });
                }
            });
        };
        wire_more_btn(&imp.library_songs_more_btn, LibraryTab::Songs);
        wire_more_btn(&imp.library_albums_more_btn, LibraryTab::Albums);
        wire_more_btn(&imp.library_playlists_more_btn, LibraryTab::Playlists);

        let win_weak = self.downgrade();
        imp.library_sign_in_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.navigate_to_account_settings();
            }
        });

        let win_weak = self.downgrade();
        imp.open_auth_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.navigate_to_account_settings();
            }
        });

        let win_weak = self.downgrade();
        imp.open_settings_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.navigate_to(SidebarPage::Settings);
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

        // 交互式音质徽章按钮（底栏 + 全屏沉浸歌词页）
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

        let win_weak = self.downgrade();
        imp.lyrics_page
            .quality_badge_button()
            .connect_clicked(move |_| {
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

        // 右侧轻量播放列表抽屉状态同步
        let win_weak = self.downgrade();
        imp.queue_drawer_split
            .connect_show_sidebar_notify(move |split| {
                if let Some(win) = win_weak.upgrade() {
                    let open = split.shows_sidebar();
                    let prev = win.imp().suppress_drawer_sync.replace(true);
                    win.imp().player_bar.set_queue_drawer_open(open);
                    win.imp().lyrics_page.set_queue_drawer_open(open);
                    win.imp().suppress_drawer_sync.set(prev);
                }
            });

        let win_weak = self.downgrade();
        imp.drawer_close_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.set_queue_drawer_open(false);
            }
        });

        let win_weak = self.downgrade();
        imp.drawer_tab_up_next.connect_toggled(move |btn| {
            if let Some(win) = win_weak.upgrade()
                && btn.is_active()
            {
                win.imp().active_drawer_tab.set(DrawerTab::UpNext);
                win.imp().drawer_stack.set_visible_child_name("up_next");
                win.sync_drawer_subtitle();
            }
        });

        let win_weak = self.downgrade();
        imp.drawer_tab_history.connect_toggled(move |btn| {
            if let Some(win) = win_weak.upgrade()
                && btn.is_active()
            {
                win.imp().active_drawer_tab.set(DrawerTab::History);
                win.imp().drawer_stack.set_visible_child_name("history");
                win.sync_drawer_subtitle();
            }
        });

        let win_weak = self.downgrade();
        imp.drawer_clear_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                match win.imp().active_drawer_tab.get() {
                    DrawerTab::UpNext => win.emit_action(UiAction::ClearQueue),
                    DrawerTab::History => win.emit_action(UiAction::ClearHistory),
                }
            }
        });

        // 抽屉顶部三颗独立播控胶囊
        let win_weak = self.downgrade();
        imp.drawer_shuffle_btn.connect_toggled(move |btn| {
            if let Some(win) = win_weak.upgrade()
                && !win.imp().suppress_mode_sync.get()
            {
                win.emit_action(UiAction::SetShuffle(btn.is_active()));
            }
        });

        let win_weak = self.downgrade();
        imp.drawer_repeat_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.emit_action(UiAction::CycleRepeatMode);
            }
        });

        let win_weak = self.downgrade();
        imp.drawer_autoplay_btn.connect_toggled(move |btn| {
            if let Some(win) = win_weak.upgrade()
                && !win.imp().suppress_mode_sync.get()
            {
                win.emit_action(UiAction::SetAutoplay(btn.is_active()));
            }
        });

        // 沉浸歌词页右上角设置浮层：偏移调节 (-10ms / Reset / +10ms)
        let win_weak = self.downgrade();
        imp.lyrics_page
            .offset_minus_btn()
            .connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.adjust_lyrics_offset_by(-OFFSET_STEP_MS);
                }
            });

        let win_weak = self.downgrade();
        imp.lyrics_page
            .offset_reset_btn()
            .connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.reset_lyrics_offset();
                }
            });

        let win_weak = self.downgrade();
        imp.lyrics_page.offset_plus_btn().connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.adjust_lyrics_offset_by(OFFSET_STEP_MS);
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

    fn reset_lyrics_offset(&self) {
        let (sink_node_name, mode, offset_ms) = {
            let mut st = self.imp().offset_state.borrow_mut();
            let next = st.reset_active_ms();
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
        let imp = self.imp();
        imp.lyrics_page.set_offset_ms(offset_ms);
        if let Some(lv) = self.lyrics_view() {
            lv.set_offset_ms(offset_ms);
        }
        imp.settings_page
            .apply_offset_state(&imp.offset_state.borrow());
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

    /// 将完整 [`PlaybackSnapshot`] 绑定到播放栏、全屏歌词页与活跃徽章/错误态。
    pub fn bind_playback_snapshot(&self, snapshot: &PlaybackSnapshot) {
        let imp = self.imp();
        *imp.active_badge.borrow_mut() = snapshot.badge.clone();
        if let PlaybackState::Error(err) = &snapshot.state {
            *imp.active_error.borrow_mut() = Some(err.clone());
        } else {
            *imp.active_error.borrow_mut() = None;
        }

        imp.player_bar.bind_snapshot(snapshot);
        imp.lyrics_page.bind_snapshot(snapshot);

        if let Some(lv) = self.lyrics_view() {
            lv.set_playing(matches!(snapshot.state, PlaybackState::Playing));
        }

        imp.settings_page
            .set_strict_bit_perfect(snapshot.strict_bit_perfect);
    }

    /// 刷新播放条与全屏歌词页当前时间与总时长（ms）。
    pub fn set_playback_position_ms(&self, position_ms: u64, duration_ms: u64) {
        let imp = self.imp();
        imp.player_bar.set_position_ms(position_ms, duration_ms);
        imp.lyrics_page.set_position_ms(position_ms, duration_ms);
    }

    /// 同步三独立播控（Shuffle / Repeat / ∞ Autoplay）至底栏、全屏歌词页与右侧抽屉胶囊。
    pub fn set_playback_controls(&self, controls: PlaybackControlState) {
        let imp = self.imp();
        imp.playback_controls.set(controls);
        imp.player_bar.set_playback_controls(controls);
        imp.lyrics_page.set_playback_controls(controls);

        let prev = imp.suppress_mode_sync.replace(true);
        imp.drawer_shuffle_btn.set_active(controls.shuffle);
        imp.drawer_shuffle_btn
            .set_tooltip_text(Some(if controls.shuffle {
                "Shuffle: On"
            } else {
                "Shuffle: Off"
            }));
        if controls.shuffle {
            imp.drawer_shuffle_btn.add_css_class("hesper-mode-active");
        } else {
            imp.drawer_shuffle_btn
                .remove_css_class("hesper-mode-active");
        }

        imp.drawer_repeat_icon
            .set_icon_name(Some(repeat_mode_icon_name(controls.repeat)));
        imp.drawer_repeat_label.set_label(match controls.repeat {
            RepeatMode::Off => "Repeat",
            RepeatMode::All => "All",
            RepeatMode::One => "One",
        });
        imp.drawer_repeat_btn
            .set_tooltip_text(Some(repeat_mode_tooltip(controls.repeat)));
        if controls.repeat == RepeatMode::Off {
            imp.drawer_repeat_btn.remove_css_class("hesper-mode-active");
        } else {
            imp.drawer_repeat_btn.add_css_class("hesper-mode-active");
        }

        imp.drawer_autoplay_btn.set_active(controls.autoplay);
        imp.drawer_autoplay_btn
            .set_tooltip_text(Some(if controls.autoplay {
                "∞ Autoplay: On"
            } else {
                "∞ Autoplay: Off"
            }));
        if controls.autoplay {
            imp.drawer_autoplay_btn.add_css_class("hesper-mode-active");
        } else {
            imp.drawer_autoplay_btn
                .remove_css_class("hesper-mode-active");
        }
        imp.suppress_mode_sync.set(prev);

        self.sync_drawer_subtitle();
    }

    pub fn set_lyrics_blend_plus_lighter(&self, enabled: bool) {
        self.imp().lyrics_page.set_blend_plus_lighter(enabled);
        if let Some(lv) = self.lyrics_view() {
            lv.set_blend_plus_lighter(enabled);
        }
    }

    pub fn set_lyrics_show_translations(&self, show: bool) {
        self.imp().lyrics_page.set_show_translations(show);
        if let Some(lv) = self.lyrics_view() {
            lv.set_show_translations(show);
        }
    }

    /// 配置全屏歌词页 `⋮` 更多菜单已接通的能力集合（未接通项自动隐藏，不渲染空壳按钮）。
    pub fn set_track_menu_capabilities(&self, capabilities: TrackMenuCapabilities) {
        self.imp()
            .lyrics_page
            .set_track_menu_capabilities(capabilities);
    }

    pub fn track_menu_capabilities(&self) -> TrackMenuCapabilities {
        self.imp().lyrics_page.track_menu_capabilities()
    }

    /// 切歌时预同步当前曲目 ID 并立即重置 ⭐ 为未喜爱态，避免旧曲残留与快照回写竞态。
    pub fn set_active_track_id(&self, track_id: Option<&str>) {
        self.imp().lyrics_page.set_active_track_id(track_id);
    }

    /// 同步当前播放曲目的喜爱状态至全屏歌词页 ⭐ 按钮与 `⋮` 菜单。
    pub fn set_track_favorite(&self, favorite: bool) {
        self.imp().lyrics_page.set_track_favorite(favorite);
    }

    /// 同步当前播放曲目的「减少推荐」状态至全屏歌词页 `⋮` 菜单。
    pub fn set_track_disliked(&self, disliked: bool) {
        self.imp().lyrics_page.set_track_disliked(disliked);
    }

    /// 应用动态色板：同步窗口明暗类、刷新单个 `CssProvider` 并推送至 `LyricsView` 与全屏背景。
    pub fn set_palette(&self, palette: &DynamicPalette) {
        self.imp().lyrics_page.set_palette(palette);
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

    /// 设置高清封面纹理（底栏自动锁死 52×52 裁剪，全屏沉浸歌词页高清展示）。
    pub fn set_artwork_texture(&self, texture: Option<&gdk::Texture>) {
        let imp = self.imp();
        imp.player_bar.set_artwork_texture(texture);
        imp.lyrics_page.set_artwork_texture(texture);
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

    fn library_tab_widgets(
        &self,
        tab: LibraryTab,
    ) -> (
        &'static str,
        &gtk::Stack,
        &gtk::ListBox,
        &gtk::Button,
        usize,
    ) {
        let imp = self.imp();
        match tab {
            LibraryTab::Songs => (
                "songs",
                &imp.library_songs_stack,
                &imp.library_songs_list,
                &imp.library_songs_more_btn,
                0,
            ),
            LibraryTab::Albums => (
                "albums",
                &imp.library_albums_stack,
                &imp.library_albums_list,
                &imp.library_albums_more_btn,
                1,
            ),
            LibraryTab::Playlists => (
                "playlists",
                &imp.library_playlists_stack,
                &imp.library_playlists_list,
                &imp.library_playlists_more_btn,
                2,
            ),
        }
    }

    /// 切换 Library 子标签时 0ms 切页，保留各子页现有列表行与滚动位置。
    fn switch_library_tab_immediate(&self, tab: LibraryTab) {
        let imp = self.imp();
        imp.active_library_tab.set(tab);
        let (stack_name, _, _, _, idx) = self.library_tab_widgets(tab);
        imp.library_tabs_stack.set_visible_child_name(stack_name);
        if imp.library_signed_in.get() {
            imp.library_stack.set_visible_child_name("tabs");
        } else {
            imp.library_stack.set_visible_child_name("signed_out");
        }
        let summary = imp.library_tab_caches.borrow()[idx].summary.clone();
        if summary.is_empty() {
            imp.library_summary_label.set_label("Personal Library");
        } else {
            imp.library_summary_label.set_label(&summary);
        }
    }

    /// 更新个人资料库视图（三类独立子页、按差异增量更新，消除切换延迟与重建卡顿）。
    pub fn set_library(&self, vm: &LibraryViewModel) {
        let imp = self.imp();
        imp.library_signed_in.set(vm.signed_in);

        let summary = if !vm.status_message.is_empty() {
            vm.status_message.clone()
        } else if let Some(total) = vm.total {
            format!("Loaded {} of {total}", vm.items.len())
        } else {
            format!("{} items", vm.items.len())
        };

        let (stack_name, tab_stack, list_box, more_btn, idx) = self.library_tab_widgets(vm.tab);

        // 先检测与上次渲染列表的差异：一致则跳过重建，前缀追加则增量 append
        let prev_items = imp.library_tab_caches.borrow()[idx].items.clone();
        let is_exact_same = prev_items == vm.items;
        let append_tail = if !is_exact_same
            && !prev_items.is_empty()
            && vm.items.len() > prev_items.len()
            && vm.items[..prev_items.len()] == prev_items[..]
        {
            Some(&vm.items[prev_items.len()..])
        } else {
            None
        };

        {
            let mut caches = imp.library_tab_caches.borrow_mut();
            caches[idx] = LibraryTabCacheSlot {
                items: vm.items.clone(),
                summary: summary.clone(),
            };
        }

        if !vm.signed_in {
            more_btn.set_visible(false);
            if imp.active_library_tab.get() == vm.tab {
                imp.library_summary_label.set_label(&summary);
            }
            imp.library_stack.set_visible_child_name("signed_out");
            return;
        }

        imp.library_stack.set_visible_child_name("tabs");

        if vm.items.is_empty() {
            clear_list_box(list_box);
            more_btn.set_visible(false);
            tab_stack.set_visible_child_name("empty");
        } else {
            if let Some(tail) = append_tail {
                append_catalog_result_rows(
                    list_box,
                    tail,
                    &imp.action_tx,
                    UiAction::OpenLibraryItem,
                );
            } else if !is_exact_same {
                clear_list_box(list_box);
                append_catalog_result_rows(
                    list_box,
                    &vm.items,
                    &imp.action_tx,
                    UiAction::OpenLibraryItem,
                );
            }
            more_btn.set_visible(vm.has_more);
            tab_stack.set_visible_child_name("list");
        }

        if imp.active_library_tab.get() == vm.tab {
            imp.library_summary_label.set_label(&summary);
            imp.library_tabs_stack.set_visible_child_name(stack_name);
        }
    }

    /// 更新专辑/歌单详情视图（点播列表内任一曲目自动将该合集余曲加入队列）。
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

        for (idx, track) in col.tracks.iter().enumerate() {
            let row = build_collection_track_row(&col.id, idx, track, imp.action_tx.clone());
            imp.collection_tracks_list.append(&row);
        }
        imp.collection_stack.set_visible_child_name("loaded");
    }

    /// 同步待播队列至右侧柔和抽屉 Up Next 视图（含来源标题与 `∞` 自动推荐分割行）。
    pub fn set_queue(&self, tracks: &[TrackListItem], source_header: Option<&str>) {
        let imp = self.imp();
        imp.queue_count.set(tracks.len());
        *imp.queue_source_header.borrow_mut() = source_header
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        clear_list_box(&imp.drawer_up_next_list);
        self.prune_dead_thumb_slots();

        if tracks.is_empty() {
            imp.drawer_up_next_stack.set_visible_child_name("empty");
        } else {
            let mut autoplay_divider_inserted = false;
            for track in tracks {
                if track.is_autoplay && !autoplay_divider_inserted {
                    autoplay_divider_inserted = true;
                    imp.drawer_up_next_list
                        .append(&build_drawer_autoplay_divider_row());
                }
                let thumb = self.create_bound_drawer_thumb(track.artwork_url.as_deref());
                let drawer_row = build_drawer_queue_row(track, imp.action_tx.clone(), thumb);
                imp.drawer_up_next_list.append(&drawer_row);
            }
            imp.drawer_up_next_stack.set_visible_child_name("list");
        }
        self.sync_drawer_subtitle();
    }

    /// 同步播放历史列表到右侧轻量抽屉 History 视图（支持一键重播、入队与移除）。
    pub fn set_history(&self, tracks: &[TrackListItem]) {
        let imp = self.imp();
        imp.history_count.set(tracks.len());
        clear_list_box(&imp.drawer_history_list);
        self.prune_dead_thumb_slots();

        if tracks.is_empty() {
            imp.drawer_history_stack.set_visible_child_name("empty");
        } else {
            for (idx, track) in tracks.iter().enumerate() {
                let thumb = self.create_bound_drawer_thumb(track.artwork_url.as_deref());
                let row = build_drawer_history_row(idx, track, imp.action_tx.clone(), thumb);
                imp.drawer_history_list.append(&row);
            }
            imp.drawer_history_stack.set_visible_child_name("list");
        }
        self.sync_drawer_subtitle();
    }

    /// 将后台线程解码好的封面缩略图注入内存缓存并刷新抽屉中所有绑定该 URL 的行封面。
    pub fn set_artwork_thumbnail(&self, url: &str, texture: &gdk::Texture) {
        let imp = self.imp();
        imp.pending_thumbs.borrow_mut().remove(url);
        {
            let mut cache = imp.thumbnail_cache.borrow_mut();
            let mut order = imp.thumbnail_order.borrow_mut();
            if !cache.contains_key(url) {
                while cache.len() >= 256 {
                    if let Some(oldest) = order.pop_front() {
                        cache.remove(&oldest);
                    } else {
                        break;
                    }
                }
                order.push_back(url.to_string());
            }
            cache.insert(url.to_string(), texture.clone());
        }

        if let Some(slots) = imp.thumb_slots.borrow_mut().get_mut(url) {
            slots.retain(|weak| {
                if let Some(frame) = weak.upgrade() {
                    frame.set_texture(Some(texture));
                    true
                } else {
                    false
                }
            });
        }
    }

    /// 清理内存中的缩略图缓存（供用户清空 XDG 磁盘缓存时同步调用）。
    pub fn clear_thumbnail_cache(&self) {
        let imp = self.imp();
        imp.thumbnail_cache.borrow_mut().clear();
        imp.thumbnail_order.borrow_mut().clear();
        imp.pending_thumbs.borrow_mut().clear();
    }

    fn create_bound_drawer_thumb(&self, artwork_url: Option<&str>) -> HesperArtworkFrame {
        let frame = HesperArtworkFrame::new();
        frame.set_fixed_size(40);
        frame.add_css_class("hesper-drawer-thumb");
        frame.set_valign(gtk::Align::Center);

        if let Some(url) = artwork_url.map(str::trim).filter(|s| !s.is_empty()) {
            let imp = self.imp();
            if let Some(tex) = imp.thumbnail_cache.borrow().get(url).cloned() {
                frame.set_texture(Some(&tex));
            } else {
                imp.thumb_slots
                    .borrow_mut()
                    .entry(url.to_string())
                    .or_default()
                    .push(frame.downgrade());
                if imp.pending_thumbs.borrow_mut().insert(url.to_string()) {
                    self.emit_action(UiAction::RequestArtworkThumbnail {
                        url: url.to_string(),
                    });
                }
            }
        }
        frame
    }

    fn prune_dead_thumb_slots(&self) {
        self.imp().thumb_slots.borrow_mut().retain(|_, list| {
            list.retain(|weak| weak.upgrade().is_some());
            !list.is_empty()
        });
    }

    fn sync_drawer_subtitle(&self) {
        let imp = self.imp();
        let src_header = imp.queue_source_header.borrow().clone();
        match imp.active_drawer_tab.get() {
            DrawerTab::UpNext => {
                if let Some(src) = src_header {
                    imp.drawer_source_label.set_label(&src);
                    imp.drawer_source_label.set_visible(true);
                } else {
                    imp.drawer_source_label.set_visible(false);
                }
                let n = imp.queue_count.get();
                let noun = if n == 1 { "track" } else { "tracks" };
                imp.drawer_subtitle_label.set_label(&format!("{n} {noun}"));
            }
            DrawerTab::History => {
                imp.drawer_source_label.set_visible(false);
                let n = imp.history_count.get();
                let noun = if n == 1 { "track" } else { "tracks" };
                imp.drawer_subtitle_label
                    .set_label(&format!("{n} {noun} in History"));
            }
        }
    }

    fn sync_settings_account_summary(&self) {
        let imp = self.imp();
        let auth_summary = imp.auth_status.borrow().status_summary.clone();
        let wrapper_detail = imp.wrapper_health.borrow().detail.clone();
        let summary = if wrapper_detail.trim().is_empty() {
            auth_summary
        } else {
            format!("{auth_summary} · Wrapper v2: {wrapper_detail}")
        };
        imp.settings_page.set_account_summary(&summary);
    }

    /// 绑定账号认证状态到内置设置页与 Account & Wrapper 子页面。
    pub fn set_auth_status(&self, status: &AuthStatus) {
        let imp = self.imp();
        *imp.auth_status.borrow_mut() = status.clone();
        self.sync_settings_account_summary();
        imp.settings_page.apply_auth_status(status);
    }

    /// 绑定 Wrapper v2 健康状态到内置设置页与 Account & Wrapper 子页面。
    pub fn set_wrapper_health(&self, health: &WrapperHealth) {
        let imp = self.imp();
        *imp.wrapper_health.borrow_mut() = health.clone();
        self.sync_settings_account_summary();
        imp.settings_page.apply_wrapper_health(health);
    }

    /// 绑定当前输出设备与模式的歌词延迟偏移。
    pub fn set_offset_state(&self, state: &OffsetState) {
        let resolved = state.offset_ms;
        *self.imp().offset_state.borrow_mut() = state.clone();
        self.apply_offset_visuals(resolved);
    }

    /// 设置当前展示的持久化随机 `device_id`。
    pub fn set_device_id(&self, device_id: &str) {
        self.imp().settings_page.set_device_id(device_id);
    }

    /// 切换窗口级透明模糊开关（`.hesper-opaque`）。
    pub fn set_window_opaque(&self, opaque: bool) {
        self.imp().is_opaque.set(opaque);
        sync_window_opaque_class(self, opaque);
        self.imp().settings_page.set_opaque_window(opaque);
    }

    pub fn is_window_opaque(&self) -> bool {
        self.imp().is_opaque.get()
    }

    /// 同步 Wayland `zwp_idle_inhibit_manager_v1` 防休眠开关。
    pub fn set_idle_inhibit_enabled(&self, enabled: bool) {
        self.imp().settings_page.set_idle_inhibit_enabled(enabled);
    }

    /// 更新设置面板的磁盘缓存体积与可清理状态。
    pub fn set_cache_summary(&self, summary: &str, can_clear: bool) {
        self.imp()
            .settings_page
            .set_cache_summary(summary, can_clear);
    }

    /// 切换主窗口顶层 `GtkStack` 的全屏沉浸歌词页（彻底避免弹窗遮罩掉帧与高度塌陷）。
    pub fn set_lyrics_open(&self, open: bool) {
        let imp = self.imp();
        if open {
            imp.lyrics_page
                .prepare_for_window_size(self.width(), self.height());
            if let Some(lv) = imp.lyrics_view.get() {
                lv.notify_transition_started(180);
            }
        }
        imp.root_view_stack
            .set_visible_child_name(if open { "lyrics" } else { "main" });
    }

    pub fn is_lyrics_open(&self) -> bool {
        self.imp().root_view_stack.visible_child_name().as_deref() == Some("lyrics")
    }

    /// 展开或收起主窗口右侧 `AdwOverlaySplitView` 播放列表/历史抽屉。
    pub fn set_queue_drawer_open(&self, open: bool) {
        let imp = self.imp();
        let prev = imp.suppress_drawer_sync.replace(true);
        imp.queue_drawer_split.set_show_sidebar(open);
        imp.player_bar.set_queue_drawer_open(open);
        imp.lyrics_page.set_queue_drawer_open(open);
        imp.suppress_drawer_sync.set(prev);
    }

    pub fn is_queue_drawer_open(&self) -> bool {
        self.imp().queue_drawer_split.shows_sidebar()
    }

    pub fn lyrics_page(&self) -> &HesperLyricsPage {
        &self.imp().lyrics_page
    }

    /// 切换主内容区页面（记忆顶层大页供下次启动自动恢复）。
    pub fn navigate_to(&self, page: SidebarPage) {
        let imp = self.imp();
        match page {
            SidebarPage::Search => {
                imp.last_browse_page.set(SidebarPage::Search);
                imp.content_stack.set_visible_child_name("search");
                imp.content_nav_page.set_title("Search");
                imp.header_title.set_subtitle("Search Catalog");
                imp.nav_list.select_row(Some(&*imp.nav_search_row));
                imp.split_view.set_show_content(true);
            }
            SidebarPage::Library => {
                imp.last_browse_page.set(SidebarPage::Library);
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
                imp.split_view.set_show_content(true);
            }
            SidebarPage::Settings => {
                imp.settings_page.pop_to_root();
                imp.content_stack.set_visible_child_name("settings");
                imp.content_nav_page.set_title("Settings");
                imp.header_title.set_subtitle("Preferences");
                imp.nav_list.select_row(Some(&*imp.nav_settings_row));
                imp.split_view.set_show_content(true);
                self.emit_action(UiAction::RefreshCacheStats);
            }
        }
        if !imp.suppress_page_persist.get()
            && let Some(key) = page.persist_key()
        {
            self.emit_action(UiAction::PersistLastPage(key.to_string()));
        }
    }

    /// 启动时恢复上次关闭前所在的顶层页面（不会反写配置）。
    pub fn restore_startup_page(&self, page: SidebarPage) {
        let target = match page {
            SidebarPage::Collection => SidebarPage::Search,
            other => other,
        };
        let prev = self.imp().suppress_page_persist.replace(true);
        self.navigate_to(target);
        self.imp().suppress_page_persist.set(prev);
        if target == SidebarPage::Library {
            self.emit_action(UiAction::PrefetchLibrary);
        }
    }

    /// 切换至主内容区 Settings 页并压入内置 `Account & Wrapper v2` 子页面（零全窗对话框遮罩）。
    pub fn navigate_to_account_settings(&self) {
        let imp = self.imp();
        self.set_lyrics_open(false);
        imp.content_stack.set_visible_child_name("settings");
        imp.content_nav_page.set_title("Settings");
        imp.header_title.set_subtitle("Account & Wrapper v2");
        imp.nav_list.select_row(Some(&*imp.nav_settings_row));
        imp.split_view.set_show_content(true);
        imp.settings_page.open_account_subpage();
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

    /// 显示非阻塞底部 Toast 通知（严格按纯文本渲染，防止 `&`/`<`/`>` 触发 Pango Markup 解析报错导致空白 Toast）。
    pub fn show_toast(&self, message: &str) {
        self.imp()
            .toast_overlay
            .add_toast(build_plain_toast(message));
    }

    pub fn player_bar(&self) -> &HesperPlayerBar {
        &self.imp().player_bar
    }
}

/// 构造禁用 Pango Markup 解析的纯文本 [`adw::Toast`]，确保含 `&`、`&` 与 `<`/`>` 的提示永不空白。
pub fn build_plain_toast(message: &str) -> adw::Toast {
    let toast = adw::Toast::new("");
    toast.set_use_markup(false);
    toast.set_title(message);
    toast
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
            let dur_label = gtk::Label::builder()
                .label(format_duration_ms(dur))
                .valign(gtk::Align::Center)
                .build();
            dur_label.add_css_class("caption");
            dur_label.add_css_class("dim-label");
            row.add_suffix(&dur_label);
        }
        if item.preview_only {
            let badge = gtk::Label::builder()
                .label("Preview")
                .valign(gtk::Align::Center)
                .halign(gtk::Align::Center)
                .vexpand(false)
                .hexpand(false)
                .build();
            badge.add_css_class("hesper-preview-badge");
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

fn build_collection_track_row(
    collection_id: &str,
    track_index: usize,
    track: &TrackListItem,
    tx: async_channel::Sender<UiAction>,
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

    let col_id = collection_id.to_string();
    row.connect_activated(move |_| {
        let _ = tx.try_send(UiAction::PlayCollectionTrack {
            collection_id: col_id.clone(),
            track_index,
        });
    });

    row
}

fn build_drawer_autoplay_divider_row() -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_activatable(false);
    row.set_selectable(false);
    row.add_css_class("hesper-drawer-divider");

    let box_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    box_row.set_valign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name("hesper-autoplay-symbolic");
    icon.set_pixel_size(14);
    icon.add_css_class("dim-label");
    let label = gtk::Label::new(Some("正在自动播放类似音乐"));
    label.set_xalign(0.0);
    label.add_css_class("caption-heading");
    label.add_css_class("dim-label");
    box_row.append(&icon);
    box_row.append(&label);
    row.set_child(Some(&box_row));
    row
}

fn build_drawer_queue_row(
    track: &TrackListItem,
    tx: async_channel::Sender<UiAction>,
    thumb: HesperArtworkFrame,
) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_activatable(true);
    row.set_selectable(false);
    row.add_css_class("hesper-drawer-row");
    if track.is_current {
        row.add_css_class("hesper-drawer-row-current");
    }

    let outer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    outer.set_valign(gtk::Align::Center);
    outer.append(&thumb);

    let meta_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    meta_box.set_hexpand(true);
    meta_box.set_valign(gtk::Align::Center);

    let title_lbl = gtk::Label::new(Some(&track.title));
    title_lbl.set_xalign(0.0);
    title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title_lbl.set_single_line_mode(true);
    title_lbl.add_css_class(if track.is_current {
        "caption-heading"
    } else {
        "heading"
    });

    let artist_lbl = gtk::Label::new(Some(&track.artist));
    artist_lbl.set_xalign(0.0);
    artist_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    artist_lbl.set_single_line_mode(true);
    artist_lbl.add_css_class("caption");
    artist_lbl.add_css_class("dim-label");

    meta_box.append(&title_lbl);
    meta_box.append(&artist_lbl);
    outer.append(&meta_box);

    // 右侧默认显示时长，悬停时浮现轻量移除按钮
    let trail_stack = gtk::Stack::new();
    trail_stack.set_valign(gtk::Align::Center);
    trail_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    trail_stack.set_transition_duration(110);

    let dur_label = gtk::Label::new(Some(&format_duration_ms(track.duration_ms)));
    dur_label.add_css_class("caption");
    dur_label.add_css_class("numeric");
    dur_label.add_css_class("dim-label");
    trail_stack.add_named(&dur_label, Some("duration"));

    let remove_btn = gtk::Button::builder()
        .icon_name("list-remove-symbolic")
        .tooltip_text("Remove from Up Next")
        .valign(gtk::Align::Center)
        .width_request(26)
        .height_request(26)
        .build();
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");
    let queue_index = track.queue_index;
    let tx_rm = tx.clone();
    remove_btn.connect_clicked(move |_| {
        let _ = tx_rm.try_send(UiAction::RemoveQueueIndex(queue_index));
    });
    trail_stack.add_named(&remove_btn, Some("actions"));
    trail_stack.set_visible_child_name("duration");
    outer.append(&trail_stack);

    let motion = gtk::EventControllerMotion::new();
    let stack_enter = trail_stack.downgrade();
    motion.connect_enter(move |_, _, _| {
        if let Some(s) = stack_enter.upgrade() {
            s.set_visible_child_name("actions");
        }
    });
    let stack_leave = trail_stack.downgrade();
    motion.connect_leave(move |_| {
        if let Some(s) = stack_leave.upgrade() {
            s.set_visible_child_name("duration");
        }
    });
    row.add_controller(motion);

    row.set_child(Some(&outer));
    let activate_tx = tx.clone();
    let activate_idx = track.queue_index;
    row.connect_activate(move |_| {
        let _ = activate_tx.try_send(UiAction::PlayQueueIndex(activate_idx));
    });
    row
}

fn build_drawer_history_row(
    index: usize,
    track: &TrackListItem,
    tx: async_channel::Sender<UiAction>,
    thumb: HesperArtworkFrame,
) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_activatable(true);
    row.set_selectable(false);
    row.add_css_class("hesper-drawer-row");

    let outer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    outer.set_valign(gtk::Align::Center);
    outer.append(&thumb);

    let meta_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    meta_box.set_hexpand(true);
    meta_box.set_valign(gtk::Align::Center);

    let title_lbl = gtk::Label::new(Some(&track.title));
    title_lbl.set_xalign(0.0);
    title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title_lbl.set_single_line_mode(true);
    title_lbl.add_css_class("heading");

    let artist_lbl = gtk::Label::new(Some(&track.artist));
    artist_lbl.set_xalign(0.0);
    artist_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    artist_lbl.set_single_line_mode(true);
    artist_lbl.add_css_class("caption");
    artist_lbl.add_css_class("dim-label");

    meta_box.append(&title_lbl);
    meta_box.append(&artist_lbl);
    outer.append(&meta_box);

    let trail_stack = gtk::Stack::new();
    trail_stack.set_valign(gtk::Align::Center);
    trail_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    trail_stack.set_transition_duration(110);

    let dur_label = gtk::Label::new(Some(&format_duration_ms(track.duration_ms)));
    dur_label.add_css_class("caption");
    dur_label.add_css_class("numeric");
    dur_label.add_css_class("dim-label");
    trail_stack.add_named(&dur_label, Some("duration"));

    let actions_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    let enqueue_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Add to Up Next")
        .valign(gtk::Align::Center)
        .width_request(26)
        .height_request(26)
        .build();
    enqueue_btn.add_css_class("flat");
    enqueue_btn.add_css_class("circular");
    let tx_enq = tx.clone();
    let tid_enq = track.track_id.clone();
    enqueue_btn.connect_clicked(move |_| {
        let _ = tx_enq.try_send(UiAction::EnqueueTrack {
            track_id: tid_enq.clone(),
        });
    });
    actions_box.append(&enqueue_btn);

    let remove_btn = gtk::Button::builder()
        .icon_name("list-remove-symbolic")
        .tooltip_text("Remove from History")
        .valign(gtk::Align::Center)
        .width_request(26)
        .height_request(26)
        .build();
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");
    let tx_rm = tx.clone();
    remove_btn.connect_clicked(move |_| {
        let _ = tx_rm.try_send(UiAction::RemoveHistoryIndex(index));
    });
    actions_box.append(&remove_btn);

    trail_stack.add_named(&actions_box, Some("actions"));
    trail_stack.set_visible_child_name("duration");
    outer.append(&trail_stack);

    let motion = gtk::EventControllerMotion::new();
    let stack_enter = trail_stack.downgrade();
    motion.connect_enter(move |_, _, _| {
        if let Some(s) = stack_enter.upgrade() {
            s.set_visible_child_name("actions");
        }
    });
    let stack_leave = trail_stack.downgrade();
    motion.connect_leave(move |_| {
        if let Some(s) = stack_leave.upgrade() {
            s.set_visible_child_name("duration");
        }
    });
    row.add_controller(motion);

    row.set_child(Some(&outer));
    let tid_row = track.track_id.clone();
    row.connect_activate(move |_| {
        let _ = tx.try_send(UiAction::ReplayHistoryTrack {
            track_id: tid_row.clone(),
        });
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::AtomicClockStore;

    #[test]
    fn sidebar_page_persist_key_and_fallback_work() {
        assert_eq!(SidebarPage::Search.persist_key(), Some("search"));
        assert_eq!(SidebarPage::Library.persist_key(), Some("library"));
        assert_eq!(SidebarPage::Settings.persist_key(), Some("settings"));
        assert_eq!(SidebarPage::Collection.persist_key(), None);

        assert_eq!(
            SidebarPage::from_persist_key("library"),
            SidebarPage::Library
        );
        assert_eq!(
            SidebarPage::from_persist_key("library_songs"),
            SidebarPage::Library
        );
        assert_eq!(
            SidebarPage::from_persist_key("settings"),
            SidebarPage::Settings
        );
        assert_eq!(
            SidebarPage::from_persist_key("unknown_page"),
            SidebarPage::Search
        );
    }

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
            assert!((64..=120).contains(&win.player_bar().seek_scale().width_request()));
            assert!(
                win.player_bar()
                    .play_pause_button()
                    .has_css_class("hesper-play-paused")
            );
            assert!(!win.is_lyrics_open());
            assert!(!win.is_queue_drawer_open());

            // 验证 600x600 高清纹理注入后，底栏封面框严格锁定在 52x52，绝不撑高底栏
            let big_pixels = vec![120u8; 600 * 600 * 4];
            let big_tex: gdk::Texture = gdk::MemoryTexture::new(
                600,
                600,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from(&big_pixels),
                600 * 4,
            )
            .upcast();
            win.set_artwork_texture(Some(&big_tex));
            let (art_min_w, art_nat_w, _, _) = win
                .player_bar()
                .artwork_frame()
                .measure(gtk::Orientation::Horizontal, -1);
            let (art_min_h, art_nat_h, _, _) = win
                .player_bar()
                .artwork_frame()
                .measure(gtk::Orientation::Vertical, -1);
            assert_eq!((art_min_w, art_nat_w), (52, 52));
            assert_eq!((art_min_h, art_nat_h), (52, 52));
            let (_, bar_nat_h, _, _) = win.player_bar().measure(gtk::Orientation::Vertical, 1100);
            assert!(
                bar_nat_h <= 96,
                "player_bar height {bar_nat_h}px blown up by 600x600 artwork"
            );
            let (lyrics_cov_min, lyrics_cov_nat, _, _) = win
                .lyrics_page()
                .cover_frame()
                .measure(gtk::Orientation::Horizontal, -1);
            assert!(lyrics_cov_nat >= 240 && lyrics_cov_min >= 84);

            let playing_snap = PlaybackSnapshot {
                state: am_core::PlaybackState::Playing,
                current_track: Some(am_core::TrackMetadata {
                    track_id: "track-sym-9".to_string(),
                    title: "Symphony No. 9 in D Minor, Op. 125: IV. Presto - Allegro assai (Live)"
                        .to_string(),
                    artist: "Berliner Philharmoniker & Herbert von Karajan".to_string(),
                    album: "Beethoven: Complete Symphonies".to_string(),
                    codec: "ALAC".to_string(),
                    sample_rate_hz: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    duration_ms: 240_000,
                }),
                ..snap
            };
            win.bind_playback_snapshot(&playing_snap);
            assert!(
                !win.player_bar()
                    .play_pause_button()
                    .has_css_class("hesper-play-paused")
            );

            // 验证底栏左下角曲目信息长度自适应：无固定 max-width-chars 截断，宽屏自由展开，窄屏仍 <= 500px
            assert!(win.player_bar().track_meta_box().hexpands());
            assert!(win.player_bar().track_title_label().hexpands());
            assert!(win.player_bar().track_subtitle_label().hexpands());
            assert!((win.player_bar().track_title_label().xalign() - 0.0).abs() < f32::EPSILON);
            assert!((win.player_bar().track_subtitle_label().xalign() - 0.0).abs() < f32::EPSILON);
            assert_eq!(
                win.player_bar().track_title_label().ellipsize(),
                gtk::pango::EllipsizeMode::End
            );
            assert_eq!(
                win.player_bar().track_subtitle_label().ellipsize(),
                gtk::pango::EllipsizeMode::End
            );
            assert_eq!(win.player_bar().track_title_label().width_chars(), 6);
            assert_eq!(win.player_bar().track_subtitle_label().width_chars(), 6);
            assert_eq!(win.player_bar().track_title_label().max_width_chars(), -1);
            assert_eq!(
                win.player_bar().track_subtitle_label().max_width_chars(),
                -1
            );
            let (title_min_w, title_nat_w, _, _) = win
                .player_bar()
                .track_title_label()
                .measure(gtk::Orientation::Horizontal, -1);
            assert!(
                title_nat_w > 250 && title_min_w <= 100,
                "expected adaptive title measurement, got min={title_min_w}, nat={title_nat_w}"
            );

            // 验证底栏与全屏歌词页进度条拖拽防抖：拖动中不发 SeekMs 且屏蔽后台旧时钟回拉，松手发一次 SeekMs
            while win.action_receiver().try_recv().is_ok() {}
            win.set_playback_position_ms(10_000, 240_000);
            assert_eq!(win.player_bar().position_label().label(), "0:10");
            assert_eq!(win.lyrics_page().position_label().label(), "0:10");
            {
                let bar_seek = win.player_bar().imp().seek_controller.state_rc();
                bar_seek.borrow_mut().on_pointer_press();
                assert_eq!(
                    bar_seek.borrow_mut().on_change_value(95_000.0),
                    crate::seek::SeekDecision::PreviewOnly { preview_ms: 95_000 }
                );
                win.player_bar().position_label().set_label("1:35");
                // 拖动中后台旧时钟刷新不得覆盖预览
                win.player_bar().set_position_ms(11_000, 240_000);
                assert_eq!(win.player_bar().position_label().label(), "1:35");
                assert!(
                    win.action_receiver().try_recv().is_err(),
                    "dragging must not emit SeekMs"
                );
                let commit = bar_seek
                    .borrow_mut()
                    .on_pointer_release(std::time::Instant::now());
                assert_eq!(
                    commit,
                    crate::seek::SeekDecision::CommitSeek { target_ms: 95_000 }
                );
                // 刚松手后台旧时钟刷新仍被保护窗口拦截
                win.player_bar().set_position_ms(11_500, 240_000);
                assert_eq!(win.player_bar().position_label().label(), "1:35");
                // 真实时钟追上后平滑恢复跟踪
                win.player_bar().set_position_ms(95_500, 240_000);
                assert_eq!(win.player_bar().position_label().label(), "1:35");
                win.player_bar().set_position_ms(97_000, 240_000);
                assert_eq!(win.player_bar().position_label().label(), "1:37");
            }
            {
                let lp_seek = win.lyrics_page().imp().seek_controller.state_rc();
                lp_seek.borrow_mut().on_pointer_press();
                assert_eq!(
                    lp_seek.borrow_mut().on_change_value(125_000.0),
                    crate::seek::SeekDecision::PreviewOnly {
                        preview_ms: 125_000
                    }
                );
                win.lyrics_page().position_label().set_label("2:05");
                win.lyrics_page().set_position_ms(12_000, 240_000);
                assert_eq!(win.lyrics_page().position_label().label(), "2:05");
                assert_eq!(
                    lp_seek
                        .borrow_mut()
                        .on_pointer_release(std::time::Instant::now()),
                    crate::seek::SeekDecision::CommitSeek { target_ms: 125_000 }
                );
                win.lyrics_page().set_position_ms(126_000, 240_000);
                assert_eq!(win.lyrics_page().position_label().label(), "2:06");
            }

            // 验证全屏歌词页左栏 5 行绑定、等宽对齐与 `⋮` 菜单未接通项隐藏逻辑
            win.lyrics_page().prepare_for_window_size(1280, 800);
            let expected_side = crate::compute_lyrics_cover_side(1280, 800);
            assert_eq!(
                win.lyrics_page().imp().left_inner_box.width_request(),
                expected_side
            );
            assert!(win.lyrics_page().title_label().hexpands());
            assert_eq!(
                win.lyrics_page().title_label().ellipsize(),
                gtk::pango::EllipsizeMode::End
            );
            assert!(!win.lyrics_page().quality_badge_button().hexpands());
            assert_eq!(
                win.lyrics_page().quality_badge_text(),
                "Bit-Perfect · 24/96"
            );
            assert_eq!(
                win.lyrics_page().subtitle_label().label(),
                "Berliner Philharmoniker & Herbert von Karajan"
            );
            assert_eq!(
                win.lyrics_page().album_label().label(),
                "Beethoven: Complete Symphonies"
            );
            assert!(
                win.lyrics_page()
                    .controls_reveal_box()
                    .property::<bool>("visible")
            );
            assert!(win.lyrics_page().is_controls_revealed());
            assert_eq!(
                win.lyrics_page().controls_reveal_box().halign(),
                gtk::Align::Fill
            );
            assert_eq!(
                win.lyrics_page().controls_reveal_box().valign(),
                gtk::Align::End
            );
            assert_eq!(
                win.lyrics_page().controls_reveal_box().parent().as_ref(),
                Some(
                    win.lyrics_page()
                        .imp()
                        .root_overlay
                        .upcast_ref::<gtk::Widget>()
                )
            );
            assert_eq!(win.lyrics_page().imp().seek_scale.width_request(), 400);
            assert!(
                win.lyrics_page()
                    .top_bar()
                    .has_css_class("hesper-lyrics-controls-wrap")
            );
            assert!(
                (480..=540).contains(&win.lyrics_page().imp().left_width_guide.content_width())
            );
            assert!((40..=56).contains(&win.lyrics_page().imp().body_box.spacing()));

            // 底栏曲目卡片与纯点击触发按钮禁用 click 焦点残留
            assert!(
                !win.player_bar()
                    .open_lyrics_button()
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.player_bar()
                    .shuffle_button()
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.player_bar()
                    .imp()
                    .prev_button
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.player_bar()
                    .play_pause_button()
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.player_bar()
                    .imp()
                    .next_button
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.player_bar()
                    .repeat_button()
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.lyrics_page()
                    .shuffle_button()
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.lyrics_page()
                    .prev_button()
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.lyrics_page()
                    .play_pause_button()
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.lyrics_page()
                    .next_button()
                    .property::<bool>("focus-on-click")
            );
            assert!(
                !win.lyrics_page()
                    .repeat_button()
                    .property::<bool>("focus-on-click")
            );

            // 歌名行右端轻量 24px ⭐ 喜爱/取消喜爱按钮切换与动作派发（24x24 居中 GtkImage + 双态 Apple Music SVG）
            while win.action_receiver().try_recv().is_ok() {}
            let fav_btn = win.lyrics_page().favorite_button();
            let fav_icon = win.lyrics_page().favorite_icon();
            assert!(fav_btn.is_sensitive());
            assert!(!fav_btn.property::<bool>("focus-on-click"));
            assert_eq!(fav_btn.halign(), gtk::Align::Center);
            assert_eq!(fav_btn.valign(), gtk::Align::Center);
            assert_eq!(fav_btn.width_request(), 24);
            assert_eq!(fav_btn.height_request(), 24);
            assert!(fav_btn.has_css_class("favorite-btn"));
            assert_eq!(fav_icon.pixel_size(), 24);
            assert!(!win.lyrics_page().is_track_favorite());
            assert_eq!(
                fav_icon.icon_name().as_deref(),
                Some(crate::STAR_OUTLINE_ICON)
            );
            if let Some(display) = gtk::gdk::Display::default() {
                let theme = gtk::IconTheme::for_display(&display);
                for name in [crate::STAR_OUTLINE_ICON, crate::STAR_FILLED_BADGE_ICON] {
                    assert!(theme.has_icon(name));
                    let paintable = theme.lookup_icon(
                        name,
                        &[],
                        24,
                        1,
                        gtk::TextDirection::Ltr,
                        gtk::IconLookupFlags::empty(),
                    );
                    let uri = paintable
                        .file()
                        .map(|f| f.uri().to_string())
                        .unwrap_or_default();
                    assert!(
                        uri.starts_with("resource:///io/github/hesper/Hesper/icons/"),
                        "star icon `{name}` must resolve from embedded GResource, got `{uri}`"
                    );
                }
            }
            fav_btn.emit_clicked();
            assert!(win.lyrics_page().is_track_favorite());
            assert_eq!(
                fav_icon.icon_name().as_deref(),
                Some(crate::STAR_FILLED_BADGE_ICON)
            );
            assert!(fav_btn.has_css_class("is-favorited"));
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::SetTrackFavorite {
                    track_id: "track-sym-9".to_string(),
                    favorite: true,
                })
            );
            fav_btn.emit_clicked();
            assert!(!win.lyrics_page().is_track_favorite());
            assert!(!fav_btn.has_css_class("is-favorited"));
            assert_eq!(
                fav_icon.icon_name().as_deref(),
                Some(crate::STAR_OUTLINE_ICON)
            );
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::SetTrackFavorite {
                    track_id: "track-sym-9".to_string(),
                    favorite: false,
                })
            );

            // 验证 TrackSelected 先到达后，异步设置喜爱不会被同曲目的后续 PlaybackSnapshot 擦除，切新曲才重置
            win.set_active_track_id(Some("track-preloaded-fav"));
            assert!(!win.lyrics_page().is_track_favorite());
            win.set_track_favorite(true);
            let preloaded_snap = PlaybackSnapshot {
                current_track: Some(am_core::TrackMetadata {
                    track_id: "track-preloaded-fav".to_string(),
                    title: "Preloaded".to_string(),
                    artist: "Artist".to_string(),
                    album: "Album".to_string(),
                    codec: "ALAC".to_string(),
                    sample_rate_hz: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    duration_ms: 180_000,
                }),
                ..playing_snap.clone()
            };
            win.bind_playback_snapshot(&preloaded_snap);
            assert!(win.lyrics_page().is_track_favorite());
            assert!(fav_btn.has_css_class("is-favorited"));
            win.bind_playback_snapshot(&playing_snap);
            assert!(!win.lyrics_page().is_track_favorite());
            assert_eq!(
                fav_icon.icon_name().as_deref(),
                Some(crate::STAR_OUTLINE_ICON)
            );

            // 第 5 行 `⋮` 更多菜单：默认全未接通 -> 整颗 `⋮` 按钮与全部 8 项均隐藏（零空壳）
            assert!(
                !win.lyrics_page()
                    .track_more_button()
                    .property::<bool>("visible")
            );
            for action in crate::TrackMenuAction::ALL {
                assert!(!win.lyrics_page().is_track_menu_action_visible(action));
            }

            // 仅接通部分能力 -> 仅显示已接通项，其余自动隐藏，点击发出精确 UiAction
            let partial_caps = TrackMenuCapabilities {
                add_to_library: true,
                create_station: true,
                favorite: true,
                ..TrackMenuCapabilities::none()
            };
            win.set_track_menu_capabilities(partial_caps);
            assert_eq!(win.track_menu_capabilities(), partial_caps);
            assert!(
                win.lyrics_page()
                    .track_more_button()
                    .property::<bool>("visible")
            );
            assert!(
                win.lyrics_page()
                    .is_track_menu_action_visible(crate::TrackMenuAction::AddToLibrary)
            );
            assert!(
                win.lyrics_page()
                    .is_track_menu_action_visible(crate::TrackMenuAction::CreateStation)
            );
            assert!(
                win.lyrics_page()
                    .is_track_menu_action_visible(crate::TrackMenuAction::Favorite)
            );
            assert!(
                !win.lyrics_page()
                    .is_track_menu_action_visible(crate::TrackMenuAction::AddToPlaylist)
            );
            assert!(
                !win.lyrics_page()
                    .is_track_menu_action_visible(crate::TrackMenuAction::CopyLink)
            );
            assert!(
                !win.lyrics_page()
                    .is_track_menu_action_visible(crate::TrackMenuAction::TrackInfo)
            );
            assert!(
                !win.lyrics_page()
                    .is_track_menu_action_visible(crate::TrackMenuAction::SleepTimer)
            );
            assert!(
                !win.lyrics_page()
                    .is_track_menu_action_visible(crate::TrackMenuAction::SuggestLess)
            );

            while win.action_receiver().try_recv().is_ok() {}
            win.lyrics_page()
                .track_menu_item_button(crate::TrackMenuAction::AddToLibrary)
                .emit_clicked();
            win.lyrics_page()
                .track_menu_item_button(crate::TrackMenuAction::CreateStation)
                .emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::AddTrackToLibrary {
                    track_id: "track-sym-9".to_string(),
                })
            );
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::CreateTrackStation {
                    track_id: "track-sym-9".to_string(),
                })
            );

            // 全接通校验与互斥口味动作
            win.set_track_menu_capabilities(TrackMenuCapabilities::all());
            for action in crate::TrackMenuAction::ALL {
                assert!(win.lyrics_page().is_track_menu_action_visible(action));
            }
            win.lyrics_page()
                .track_menu_item_button(crate::TrackMenuAction::SuggestLess)
                .emit_clicked();
            win.lyrics_page()
                .track_menu_item_button(crate::TrackMenuAction::SleepTimer)
                .emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::SetTrackDisliked {
                    track_id: "track-sym-9".to_string(),
                    disliked: true,
                })
            );
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::OpenSleepTimer)
            );
            win.set_track_menu_capabilities(TrackMenuCapabilities::none());
            assert!(
                !win.lyrics_page()
                    .track_more_button()
                    .property::<bool>("visible")
            );

            win.player_bar().set_compact(true);
            assert!(!win.player_bar().volume_scale().property::<bool>("visible"));
            win.player_bar().set_compact(false);
            assert!(win.player_bar().volume_scale().property::<bool>("visible"));
            assert!(win.player_bar().volume_scale().width_request() >= 100);

            let (min_width, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
            assert!(
                min_width <= 500,
                "window min width {min_width}px exceeds 500px narrow tiling budget"
            );

            // 3. 窗口默认不透明实色与可选透明切换 + 顶层栈全屏歌词页 + 窄屏自适应 + 右侧抽屉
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
            win.lyrics_page().set_narrow(true);
            assert!(win.lyrics_page().is_narrow());
            let (narrow_cov_min, narrow_cov_nat, _, _) = win
                .lyrics_page()
                .cover_frame()
                .measure(gtk::Orientation::Horizontal, -1);
            assert_eq!((narrow_cov_min, narrow_cov_nat), (84, 84));
            win.lyrics_page().set_narrow(false);
            assert!(!win.lyrics_page().is_narrow());
            win.set_lyrics_open(false);
            assert!(!win.is_lyrics_open());

            win.set_queue_drawer_open(true);
            assert!(win.is_queue_drawer_open());
            win.set_queue_drawer_open(false);
            assert!(!win.is_queue_drawer_open());

            // 官方 5 键独立随机/循环双向同步校验（底栏 / 全屏歌词页 / 抽屉三端同时亮起，互不覆盖且不出现 Standard 文案）
            let active_ctrl = PlaybackControlState {
                shuffle: true,
                repeat: RepeatMode::One,
                autoplay: true,
            };
            win.set_playback_controls(active_ctrl);
            assert!(win.player_bar().shuffle_button().is_active());
            assert!(
                win.player_bar()
                    .shuffle_button()
                    .has_css_class("hesper-mode-active")
            );
            assert!(
                win.player_bar()
                    .repeat_button()
                    .has_css_class("hesper-mode-active")
            );
            assert_eq!(
                win.player_bar().repeat_button().icon_name().as_deref(),
                Some("media-playlist-repeat-song-symbolic")
            );
            assert!(win.lyrics_page().shuffle_button().is_active());
            assert!(
                win.lyrics_page()
                    .shuffle_button()
                    .has_css_class("hesper-mode-active")
            );
            assert!(
                win.lyrics_page()
                    .repeat_button()
                    .has_css_class("hesper-mode-active")
            );
            assert_eq!(
                win.lyrics_page().repeat_button().icon_name().as_deref(),
                Some("media-playlist-repeat-song-symbolic")
            );
            assert!(
                win.imp()
                    .drawer_shuffle_btn
                    .has_css_class("hesper-mode-active")
            );
            assert!(
                win.imp()
                    .drawer_repeat_btn
                    .has_css_class("hesper-mode-active")
            );
            assert!(
                win.imp()
                    .drawer_autoplay_btn
                    .has_css_class("hesper-mode-active")
            );
            assert!(!win.imp().drawer_subtitle_label.label().contains("Standard"));

            // Shuffle + RepeatAll 共存验证
            win.set_playback_controls(PlaybackControlState {
                shuffle: true,
                repeat: RepeatMode::All,
                autoplay: false,
            });
            assert!(win.player_bar().shuffle_button().is_active());
            assert!(
                win.player_bar()
                    .repeat_button()
                    .has_css_class("hesper-mode-active")
            );
            assert_eq!(
                win.player_bar().repeat_button().icon_name().as_deref(),
                Some("media-playlist-repeat-symbolic")
            );
            assert!(win.lyrics_page().shuffle_button().is_active());
            assert_eq!(
                win.lyrics_page().repeat_button().icon_name().as_deref(),
                Some("media-playlist-repeat-symbolic")
            );

            // 点击底栏与全屏页 5 键独立动作派发验证
            while win.action_receiver().try_recv().is_ok() {}
            win.player_bar().shuffle_button().emit_clicked();
            win.player_bar().repeat_button().emit_clicked();
            win.lyrics_page().shuffle_button().emit_clicked();
            win.lyrics_page().repeat_button().emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::SetShuffle(false))
            );
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::CycleRepeatMode)
            );
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::SetShuffle(false))
            );
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::CycleRepeatMode)
            );

            win.set_playback_controls(PlaybackControlState::default());
            assert!(!win.player_bar().shuffle_button().is_active());
            assert!(
                !win.player_bar()
                    .shuffle_button()
                    .has_css_class("hesper-mode-active")
            );
            assert!(
                !win.player_bar()
                    .repeat_button()
                    .has_css_class("hesper-mode-active")
            );
            assert!(!win.lyrics_page().shuffle_button().is_active());
            assert!(
                !win.lyrics_page()
                    .repeat_button()
                    .has_css_class("hesper-mode-active")
            );
            assert!(
                !win.imp()
                    .drawer_autoplay_btn
                    .has_css_class("hesper-mode-active")
            );
            assert!(!win.imp().drawer_subtitle_label.label().contains("Standard"));

            // 全屏歌词二级设置开关校验
            win.set_lyrics_blend_plus_lighter(false);
            assert!(!win.lyrics_page().blend_mode_switch().is_active());
            assert!(!lv.blend_plus_lighter());
            win.set_lyrics_blend_plus_lighter(true);
            assert!(win.lyrics_page().blend_mode_switch().is_active());
            assert!(lv.blend_plus_lighter());
            win.set_lyrics_show_translations(false);
            assert!(!lv.show_translations());
            win.set_lyrics_show_translations(true);
            assert!(lv.show_translations());

            // 4. 列表（含 `&` 字符防腐）与独立三子页 Library 缓存保留校验
            win.set_search_results(&[
                SearchResultItem {
                    id: "123".to_string(),
                    kind: SearchResultKind::Song,
                    title: "Test Track & Echo".to_string(),
                    subtitle: "HOYO-MiX & 黄霄雲 — Original".to_string(),
                    artwork_url: None,
                    audio_traits: vec!["lossless".to_string()],
                    duration_ms: Some(180_000),
                    preview_only: true,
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
            let mut found_preview_badge = false;
            fn find_preview_label(w: &gtk::Widget) -> Option<gtk::Label> {
                if let Some(lbl) = w.downcast_ref::<gtk::Label>()
                    && lbl.label() == "Preview"
                {
                    return Some(lbl.clone());
                }
                let mut child = w.first_child();
                while let Some(c) = child {
                    if let Some(found) = find_preview_label(&c) {
                        return Some(found);
                    }
                    child = c.next_sibling();
                }
                None
            }
            if let Some(badge) = find_preview_label(search_row.upcast_ref()) {
                found_preview_badge = true;
                assert_eq!(badge.valign(), gtk::Align::Center);
                assert!(!badge.vexpands());
                assert!(!badge.hexpands());
                assert!(badge.has_css_class("hesper-preview-badge"));
                assert!(!badge.has_css_class("hesper-badge-pill"));
            }
            assert!(
                found_preview_badge,
                "preview_only row must render Preview badge"
            );

            // 校验含 & / < / > 的 Toast 禁用 markup 且完整保留原文，不触发空白药丸
            let raw_toast = "Wrapper v2 not signed in — playing 30s Preview (<Account & Wrapper>)";
            let plain_toast = crate::build_plain_toast(raw_toast);
            assert!(!plain_toast.uses_markup());
            assert_eq!(plain_toast.title().as_deref(), Some(raw_toast));
            win.show_toast(raw_toast);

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
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Albums,
                signed_in: true,
                items: vec![SearchResultItem {
                    id: "alb-1".to_string(),
                    kind: SearchResultKind::Album,
                    title: "Album & One".to_string(),
                    subtitle: "Curator & Co".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                }],
                total: Some(1),
                has_more: false,
                status_message: "Loaded 1 of 1".to_string(),
            });
            assert!(win.imp().library_songs_more_btn.property::<bool>("visible"));
            let lib_row = win
                .imp()
                .library_songs_list
                .row_at_index(0)
                .expect("first library song row preserved")
                .downcast::<adw::ActionRow>()
                .expect("ActionRow");
            assert!(!lib_row.uses_markup());
            assert_eq!(lib_row.subtitle().as_deref(), Some("Artist A & Artist B"));
            win.switch_library_tab_immediate(LibraryTab::Songs);
            assert_eq!(
                win.imp().library_tabs_stack.visible_child_name().as_deref(),
                Some("songs")
            );

            let manual_track = TrackListItem {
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
                artwork_url: Some("https://example.com/art1.jpg".to_string()),
                queue_index: 0,
                is_autoplay: false,
            };
            let autoplay_track = TrackListItem {
                track_id: "124".to_string(),
                title: "Related & Echo".to_string(),
                artist: "Related Artist".to_string(),
                album: "Related Album".to_string(),
                duration_ms: 210_000,
                codec: "ALAC".to_string(),
                sample_rate_hz: 44_100,
                bit_depth: 16,
                is_playing: false,
                is_current: false,
                artwork_url: None,
                queue_index: 1,
                is_autoplay: true,
            };
            win.set_queue(
                &[manual_track.clone(), autoplay_track],
                Some("来自 喜爱歌曲"),
            );
            win.set_history(std::slice::from_ref(&manual_track));
            assert!(win.imp().drawer_source_label.property::<bool>("visible"));
            assert_eq!(win.imp().drawer_source_label.label(), "来自 喜爱歌曲");
            assert_eq!(win.imp().drawer_subtitle_label.label(), "2 tracks");
            // row 0 = manual_track, row 1 = `正在自动播放类似音乐` 分割行, row 2 = autoplay_track
            assert!(
                win.imp()
                    .drawer_up_next_list
                    .row_at_index(0)
                    .expect("manual drawer row")
                    .has_css_class("hesper-drawer-row-current")
            );
            assert!(
                win.imp()
                    .drawer_up_next_list
                    .row_at_index(1)
                    .expect("autoplay divider row")
                    .has_css_class("hesper-drawer-divider")
            );
            assert!(win.imp().drawer_up_next_list.row_at_index(2).is_some());
            assert!(
                win.imp()
                    .drawer_history_list
                    .row_at_index(0)
                    .expect("first history row")
                    .has_css_class("hesper-drawer-row")
            );
            win.set_artwork_thumbnail("https://example.com/art1.jpg", &big_tex);

            // 验证侧边栏精简为 3 个核心入口（Search / Library / Settings；移除冗余 Queue）
            let mut nav_rows = 0usize;
            while win.imp().nav_list.row_at_index(nav_rows as i32).is_some() {
                nav_rows += 1;
            }
            assert_eq!(nav_rows, 3);

            // 验证启动大页恢复不会额外触发持久化循环，正常导航才派发 PersistLastPage
            while win.action_receiver().try_recv().is_ok() {}
            win.restore_startup_page(SidebarPage::Library);
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("library")
            );
            let mut saw_persist = false;
            while let Ok(act) = win.action_receiver().try_recv() {
                if matches!(act, UiAction::PersistLastPage(_)) {
                    saw_persist = true;
                }
            }
            assert!(!saw_persist, "restore_startup_page must not re-persist");

            // 验证内置 Account & Wrapper v2 子页面（AdwNavigationView 内嵌切换，无全窗 AdwDialog）
            assert!(!win.imp().settings_page.is_account_subpage_visible());
            win.set_auth_status(&AuthStatus::default());
            win.set_wrapper_health(&WrapperHealth::default());
            let account_page = win
                .imp()
                .settings_page
                .account_page()
                .expect("embedded account subpage");
            assert!(account_page.validate_current_wrapper_url().is_ok());

            win.navigate_to_account_settings();
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("settings")
            );
            assert!(win.imp().settings_page.is_account_subpage_visible());

            let mut saw_open_account = false;
            while let Ok(act) = win.action_receiver().try_recv() {
                if matches!(act, UiAction::OpenAccountPage) {
                    saw_open_account = true;
                }
            }
            assert!(saw_open_account);

            let settings_page = HesperSettingsPage::new(win.action_sender());
            settings_page.set_strict_bit_perfect(true);
            settings_page.set_opaque_window(true);
            settings_page.set_idle_inhibit_enabled(true);
            settings_page.set_cache_summary("1.20 MiB (12 files)", true);
            settings_page.set_device_id("0123456789abcdef");
            settings_page.set_account_summary("Ready · Wrapper v2: Online");
            settings_page.apply_offset_state(&OffsetState::default());

            // 切回 Settings 根页时自动退回 root 子页面并异步触发缓存刷新
            win.navigate_to(SidebarPage::Settings);
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("settings")
            );
            assert!(!win.imp().settings_page.is_account_subpage_visible());
            let mut saw_refresh_cache = false;
            while let Ok(act) = win.action_receiver().try_recv() {
                if matches!(act, UiAction::RefreshCacheStats) {
                    saw_refresh_cache = true;
                }
            }
            assert!(saw_refresh_cache);

            ran_clone.set(true);
            win.close();
            app.quit();
        });

        let code = app.run_with_args::<&str>(&[]);
        assert_eq!(code, glib::ExitCode::SUCCESS);
        assert!(ran.get());
    }
}
