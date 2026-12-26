//! Blueprint 复合模板 `HesperWindow`、导航视图模型、`UiAction` 通道与 `LyricsView` 挂载窗口。

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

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
    AuthStatus, HesperSettingsPage, OffsetState, WrapperHealth, present_clock_mismatch_dialog,
};
use crate::lyrics_page::{HesperLyricsPage, TrackMenuCapabilities};
use crate::palette::{
    ArtworkLuminance, DynamicCssManager, PalettePair, default_palette_for_scheme, luminance,
    page_background, sync_window_language_class, sync_window_theme_class,
};
use crate::player_bar::{
    HesperPlayerBar, OpticalCenterLayout, format_duration_ms, repeat_mode_icon_name,
    repeat_mode_tooltip,
};

mod context_menu;
mod cover_grid;
mod credits;
pub use credits::{TrackCreditGroup, TrackCredits, TrackCreditsUpdate};
mod library_artists;
mod library_pagination;
mod nav_row;
mod queue_row;
mod search;
use queue_row::QueueRow;
pub use search::{SearchMedia, SearchPage, SearchRequest, SearchSection};
mod track_table;
use context_menu::{EntityContextMenuState, EntityContextTarget};
use cover_grid::{CoverGrid, CoverRail};
pub(crate) use track_table::track_table_header_text;
use track_table::{
    TRACK_TABLE_CONTENT_MARGIN, TRACK_TABLE_DIVIDER_END_IN_ROW, TRACK_TABLE_DIVIDER_START_IN_ROW,
    TRACK_TABLE_LIST_MARGIN_END, TRACK_TABLE_LIST_MARGIN_START, TrackTableLayout,
    album_track_number,
};

pub const ARTIST_BLUR_THUMBNAIL_PX: u32 = 96;
pub const ARTIST_HERO_THUMBNAIL_PX: u32 = 1200;
/// 艺人 Hero 封面默认偏上裁剪锚点（Apple Music 肖像构图约 0.21，避免人像头部被切掉）。
const ARTIST_HERO_DEFAULT_FOCAL_Y: f32 = 0.21;
const ARTIST_HERO_PARALLAX_PX: i32 = 38;
const ARTIST_TOP_SONGS_PREVIEW: usize = 9;
const ARTIST_LATEST_COVER_PX: i32 = 156;
const ARTIST_HIGHLIGHTS_SIDE_BY_SIDE_PX: i32 = 940;
const ARTIST_TOP_SONGS_WIDE_PX: i32 = 820;
const ARTIST_TOP_SONGS_TWO_COLUMNS_MIN_PX: i32 = 280;
const ARTIST_HERO_MIN_HEIGHT: i32 = 240;
const ARTIST_HERO_MAX_HEIGHT: i32 = 702;
const ARTIST_HIGHLIGHTS_FOLD_RESERVE_PX: f64 = 262.0;
/// Navigation (docked or overlaid) and the library artist list use the same logical width.
const SIDEBAR_WIDTH_PX: i32 = 256;
/// A 220px pitch gives six regular or five artist covers at 1600px.
const COVER_CARD_PX: i32 = 192;
// Apple Music web uses different crops of the same 4:1 subscriptionHero artwork.
const CATEGORY_ARTWORK_ASPECT: f64 = 16.0 / 9.0;
const WIDE_ARTWORK_ASPECT: f64 = 68.0 / 39.0;
const WIDE_ARTWORK_HEIGHT: i32 = COVER_CARD_PX;
const WIDE_ARTWORK_WIDTH: i32 = (WIDE_ARTWORK_HEIGHT as f64 * WIDE_ARTWORK_ASPECT).round() as i32;
const COVER_MIN_SIDE: i32 = 100;
const COVER_CARD_SPACING: i32 = 16;
const COLLECTION_INITIAL_BATCH: usize = 36;
const COLLECTION_SCROLL_BATCH: usize = 36;
const TRACK_SCROLL_PREFETCH_PX: f64 = 640.0;

// The ascender and fallback font depend on the actual first line. A mixed-script
// probe over-trims Latin titles and misses accents extending above cap height.
fn collection_title_trim(label: &gtk::Label, width: i32) -> f32 {
    let layout = label.layout().copy();
    if width > 0 {
        layout.set_width(width.saturating_mul(gtk::pango::SCALE));
    }
    let (ink, logical) = layout.iter().line_extents();
    if ink.height() <= 0 {
        return 0.0;
    }
    // Trim only whole empty pixels. A fractional translation can rasterize
    // the first row of antialiased glyphs above the square cover.
    ((ink.y() - logical.y()).max(0) / gtk::pango::SCALE) as f32
}

mod optical_top_align_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct OpticalTopAlignLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for OpticalTopAlignLayout {
        const NAME: &'static str = "HesperOpticalTopAlignLayout";
        type Type = super::OpticalTopAlignLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for OpticalTopAlignLayout {}

    impl LayoutManagerImpl for OpticalTopAlignLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else {
                return (0, 0, -1, -1);
            };
            let (min, nat, _, _) = child.measure(orientation, for_size);
            if orientation == gtk::Orientation::Horizontal {
                return (min, nat, -1, -1);
            }
            let trim = child
                .downcast_ref::<gtk::Label>()
                .map_or(0, |label| collection_title_trim(label, for_size) as i32);
            ((min - trim).max(1), (nat - trim).max(1), -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else {
                return;
            };
            let (min_h, nat_h, _, _) = child.measure(gtk::Orientation::Vertical, width);
            let child_h = nat_h.max(min_h).max(1);
            let trim = child
                .downcast_ref::<gtk::Label>()
                .map_or(0.0, |label| collection_title_trim(label, width));
            if trim > 1e-3 {
                let transform =
                    gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(0.0, -trim));
                child.allocate(width, child_h, -1, Some(transform));
            } else {
                child.allocate(width, child_h, -1, None);
            }
        }
    }
}

glib::wrapper! {
    /// Aligns a display title label's visible Pango cap-height top edge flush with
    /// adjacent artwork so playlist and album detail headers share an identical top axis.
    pub struct OpticalTopAlignLayout(ObjectSubclass<optical_top_align_layout_imp::OpticalTopAlignLayout>)
        @extends gtk::LayoutManager;
}

impl OpticalTopAlignLayout {
    fn new() -> Self {
        glib::Object::new()
    }
}

/// Horizontal row layout for `[ellipsized_label, optional_more_label]` that caps
/// vertical natural height to minimum height so GTK4's `GtkLabel(wrap + lines: 2)`
/// never inflates the collection header with un-ellipsized paragraph height.
mod description_row_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct DescriptionRowLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for DescriptionRowLayout {
        const NAME: &'static str = "HesperDescriptionRowLayout";
        type Type = super::DescriptionRowLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for DescriptionRowLayout {}

    impl LayoutManagerImpl for DescriptionRowLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(label) = widget.first_child().filter(WidgetExt::should_layout) else {
                return (0, 0, -1, -1);
            };
            let more = label.next_sibling().filter(WidgetExt::should_layout);
            const GAP: i32 = 8;

            if orientation == gtk::Orientation::Horizontal {
                let (l_min, l_nat, _, _) = label.measure(gtk::Orientation::Horizontal, -1);
                if let Some(m) = more {
                    let (m_min, m_nat, _, _) = m.measure(gtk::Orientation::Horizontal, -1);
                    return (l_min + GAP + m_min, l_nat + GAP + m_nat, -1, -1);
                }
                return (l_min, l_nat, -1, -1);
            }

            let (more_w, more_h) = if let Some(ref m) = more {
                let (mw, mnw, _, _) = m.measure(gtk::Orientation::Horizontal, -1);
                let w = mnw.max(mw);
                let (mh, mnh, _, _) = m.measure(gtk::Orientation::Vertical, w);
                (w + GAP, mnh.max(mh))
            } else {
                (0, 0)
            };
            let label_for_w = if for_size > 0 {
                (for_size - more_w).max(1)
            } else {
                -1
            };
            let (l_min_h, _l_nat_h, _, _) = label.measure(gtk::Orientation::Vertical, label_for_w);
            let capped_h = l_min_h.max(more_h);
            (capped_h, capped_h, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            let Some(label) = widget.first_child().filter(WidgetExt::should_layout) else {
                return;
            };
            let more = label.next_sibling().filter(WidgetExt::should_layout);
            const GAP: i32 = 8;

            if let Some(m) = more {
                let (mw, mnw, _, _) = m.measure(gtk::Orientation::Horizontal, -1);
                let more_w = mnw.max(mw).min((width / 2).max(1));
                let (mh, mnh, _, _) = m.measure(gtk::Orientation::Vertical, more_w);
                let more_h = mnh.max(mh).min(height);
                let label_w = (width - more_w - GAP).max(1);
                label.allocate(label_w, height, -1, None);
                let transform = gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(
                    (label_w + GAP) as f32,
                    (height - more_h).max(0) as f32,
                ));
                m.allocate(more_w, more_h, -1, Some(transform));
            } else {
                label.allocate(width, height, -1, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct DescriptionRowLayout(ObjectSubclass<description_row_layout_imp::DescriptionRowLayout>)
        @extends gtk::LayoutManager;
}

impl DescriptionRowLayout {
    fn new() -> Self {
        glib::Object::new()
    }
}

mod symbolic_aspect_icon_imp {
    use std::cell::{Cell, RefCell};

    use gtk4 as gtk;
    use gtk4::glib;
    use gtk4::prelude::*;
    use gtk4::subclass::prelude::*;

    #[derive(Default)]
    pub struct SymbolicAspectIcon {
        pub icon_name: RefCell<String>,
        pub icon_width: Cell<i32>,
        pub icon_height: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SymbolicAspectIcon {
        const NAME: &'static str = "HesperSymbolicAspectIcon";
        type Type = super::SymbolicAspectIcon;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for SymbolicAspectIcon {}

    impl WidgetImpl for SymbolicAspectIcon {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let size = match orientation {
                gtk::Orientation::Horizontal => self.icon_width.get().max(1),
                gtk::Orientation::Vertical => self.icon_height.get().max(1),
                _ => self.icon_height.get().max(1),
            };
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let w = widget.width();
            let h = widget.height();
            if w <= 0 || h <= 0 {
                return;
            }
            let name = self.icon_name.borrow();
            if name.is_empty() {
                return;
            }
            let theme = gtk::IconTheme::for_display(&widget.display());
            let paintable = theme.lookup_icon(
                name.as_str(),
                &[],
                w.max(h),
                widget.scale_factor().max(1),
                gtk::TextDirection::None,
                gtk::IconLookupFlags::FORCE_SYMBOLIC,
            );
            let fg = widget.color();
            paintable.snapshot_symbolic(snapshot, f64::from(w), f64::from(h), &[fg]);
        }
    }
}

glib::wrapper! {
    /// Renders a symbolic SVG icon at its true non-square aspect ratio using `currentColor`.
    pub struct SymbolicAspectIcon(ObjectSubclass<symbolic_aspect_icon_imp::SymbolicAspectIcon>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl SymbolicAspectIcon {
    pub fn new(icon_name: &str, width: i32, height: i32) -> Self {
        let obj: Self = glib::Object::new();
        *obj.imp().icon_name.borrow_mut() = icon_name.to_owned();
        obj.imp().icon_width.set(width.max(1));
        obj.imp().icon_height.set(height.max(1));
        obj.set_valign(gtk::Align::Center);
        obj.set_halign(gtk::Align::Center);
        obj
    }

    pub fn icon_name(&self) -> String {
        self.imp().icon_name.borrow().clone()
    }
}

struct CollectionPendingRows {
    collection_id: String,
    album_number_width: Option<i32>,
    tracks: Vec<TrackListItem>,
    base_index: usize,
    next_index: usize,
}

fn switch_stack_page(stack: &gtk::Stack, name: &str, crossfade_ms: u32) {
    if stack.visible_child_name().as_deref() == Some(name) {
        return;
    }
    let can_animate = crossfade_ms > 0
        && stack.is_mapped()
        && stack
            .visible_child()
            .is_some_and(|c| c.is_mapped() && c.width() > 0 && c.height() > 0)
        && stack.child_by_name(name).is_some();
    if can_animate {
        stack.set_transition_duration(crossfade_ms);
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    } else {
        stack.set_transition_type(gtk::StackTransitionType::None);
    }
    stack.set_visible_child_name(name);
}

fn artist_hero_target_height(viewport_height: f64) -> i32 {
    if !viewport_height.is_finite() || viewport_height <= 0.0 {
        return 402;
    }
    (viewport_height - ARTIST_HIGHLIGHTS_FOLD_RESERVE_PX)
        .round()
        .clamp(
            f64::from(ARTIST_HERO_MIN_HEIGHT),
            f64::from(ARTIST_HERO_MAX_HEIGHT),
        ) as i32
}

/// 侧边栏主导航与内容区页面路由标识（对齐 Apple Music Web 官方三大分组，纯音频跳过音乐视频）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarPage {
    Search,
    Home,
    New,
    Radio,
    LibraryRecentlyAdded,
    LibraryArtists,
    LibraryAlbums,
    LibrarySongs,
    LibraryMadeForYou,
    PlaylistsAll,
    PlaylistsFavorites,
    UserPlaylist(String),
    Artist,
    ArtistTopSongs,
    Collection,
    BrowseDrilldown,
    Settings,
}

impl SidebarPage {
    /// 持久化键（排除临时歌单/艺人/合集/发现下钻详情页与全屏歌词页）。
    pub fn persist_key(&self) -> Option<&'static str> {
        match self {
            Self::Search => Some("search"),
            Self::Home => Some("home"),
            Self::New => Some("new"),
            Self::Radio => Some("radio"),
            Self::LibraryRecentlyAdded => Some("library_recently_added"),
            Self::LibraryArtists => Some("library_artists"),
            Self::LibraryAlbums => Some("library_albums"),
            Self::LibrarySongs => Some("library_songs"),
            Self::LibraryMadeForYou => Some("library_made_for_you"),
            Self::PlaylistsAll => Some("playlists_all"),
            Self::PlaylistsFavorites => Some("playlists_favorites"),
            Self::Settings
            | Self::UserPlaylist(_)
            | Self::Artist
            | Self::ArtistTopSongs
            | Self::Collection
            | Self::BrowseDrilldown => None,
        }
    }

    /// 归一化单键启动页（历史 `"library"` 无损映射到 `LibrarySongs`，未知值回退 `New`）。
    pub fn from_persist_key(raw: &str) -> Self {
        match am_core::normalize_persisted_page_key(raw) {
            Some("search") => Self::Search,
            Some("home") => Self::Home,
            Some("new") => Self::New,
            Some("radio") => Self::Radio,
            Some("library_recently_added") => Self::LibraryRecentlyAdded,
            Some("library_artists") => Self::LibraryArtists,
            Some("library_albums") => Self::LibraryAlbums,
            Some("library_songs") => Self::LibrarySongs,
            Some("library_made_for_you") => Self::LibraryMadeForYou,
            Some("playlists_all") => Self::PlaylistsAll,
            Some("playlists_favorites") => Self::PlaylistsFavorites,
            Some("settings") => Self::Settings,
            _ => Self::New,
        }
    }

    /// 双态默认启动页解析：若记录为设置页则跳转 `Home`；有合法保存键则恢复，否则已登录默认 `Home`、未登录默认 `New`。
    pub fn for_startup(last_page: Option<&str>, signed_in: bool) -> Self {
        if let Some(raw) = last_page {
            if am_core::normalize_persisted_page_key(raw) == Some("settings") {
                return Self::Home;
            }
            if let Some(norm) = am_core::normalize_last_page_key(raw) {
                return Self::from_persist_key(norm);
            }
        }
        if signed_in { Self::Home } else { Self::New }
    }

    /// 返回该页面关联的资料库子视图；非资料库网格/列表页返回 `None`。
    pub fn library_tab(&self) -> Option<LibraryTab> {
        match self {
            Self::LibraryRecentlyAdded => Some(LibraryTab::RecentlyAdded),
            Self::LibraryArtists => Some(LibraryTab::Artists),
            Self::LibraryAlbums => Some(LibraryTab::Albums),
            Self::LibrarySongs => Some(LibraryTab::Songs),
            Self::LibraryMadeForYou => Some(LibraryTab::MadeForYou),
            Self::PlaylistsAll => Some(LibraryTab::Playlists),
            _ => None,
        }
    }
}

/// 个人资料库及歌单总览分栏页签（与官方侧边栏顺序对齐，零音乐视频入口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibraryTab {
    RecentlyAdded,
    Artists,
    Albums,
    #[default]
    Songs,
    MadeForYou,
    Playlists,
}

impl LibraryTab {
    pub const ALL: [Self; 6] = [
        Self::RecentlyAdded,
        Self::Artists,
        Self::Albums,
        Self::Songs,
        Self::MadeForYou,
        Self::Playlists,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::RecentlyAdded => 0,
            Self::Artists => 1,
            Self::Albums => 2,
            Self::Songs => 3,
            Self::MadeForYou => 4,
            Self::Playlists => 5,
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::RecentlyAdded => "Recently Added",
            Self::Artists => "Artists",
            Self::Albums => "Albums",
            Self::Songs => "Songs",
            Self::MadeForYou => "Made For You",
            Self::Playlists => "All Playlists",
        }
    }

    pub const fn count_unit(self) -> am_core::CountUnit {
        match self {
            Self::RecentlyAdded => am_core::CountUnit::Items,
            Self::Artists => am_core::CountUnit::Artists,
            Self::Albums => am_core::CountUnit::Albums,
            Self::Songs => am_core::CountUnit::Songs,
            Self::MadeForYou => am_core::CountUnit::Mixes,
            Self::Playlists => am_core::CountUnit::Playlists,
        }
    }

    pub const fn sidebar_page(self) -> SidebarPage {
        match self {
            Self::RecentlyAdded => SidebarPage::LibraryRecentlyAdded,
            Self::Artists => SidebarPage::LibraryArtists,
            Self::Albums => SidebarPage::LibraryAlbums,
            Self::Songs => SidebarPage::LibrarySongs,
            Self::MadeForYou => SidebarPage::LibraryMadeForYou,
            Self::Playlists => SidebarPage::PlaylistsAll,
        }
    }
}

/// 侧边栏「播放列表」区动态用户歌单条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarPlaylistItem {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub is_favorite_songs: bool,
    pub can_edit: Option<bool>,
    pub can_delete: Option<bool>,
    pub catalog_id: Option<String>,
}

/// 个人资料库页面视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryViewModel {
    pub tab: LibraryTab,
    pub signed_in: bool,
    pub items: Vec<SearchResultItem>,
    pub total: Option<u64>,
    pub has_more: bool,
    pub page_failed: bool,
    pub status_message: String,
}

/// 艺人详情页视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtistDetailViewModel {
    pub id: String,
    pub catalog_id: Option<String>,
    pub name: String,
    pub genre: String,
    pub artwork_url: Option<String>,
    pub artwork_focal_y_permille: Option<u16>,
    pub biography: Option<String>,
    pub latest_release: Option<ArtistLatestReleaseViewModel>,
    pub library_albums: Vec<SearchResultItem>,
    pub top_songs: Vec<TrackListItem>,
    pub catalog_albums: Vec<SearchResultItem>,
    pub singles: Vec<SearchResultItem>,
    pub appears_on: Vec<SearchResultItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistLatestReleaseViewModel {
    pub album: SearchResultItem,
    pub release_date: Option<String>,
    pub track_count: Option<u32>,
    pub in_library: bool,
    pub is_explicit: bool,
}

/// 搜索结果条目类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    pub track_row: Option<LibraryTrackRowMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryTrackRowMetadata {
    pub album: String,
    pub row_metadata: TrackRowMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackRowMetadata {
    pub artists: Vec<ArtistLink>,
    pub album_id: Option<String>,
    pub library_id: Option<String>,
    pub explicit: bool,
    pub release_year: Option<String>,
    pub track_number: Option<u32>,
    pub audio_traits: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistLink {
    pub id: String,
    pub name: Option<String>,
    pub is_library: bool,
}

impl ArtistLink {
    fn open(&self, title: &str) -> UiAction {
        let item = SearchResultItem {
            id: self.id.clone(),
            kind: SearchResultKind::Artist,
            title: self.label(title).to_owned(),
            subtitle: String::new(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        };
        if self.is_library {
            UiAction::OpenLibraryItem(item)
        } else {
            UiAction::OpenSearchResult(item)
        }
    }
    fn label<'a>(&'a self, fallback: &'a str) -> &'a str {
        self.name.as_deref().unwrap_or(fallback)
    }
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
    pub row_metadata: TrackRowMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AlbumDetailViewModel {
    pub artists: Vec<ArtistLink>,
    pub complete_album_id: Option<String>,
    pub genre: Option<String>,
    pub year: Option<String>,
    pub artwork_color: Option<String>,
    pub in_library: bool,
    pub release_date: Option<String>,
    pub track_count: Option<u32>,
    pub copyright: Option<String>,
    pub audio_traits: Vec<String>,
}

/// 专辑/歌单详情视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionViewModel {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub description: Option<String>,
    pub can_edit: Option<bool>,
    pub can_delete: Option<bool>,
    pub catalog_id: Option<String>,
    pub is_favorite_songs: bool,
    pub artwork_url: Option<String>,
    pub album: Option<AlbumDetailViewModel>,
    pub tracks: Vec<TrackListItem>,
}

/// 发现页卡片资源类型（对齐 Apple Music 纯音频目录与点播电台）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryCardKind {
    Song,
    Album,
    Playlist,
    Artist,
    Station,
}

/// 发现页货架（Home / New / Radio / Drilldown）卡片视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryCardItem {
    pub id: String,
    pub kind: DiscoveryCardKind,
    pub title: String,
    pub subtitle: String,
    pub artwork_url: Option<String>,
    pub is_library: bool,
    pub has_portrait_artwork: bool,
    pub has_wide_artwork: bool,
}

/// 发现页横向滚动货架视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryShelfViewModel {
    pub id: String,
    pub title: String,
    pub is_hero: bool,
    pub is_wide_hero: bool,
    pub items: Vec<DiscoveryCardItem>,
}

/// Search 分类卡片下钻路由目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseCategoryTargetUi {
    Curator(String),
    Grouping(String),
    Charts { genre_id: Option<String> },
}

/// Search 空态「类别浏览」卡片视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseCategoryViewModel {
    pub id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub bg_color: Option<String>,
    pub target: BrowseCategoryTargetUi,
}

/// New 页面流派过滤胶囊视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenreChipViewModel {
    pub id: String,
    pub name: String,
}

/// 主页（Home）视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HomePageViewModel {
    pub signed_in: bool,
    pub shelves: Vec<DiscoveryShelfViewModel>,
    pub status_message: String,
}

/// 新发现（New）视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewPageViewModel {
    pub selected_genre_id: Option<String>,
    pub genres: Vec<GenreChipViewModel>,
    pub shelves: Vec<DiscoveryShelfViewModel>,
    pub top_songs: Vec<TrackListItem>,
    pub top_albums: Vec<DiscoveryCardItem>,
    pub top_playlists: Vec<DiscoveryCardItem>,
    pub status_message: String,
}

/// 广播（Radio — 仅点播）视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RadioPageViewModel {
    pub signed_in: bool,
    pub shelves: Vec<DiscoveryShelfViewModel>,
    pub status_message: String,
}

/// 搜索空态（Search Landing）视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchLandingViewModel {
    pub categories: Vec<BrowseCategoryViewModel>,
    pub status_message: String,
}

/// Search 分类下钻（Curator / Grouping / Charts）详情页视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrowseDrilldownViewModel {
    pub title: String,
    pub subtitle: String,
    pub shelves: Vec<DiscoveryShelfViewModel>,
    pub songs: Vec<TrackListItem>,
}

/// 全实体 AMP 个人评分目标类型（用于喜爱 / 减少推荐菜单与后端路由）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityRatingKind {
    Album,
    Playlist,
    Artist,
    Station,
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
    /// Clicking a timed line also resumes a paused track. Slider seeks preserve pause.
    SeekLyric(u64),
    SetVolume(f32),
    SetStrictBitPerfect(bool),
    PlayTrack {
        track_id: String,
    },
    EnqueueTrack {
        track_id: String,
    },
    EnqueueTrackNext {
        track_id: String,
    },
    PlayCollection {
        collection_id: String,
    },
    ShuffleCollection {
        collection_id: String,
    },
    PlayCollectionTrack {
        collection_id: String,
        track_index: usize,
    },
    EnqueueCollection {
        collection_id: String,
    },
    EnqueueCollectionNext {
        collection_id: String,
        is_playlist: bool,
    },
    AddCollectionToPlaylist {
        collection_id: String,
        is_playlist: bool,
        playlist_id: String,
        playlist_name: String,
    },
    CreatePlaylistAndAdd {
        name: String,
        description: String,
        source_collection_id: String,
        is_playlist: bool,
    },
    CreatePlaylistWithTracks {
        name: String,
        description: String,
        track_ids: Vec<String>,
    },
    RemoveTrackFromPlaylist {
        playlist_id: String,
        track_id: String,
        position: usize,
    },
    AddPlaylistToLibrary {
        playlist_id: String,
    },
    SavePlaylistEdits {
        playlist_id: String,
        name: String,
        description: String,
    },
    DeletePlaylist {
        playlist_id: String,
    },
    RemovePlaylistFromLibrary {
        playlist_id: String,
    },
    TogglePinPlaylist {
        playlist_id: String,
        pinned: bool,
    },
    CopyCollectionLink {
        collection_id: String,
        is_playlist: bool,
    },
    CopyCollectionEmbedCode {
        collection_id: String,
        is_playlist: bool,
    },
    CopyTrackEmbedCode {
        track_id: String,
    },
    ViewTrackCredits {
        track_id: String,
    },
    PlayArtistContext {
        artist_id: String,
        name: String,
        shuffle: bool,
    },
    ToggleArtistFavoriteContext {
        artist_id: String,
        favorite: bool,
    },
    LoadArtistFavorite {
        artist_id: String,
        catalog_id: Option<String>,
    },
    CopyArtistLink {
        artist_id: String,
    },
    CopyStationLink {
        station_id: String,
    },
    CreateArtistStation {
        artist_id: String,
    },
    TogglePinArtist {
        artist_id: String,
        pinned: bool,
    },
    TogglePinAlbum {
        album_id: String,
        pinned: bool,
    },
    TogglePinSong {
        song_id: String,
        pinned: bool,
    },
    SetEntityFavorite {
        kind: EntityRatingKind,
        id: String,
        favorite: bool,
    },
    SuggestLessEntity {
        kind: EntityRatingKind,
        id: String,
    },
    ClearQueue,
    SearchSubmitted(SearchRequest),
    OpenAppleMusic(String),
    OpenSearchResult(SearchResultItem),
    RestoreDetail {
        history_id: u64,
        request: u64,
    },
    OpenTrackRelated {
        track_id: String,
        kind: SearchResultKind,
        title: String,
        artist: String,
    },
    LoadLibrary {
        tab: LibraryTab,
        reset: bool,
    },
    LoadHome {
        force: bool,
    },
    LoadNew {
        force: bool,
        genre_id: Option<String>,
    },
    LoadRadio {
        force: bool,
    },
    LoadSearchLanding {
        force: bool,
    },
    OpenDiscoveryItem(DiscoveryCardItem),
    OpenBrowseCategory {
        title: String,
        target: BrowseCategoryTargetUi,
    },
    PlayNewChartSongs {
        start_index: usize,
    },
    PlayDrilldownSongs {
        start_index: usize,
    },
    OpenLibraryItem(SearchResultItem),
    LoadLibraryArtist {
        id: String,
        request: u64,
    },
    PlayLibraryArtist {
        name: String,
        albums: Vec<String>,
        shuffle: bool,
    },
    PrefetchDetail {
        item: SearchResultItem,
        library: bool,
    },
    OpenCollection {
        collection_id: String,
    },
    AddAlbumToLibrary {
        album_id: String,
    },
    RemoveAlbumFromLibrary {
        album_id: String,
    },
    OpenFavoriteSongs,
    OpenLibraryPlaylist {
        playlist_id: String,
        title: String,
    },
    RefreshSidebarPlaylists,
    LoadArtistTopSongs {
        artist_id: String,
        artist_name: String,
        catalog_id: String,
        request: u64,
    },
    PlayArtistTopSongs {
        artist_id: String,
        shuffle: bool,
    },
    PlayArtistTopSongsPage {
        artist_id: String,
        request: u64,
        shuffle: bool,
        track_index: Option<usize>,
    },
    PlayArtistTrack {
        artist_id: String,
        track_index: usize,
    },
    ToggleArtistFavorite {
        artist_id: String,
        favorite: bool,
    },
    ImportCookieFile(PathBuf),
    ImportCookieText(String),
    ImportManualToken(String),
    SaveWrapperUrl(String),
    CheckWrapperHealth(String),
    RestoreWrapperSession(String),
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
    SetIdleInhibitEnabled(bool),
    SetAudioQualityPriority(am_core::AudioQualityPriority),
    SwitchCurrentTrackQuality(am_core::AudioQualityPriority),
    SetAtmosOutputMode(am_core::AtmosOutputMode),
    ImportCustomHrtf(std::path::PathBuf),
    ResetCustomHrtf,
    ImportCustomSpeakerLayout(std::path::PathBuf),
    ResetCustomSpeakerLayout,
    SetHdmiPassthroughEnabled(bool),
    SetLanguage(am_core::AppLanguage),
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
    MoveQueueIndex {
        from: usize,
        to: usize,
        promote_to_manual: bool,
        expected: Vec<(usize, String)>,
    },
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
    SetFluidSettings(am_core::FluidSettings),
    SetLongTitleScroll(bool),
    SetLyricsShowTranslations(bool),
    RequestArtworkThumbnail {
        url: String,
        target_px: u32,
    },
    SetTrackFavorite {
        track_id: String,
        favorite: bool,
    },
    SetTrackFavoriteFromList {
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
    RemoveTrackFromLibrary {
        track_id: String,
        library_id: String,
    },
    AddTrackToPlaylist {
        track_id: String,
    },
    AddTrackToPlaylistTarget {
        track_id: String,
        playlist_id: String,
        playlist_name: String,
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
            Self::SeekLyric(ms) => f.debug_tuple("SeekLyric").field(ms).finish(),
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
            Self::EnqueueTrackNext { track_id } => f
                .debug_struct("EnqueueTrackNext")
                .field("track_id", track_id)
                .finish(),
            Self::PlayCollection { collection_id } => f
                .debug_struct("PlayCollection")
                .field("collection_id", collection_id)
                .finish(),
            Self::ShuffleCollection { collection_id } => f
                .debug_struct("ShuffleCollection")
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
            Self::EnqueueCollectionNext {
                collection_id,
                is_playlist,
            } => f
                .debug_struct("EnqueueCollectionNext")
                .field("collection_id", collection_id)
                .field("is_playlist", is_playlist)
                .finish(),
            Self::AddCollectionToPlaylist {
                collection_id,
                is_playlist,
                playlist_id,
                ..
            } => f
                .debug_struct("AddCollectionToPlaylist")
                .field("collection_id", collection_id)
                .field("is_playlist", is_playlist)
                .field("playlist_id", playlist_id)
                .finish(),
            Self::CreatePlaylistAndAdd {
                name,
                description,
                source_collection_id,
                is_playlist,
            } => f
                .debug_struct("CreatePlaylistAndAdd")
                .field("name", name)
                .field("description_len", &description.len())
                .field("source_collection_id", source_collection_id)
                .field("is_playlist", is_playlist)
                .finish(),
            Self::CreatePlaylistWithTracks {
                name,
                description,
                track_ids,
            } => f
                .debug_struct("CreatePlaylistWithTracks")
                .field("name", name)
                .field("description_len", &description.len())
                .field("track_count", &track_ids.len())
                .finish(),
            Self::RemoveTrackFromPlaylist {
                playlist_id,
                track_id,
                position,
            } => f
                .debug_struct("RemoveTrackFromPlaylist")
                .field("playlist_id", playlist_id)
                .field("track_id", track_id)
                .field("position", position)
                .finish(),
            Self::AddPlaylistToLibrary { playlist_id } => f
                .debug_struct("AddPlaylistToLibrary")
                .field("playlist_id", playlist_id)
                .finish(),
            Self::RemovePlaylistFromLibrary { playlist_id } => f
                .debug_struct("RemovePlaylistFromLibrary")
                .field("playlist_id", playlist_id)
                .finish(),
            Self::SavePlaylistEdits {
                playlist_id,
                name,
                description,
            } => f
                .debug_struct("SavePlaylistEdits")
                .field("playlist_id", playlist_id)
                .field("name", name)
                .field("description_len", &description.len())
                .finish(),
            Self::DeletePlaylist { playlist_id } => f
                .debug_struct("DeletePlaylist")
                .field("playlist_id", playlist_id)
                .finish(),
            Self::TogglePinPlaylist {
                playlist_id,
                pinned,
            } => f
                .debug_struct("TogglePinPlaylist")
                .field("playlist_id", playlist_id)
                .field("pinned", pinned)
                .finish(),
            Self::CopyCollectionLink {
                collection_id,
                is_playlist,
            } => f
                .debug_struct("CopyCollectionLink")
                .field("collection_id", collection_id)
                .field("is_playlist", is_playlist)
                .finish(),
            Self::CopyCollectionEmbedCode {
                collection_id,
                is_playlist,
            } => f
                .debug_struct("CopyCollectionEmbedCode")
                .field("collection_id", collection_id)
                .field("is_playlist", is_playlist)
                .finish(),
            Self::CopyTrackEmbedCode { track_id } => f
                .debug_struct("CopyTrackEmbedCode")
                .field("track_id", track_id)
                .finish(),
            Self::ViewTrackCredits { track_id } => f
                .debug_struct("ViewTrackCredits")
                .field("track_id", track_id)
                .finish(),
            Self::PlayArtistContext {
                artist_id,
                name,
                shuffle,
            } => f
                .debug_struct("PlayArtistContext")
                .field("artist_id", artist_id)
                .field("name", name)
                .field("shuffle", shuffle)
                .finish(),
            Self::ToggleArtistFavoriteContext {
                artist_id,
                favorite,
            } => f
                .debug_struct("ToggleArtistFavoriteContext")
                .field("artist_id", artist_id)
                .field("favorite", favorite)
                .finish(),
            Self::LoadArtistFavorite {
                artist_id,
                catalog_id,
            } => f
                .debug_struct("LoadArtistFavorite")
                .field("artist_id", artist_id)
                .field("catalog_id", catalog_id)
                .finish(),
            Self::CopyArtistLink { artist_id } => f
                .debug_struct("CopyArtistLink")
                .field("artist_id", artist_id)
                .finish(),
            Self::CopyStationLink { station_id } => f
                .debug_struct("CopyStationLink")
                .field("station_id", station_id)
                .finish(),
            Self::CreateArtistStation { artist_id } => f
                .debug_struct("CreateArtistStation")
                .field("artist_id", artist_id)
                .finish(),
            Self::TogglePinArtist { artist_id, pinned } => f
                .debug_struct("TogglePinArtist")
                .field("artist_id", artist_id)
                .field("pinned", pinned)
                .finish(),
            Self::TogglePinAlbum { album_id, pinned } => f
                .debug_struct("TogglePinAlbum")
                .field("album_id", album_id)
                .field("pinned", pinned)
                .finish(),
            Self::TogglePinSong { song_id, pinned } => f
                .debug_struct("TogglePinSong")
                .field("song_id", song_id)
                .field("pinned", pinned)
                .finish(),
            Self::SetEntityFavorite { kind, id, favorite } => f
                .debug_struct("SetEntityFavorite")
                .field("kind", kind)
                .field("id", id)
                .field("favorite", favorite)
                .finish(),
            Self::SuggestLessEntity { kind, id } => f
                .debug_struct("SuggestLessEntity")
                .field("kind", kind)
                .field("id", id)
                .finish(),
            Self::ClearQueue => f.write_str("ClearQueue"),
            Self::RestoreDetail {
                history_id,
                request,
            } => f
                .debug_struct("RestoreDetail")
                .field("history_id", history_id)
                .field("request", request)
                .finish(),
            Self::SearchSubmitted(request) => {
                f.debug_tuple("SearchSubmitted").field(request).finish()
            }
            Self::OpenAppleMusic(_) => f.write_str("OpenAppleMusic"),
            Self::LoadHome { force } => f.debug_struct("LoadHome").field("force", force).finish(),
            Self::LoadNew { force, genre_id } => f
                .debug_struct("LoadNew")
                .field("force", force)
                .field("genre_id", genre_id)
                .finish(),
            Self::LoadRadio { force } => f.debug_struct("LoadRadio").field("force", force).finish(),
            Self::LoadSearchLanding { force } => f
                .debug_struct("LoadSearchLanding")
                .field("force", force)
                .finish(),
            Self::OpenDiscoveryItem(item) => f
                .debug_struct("OpenDiscoveryItem")
                .field("id", &item.id)
                .finish(),
            Self::OpenBrowseCategory { title, target } => f
                .debug_struct("OpenBrowseCategory")
                .field("title", title)
                .field("target", target)
                .finish(),
            Self::PlayNewChartSongs { start_index } => f
                .debug_struct("PlayNewChartSongs")
                .field("start_index", start_index)
                .finish(),
            Self::PlayDrilldownSongs { start_index } => f
                .debug_struct("PlayDrilldownSongs")
                .field("start_index", start_index)
                .finish(),
            Self::OpenSearchResult(item) => {
                f.debug_tuple("OpenSearchResult").field(&item.id).finish()
            }
            Self::OpenTrackRelated { track_id, kind, .. } => f
                .debug_struct("OpenTrackRelated")
                .field("track_id", track_id)
                .field("kind", kind)
                .finish(),
            Self::LoadLibrary { tab, reset } => f
                .debug_struct("LoadLibrary")
                .field("tab", tab)
                .field("reset", reset)
                .finish(),
            Self::OpenLibraryItem(item) => {
                f.debug_tuple("OpenLibraryItem").field(&item.id).finish()
            }
            Self::PrefetchDetail { item, library } => f
                .debug_struct("PrefetchDetail")
                .field("id", &item.id)
                .field("library", library)
                .finish(),
            Self::OpenCollection { collection_id } => f
                .debug_struct("OpenCollection")
                .field("collection_id", collection_id)
                .finish(),
            Self::AddAlbumToLibrary { album_id } => {
                f.debug_tuple("AddAlbumToLibrary").field(album_id).finish()
            }
            Self::RemoveAlbumFromLibrary { album_id } => f
                .debug_tuple("RemoveAlbumFromLibrary")
                .field(album_id)
                .finish(),
            Self::OpenFavoriteSongs => f.write_str("OpenFavoriteSongs"),
            Self::OpenLibraryPlaylist { playlist_id, title } => f
                .debug_struct("OpenLibraryPlaylist")
                .field("playlist_id", playlist_id)
                .field("title", title)
                .finish(),
            Self::RefreshSidebarPlaylists => f.write_str("RefreshSidebarPlaylists"),
            Self::LoadLibraryArtist { .. } => f.write_str("LoadLibraryArtist"),
            Self::PlayLibraryArtist { .. } => f.write_str("PlayLibraryArtist"),
            Self::LoadArtistTopSongs { .. } => f.write_str("LoadArtistTopSongs"),
            Self::PlayArtistTopSongsPage { .. } => f.write_str("PlayArtistTopSongsPage"),
            Self::PlayArtistTopSongs { artist_id, shuffle } => f
                .debug_struct("PlayArtistTopSongs")
                .field("artist_id", artist_id)
                .field("shuffle", shuffle)
                .finish(),
            Self::PlayArtistTrack {
                artist_id,
                track_index,
            } => f
                .debug_struct("PlayArtistTrack")
                .field("artist_id", artist_id)
                .field("track_index", track_index)
                .finish(),
            Self::ToggleArtistFavorite {
                artist_id,
                favorite,
            } => f
                .debug_struct("ToggleArtistFavorite")
                .field("artist_id", artist_id)
                .field("favorite", favorite)
                .finish(),
            Self::ImportCookieFile(path) => f.debug_tuple("ImportCookieFile").field(path).finish(),
            Self::ImportCookieText(_) => f.write_str("ImportCookieText(<redacted>)"),
            Self::ImportManualToken(_) => f.write_str("ImportManualToken(<redacted>)"),
            Self::SaveWrapperUrl(url) => f.debug_tuple("SaveWrapperUrl").field(url).finish(),
            Self::CheckWrapperHealth(url) => {
                f.debug_tuple("CheckWrapperHealth").field(url).finish()
            }
            Self::RestoreWrapperSession(url) => {
                f.debug_tuple("RestoreWrapperSession").field(url).finish()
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
            Self::SetIdleInhibitEnabled(v) => {
                f.debug_tuple("SetIdleInhibitEnabled").field(v).finish()
            }
            Self::SetAudioQualityPriority(v) => {
                f.debug_tuple("SetAudioQualityPriority").field(v).finish()
            }
            Self::SwitchCurrentTrackQuality(v) => {
                f.debug_tuple("SwitchCurrentTrackQuality").field(v).finish()
            }
            Self::SetAtmosOutputMode(v) => f.debug_tuple("SetAtmosOutputMode").field(v).finish(),
            Self::ImportCustomHrtf(p) => f.debug_tuple("ImportCustomHrtf").field(p).finish(),
            Self::ResetCustomHrtf => f.write_str("ResetCustomHrtf"),
            Self::ImportCustomSpeakerLayout(p) => {
                f.debug_tuple("ImportCustomSpeakerLayout").field(p).finish()
            }
            Self::ResetCustomSpeakerLayout => f.write_str("ResetCustomSpeakerLayout"),
            Self::SetHdmiPassthroughEnabled(v) => {
                f.debug_tuple("SetHdmiPassthroughEnabled").field(v).finish()
            }
            Self::SetLanguage(v) => f.debug_tuple("SetLanguage").field(v).finish(),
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
            Self::MoveQueueIndex {
                from,
                to,
                promote_to_manual,
                ..
            } => f
                .debug_struct("MoveQueueIndex")
                .field("from", from)
                .field("to", to)
                .field("promote_to_manual", promote_to_manual)
                .finish(),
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
            Self::SetFluidSettings(v) => f.debug_tuple("SetFluidSettings").field(v).finish(),
            Self::SetLongTitleScroll(v) => f.debug_tuple("SetLongTitleScroll").field(v).finish(),
            Self::SetLyricsBlendPlusLighter(v) => {
                f.debug_tuple("SetLyricsBlendPlusLighter").field(v).finish()
            }
            Self::SetLyricsShowTranslations(v) => {
                f.debug_tuple("SetLyricsShowTranslations").field(v).finish()
            }
            Self::RequestArtworkThumbnail { url, target_px } => f
                .debug_struct("RequestArtworkThumbnail")
                .field("url", url)
                .field("target_px", target_px)
                .finish(),
            Self::SetTrackFavorite { track_id, favorite } => f
                .debug_struct("SetTrackFavorite")
                .field("track_id", track_id)
                .field("favorite", favorite)
                .finish(),
            Self::SetTrackFavoriteFromList { track_id, favorite } => f
                .debug_struct("SetTrackFavoriteFromList")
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
            Self::RemoveTrackFromLibrary {
                track_id,
                library_id,
            } => f
                .debug_struct("RemoveTrackFromLibrary")
                .field("track_id", track_id)
                .field("library_id", library_id)
                .finish(),
            Self::AddTrackToPlaylist { track_id } => f
                .debug_struct("AddTrackToPlaylist")
                .field("track_id", track_id)
                .finish(),
            Self::AddTrackToPlaylistTarget {
                track_id,
                playlist_id,
                ..
            } => f
                .debug_struct("AddTrackToPlaylistTarget")
                .field("track_id", track_id)
                .field("playlist_id", playlist_id)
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
    #[template(resource = "/io/github/scsfu/Hesper/ui/window.ui")]
    pub struct HesperWindow {
        #[template_child]
        pub narrow_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub track_columns_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub player_bar_bin: TemplateChild<adw::BreakpointBin>,
        #[template_child]
        pub hide_time_player_bar_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub narrow_player_bar_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub compact_player_bar_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub track_menu_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub queue_drawer_split: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub root_view_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub split_view: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub sidebar_header: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub sidebar_brand_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub sidebar_brand_logo: TemplateChild<gtk::Image>,
        #[template_child]
        pub sidebar_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub sidebar_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub nav_discovery_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_search_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_home_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_new_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_radio_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_library_recently_added_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_artists_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_albums_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_songs_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_made_for_you_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_playlists_static_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_playlists_all_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_playlists_favorites_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_playlists_user_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_footer_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_settings_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub content_nav_page: TemplateChild<adw::NavigationPage>,
        #[template_child]
        pub content_toolbar_view: TemplateChild<adw::ToolbarView>,
        #[template_child]
        pub content_header_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub content_header_backdrop: TemplateChild<gtk::Box>,
        #[template_child]
        pub content_header: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub header_title: TemplateChild<adw::WindowTitle>,
        #[template_child]
        pub content_menu_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub content_back_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub content_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub content_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub search_submit_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub search_results_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub search_landing_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub search_results_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub search_landing_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub search_categories_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub search_categories_heading: TemplateChild<gtk::Label>,
        #[template_child]
        pub search_categories_grid: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub search_library: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub search_section_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub search_section_title: TemplateChild<gtk::Label>,
        #[template_child]
        pub search_section_body: TemplateChild<gtk::Box>,
        #[template_child]
        pub search_more: TemplateChild<gtk::Button>,
        #[template_child]
        pub search_results_cards_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub home_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub home_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub home_sign_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_jump_new_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_jump_search_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_open_recent_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_open_search_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub home_content_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_shelves_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub new_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub new_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub new_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub new_content_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub new_genres_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_genres_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub new_genres_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub new_genres_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_shelves_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_top_songs_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_top_songs_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub new_top_albums_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_top_albums_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub new_top_albums_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub new_top_albums_box: TemplateChild<CoverRail>,
        #[template_child]
        pub new_top_playlists_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_top_playlists_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub new_top_playlists_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub new_top_playlists_box: TemplateChild<CoverRail>,
        #[template_child]
        pub radio_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub radio_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub radio_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub radio_open_search_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub radio_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub radio_content_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub radio_guest_banner: TemplateChild<gtk::Box>,
        #[template_child]
        pub radio_sign_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub radio_shelves_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub library_heading_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_summary_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_sign_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_jump_new_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_jump_search_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_tabs_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_recently_added_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_recently_added_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_recently_added_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub library_artists_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_artists_panes_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub library_artists_panes: TemplateChild<gtk::Box>,
        #[template_child]
        pub library_artists_master_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_artists_divider: TemplateChild<gtk::Separator>,
        #[template_child]
        pub library_artists_master_scrollbar: TemplateChild<gtk::Scrollbar>,
        #[template_child]
        pub library_artists_detail_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_artists_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub library_artist_open: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_name: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_artist_chevron: TemplateChild<gtk::Image>,
        #[template_child]
        pub library_artist_plain_name: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_artist_play: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_shuffle: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_favorite: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_favorite_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub library_artist_more: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_loading: TemplateChild<gtk::Spinner>,
        #[template_child]
        pub library_artist_status: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_artist_albums: TemplateChild<CoverGrid>,
        pub library_artist_request: Cell<u64>,
        pub library_artist_selection: RefCell<Option<SearchResultItem>>,
        pub library_artist_catalog_id: RefCell<Option<String>>,
        pub library_artist_album_ids: RefCell<Vec<String>>,
        pub library_artist_is_favorite: Cell<Option<bool>>,
        #[template_child]
        pub library_albums_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_albums_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_albums_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub library_songs_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_songs_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_songs_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub library_made_for_you_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_made_for_you_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_made_for_you_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub library_playlists_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_playlists_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_playlists_grid: TemplateChild<CoverGrid>,
        pub(super) library_pagination: OnceCell<[library_pagination::LibraryPagination; 6]>,
        #[template_child]
        pub collection_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub collection_empty_status: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub collection_sign_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_jump_new_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_jump_search_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub collection_header: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub collection_header_content: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_tint: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub collection_info_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub collection_artist_links: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub collection_library_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_complete_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_footer: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_footer_meta: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_artwork: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub collection_artwork_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_meta_column: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_title_slot: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_metadata_flow: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub collection_description_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_description_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_description_more_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_actions_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_play_all_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_shuffle_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_queue_all_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_tracks_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub collection_loading_spinner: TemplateChild<adw::Spinner>,
        #[template_child]
        pub artist_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub artist_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub artist_hero: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub artist_scroll_shade: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_hero_controls: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_bio_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_artwork: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub artist_blurred_artwork: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub artist_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub artist_play_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_favorite_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_favorite_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub artist_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_library_albums_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_library_albums_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub artist_highlights: TemplateChild<gtk::Grid>,
        #[template_child]
        pub artist_latest_release_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_latest_card_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_latest_artwork: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub artist_latest_album_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_latest_meta_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_latest_title: TemplateChild<gtk::Label>,
        #[template_child]
        pub artist_latest_explicit: TemplateChild<gtk::Image>,
        #[template_child]
        pub artist_latest_date: TemplateChild<gtk::Label>,
        #[template_child]
        pub artist_latest_track_count: TemplateChild<gtk::Label>,
        #[template_child]
        pub artist_latest_library_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_top_songs_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_top_songs_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_top_songs_list: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub artist_catalog_albums_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_catalog_albums_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub artist_singles_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_singles_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub artist_appears_on_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_appears_on_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub artist_loading_spinner: TemplateChild<adw::Spinner>,
        #[template_child]
        pub artist_empty_content_status: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub browse_drilldown_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub browse_drilldown_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub browse_drilldown_empty_status: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub browse_drilldown_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub browse_drilldown_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub browse_drilldown_shelves_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub browse_drilldown_songs_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub browse_drilldown_songs_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub settings_page: TemplateChild<HesperSettingsPage>,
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
        pub drawer_meta_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub drawer_source_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub drawer_up_next_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub drawer_up_next_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub drawer_up_next_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub drawer_history_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub drawer_history_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub drawer_history_meta_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub drawer_history_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_history_list: TemplateChild<gtk::ListBox>,

        pub(super) queue_drag_scroller: OnceCell<Rc<QueueDragAutoScroller>>,
        pub(super) active_queue_drag_group: RefCell<Option<Rc<QueueDragGroup>>>,

        pub lyrics_view: OnceCell<LyricsView>,
        pub lyrics_requested_fullscreen: Cell<bool>,
        pub css_manager: OnceCell<DynamicCssManager>,
        pub action_tx: async_channel::Sender<UiAction>,
        pub action_rx: async_channel::Receiver<UiAction>,
        pub auth_status: RefCell<AuthStatus>,
        pub wrapper_health: RefCell<WrapperHealth>,
        pub current_collection_id: RefCell<Option<String>>,
        pub current_collection_is_playlist: Cell<bool>,
        pub current_collection_in_library: Cell<bool>,
        pub current_collection_can_edit: Cell<Option<bool>>,
        pub current_collection_can_delete: Cell<Option<bool>>,
        pub current_collection_catalog_id: RefCell<Option<String>>,
        pub current_collection_description: RefCell<Option<String>>,
        pub collection_description_expandable: Cell<bool>,
        pub current_collection_is_favorite_songs: Cell<bool>,
        pub pinned_playlist_ids: RefCell<HashSet<String>>,
        pub current_artist_id: RefCell<Option<String>>,
        pub current_artist_catalog_id: RefCell<Option<String>>,
        pub loaded_artist_history_id: Cell<Option<u64>>,
        pub artist_top_songs_restore_request: Cell<Option<u64>>,
        pub current_artist_favorite: Cell<Option<bool>>,
        pub artist_favorite_states: RefCell<HashMap<String, bool>>,
        pub artist_catalog_mappings: RefCell<HashMap<String, String>>,
        pub artist_favorite_pending: RefCell<HashSet<String>>,
        pub current_artist_top_songs: RefCell<Vec<TrackListItem>>,
        pub artist_top_songs_page: RefCell<Option<gtk::Box>>,
        pub artist_top_songs_scroll: RefCell<Option<gtk::ScrolledWindow>>,
        pub artist_top_songs_table: RefCell<Option<gtk::ListBox>>,
        pub artist_top_songs_artist_label: RefCell<Option<gtk::Label>>,
        pub artist_top_songs_actions: RefCell<Option<gtk::Box>>,
        pub artist_top_songs_status: RefCell<Option<gtk::Label>>,
        pub artist_top_songs_request: Cell<u64>,
        pub current_artist_bio: RefCell<Option<String>>,
        pub current_artist_latest_album: RefCell<Option<SearchResultItem>>,
        pub collection_complete_album: RefCell<Option<String>>,
        pub collection_artwork_color: Cell<Option<(f64, f64, f64)>>,
        pub current_collection_meta_items: RefCell<(Vec<String>, Vec<String>)>,
        pub(super) search: search::SearchState,
        pub active_library_tab: Cell<LibraryTab>,
        pub signed_in: Cell<bool>,
        pub home_loaded_once: Cell<bool>,
        pub selected_new_genre_id: RefCell<Option<String>>,
        pub user_has_navigated: Cell<bool>,
        pub library_tab_caches: RefCell<[LibraryTabCacheSlot; 6]>,
        pub sidebar_playlists: RefCell<Vec<SidebarPlaylistItem>>,
        pub favorite_playlist_id: RefCell<Option<String>>,
        pub current_page: RefCell<SidebarPage>,
        pub detail_request: Cell<u64>,
        pub detail_loading_pending: Cell<bool>,
        pub nav_history: RefCell<Vec<(SidebarPage, Option<u64>)>>,
        pub current_detail: Cell<Option<u64>>,
        pub last_browse_page: RefCell<SidebarPage>,
        pub playback_palette: RefCell<Option<PalettePair>>,
        pub playback_tint_active: Cell<bool>,
        pub artist_artwork_url: RefCell<Option<String>>,
        pub artist_artwork_keys: RefCell<Option<(String, String)>>,
        pub page_luminance: Cell<f32>,
        pub collection_artwork_url: RefCell<Option<String>>,
        pub detail_artwork_palettes: RefCell<VecDeque<(String, PalettePair)>>,
        pub global_palette: RefCell<Option<DynamicPalette>>,
        pub lyrics_palette: RefCell<Option<DynamicPalette>>,
        pub suppress_drawer_sync: Cell<bool>,
        pub suppress_mode_sync: Cell<bool>,
        pub suppress_page_persist: Cell<bool>,
        pub applying_language: Cell<bool>,
        pub long_title_scroll: Cell<bool>,
        pub playback_controls: Cell<PlaybackControlState>,
        pub queue_source_header: RefCell<Option<String>>,
        pub queue_has_manual: Cell<bool>,
        pub queue_has_autoplay: Cell<bool>,
        pub active_drawer_tab: Cell<DrawerTab>,
        pub queue_count: Cell<usize>,
        pub history_count: Cell<usize>,
        pub thumbnail_cache: RefCell<HashMap<String, gdk::Texture>>,
        pub artwork_luminance: RefCell<HashMap<String, ArtworkLuminance>>,
        pub thumbnail_order: RefCell<VecDeque<String>>,
        pub pending_thumbs: RefCell<HashSet<String>>,
        pub thumb_slots: RefCell<HashMap<String, Vec<glib::WeakRef<HesperArtworkFrame>>>>,
        pub collection_thumb_slots:
            RefCell<HashMap<String, Vec<glib::WeakRef<HesperArtworkFrame>>>>,
        pub pinned_artist_ids: RefCell<HashSet<String>>,
        pub pinned_album_ids: RefCell<HashSet<String>>,
        pub pinned_song_ids: RefCell<HashSet<String>>,
        pub favorited_collection_ids: RefCell<HashSet<String>>,
        pub track_row_indicators:
            RefCell<HashMap<String, Vec<glib::WeakRef<crate::HesperEqIndicator>>>>,
        pub track_row_widgets: RefCell<HashMap<String, Vec<glib::WeakRef<gtk::Widget>>>>,
        pub active_track_row: RefCell<Option<(String, &'static str, bool)>>,
        pub loading_track_row: RefCell<Option<String>>,
        pub collection_render_gen: Cell<u64>,
        pub collection_append_queued: Cell<bool>,
        pub(super) collection_pending_rows: RefCell<Option<super::CollectionPendingRows>>,
        pub(super) library_songs_pending_rows: RefCell<VecDeque<SearchResultItem>>,
        pub(super) track_table_state: super::track_table::TrackTableState,
        pub(super) entity_context_menu: EntityContextMenuState,
    }

    impl Default for HesperWindow {
        fn default() -> Self {
            let (action_tx, action_rx) = async_channel::unbounded();
            Self {
                narrow_breakpoint: Default::default(),
                track_columns_breakpoint: Default::default(),
                player_bar_bin: Default::default(),
                hide_time_player_bar_breakpoint: Default::default(),
                narrow_player_bar_breakpoint: Default::default(),
                compact_player_bar_breakpoint: Default::default(),
                toast_overlay: Default::default(),
                track_menu_overlay: Default::default(),
                queue_drawer_split: Default::default(),
                root_view_stack: Default::default(),
                split_view: Default::default(),
                sidebar_header: Default::default(),
                sidebar_brand_box: Default::default(),
                sidebar_brand_logo: Default::default(),
                sidebar_title_label: Default::default(),
                sidebar_scroll: Default::default(),
                nav_discovery_list: Default::default(),
                nav_search_row: Default::default(),
                nav_home_row: Default::default(),
                nav_new_row: Default::default(),
                nav_radio_row: Default::default(),
                nav_library_list: Default::default(),
                nav_library_recently_added_row: Default::default(),
                nav_library_artists_row: Default::default(),
                nav_library_albums_row: Default::default(),
                nav_library_songs_row: Default::default(),
                nav_library_made_for_you_row: Default::default(),
                nav_playlists_static_list: Default::default(),
                nav_playlists_all_row: Default::default(),
                nav_playlists_favorites_row: Default::default(),
                nav_playlists_user_list: Default::default(),
                nav_footer_list: Default::default(),
                nav_settings_row: Default::default(),
                content_nav_page: Default::default(),
                content_toolbar_view: Default::default(),
                content_header_overlay: Default::default(),
                content_header_backdrop: Default::default(),
                content_header: Default::default(),
                header_title: Default::default(),
                content_menu_button: Default::default(),
                content_back_button: Default::default(),
                content_refresh_btn: Default::default(),
                content_stack: Default::default(),
                search_entry: Default::default(),
                search_submit_button: Default::default(),
                search_results_stack: Default::default(),
                search_landing_scroll: Default::default(),
                search_results_scroll: Default::default(),
                search_landing_status_label: Default::default(),
                search_categories_section: Default::default(),
                search_categories_heading: Default::default(),
                search_categories_grid: Default::default(),
                search_library: Default::default(),
                search_section_scroll: Default::default(),
                search_section_title: Default::default(),
                search_section_body: Default::default(),
                search_more: Default::default(),
                search_results_cards_box: Default::default(),
                home_stack: Default::default(),
                home_scroll: Default::default(),
                home_sign_in_btn: Default::default(),
                home_jump_new_btn: Default::default(),
                home_jump_search_btn: Default::default(),
                home_refresh_btn: Default::default(),
                home_open_recent_btn: Default::default(),
                home_open_search_btn: Default::default(),
                home_status_label: Default::default(),
                home_content_refresh_btn: Default::default(),
                home_shelves_box: Default::default(),
                new_stack: Default::default(),
                new_scroll: Default::default(),
                new_refresh_btn: Default::default(),
                new_status_label: Default::default(),
                new_content_refresh_btn: Default::default(),
                new_genres_section: Default::default(),
                new_genres_overlay: Default::default(),
                new_genres_scroll: Default::default(),
                new_genres_box: Default::default(),
                new_shelves_box: Default::default(),
                new_top_songs_section: Default::default(),
                new_top_songs_list: Default::default(),
                new_top_albums_section: Default::default(),
                new_top_albums_overlay: Default::default(),
                new_top_albums_scroll: Default::default(),
                new_top_albums_box: Default::default(),
                new_top_playlists_section: Default::default(),
                new_top_playlists_overlay: Default::default(),
                new_top_playlists_scroll: Default::default(),
                new_top_playlists_box: Default::default(),
                radio_stack: Default::default(),
                radio_scroll: Default::default(),
                radio_refresh_btn: Default::default(),
                radio_open_search_btn: Default::default(),
                radio_status_label: Default::default(),
                radio_content_refresh_btn: Default::default(),
                radio_guest_banner: Default::default(),
                radio_sign_in_btn: Default::default(),
                radio_shelves_box: Default::default(),
                library_heading_label: Default::default(),
                library_summary_label: Default::default(),
                library_refresh_btn: Default::default(),
                library_stack: Default::default(),
                library_sign_in_btn: Default::default(),
                library_jump_new_btn: Default::default(),
                library_jump_search_btn: Default::default(),
                library_tabs_stack: Default::default(),
                library_recently_added_stack: Default::default(),
                library_recently_added_scroll: Default::default(),
                library_recently_added_grid: Default::default(),
                library_artists_stack: Default::default(),
                library_artists_panes_overlay: Default::default(),
                library_artists_panes: Default::default(),
                library_artists_master_scroll: Default::default(),
                library_artists_divider: Default::default(),
                library_artists_master_scrollbar: Default::default(),
                library_artists_detail_scroll: Default::default(),
                library_artists_list: Default::default(),
                library_artist_open: Default::default(),
                library_artist_name: Default::default(),
                library_artist_chevron: Default::default(),
                library_artist_plain_name: Default::default(),
                library_artist_play: Default::default(),
                library_artist_shuffle: Default::default(),
                library_artist_favorite: Default::default(),
                library_artist_favorite_icon: Default::default(),
                library_artist_more: Default::default(),
                library_artist_loading: Default::default(),
                library_artist_status: Default::default(),
                library_artist_albums: Default::default(),
                library_artist_request: Default::default(),
                library_artist_selection: Default::default(),
                library_artist_catalog_id: Default::default(),
                library_artist_album_ids: Default::default(),
                library_artist_is_favorite: Default::default(),
                library_albums_stack: Default::default(),
                library_albums_scroll: Default::default(),
                library_albums_grid: Default::default(),
                library_songs_stack: Default::default(),
                library_songs_scroll: Default::default(),
                library_songs_list: Default::default(),
                library_made_for_you_stack: Default::default(),
                library_made_for_you_scroll: Default::default(),
                library_made_for_you_grid: Default::default(),
                library_playlists_stack: Default::default(),
                library_playlists_scroll: Default::default(),
                library_playlists_grid: Default::default(),
                library_pagination: Default::default(),
                collection_stack: Default::default(),
                collection_empty_status: Default::default(),
                collection_sign_in_btn: Default::default(),
                collection_jump_new_btn: Default::default(),
                collection_jump_search_btn: Default::default(),
                collection_scroll: Default::default(),
                collection_header: Default::default(),
                collection_header_content: Default::default(),
                collection_tint: Default::default(),
                collection_info_scroll: Default::default(),
                collection_artist_links: Default::default(),
                collection_library_btn: Default::default(),
                collection_complete_btn: Default::default(),
                collection_footer: Default::default(),
                collection_footer_meta: Default::default(),
                collection_artwork: Default::default(),
                collection_artwork_row: Default::default(),
                collection_meta_column: Default::default(),
                collection_title_slot: Default::default(),
                collection_title_label: Default::default(),
                collection_subtitle_label: Default::default(),
                collection_metadata_flow: Default::default(),
                collection_description_row: Default::default(),
                collection_description_label: Default::default(),
                collection_description_more_label: Default::default(),
                collection_actions_box: Default::default(),
                collection_play_all_btn: Default::default(),
                collection_shuffle_btn: Default::default(),
                collection_queue_all_btn: Default::default(),
                collection_more_btn: Default::default(),
                collection_tracks_list: Default::default(),
                collection_loading_spinner: Default::default(),
                artist_stack: Default::default(),
                artist_scroll: Default::default(),
                artist_hero: Default::default(),
                artist_scroll_shade: Default::default(),
                artist_hero_controls: Default::default(),
                artist_bio_btn: Default::default(),
                artist_artwork: Default::default(),
                artist_blurred_artwork: Default::default(),
                artist_title_label: Default::default(),
                artist_play_btn: Default::default(),
                artist_favorite_btn: Default::default(),
                artist_favorite_icon: Default::default(),
                artist_more_btn: Default::default(),
                artist_library_albums_section: Default::default(),
                artist_library_albums_grid: Default::default(),
                artist_highlights: Default::default(),
                artist_latest_release_section: Default::default(),
                artist_latest_card_box: Default::default(),
                artist_latest_artwork: Default::default(),
                artist_latest_album_btn: Default::default(),
                artist_latest_meta_row: Default::default(),
                artist_latest_title: Default::default(),
                artist_latest_explicit: Default::default(),
                artist_latest_date: Default::default(),
                artist_latest_track_count: Default::default(),
                artist_latest_library_btn: Default::default(),
                artist_top_songs_section: Default::default(),
                artist_top_songs_more_btn: Default::default(),
                artist_top_songs_list: Default::default(),
                artist_catalog_albums_section: Default::default(),
                artist_catalog_albums_grid: Default::default(),
                artist_singles_section: Default::default(),
                artist_singles_grid: Default::default(),
                artist_appears_on_section: Default::default(),
                artist_appears_on_grid: Default::default(),
                artist_loading_spinner: Default::default(),
                artist_empty_content_status: Default::default(),
                browse_drilldown_stack: Default::default(),
                browse_drilldown_scroll: Default::default(),
                browse_drilldown_empty_status: Default::default(),
                browse_drilldown_title_label: Default::default(),
                browse_drilldown_subtitle_label: Default::default(),
                browse_drilldown_shelves_box: Default::default(),
                browse_drilldown_songs_section: Default::default(),
                browse_drilldown_songs_list: Default::default(),
                settings_page: Default::default(),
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
                drawer_meta_box: Default::default(),
                drawer_source_label: Default::default(),
                drawer_subtitle_label: Default::default(),
                drawer_stack: Default::default(),
                drawer_up_next_stack: Default::default(),
                drawer_up_next_scroll: Default::default(),
                drawer_up_next_list: Default::default(),
                drawer_history_stack: Default::default(),
                drawer_history_scroll: Default::default(),
                drawer_history_meta_box: Default::default(),
                drawer_history_subtitle_label: Default::default(),
                drawer_history_list: Default::default(),
                queue_drag_scroller: OnceCell::new(),
                active_queue_drag_group: RefCell::new(None),
                lyrics_view: OnceCell::new(),
                lyrics_requested_fullscreen: Cell::new(false),
                css_manager: OnceCell::new(),
                action_tx,
                action_rx,
                auth_status: RefCell::new(AuthStatus::default()),
                wrapper_health: RefCell::new(WrapperHealth::default()),
                current_collection_id: RefCell::new(None),
                current_collection_is_playlist: Cell::new(false),
                current_collection_in_library: Cell::new(false),
                current_collection_can_edit: Cell::new(None),
                current_collection_can_delete: Cell::new(None),
                current_collection_catalog_id: RefCell::new(None),
                current_collection_description: RefCell::new(None),
                collection_description_expandable: Cell::new(false),
                current_collection_is_favorite_songs: Cell::new(false),
                pinned_playlist_ids: RefCell::new(HashSet::new()),
                current_artist_id: RefCell::new(None),
                current_artist_catalog_id: RefCell::new(None),
                loaded_artist_history_id: Cell::new(None),
                artist_top_songs_restore_request: Cell::new(None),
                current_artist_favorite: Cell::new(None),
                artist_favorite_states: RefCell::default(),
                artist_catalog_mappings: RefCell::default(),
                artist_favorite_pending: RefCell::default(),
                current_artist_top_songs: RefCell::new(Vec::new()),
                artist_top_songs_page: RefCell::new(None),
                artist_top_songs_scroll: RefCell::new(None),
                artist_top_songs_table: RefCell::new(None),
                artist_top_songs_artist_label: RefCell::new(None),
                artist_top_songs_actions: RefCell::new(None),
                artist_top_songs_status: RefCell::new(None),
                artist_top_songs_request: Cell::new(0),
                current_artist_bio: RefCell::new(None),
                current_artist_latest_album: RefCell::new(None),
                collection_complete_album: RefCell::new(None),
                collection_artwork_color: Cell::new(None),
                current_collection_meta_items: RefCell::new((Vec::new(), Vec::new())),
                search: Default::default(),
                active_library_tab: Cell::new(LibraryTab::Songs),
                signed_in: Cell::new(false),
                home_loaded_once: Cell::new(false),
                selected_new_genre_id: RefCell::new(None),
                user_has_navigated: Cell::new(false),
                library_tab_caches: RefCell::new(Default::default()),
                sidebar_playlists: RefCell::new(Vec::new()),
                favorite_playlist_id: RefCell::new(None),
                current_page: RefCell::new(SidebarPage::New),
                detail_request: Cell::new(0),
                detail_loading_pending: Cell::new(false),
                nav_history: RefCell::new(Vec::new()),
                current_detail: Cell::new(None),
                last_browse_page: RefCell::new(SidebarPage::New),
                playback_palette: RefCell::default(),
                playback_tint_active: Cell::default(),
                artist_artwork_url: RefCell::default(),
                artist_artwork_keys: RefCell::default(),
                page_luminance: Cell::new(0.08),
                collection_artwork_url: RefCell::default(),
                detail_artwork_palettes: RefCell::default(),
                global_palette: RefCell::default(),
                lyrics_palette: RefCell::default(),
                suppress_drawer_sync: Cell::new(false),
                suppress_mode_sync: Cell::new(false),
                suppress_page_persist: Cell::new(false),
                applying_language: Cell::new(false),
                long_title_scroll: Cell::new(true),
                playback_controls: Cell::new(PlaybackControlState::default()),
                queue_source_header: RefCell::new(None),
                queue_has_manual: Cell::new(false),
                queue_has_autoplay: Cell::new(false),
                active_drawer_tab: Cell::new(DrawerTab::UpNext),
                queue_count: Cell::new(0),
                history_count: Cell::new(0),
                thumbnail_cache: RefCell::new(HashMap::new()),
                artwork_luminance: RefCell::default(),
                thumbnail_order: RefCell::new(VecDeque::new()),
                pending_thumbs: RefCell::new(HashSet::new()),
                thumb_slots: RefCell::new(HashMap::new()),
                collection_thumb_slots: RefCell::new(HashMap::new()),
                pinned_artist_ids: RefCell::new(HashSet::new()),
                pinned_album_ids: RefCell::new(HashSet::new()),
                pinned_song_ids: RefCell::new(HashSet::new()),
                favorited_collection_ids: RefCell::new(HashSet::new()),
                track_row_indicators: RefCell::new(HashMap::new()),
                track_row_widgets: RefCell::new(HashMap::new()),
                active_track_row: RefCell::new(None),
                loading_track_row: RefCell::new(None),
                collection_render_gen: Cell::new(0),
                collection_append_queued: Cell::new(false),
                collection_pending_rows: RefCell::new(None),
                library_songs_pending_rows: RefCell::new(VecDeque::new()),
                track_table_state: Default::default(),
                entity_context_menu: Default::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperWindow {
        const NAME: &'static str = "HesperWindow";
        type Type = super::HesperWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            HesperArtworkFrame::ensure_type();
            CoverGrid::ensure_type();
            CoverRail::ensure_type();
            nav_row::NavRowBox::ensure_type();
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

        let _ = window.imp().css_manager.set(DynamicCssManager::new());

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
        sync_window_language_class(&window, am_core::active_language());
        window.refresh_palettes();
        window.sync_drawer_subtitle();

        let win_weak = window.downgrade();
        style_manager.connect_dark_notify(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.refresh_palettes();
            }
        });

        let imp = window.imp();
        // AdwToolbarView wraps both bar slots in GtkWindowHandle. Disable only
        // the bottom wrapper's titlebar gestures, leaving the player's own
        // buttons, sliders and touch handling untouched.
        if let Some(handle) = imp
            .player_bar_bin
            .ancestor(gtk::WindowHandle::static_type())
        {
            for obj in handle.observe_controllers().snapshot() {
                if (obj.is::<gtk::GestureDrag>() || obj.is::<gtk::GestureClick>())
                    && let Some(gesture) = obj.downcast_ref::<gtk::Gesture>()
                {
                    gesture.set_propagation_phase(gtk::PropagationPhase::None);
                }
            }
        }
        imp.split_view
            .set_min_sidebar_width(f64::from(SIDEBAR_WIDTH_PX));
        imp.split_view
            .set_max_sidebar_width(f64::from(SIDEBAR_WIDTH_PX));
        imp.library_artists_master_scroll
            .set_width_request(SIDEBAR_WIDTH_PX);
        let header_height_group = gtk::SizeGroup::new(gtk::SizeGroupMode::Vertical);
        header_height_group.add_widget(&*imp.sidebar_header);
        header_height_group.add_widget(&*imp.content_header);
        imp.collection_artwork.set_fixed_size(224);
        imp.collection_title_slot
            .set_layout_manager(Some(OpticalTopAlignLayout::new()));
        imp.collection_description_row
            .set_layout_manager(Some(DescriptionRowLayout::new()));
        let desc_click = gtk::GestureClick::new();
        let win_weak = window.downgrade();
        desc_click.connect_released(move |_, _, _, _| {
            if let Some(win) = win_weak.upgrade()
                && win.imp().collection_description_expandable.get()
            {
                win.present_collection_description_dialog();
            }
        });
        imp.collection_description_row.add_controller(desc_click);
        let win_weak = window.downgrade();
        imp.collection_scroll
            .hadjustment()
            .connect_page_size_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_collection_description_truncation();
                }
            });
        imp.collection_header_content
            .set_margin_start(TRACK_TABLE_CONTENT_MARGIN);
        imp.collection_header_content
            .set_margin_end(TRACK_TABLE_CONTENT_MARGIN);
        if let Some(container) = imp
            .collection_tracks_list
            .parent()
            .and_downcast::<gtk::Box>()
        {
            container.set_margin_start(TRACK_TABLE_LIST_MARGIN_START);
            container.set_margin_end(TRACK_TABLE_LIST_MARGIN_END);
        }
        if let Some(container) = imp.library_songs_list.parent().and_downcast::<gtk::Box>() {
            container.set_margin_start(TRACK_TABLE_LIST_MARGIN_START);
            container.set_margin_end(TRACK_TABLE_LIST_MARGIN_END);
        }
        imp.collection_footer
            .set_margin_start(TRACK_TABLE_DIVIDER_START_IN_ROW);
        imp.collection_footer
            .set_margin_end(TRACK_TABLE_DIVIDER_END_IN_ROW);
        imp.collection_header
            .set_measure_overlay(&*imp.collection_header_content, true);
        imp.collection_header
            .connect_get_child_position(|overlay, _| {
                let w = overlay.width();
                let h = overlay.height();
                (w > 0 && h > 0).then(|| gdk::Rectangle::new(0, 0, w, h))
            });
        for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
            artwork.set_responsive_dimensions(
                32,
                32,
                ARTIST_HERO_MIN_HEIGHT - 2,
                ARTIST_HERO_MIN_HEIGHT - 2,
                None,
            );
            artwork.set_vertical_focal_point(ARTIST_HERO_DEFAULT_FOCAL_Y);
        }
        imp.artist_latest_artwork
            .set_fixed_size(ARTIST_LATEST_COVER_PX);
        window.set_signed_in(false);
        window.restore_startup_page(SidebarPage::New);

        window
    }

    fn emit_action(&self, action: UiAction) {
        let _ = self.imp().action_tx.try_send(action);
    }

    fn wire_detail_prefetch(
        &self,
        widget: &impl IsA<gtk::Widget>,
        action: impl Fn() -> Option<UiAction> + 'static,
    ) {
        let controller = gtk::EventControllerMotion::new();
        let pending = Rc::new(RefCell::new(None::<glib::SourceId>));
        let entering = Rc::clone(&pending);
        let widget_weak = widget.as_ref().downgrade();
        let sender = self.imp().action_tx.clone();
        controller.connect_enter(move |_, _, _| {
            let Some(action) = action() else {
                return;
            };
            let (queued, sender, action, widget) = (
                Rc::clone(&entering),
                sender.clone(),
                action,
                widget_weak.clone(),
            );
            let source = glib::timeout_add_local_once(Duration::from_millis(200), move || {
                queued.borrow_mut().take();
                if widget.upgrade().is_some_and(|widget| widget.is_mapped()) {
                    let _ = sender.try_send(action);
                }
            });
            if let Some(previous) = entering.borrow_mut().replace(source) {
                previous.remove();
            }
        });
        let leaving = Rc::clone(&pending);
        controller.connect_leave(move |_| {
            if let Some(source) = leaving.borrow_mut().take() {
                source.remove();
            }
        });
        widget.connect_unmap(move |_| {
            if let Some(source) = pending.borrow_mut().take() {
                source.remove();
            }
        });
        widget.add_controller(controller);
    }

    fn wire_signals(&self, lyrics_view: &LyricsView) {
        let imp = self.imp();

        let win_weak = self.downgrade();
        imp.track_columns_breakpoint.connect_apply(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.set_track_columns_compact(true);
            }
        });
        let win_weak = self.downgrade();
        imp.track_columns_breakpoint.connect_unapply(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.set_track_columns_compact(false);
            }
        });

        imp.content_header_overlay
            .set_measure_overlay(&*imp.content_header, true);
        clear_adw_header_box_spacing(imp.content_header.upcast_ref());
        let win_weak = self.downgrade();
        imp.settings_page.connect_subpage_changed(move || {
            if let Some(win) = win_weak.upgrade() {
                win.sync_content_header();
            }
        });
        let win_weak = self.downgrade();
        imp.settings_page.connect_scroll_changed(move || {
            if let Some(win) = win_weak.upgrade() {
                win.sync_content_header_foreground();
            }
        });
        let win_weak = self.downgrade();
        imp.content_stack
            .connect_visible_child_name_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_content_header();
                    win.refresh_palettes();
                }
            });
        for stack in [&imp.artist_stack, &imp.collection_stack] {
            let win_weak = self.downgrade();
            stack.connect_visible_child_name_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_content_header();
                    win.refresh_palettes();
                }
            });
        }
        for stack in [
            &imp.home_stack,
            &imp.new_stack,
            &imp.radio_stack,
            &imp.search_results_stack,
            &imp.library_stack,
            &imp.library_tabs_stack,
            &imp.library_recently_added_stack,
            &imp.library_artists_stack,
            &imp.library_albums_stack,
            &imp.library_songs_stack,
            &imp.library_made_for_you_stack,
            &imp.library_playlists_stack,
            &imp.browse_drilldown_stack,
        ] {
            let win_weak = self.downgrade();
            stack.connect_visible_child_name_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_content_header();
                }
            });
        }
        for scroller in [
            &imp.search_landing_scroll,
            &imp.search_results_scroll,
            &imp.search_section_scroll,
            &imp.home_scroll,
            &imp.new_scroll,
            &imp.radio_scroll,
            &imp.library_recently_added_scroll,
            &imp.library_artists_master_scroll,
            &imp.library_artists_detail_scroll,
            &imp.library_albums_scroll,
            &imp.library_songs_scroll,
            &imp.library_made_for_you_scroll,
            &imp.library_playlists_scroll,
            &imp.collection_scroll,
            &imp.browse_drilldown_scroll,
        ] {
            let win_weak = self.downgrade();
            scroller.vadjustment().connect_value_changed(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_content_header_foreground();
                }
            });
        }
        let win_weak = self.downgrade();
        imp.content_nav_page.connect_title_notify(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.sync_content_header();
            }
        });
        if imp.split_view.is_collapsed() {
            imp.split_view.add_css_class("hesper-sidebar-collapsed");
        }
        let win_weak = self.downgrade();
        imp.split_view.connect_collapsed_notify(move |split| {
            if split.is_collapsed() {
                split.add_css_class("hesper-sidebar-collapsed");
            } else {
                split.remove_css_class("hesper-sidebar-collapsed");
            }
            if let Some(win) = win_weak.upgrade() {
                if split.is_collapsed() && win.is_queue_drawer_open() {
                    split.set_show_sidebar(false);
                }
                win.sync_content_header();
            }
        });
        let queue_split = imp.queue_drawer_split.downgrade();
        imp.split_view.connect_show_sidebar_notify(move |split| {
            if split.is_collapsed()
                && split.shows_sidebar()
                && let Some(queue_split) = queue_split.upgrade()
            {
                queue_split.set_show_sidebar(false);
            }
        });
        let split = imp.split_view.downgrade();
        imp.content_menu_button.connect_clicked(move |_| {
            if let Some(split) = split.upgrade() {
                split.set_show_sidebar(!split.shows_sidebar());
            }
        });
        let win_weak = self.downgrade();
        imp.content_back_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                let imp = win.imp();
                if win.showing_account_subpage() {
                    imp.settings_page.pop_to_root();
                } else if win.can_navigate_back() {
                    imp.user_has_navigated.set(true);
                    win.navigate_back();
                }
            }
        });
        let win_weak = self.downgrade();
        imp.content_refresh_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.trigger_active_page_refresh();
            }
        });
        let win_weak = self.downgrade();
        imp.collection_scroll
            .vadjustment()
            .connect_value_changed(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.schedule_collection_rows_append();
                }
            });
        let win_weak = self.downgrade();
        imp.collection_scroll
            .vadjustment()
            .connect_page_size_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.schedule_collection_rows_append();
                }
            });

        let win_weak = self.downgrade();
        imp.player_bar_bin
            .connect_current_breakpoint_notify(move |bin| {
                if let Some(win) = win_weak.upgrade() {
                    let imp = win.imp();
                    let breakpoint = bin.current_breakpoint();
                    let compact = breakpoint.as_ref() == Some(&*imp.compact_player_bar_breakpoint);
                    let narrow = breakpoint.as_ref() == Some(&*imp.narrow_player_bar_breakpoint);
                    let show_time = breakpoint.is_none();
                    let show_quality = !compact && !narrow;
                    imp.player_bar.set_layout(compact, show_quality, show_time);
                }
            });

        // Esc 逐层关闭播放队列、歌词窗口全屏和歌词页。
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
                    win.dismiss_lyrics_layer();
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        self.add_controller(key_ctrl);

        let win_weak = self.downgrade();
        lyrics_view.connect_seek_requested(move |ms| {
            if let Some(win) = win_weak.upgrade() {
                win.emit_action(UiAction::SeekLyric(ms));
            }
        });

        // 侧边栏官方三大分组 + 底部设置行统一激活路由
        let wire_sidebar_list = |list: &gtk::ListBox| {
            // 抽屉展开时 GTK 会把焦点交给首行。只有当前页面可选中，其余行仍可激活。
            let mut index = 0;
            while let Some(row) = list.row_at_index(index) {
                row.set_selectable(false);
                index += 1;
            }
            let win_weak = self.downgrade();
            list.connect_row_activated(move |_, row| {
                let Some(win) = win_weak.upgrade() else {
                    return;
                };
                win.imp().user_has_navigated.set(true);
                match row.widget_name().as_str() {
                    "search" => win.navigate_to(SidebarPage::Search),
                    "home" => win.navigate_to(SidebarPage::Home),
                    "new" => win.navigate_to(SidebarPage::New),
                    "radio" => win.navigate_to(SidebarPage::Radio),
                    "library_recently_added" => win.navigate_to(SidebarPage::LibraryRecentlyAdded),
                    "library_artists" => win.navigate_to(SidebarPage::LibraryArtists),
                    "library_albums" => win.navigate_to(SidebarPage::LibraryAlbums),
                    "library_songs" => win.navigate_to(SidebarPage::LibrarySongs),
                    "library_made_for_you" => win.navigate_to(SidebarPage::LibraryMadeForYou),
                    "playlists_all" => win.navigate_to(SidebarPage::PlaylistsAll),
                    "playlists_favorites" => win.navigate_to(SidebarPage::PlaylistsFavorites),
                    "settings" => win.navigate_to(SidebarPage::Settings),
                    other if other.starts_with("user_playlist:") => {
                        let pid = other.trim_start_matches("user_playlist:").to_string();
                        let title = win
                            .imp()
                            .sidebar_playlists
                            .borrow()
                            .iter()
                            .find(|p| p.id == pid)
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| "Playlist".to_string());
                        win.open_sidebar_user_playlist(pid, title);
                    }
                    _ => {}
                }
            });
        };
        wire_sidebar_list(&imp.nav_discovery_list);
        wire_sidebar_list(&imp.nav_library_list);
        wire_sidebar_list(&imp.nav_playlists_static_list);
        wire_sidebar_list(&imp.nav_playlists_user_list);
        wire_sidebar_list(&imp.nav_footer_list);
        let win_weak = self.downgrade();
        self.wire_detail_prefetch(&*imp.nav_playlists_favorites_row, move || {
            let window = win_weak.upgrade()?;
            let id = window.imp().favorite_playlist_id.borrow().clone()?;
            Some(sidebar_playlist_prefetch(
                id,
                am_core::tr("Favorite Songs").to_owned(),
            ))
        });
        self.attach_right_click_menu(&*imp.nav_playlists_favorites_row, move |win, rect| {
            if let Some(id) = win.imp().favorite_playlist_id.borrow().clone() {
                win.open_entity_context_menu_at(
                    rect,
                    EntityContextTarget::Playlist {
                        id,
                        title: am_core::tr("Favorite Songs").to_owned(),
                        is_library_playlist: true,
                        is_favorite_songs: true,
                        show_open_playlist: true,
                    },
                );
            }
        });

        let win_weak = self.downgrade();
        imp.library_refresh_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                let tab = win.imp().active_library_tab.get();
                win.emit_action(UiAction::LoadLibrary { tab, reset: true });
            }
        });

        self.wire_library_pagination();
        self.wire_library_artists();

        let wire_sign_in = |btn: &gtk::Button| {
            let win_weak = self.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.imp().user_has_navigated.set(true);
                    win.navigate_to_account_settings();
                }
            });
        };
        wire_sign_in(&imp.home_sign_in_btn);
        wire_sign_in(&imp.radio_sign_in_btn);
        wire_sign_in(&imp.library_sign_in_btn);
        wire_sign_in(&imp.collection_sign_in_btn);

        let wire_refresh_btn = |btn: &gtk::Button, make_action: fn() -> UiAction| {
            let win_weak = self.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.emit_action(make_action());
                }
            });
        };
        wire_refresh_btn(&imp.home_refresh_btn, || UiAction::LoadHome { force: true });
        wire_refresh_btn(&imp.home_content_refresh_btn, || UiAction::LoadHome {
            force: true,
        });
        wire_refresh_btn(&imp.radio_refresh_btn, || UiAction::LoadRadio {
            force: true,
        });
        wire_refresh_btn(&imp.radio_content_refresh_btn, || UiAction::LoadRadio {
            force: true,
        });

        let wire_new_refresh = |btn: &gtk::Button| {
            let win_weak = self.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    let genre_id = win.imp().selected_new_genre_id.borrow().clone();
                    win.emit_action(UiAction::LoadNew {
                        force: true,
                        genre_id,
                    });
                }
            });
        };
        wire_new_refresh(&imp.new_refresh_btn);
        wire_new_refresh(&imp.new_content_refresh_btn);

        attach_horizontal_edge_pagers(&imp.new_genres_overlay, &imp.new_genres_scroll, true);
        attach_horizontal_edge_pagers(
            &imp.new_top_albums_overlay,
            &imp.new_top_albums_scroll,
            false,
        );
        imp.new_top_albums_box
            .bind_scrolled_window(&imp.new_top_albums_scroll);
        attach_horizontal_edge_pagers(
            &imp.new_top_playlists_overlay,
            &imp.new_top_playlists_scroll,
            false,
        );
        imp.new_top_playlists_box
            .bind_scrolled_window(&imp.new_top_playlists_scroll);

        let wire_jump_btn = |btn: &gtk::Button, target: SidebarPage| {
            let win_weak = self.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.imp().user_has_navigated.set(true);
                    win.navigate_to(target.clone());
                }
            });
        };
        wire_jump_btn(&imp.home_jump_new_btn, SidebarPage::New);
        wire_jump_btn(&imp.home_jump_search_btn, SidebarPage::Search);
        wire_jump_btn(&imp.home_open_recent_btn, SidebarPage::LibraryRecentlyAdded);
        wire_jump_btn(&imp.home_open_search_btn, SidebarPage::Search);
        wire_jump_btn(&imp.radio_open_search_btn, SidebarPage::Search);
        wire_jump_btn(&imp.library_jump_new_btn, SidebarPage::New);
        wire_jump_btn(&imp.library_jump_search_btn, SidebarPage::Search);
        wire_jump_btn(&imp.collection_jump_new_btn, SidebarPage::New);
        wire_jump_btn(&imp.collection_jump_search_btn, SidebarPage::Search);

        self.wire_search();

        self.wire_detail_headers();

        // 专辑/歌单批量播放/随机/入队
        let win_weak = self.downgrade();
        imp.collection_play_all_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(id) = win.imp().current_collection_id.borrow().clone()
            {
                win.emit_action(UiAction::PlayCollection { collection_id: id });
            }
        });

        let win_weak = self.downgrade();
        imp.collection_shuffle_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(id) = win.imp().current_collection_id.borrow().clone()
            {
                win.emit_action(UiAction::ShuffleCollection { collection_id: id });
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

        // Play the artist's top songs.
        let win_weak = self.downgrade();
        imp.artist_play_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(artist_id) = win.imp().current_artist_id.borrow().clone()
            {
                win.emit_action(UiAction::PlayArtistTopSongs {
                    artist_id,
                    shuffle: false,
                });
            }
        });

        // GTK 在合成器确认后才更新 fullscreened，也可能由窗口管理器直接切换。
        imp.lyrics_page.sync_fullscreen_button(self.is_fullscreen());
        self.connect_fullscreened_notify(|win| {
            let fullscreen = win.is_fullscreen();
            if !fullscreen {
                win.imp().lyrics_requested_fullscreen.set(false);
            }
            win.lyrics_page().sync_fullscreen_button(fullscreen);
        });
        let win_weak = self.downgrade();
        imp.lyrics_page
            .fullscreen_button()
            .connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade()
                    && !win.exit_lyrics_fullscreen()
                {
                    win.imp().lyrics_requested_fullscreen.set(true);
                    win.fullscreen();
                }
            });

        // 右侧轻量播放列表抽屉状态同步
        let win_weak = self.downgrade();
        imp.queue_drawer_split
            .connect_show_sidebar_notify(move |split| {
                if let Some(win) = win_weak.upgrade() {
                    let open = split.shows_sidebar();
                    if open
                        && win.imp().split_view.is_collapsed()
                        && win.imp().split_view.shows_sidebar()
                    {
                        win.imp().split_view.set_show_sidebar(false);
                    }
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

        let scroller = QueueDragAutoScroller::attach(self);
        let _ = imp.queue_drag_scroller.set(scroller);
        self.setup_queue_list_drop_target();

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

    /// 兼容应用层的状态文本更新。重要提示通过独立的 Toast 或对话框显示。
    pub fn set_status_text(&self, _text: &str) {}

    /// 更新底部音质/直通徽章展示。
    pub fn set_badge(&self, badge: &BitPerfectBadge) {
        let imp = self.imp();
        imp.player_bar.set_badge(badge);
        imp.settings_page
            .set_output_status(&imp.player_bar.output_status());
    }

    /// 将完整 [`PlaybackSnapshot`] 绑定到播放栏与全屏歌词页。
    pub fn bind_playback_snapshot(&self, snapshot: &PlaybackSnapshot) {
        let imp = self.imp();
        imp.player_bar.bind_snapshot(snapshot);
        imp.lyrics_page.bind_snapshot(snapshot);
        imp.settings_page
            .set_current_stream(&imp.player_bar.current_stream_description());
        imp.settings_page
            .set_output_status(&imp.player_bar.output_status());
        imp.settings_page
            .set_output_device(&snapshot.active_sink_name, snapshot.route_mode);

        let indicator = match snapshot.state {
            PlaybackState::Playing => Some(("media-playback-pause-symbolic", true)),
            PlaybackState::Paused => Some(("media-playback-start-symbolic", false)),
            PlaybackState::PreBuffering { .. }
            | PlaybackState::Seeking { .. }
            | PlaybackState::DrainingForRateSwitch { .. } => {
                Some(("media-playback-start-symbolic", false))
            }
            _ => None,
        };
        let is_buffering = matches!(
            snapshot.state,
            PlaybackState::PreBuffering { .. }
                | PlaybackState::Seeking { .. }
                | PlaybackState::DrainingForRateSwitch { .. }
        );
        if is_buffering {
            if let Some(track) = snapshot.current_track.as_ref() {
                self.set_loading_track_row(Some(track.track_id.as_str()));
            }
        } else {
            self.set_loading_track_row(None);
        }
        let tint_active = snapshot.current_track.is_some()
            && match snapshot.state {
                PlaybackState::Playing | PlaybackState::Paused => true,
                PlaybackState::Idle | PlaybackState::Error(_) => false,
                _ => imp.playback_tint_active.get(),
            };
        if imp.playback_tint_active.replace(tint_active) != tint_active {
            self.refresh_palettes();
        }
        self.set_track_row_indicator_state(
            snapshot
                .current_track
                .as_ref()
                .zip(indicator)
                .map(|(track, (icon, playing))| (track.track_id.as_str(), icon, playing)),
        );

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

    pub fn set_fluid_settings(&self, settings: am_core::FluidSettings) {
        self.imp().settings_page.set_fluid_settings(settings);
        self.imp().lyrics_page.set_fluid_settings(settings);
    }

    pub fn set_long_title_scroll(&self, enabled: bool) {
        self.imp().long_title_scroll.set(enabled);
        self.imp().settings_page.set_long_title_scroll(enabled);
        self.imp().lyrics_page.set_long_title_scroll(enabled);
    }

    pub fn set_lyrics_blend_plus_lighter(&self, enabled: bool) {
        self.imp().settings_page.set_blend_plus_lighter(enabled);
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

    pub fn set_has_lyrics(&self, has_lyrics: bool) {
        self.imp().lyrics_page.set_has_lyrics(has_lyrics);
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
        let imp = self.imp();
        imp.lyrics_page.set_active_track_id(track_id);
        let library_id = track_id.and_then(|id| self.track_row_library_id(id));
        imp.lyrics_page.set_track_library_id(library_id.as_deref());
        let changed = imp
            .active_track_row
            .borrow()
            .as_ref()
            .is_some_and(|(id, _, _)| Some(id.as_str()) != track_id);
        if changed {
            self.set_track_row_indicator(None);
        }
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
        self.apply_global_palette(palette, palette);
        self.apply_lyrics_palette(palette);
    }

    fn apply_global_palette(&self, palette: &DynamicPalette, playback: &DynamicPalette) {
        let imp = self.imp();
        let same_global = imp.global_palette.borrow().as_ref() == Some(palette);
        if (!same_global || imp.lyrics_palette.borrow().as_ref() != Some(playback))
            && let Some(css) = imp.css_manager.get()
        {
            css.apply_palettes(palette, playback);
        }
        if same_global {
            return;
        }
        *imp.global_palette.borrow_mut() = Some(palette.clone());
        let page = page_background(palette);
        imp.page_luminance.set(luminance(page.r, page.g, page.b));
        let scrim = gdk::RGBA::new(page.r, page.g, page.b, 1.0);
        imp.artist_artwork.set_bottom_scrim_color(Some(scrim));
        imp.artist_blurred_artwork
            .set_bottom_scrim_color(Some(scrim));
        sync_window_theme_class(self, palette.is_dark);
        imp.collection_tint.queue_draw();
        self.sync_content_header_foreground();
    }

    fn apply_lyrics_palette(&self, palette: &DynamicPalette) {
        let imp = self.imp();
        if imp.lyrics_palette.borrow().as_ref() != Some(palette) {
            *imp.lyrics_palette.borrow_mut() = Some(palette.clone());
            imp.lyrics_page.set_palette(palette);
            if let Some(lv) = self.lyrics_view() {
                lv.set_palette(palette);
            }
        }
    }

    /// Cache the current track's palette independently of the detail page.
    pub fn set_palette_pair(&self, pair: Option<PalettePair>) {
        *self.imp().playback_palette.borrow_mut() = pair;
        self.refresh_palettes();
    }

    /// Cache palette extraction by artwork URL and update the tint only for the visible detail.
    pub fn set_detail_artwork_palette(&self, url: &str, palette: PalettePair) {
        const DETAIL_PALETTE_CAPACITY: usize = 256;
        {
            let mut cache = self.imp().detail_artwork_palettes.borrow_mut();
            if let Some(index) = cache.iter().position(|(key, _)| key == url) {
                cache.remove(index);
            }
            cache.push_back((url.to_owned(), palette));
            if cache.len() > DETAIL_PALETTE_CAPACITY {
                cache.pop_front();
            }
        }
        self.refresh_palettes();
    }

    fn refresh_palettes(&self) {
        let imp = self.imp();
        let is_dark = adw::StyleManager::default().is_dark();
        let playback_palette = imp.playback_palette.borrow();
        let playback = playback_palette
            .as_ref()
            .filter(|_| imp.playback_tint_active.get())
            .map(|pair| pair.for_scheme(is_dark).clone())
            .unwrap_or_else(|| default_palette_for_scheme(is_dark));

        let artwork = match imp.content_stack.visible_child_name().as_deref() {
            Some("artist" | "artist_top_songs") => {
                Some((&imp.artist_stack, &imp.artist_artwork_url))
            }
            Some("collection") => Some((&imp.collection_stack, &imp.collection_artwork_url)),
            _ => None,
        };
        let global = if let Some((stack, url)) = artwork {
            let url = url.borrow();
            let visible_url = (stack.visible_child_name().as_deref() == Some("loaded"))
                .then_some(url.as_deref())
                .flatten();
            let mut cache = imp.detail_artwork_palettes.borrow_mut();
            let cached = cache
                .iter()
                .position(|(key, _)| Some(key.as_str()) == visible_url)
                .and_then(|index| cache.remove(index));
            if let Some(entry) = cached {
                let palette = entry.1.for_scheme(is_dark).clone();
                cache.push_back(entry);
                palette
            } else {
                default_palette_for_scheme(is_dark)
            }
        } else {
            playback.clone()
        };

        self.apply_global_palette(&global, &playback);
        self.apply_lyrics_palette(&playback);
    }

    /// 设置高清封面纹理（底栏自动锁死 56×56 裁剪，全屏沉浸歌词页高清展示）。
    pub fn set_artwork_texture(&self, texture: Option<&gdk::Texture>) {
        let imp = self.imp();
        imp.player_bar.set_artwork_texture(texture);
        imp.lyrics_page.set_artwork_texture(texture);
    }

    fn library_tab_widgets(
        &self,
        tab: LibraryTab,
    ) -> (&'static str, &gtk::Stack, LibraryContainer<'_>) {
        let imp = self.imp();
        match tab {
            LibraryTab::RecentlyAdded => (
                "recently_added",
                &imp.library_recently_added_stack,
                LibraryContainer::Grid(&imp.library_recently_added_grid),
            ),
            LibraryTab::Artists => (
                "artists",
                &imp.library_artists_stack,
                LibraryContainer::List(&imp.library_artists_list),
            ),
            LibraryTab::Albums => (
                "albums",
                &imp.library_albums_stack,
                LibraryContainer::Grid(&imp.library_albums_grid),
            ),
            LibraryTab::Songs => (
                "songs",
                &imp.library_songs_stack,
                LibraryContainer::List(&imp.library_songs_list),
            ),
            LibraryTab::MadeForYou => (
                "made_for_you",
                &imp.library_made_for_you_stack,
                LibraryContainer::Grid(&imp.library_made_for_you_grid),
            ),
            LibraryTab::Playlists => (
                "playlists",
                &imp.library_playlists_stack,
                LibraryContainer::Grid(&imp.library_playlists_grid),
            ),
        }
    }

    /// 切换 Library 子视图时 0ms 切页，保留各子页现有卡片/列表行与滚动位置。
    fn switch_library_tab_immediate(&self, tab: LibraryTab) {
        let imp = self.imp();
        imp.active_library_tab.set(tab);
        let (stack_name, _, _) = self.library_tab_widgets(tab);
        imp.library_heading_label
            .set_label(am_core::tr(tab.title()));
        imp.library_tabs_stack.set_visible_child_name(stack_name);
        if imp.signed_in.get() {
            imp.library_stack.set_visible_child_name("tabs");
        } else {
            imp.library_stack.set_visible_child_name("signed_out");
        }
        let summary = imp.library_tab_caches.borrow()[tab.index()].summary.clone();
        if summary.is_empty() {
            imp.library_summary_label
                .set_label(if tab == LibraryTab::Playlists {
                    am_core::tr("Playlists")
                } else {
                    am_core::tr("Personal Library")
                });
        } else {
            let display = am_core::translate_ui_text(&summary, am_core::active_language())
                .map(str::to_string)
                .or_else(|| am_core::translate_count_text(&summary, am_core::active_language()))
                .unwrap_or(summary);
            imp.library_summary_label.set_label(&display);
        }
    }

    /// 更新个人资料库视图（6 类独立子页、按差异增量更新，消除切换延迟与重建卡顿）。
    pub fn set_library(&self, vm: &LibraryViewModel) {
        let imp = self.imp();
        self.set_signed_in(vm.signed_in);

        let summary = if !vm.status_message.is_empty() {
            am_core::translate_ui_text(&vm.status_message, am_core::active_language())
                .map(str::to_string)
                .or_else(|| {
                    am_core::translate_count_text(&vm.status_message, am_core::active_language())
                })
                .unwrap_or_else(|| vm.status_message.clone())
        } else {
            let count = vm
                .total
                .map(|total| total as usize)
                .unwrap_or(vm.items.len());
            am_core::format_count(vm.tab.count_unit(), count)
        };

        let idx = vm.tab.index();
        let (stack_name, tab_stack, container) = self.library_tab_widgets(vm.tab);

        let mut ordered_items;
        let effective_items: &[SearchResultItem] = if vm.tab == LibraryTab::Artists {
            let pinned = imp.pinned_artist_ids.borrow();
            if !pinned.is_empty() {
                ordered_items = vm.items.clone();
                ordered_items.sort_by_key(|item| !pinned.contains(&item.id));
                &ordered_items
            } else {
                &vm.items
            }
        } else if vm.tab == LibraryTab::Albums {
            let pinned = imp.pinned_album_ids.borrow();
            if !pinned.is_empty() {
                ordered_items = vm.items.clone();
                ordered_items.sort_by_key(|item| !pinned.contains(&item.id));
                &ordered_items
            } else {
                &vm.items
            }
        } else if vm.tab == LibraryTab::Songs {
            let pinned = imp.pinned_song_ids.borrow();
            if !pinned.is_empty() {
                ordered_items = vm.items.clone();
                ordered_items.sort_by_key(|item| {
                    let library_id = item
                        .track_row
                        .as_ref()
                        .and_then(|row| row.row_metadata.library_id.as_deref())
                        .unwrap_or(&item.id);
                    !pinned.contains(library_id)
                });
                &ordered_items
            } else {
                &vm.items
            }
        } else {
            &vm.items
        };

        // 先检测与上次渲染列表的差异：一致则跳过重建，前缀追加则增量 append
        let previous_artist = imp
            .library_artist_selection
            .borrow()
            .as_ref()
            .map(|item| item.id.clone());
        let prev_items = imp.library_tab_caches.borrow()[idx].items.clone();
        let is_exact_same = prev_items == effective_items;
        let append_tail = if !is_exact_same
            && !prev_items.is_empty()
            && effective_items.len() > prev_items.len()
            && effective_items[..prev_items.len()] == prev_items[..]
        {
            Some(&effective_items[prev_items.len()..])
        } else {
            None
        };

        {
            let mut caches = imp.library_tab_caches.borrow_mut();
            caches[idx] = LibraryTabCacheSlot {
                items: effective_items.to_vec(),
                summary: summary.clone(),
            };
        }

        if !vm.signed_in {
            self.sync_library_pagination(vm);
            if imp.active_library_tab.get() == vm.tab {
                imp.library_heading_label
                    .set_label(am_core::tr(vm.tab.title()));
                imp.library_summary_label.set_label(&summary);
            }
            imp.library_stack.set_visible_child_name("signed_out");
            return;
        }

        imp.library_stack.set_visible_child_name("tabs");

        if effective_items.is_empty() {
            if vm.tab == LibraryTab::Songs {
                imp.library_songs_pending_rows.borrow_mut().clear();
            }
            match container {
                LibraryContainer::List(list_box) => clear_list_box(list_box),
                LibraryContainer::Grid(grid) => clear_box_children(grid.upcast_ref()),
            }
            tab_stack.set_visible_child_name(if vm.has_more || vm.page_failed {
                "list"
            } else {
                "empty"
            });
            if vm.tab == LibraryTab::Artists {
                self.select_library_artist(None);
            }
        } else {
            let items_to_render = if let Some(tail) = append_tail {
                Some(tail)
            } else if !is_exact_same {
                if vm.tab == LibraryTab::Songs {
                    imp.library_songs_pending_rows.borrow_mut().clear();
                }
                match container {
                    LibraryContainer::List(list_box) => clear_list_box(list_box),
                    LibraryContainer::Grid(grid) => clear_box_children(grid.upcast_ref()),
                }
                Some(effective_items)
            } else {
                None
            };
            if let Some(render_items) = items_to_render {
                self.prune_dead_thumb_slots();
                match container {
                    LibraryContainer::List(list_box) if vm.tab == LibraryTab::Songs => {
                        self.enqueue_library_track_rows(list_box, render_items);
                    }
                    LibraryContainer::List(_) => self.append_library_artist_rows(render_items),
                    LibraryContainer::Grid(grid) => {
                        self.append_square_cover_cards(
                            grid,
                            render_items,
                            UiAction::OpenLibraryItem,
                        );
                    }
                }
            }
            tab_stack.set_visible_child_name("list");
            if vm.tab == LibraryTab::Artists && imp.library_artists_list.selected_row().is_none() {
                let index = effective_items
                    .iter()
                    .position(|item| Some(&item.id) == previous_artist.as_ref())
                    .unwrap_or(0);
                imp.library_artists_list
                    .select_row(imp.library_artists_list.row_at_index(index as i32).as_ref());
            }
        }

        if imp.active_library_tab.get() == vm.tab {
            imp.library_heading_label
                .set_label(am_core::tr(vm.tab.title()));
            imp.library_summary_label.set_label(&summary);
            imp.library_tabs_stack.set_visible_child_name(stack_name);
        }
        self.sync_library_pagination(vm);
    }

    /// 同步登录态至各双态引导视图（Home / Library / Favorite Songs / Radio 提示横幅）。
    pub fn set_signed_in(&self, signed_in: bool) {
        let imp = self.imp();
        let was_signed_in = imp.signed_in.replace(signed_in);
        if was_signed_in != signed_in {
            self.clear_artist_menu_state();
            if imp.search_library.is_active() {
                self.submit_search(true);
            }
        }
        if signed_in {
            if imp.home_shelves_box.first_child().is_some() || !imp.home_loaded_once.get() {
                imp.home_stack.set_visible_child_name("content");
            } else {
                imp.home_stack.set_visible_child_name("empty");
            }
            imp.library_stack.set_visible_child_name("tabs");
            imp.radio_guest_banner.set_visible(false);
        } else {
            if was_signed_in {
                self.reset_library_pagination();
            }
            if imp.library_artist_selection.borrow().is_some() {
                self.reset_library_artists();
            }
            imp.home_loaded_once.set(false);
            clear_box_children(&imp.home_shelves_box);
            imp.home_stack.set_visible_child_name("signed_out");
            imp.library_stack.set_visible_child_name("signed_out");
            if *imp.current_page.borrow() == SidebarPage::PlaylistsFavorites {
                imp.collection_stack.set_visible_child_name("signed_out");
            }
            if *imp.current_page.borrow() == SidebarPage::Radio
                || imp.radio_shelves_box.first_child().is_some()
            {
                imp.radio_guest_banner.set_visible(true);
            }
        }
    }

    /// 绑定并渲染「主页（Home）」个性化推荐货架（首栏 Hero 竖版海报 + 其余方卡货架）。
    pub fn set_home_data(&self, vm: &HomePageViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        clear_box_children(&imp.home_shelves_box);
        imp.home_loaded_once.set(true);
        imp.home_status_label.set_label(&vm.status_message);

        if !vm.signed_in && !imp.signed_in.get() {
            imp.home_stack.set_visible_child_name("signed_out");
            return;
        }
        if vm.shelves.is_empty() {
            imp.home_stack.set_visible_child_name("empty");
            return;
        }
        self.populate_discovery_shelves(&imp.home_shelves_box, &vm.shelves);
        imp.home_stack.set_visible_child_name("content");
    }

    /// 绑定并渲染「新发现（New）」流派筛选胶囊、编辑精选货架及 Top Songs/Albums/Playlists 榜单。
    pub fn set_new_data(&self, vm: &NewPageViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        *imp.selected_new_genre_id.borrow_mut() = vm.selected_genre_id.clone();
        imp.new_status_label.set_label(&vm.status_message);

        clear_box_children(&imp.new_genres_box);
        let has_genres = !vm.genres.is_empty();
        imp.new_genres_section.set_visible(has_genres);
        if has_genres {
            let append_genre_chip = |label: &str, gid: Option<String>, selected: bool| {
                let btn = gtk::Button::builder()
                    .label(label)
                    .focus_on_click(false)
                    .build();
                btn.add_css_class("flat");
                btn.add_css_class("hesper-genre-chip");
                if selected {
                    btn.add_css_class("is-selected");
                }
                let tx = imp.action_tx.clone();
                let target_gid = gid;
                btn.connect_clicked(move |_| {
                    let _ = tx.try_send(UiAction::LoadNew {
                        force: false,
                        genre_id: target_gid.clone(),
                    });
                });
                imp.new_genres_box.append(&btn);
            };
            append_genre_chip(
                am_core::tr("All Genres"),
                None,
                vm.selected_genre_id.is_none(),
            );
            for g in &vm.genres {
                let selected = vm.selected_genre_id.as_deref() == Some(g.id.as_str());
                append_genre_chip(&g.name, Some(g.id.clone()), selected);
            }
        }

        clear_box_children(&imp.new_shelves_box);
        self.populate_discovery_shelves(&imp.new_shelves_box, &vm.shelves);

        clear_list_box(&imp.new_top_songs_list);
        imp.new_top_songs_section
            .set_visible(!vm.top_songs.is_empty());
        for (idx, track) in vm.top_songs.iter().enumerate() {
            let row = build_track_list_row(
                track,
                self,
                self.create_track_row_thumb(&track.track_id, track.artwork_url.as_deref()),
                UiAction::PlayNewChartSongs { start_index: idx },
            );
            imp.new_top_songs_list.append(&row);
        }

        clear_box_children(imp.new_top_albums_box.upcast_ref());
        imp.new_top_albums_section
            .set_visible(!vm.top_albums.is_empty());
        if !vm.top_albums.is_empty() {
            self.append_horizontal_discovery_cards(
                imp.new_top_albums_box.upcast_ref(),
                &vm.top_albums,
                false,
                false,
            );
        }

        clear_box_children(imp.new_top_playlists_box.upcast_ref());
        imp.new_top_playlists_section
            .set_visible(!vm.top_playlists.is_empty());
        if !vm.top_playlists.is_empty() {
            self.append_horizontal_discovery_cards(
                imp.new_top_playlists_box.upcast_ref(),
                &vm.top_playlists,
                false,
                false,
            );
        }

        let is_empty = vm.shelves.is_empty()
            && vm.top_songs.is_empty()
            && vm.top_albums.is_empty()
            && vm.top_playlists.is_empty();
        imp.new_stack
            .set_visible_child_name(if is_empty { "empty" } else { "content" });
    }

    /// 绑定并渲染「广播（Radio — 仅点播）」热门电台与风格电台货架。
    pub fn set_radio_data(&self, vm: &RadioPageViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        imp.radio_status_label.set_label(&vm.status_message);
        imp.radio_guest_banner
            .set_visible(!vm.signed_in && !imp.signed_in.get());

        clear_box_children(&imp.radio_shelves_box);
        self.populate_discovery_shelves(&imp.radio_shelves_box, &vm.shelves);

        let is_empty = vm.shelves.is_empty();
        imp.radio_stack
            .set_visible_child_name(if is_empty { "empty" } else { "content" });
    }

    /// 搜索页独立的类别浏览网格，按可用宽度排列，最多五列。
    pub fn set_search_landing(&self, vm: &SearchLandingViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        imp.search_landing_status_label
            .set_label(&vm.status_message);
        imp.search_landing_status_label
            .set_visible(vm.categories.is_empty());

        clear_flow_box(&imp.search_categories_grid);
        imp.search_categories_grid
            .add_css_class("hesper-cover-grid");
        imp.search_categories_section
            .set_visible(!vm.categories.is_empty());
        for cat in &vm.categories {
            let btn = self.build_category_card_button(cat);
            imp.search_categories_grid.insert(&btn, -1);
            if let Some(fb_child) = btn.parent().and_downcast::<gtk::FlowBoxChild>() {
                fb_child.set_focusable(false);
                fb_child.set_halign(gtk::Align::Fill);
                fb_child.set_hexpand(true);
            }
        }

        if imp.search_entry.text().trim().is_empty() {
            imp.search_results_stack.set_visible_child_name("landing");
        }
    }

    /// 绑定并推入 Search 分类下钻详情页（Curator / Editorial Grouping / Genre Charts）。
    pub fn present_browse_drilldown(&self, vm: &BrowseDrilldownViewModel) {
        self.begin_detail_request();
        let imp = self.imp();
        self.prune_dead_thumb_slots();

        imp.browse_drilldown_title_label.set_label(&vm.title);
        imp.browse_drilldown_subtitle_label.set_label(&vm.subtitle);
        imp.browse_drilldown_subtitle_label
            .set_visible(!vm.subtitle.trim().is_empty());

        clear_box_children(&imp.browse_drilldown_shelves_box);
        self.populate_discovery_shelves(&imp.browse_drilldown_shelves_box, &vm.shelves);

        clear_list_box(&imp.browse_drilldown_songs_list);
        imp.browse_drilldown_songs_section
            .set_visible(!vm.songs.is_empty());
        for (idx, track) in vm.songs.iter().enumerate() {
            let row = build_track_list_row(
                track,
                self,
                self.create_track_row_thumb(&track.track_id, track.artwork_url.as_deref()),
                UiAction::PlayDrilldownSongs { start_index: idx },
            );
            imp.browse_drilldown_songs_list.append(&row);
        }

        let is_empty = vm.shelves.is_empty() && vm.songs.is_empty();
        if is_empty {
            imp.browse_drilldown_empty_status.set_title(&vm.title);
            imp.browse_drilldown_stack.set_visible_child_name("empty");
        } else {
            imp.browse_drilldown_stack.set_visible_child_name("content");
        }

        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        if prev != SidebarPage::BrowseDrilldown {
            self.push_nav_history(prev);
        }
        imp.current_detail.set(None);
        *imp.current_page.borrow_mut() = SidebarPage::BrowseDrilldown;
        self.sync_sidebar_selection(&SidebarPage::BrowseDrilldown);
        imp.content_stack.set_visible_child_name("browse_drilldown");
        imp.content_nav_page.set_title(&vm.title);
        imp.header_title.set_subtitle(&vm.subtitle);
        self.close_navigation_drawer();
        self.sync_content_header();
    }

    pub fn has_user_navigated(&self) -> bool {
        self.imp().user_has_navigated.get()
    }

    /// 动态填充侧边栏「Playlists」区用户自定义歌单列表（置顶置空去重「喜爱歌曲」）。
    pub fn set_sidebar_playlists(&self, items: &[SidebarPlaylistItem]) {
        let imp = self.imp();
        clear_list_box(&imp.nav_playlists_user_list);

        let fav_id = items
            .iter()
            .find(|it| it.is_favorite_songs && !it.id.trim().is_empty())
            .map(|it| it.id.clone());
        *imp.favorite_playlist_id.borrow_mut() = fav_id;

        let mut seen = HashSet::new();
        let mut user_items = Vec::new();
        for it in items {
            let trimmed_id = it.id.trim();
            if it.is_favorite_songs || trimmed_id.is_empty() || !seen.insert(trimmed_id.to_string())
            {
                continue;
            }
            user_items.push(SidebarPlaylistItem {
                id: trimmed_id.to_string(),
                name: it.name.clone(),
                description: it.description.clone(),
                is_favorite_songs: false,
                can_edit: it.can_edit,
                can_delete: it.can_delete,
                catalog_id: it.catalog_id.clone(),
            });
        }
        {
            let pinned = imp.pinned_playlist_ids.borrow();
            user_items.sort_by_key(|it| !pinned.contains(&it.id));
        }
        for normalized in &user_items {
            let is_pinned = self.is_playlist_pinned(&normalized.id);
            let row = build_sidebar_user_playlist_row(normalized, is_pinned);
            row.set_selectable(false);
            let (id, name) = (normalized.id.clone(), normalized.name.clone());
            self.wire_detail_prefetch(&row, {
                let id = id.clone();
                let name = name.clone();
                move || Some(sidebar_playlist_prefetch(id.clone(), name.clone()))
            });
            self.attach_right_click_menu(&row, move |win, rect| {
                win.open_entity_context_menu_at(
                    rect,
                    EntityContextTarget::Playlist {
                        id: id.clone(),
                        title: name.clone(),
                        is_library_playlist: id.starts_with("p."),
                        is_favorite_songs: false,
                        show_open_playlist: true,
                    },
                );
            });
            imp.nav_playlists_user_list.append(&row);
        }
        *imp.sidebar_playlists.borrow_mut() = user_items;
        self.refresh_track_menu_playlists();

        let current = imp.current_page.borrow().clone();
        if matches!(current, SidebarPage::UserPlaylist(_)) {
            self.sync_sidebar_selection(&current);
        }
    }

    fn wire_detail_headers(&self) {
        let imp = self.imp();
        let weak = self.downgrade();
        imp.collection_tint
            .set_draw_func(move |_, context, width, height| {
                if width <= 0 || height <= 0 {
                    return;
                }
                let Some(window) = weak.upgrade() else { return };
                let Some((r, g, b)) = window.imp().collection_artwork_color.get() else {
                    return;
                };
                let gradient = gtk::cairo::LinearGradient::new(0.0, 0.0, 0.0, f64::from(height));
                gradient.add_color_stop_rgba(0.0, r, g, b, 0.16);
                gradient.add_color_stop_rgba(1.0, r, g, b, 0.0);
                if context.set_source(&gradient).is_ok() {
                    let _ = context.paint();
                }
            });
        let weak = self.downgrade();
        imp.collection_complete_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(collection_id) = window.imp().collection_complete_album.borrow().clone()
            {
                window.emit_action(UiAction::OpenCollection { collection_id });
            }
        });
        let weak = self.downgrade();
        imp.collection_library_btn.connect_clicked(move |_| {
            let Some(window) = weak.upgrade() else { return };
            let imp = window.imp();
            let Some(collection_id) = imp.current_collection_id.borrow().clone() else {
                return;
            };
            if imp.current_collection_is_playlist.get() {
                if imp.current_collection_is_favorite_songs.get() {
                    return;
                }
                if imp.current_collection_in_library.get() {
                    if imp.current_collection_can_delete.get() == Some(true) {
                        window.emit_action(UiAction::RemovePlaylistFromLibrary {
                            playlist_id: collection_id,
                        });
                    }
                } else {
                    let playlist_id = imp
                        .current_collection_catalog_id
                        .borrow()
                        .clone()
                        .unwrap_or(collection_id);
                    window.emit_action(UiAction::AddPlaylistToLibrary { playlist_id });
                }
            } else {
                window.emit_album_library_action(&imp.collection_library_btn, collection_id);
            }
        });
        let weak = self.downgrade();
        imp.collection_more_btn.connect_clicked(move |btn| {
            if let Some(window) = weak.upgrade()
                && let Some(target) = window.current_collection_context_target()
            {
                window.open_entity_context_menu_for_widget(btn, target);
            }
        });
        self.attach_right_click_menu(&*imp.collection_header, move |win, rect| {
            if let Some(target) = win.current_collection_context_target() {
                win.open_entity_context_menu_at(rect, target);
            }
        });
        let weak = self.downgrade();
        imp.artist_scroll
            .vadjustment()
            .connect_value_changed(move |_| {
                if let Some(window) = weak.upgrade() {
                    window.sync_artist_scroll();
                }
            });
        let weak = self.downgrade();
        imp.artist_scroll
            .vadjustment()
            .connect_page_size_notify(move |adjustment| {
                if let Some(window) = weak.upgrade() {
                    let page_size = adjustment.page_size();
                    if page_size <= 1.0 {
                        return;
                    }
                    if window.imp().artist_scroll.is_mapped() {
                        let win_weak = window.downgrade();
                        glib::idle_add_local_once(move || {
                            if let Some(win) = win_weak.upgrade()
                                && win.sync_artist_hero_height(page_size)
                            {
                                win.imp().artist_hero.queue_resize();
                            }
                        });
                    } else {
                        window.sync_artist_hero_height(page_size);
                    }
                }
            });
        self.attach_right_click_menu(&*imp.artist_hero, move |win, rect| {
            if let Some(target) = win.current_artist_context_target() {
                win.open_entity_context_menu_at(rect, target);
            }
        });
        let weak = self.downgrade();
        imp.artist_bio_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(body) = window.imp().current_artist_bio.borrow().as_ref()
            {
                let title = window.imp().artist_title_label.label().to_string();
                let dialog = window.build_long_text_dialog(&title, None, body);
                dialog.present(Some(&window));
            }
        });
        let weak = self.downgrade();
        imp.artist_favorite_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(artist_id) = window.imp().current_artist_catalog_id.borrow().clone()
                && let Some(favorite) = window.imp().current_artist_favorite.get()
            {
                window.imp().artist_favorite_btn.set_sensitive(false);
                window.emit_action(UiAction::ToggleArtistFavorite {
                    artist_id,
                    favorite: !favorite,
                });
            }
        });
        let weak = self.downgrade();
        imp.artist_more_btn.connect_clicked(move |btn| {
            let Some(window) = weak.upgrade() else { return };
            let target = match window.imp().content_stack.visible_child_name().as_deref() {
                Some("collection") => window.current_collection_context_target(),
                Some("artist") => window.current_artist_context_target(),
                _ => None,
            };
            if let Some(target) = target {
                window.open_entity_context_menu_for_widget(btn, target);
            }
        });
        let weak = self.downgrade();
        imp.artist_top_songs_more_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.present_artist_top_songs();
            }
        });
        let weak = self.downgrade();
        imp.artist_scroll
            .hadjustment()
            .connect_page_size_notify(move |adjustment| {
                if let Some(window) = weak.upgrade() {
                    let page_size = adjustment.page_size();
                    if page_size <= 1.0 {
                        return;
                    }
                    if window.imp().artist_scroll.is_mapped() {
                        let win_weak = window.downgrade();
                        glib::idle_add_local_once(move || {
                            if let Some(win) = win_weak.upgrade() {
                                win.sync_artist_highlights_layout(
                                    page_size as i32 - 2 * TRACK_TABLE_CONTENT_MARGIN,
                                );
                                win.imp().artist_highlights.queue_resize();
                            }
                        });
                    } else {
                        window.sync_artist_highlights_layout(
                            page_size as i32 - 2 * TRACK_TABLE_CONTENT_MARGIN,
                        );
                    }
                }
            });
        let weak = self.downgrade();
        imp.artist_latest_album_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(album) = window.imp().current_artist_latest_album.borrow().clone()
            {
                window.emit_action(UiAction::OpenSearchResult(album));
            }
        });
        self.attach_right_click_menu(&*imp.artist_latest_card_box, move |win, rect| {
            if let Some(album) = win.imp().current_artist_latest_album.borrow().clone()
                && let Some(target) = win.entity_target_from_item(&album)
            {
                win.open_entity_context_menu_at(rect, target);
            }
        });
        let weak = self.downgrade();
        self.wire_detail_prefetch(&*imp.artist_latest_album_btn, move || {
            let window = weak.upgrade()?;
            let item = window.imp().current_artist_latest_album.borrow().clone()?;
            detail_prefetch_for_open(UiAction::OpenSearchResult(item))
        });
        let weak = self.downgrade();
        imp.artist_latest_library_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(album) = window.imp().current_artist_latest_album.borrow().as_ref()
            {
                window.emit_album_library_action(
                    &window.imp().artist_latest_library_btn,
                    album.id.clone(),
                );
            }
        });
    }

    fn set_collection_header(&self, col: &CollectionViewModel) {
        let imp = self.imp();
        let show_subtitle = !self.set_collection_artist_links(col);
        let mut metadata: Vec<String> = Vec::new();
        if show_subtitle {
            let localized_sub =
                am_core::translate_ui_text(&col.subtitle, am_core::active_language())
                    .unwrap_or(&col.subtitle);
            if !localized_sub.trim().is_empty() {
                metadata.push(localized_sub.to_owned());
            }
        }
        if let Some(album) = col.album.as_ref() {
            if let Some(genre) = album.genre.as_deref()
                && !genre.trim().is_empty()
            {
                metadata.push(genre.trim().to_owned());
            }
            if let Some(year) = album.year.as_deref()
                && !year.trim().is_empty()
            {
                metadata.push(year.trim().to_owned());
            }
        } else {
            let track_count = col.tracks.len();
            if track_count > 0 {
                metadata.push(am_core::format_song_count(track_count));
            }
            let total_duration_ms = col.tracks.iter().try_fold(0_u64, |total, track| {
                (track.duration_ms > 0).then(|| total.saturating_add(track.duration_ms))
            });
            if let Some(duration_ms) = total_duration_ms.filter(|&d| d > 0) {
                metadata.push(format_collection_duration_ms(duration_ms));
            }
        }
        imp.collection_subtitle_label
            .set_label(&metadata.join(" · "));
        imp.collection_subtitle_label.set_visible(false);

        let traits = collect_collection_audio_traits(col);
        *imp.current_collection_meta_items.borrow_mut() = (metadata.clone(), traits.clone());
        self.render_collection_metadata_flow(&metadata, &traits);
        imp.collection_info_scroll.vadjustment().set_value(0.0);
        imp.collection_info_scroll.set_visible(
            imp.collection_metadata_flow.get_visible() || imp.collection_artist_links.get_visible(),
        );

        let description = col
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        self.update_collection_description(description);

        if let Some(album) = &col.album {
            imp.collection_library_btn.set_visible(true);
            imp.collection_library_btn.set_sensitive(true);
            Self::sync_album_library_button(&imp.collection_library_btn, album.in_library);
        } else {
            let in_library = imp.current_collection_in_library.get();
            let is_fav_playlist = imp.current_collection_is_favorite_songs.get();
            let can_remove = col.can_delete == Some(true) && !is_fav_playlist;
            imp.collection_library_btn.set_visible(!is_fav_playlist);
            imp.collection_library_btn
                .set_sensitive(!in_library || can_remove);
            Self::sync_playlist_library_button(&imp.collection_library_btn, in_library, can_remove);
        }

        imp.collection_artwork_color
            .set(col.album.as_ref().and_then(|album| {
                let color = album.artwork_color.as_deref()?;
                if color.len() != 6 {
                    return None;
                }
                let rgb = u32::from_str_radix(color, 16).ok()?;
                Some((
                    f64::from(rgb >> 16) / 255.0,
                    f64::from((rgb >> 8) & 255) / 255.0,
                    f64::from(rgb & 255) / 255.0,
                ))
            }));
        imp.collection_tint.queue_draw();
    }

    fn render_collection_metadata_flow(&self, text_items: &[String], traits: &[String]) {
        let flow = &self.imp().collection_metadata_flow;
        clear_flow_box(flow);
        let lang = am_core::active_language();
        let badges = resolve_collection_audio_badges(traits);
        let total_items = text_items.len() + badges.len();
        let mut item_idx = 0usize;

        let append_entry = |widget: &gtk::Widget, idx: usize| {
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            cell.set_valign(gtk::Align::Center);
            cell.append(widget);
            if idx + 1 < total_items {
                let sep = gtk::Label::builder()
                    .label(" · ")
                    .single_line_mode(true)
                    .valign(gtk::Align::Center)
                    .build();
                sep.add_css_class("hesper-collection-meta-sep");
                cell.append(&sep);
            }
            flow.insert(&cell, -1);
            if let Some(child) = cell.parent().and_downcast::<gtk::FlowBoxChild>() {
                child.set_focusable(false);
            }
        };

        for text in text_items {
            let lbl = gtk::Label::builder()
                .label(text)
                .single_line_mode(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .valign(gtk::Align::Center)
                .build();
            lbl.add_css_class("hesper-collection-meta-item");
            append_entry(lbl.upcast_ref(), item_idx);
            item_idx += 1;
        }

        for kind in &badges {
            let item = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            item.set_valign(gtk::Align::Center);
            item.add_css_class("hesper-collection-audio-badge");

            let (icon_w, icon_h) = kind.icon_size();
            let icon = SymbolicAspectIcon::new(kind.icon_name(), icon_w, icon_h);
            item.append(&icon);

            let label = gtk::Label::builder()
                .label(kind.label_for(lang))
                .single_line_mode(true)
                .valign(gtk::Align::Center)
                .build();
            item.append(&label);

            append_entry(item.upcast_ref(), item_idx);
            item_idx += 1;
        }

        flow.set_visible(total_items > 0);
    }

    fn update_collection_description(&self, description: Option<&str>) {
        let imp = self.imp();
        let trimmed = description.map(str::trim).filter(|s| !s.is_empty());
        let Some(full_text) = trimmed else {
            imp.collection_description_expandable.set(false);
            imp.collection_description_label.set_label("");
            imp.collection_description_label.set_visible(false);
            imp.collection_description_more_label.set_visible(false);
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            imp.collection_description_row.set_tooltip_text(None);
            imp.collection_description_row.set_visible(false);
            self.sync_collection_description_truncation();
            return;
        };

        let preview: String = full_text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        imp.collection_description_label.set_label(&preview);
        imp.collection_description_label.set_visible(true);
        imp.collection_description_more_label
            .set_label(am_core::tr("More"));
        imp.collection_description_row.set_visible(true);
        self.sync_collection_description_truncation();

        let win_weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(win) = win_weak.upgrade() {
                win.sync_collection_description_truncation();
            }
        });
    }

    // Re-evaluate the full text on viewport or content changes so a wider window
    // restores the preview. Keep the artists and audio badges reachable even
    // when a long list cannot fit between a single-line title and the actions.
    fn fit_collection_header(&self, width: i32) {
        if width <= 0 {
            return;
        }
        let imp = self.imp();
        let info = &imp.collection_info_scroll;
        let column = &imp.collection_meta_column;
        let height = imp.collection_artwork.height_request();
        info.set_max_content_height(-1);
        info.set_vscrollbar_policy(gtk::PolicyType::External);
        for (title_lines, desc_lines, gap) in [(2, 2, 6), (2, 1, 3), (1, 2, 6), (1, 1, 2)] {
            imp.collection_title_label.set_lines(title_lines);
            imp.collection_description_label.set_lines(desc_lines);
            column.set_spacing(gap);
            if column.measure(gtk::Orientation::Vertical, width).1 <= height {
                return;
            }
        }
        let overflow = column.measure(gtk::Orientation::Vertical, width).1 - height;
        let rows = info.measure(gtk::Orientation::Vertical, width).1;
        info.set_max_content_height((rows - overflow).max(1));
        info.set_vscrollbar_policy(gtk::PolicyType::Automatic);
    }

    pub(crate) fn sync_collection_description_truncation(&self) {
        let imp = self.imp();
        self.fit_collection_header(imp.collection_meta_column.width());
        if !imp.collection_description_row.get_visible() {
            imp.collection_description_expandable.set(false);
            imp.collection_description_more_label.set_visible(false);
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            return;
        }
        let preview = imp.collection_description_label.label();
        if preview.is_empty() {
            imp.collection_description_expandable.set(false);
            imp.collection_description_more_label.set_visible(false);
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            return;
        }

        let avail_w = imp
            .collection_meta_column
            .width()
            .max(imp.collection_description_label.width());
        let preview_truncated = if avail_w > 24 {
            let layout = imp
                .collection_description_label
                .create_pango_layout(Some(preview.as_str()));
            layout.set_width(avail_w * gtk::pango::SCALE);
            layout.set_wrap(gtk::pango::WrapMode::WordChar);
            layout.line_count() > imp.collection_description_label.lines()
        } else {
            preview.chars().count() > 110
                || imp
                    .current_collection_description
                    .borrow()
                    .as_deref()
                    .is_some_and(|s| s.contains('\n'))
        };

        imp.collection_description_expandable.set(preview_truncated);
        imp.collection_description_more_label
            .set_visible(preview_truncated);
        if preview_truncated {
            imp.collection_description_row
                .add_css_class("is-expandable");
            imp.collection_description_row
                .set_cursor_from_name(Some("pointer"));
            imp.collection_description_row
                .set_tooltip_text(Some(am_core::tr("More")));
        } else {
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            imp.collection_description_row.set_tooltip_text(None);
        }
    }

    pub(crate) fn build_long_text_dialog(
        &self,
        title: &str,
        subtitle: Option<&str>,
        full_text: &str,
    ) -> adw::Dialog {
        let win_h = self.height().max(520);
        let target_w = (self.width() - 48).clamp(320, 540);
        let max_dialog_h = ((f64::from(win_h) * 0.70).round() as i32).clamp(260, 560);

        let dialog = adw::Dialog::builder().content_width(target_w).build();
        dialog.add_css_class("hesper-description-dialog");
        dialog.add_css_class("hesper-m3-dialog");

        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.add_css_class("hesper-dialog-sheet-content");

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let title_col = gtk::Box::new(gtk::Orientation::Vertical, 3);
        title_col.set_hexpand(true);
        let title_lbl = gtk::Label::builder()
            .label(title)
            .tooltip_text(title)
            .width_chars(1)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .lines(2)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .build();
        title_lbl.add_css_class("hesper-dialog-title");
        title_col.append(&title_lbl);
        if let Some(sub) = subtitle.map(str::trim).filter(|s| !s.is_empty()) {
            let sub_lbl = gtk::Label::builder()
                .label(sub)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            sub_lbl.add_css_class("hesper-dialog-subtitle");
            title_col.append(&sub_lbl);
        }
        header.append(&title_col);

        let close_btn = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(am_core::tr("Close"))
            .valign(gtk::Align::Start)
            .focus_on_click(false)
            .build();
        close_btn.add_css_class("flat");
        close_btn.add_css_class("circular");
        close_btn.add_css_class("hesper-dialog-close-btn");
        let dialog_weak = dialog.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(d) = dialog_weak.upgrade() {
                d.close();
            }
        });
        header.append(&close_btn);
        root.append(&header);

        let body_lbl = gtk::Label::builder()
            .label(full_text)
            .xalign(0.0)
            .yalign(0.0)
            .valign(gtk::Align::Start)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .margin_end(12)
            .margin_top(2)
            .margin_bottom(2)
            .selectable(true)
            .build();
        body_lbl.add_css_class("hesper-dialog-body");

        // Album dialogs add a subtitle and can wrap their title. Reserve the
        // measured header, 24px sheet padding and 12px gap before capping the body.
        let content_width = target_w - 48;
        let header_h = header.measure(gtk::Orientation::Vertical, content_width).0;
        let viewport = gtk::Viewport::builder()
            .scroll_to_focus(false)
            .child(&body_lbl)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height((max_dialog_h - 48 - 12 - header_h).max(120))
            .overlay_scrolling(true)
            .hexpand(true)
            .child(&viewport)
            .build();
        root.append(&scroll);

        dialog.set_child(Some(&root));
        dialog.set_focus(Some(&close_btn));
        dialog
    }

    pub(crate) fn build_collection_description_dialog(&self) -> Option<adw::Dialog> {
        let imp = self.imp();
        let full_text = imp
            .current_collection_description
            .borrow()
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let title = imp.collection_title_label.label().to_string();
        let subtitle = imp.collection_subtitle_label.label().to_string();
        Some(self.build_long_text_dialog(&title, Some(&subtitle), &full_text))
    }

    fn present_collection_description_dialog(&self) {
        if let Some(dialog) = self.build_collection_description_dialog() {
            dialog.present(Some(self));
        }
    }

    fn set_collection_artist_links(&self, col: &CollectionViewModel) -> bool {
        let links = &self.imp().collection_artist_links;
        clear_flow_box(links);
        if let Some(album) = &col.album {
            for (index, artist) in album.artists.iter().enumerate() {
                let separator = match album.artists.len() - index {
                    1 => "",
                    2 => " & ",
                    _ => ", ",
                };
                let fallback = if album.artists.len() == 1 {
                    &col.subtitle
                } else {
                    &artist.id
                };
                self.append_collection_artist_link(
                    artist.label(fallback),
                    separator,
                    artist.open(fallback),
                );
            }
            if album.artists.is_empty()
                && let Some(track) = col.tracks.first()
            {
                self.append_collection_artist_link(
                    &col.subtitle,
                    "",
                    UiAction::OpenTrackRelated {
                        track_id: track.track_id.clone(),
                        kind: SearchResultKind::Artist,
                        title: col.subtitle.clone(),
                        artist: col.subtitle.clone(),
                    },
                );
            }
        }
        let has_links = links.first_child().is_some();
        links.set_visible(has_links);
        has_links
    }

    fn append_collection_artist_link(&self, title: &str, separator: &str, action: UiAction) {
        let label = gtk::Label::builder()
            .label(title)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let button = gtk::Button::builder()
            .child(&label)
            .focus_on_click(false)
            .css_classes(["flat", "hesper-album-artist"])
            .tooltip_text(title)
            .build();
        let weak = self.downgrade();
        button.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade() {
                win.emit_action(action.clone());
            }
        });
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.append(&button);
        if !separator.is_empty() {
            row.append(&gtk::Label::new(Some(separator)));
        }
        let links = &self.imp().collection_artist_links;
        links.insert(&row, -1);
        if let Some(child) = row.parent().and_downcast::<gtk::FlowBoxChild>() {
            child.set_focusable(false);
        }
    }

    fn set_collection_footer(&self, col: &CollectionViewModel) {
        let imp = self.imp();
        let album = col.album.as_ref();
        let release_date = album.and_then(|album| album.release_date.as_deref());
        let copyright = album.and_then(|album| album.copyright.as_deref());
        let track_count = album
            .and_then(|album| album.track_count)
            .map_or(col.tracks.len(), |count| count as usize);
        let duration_ms = col.tracks.iter().try_fold(0_u64, |total, track| {
            (track.duration_ms > 0).then(|| total.saturating_add(track.duration_ms))
        });
        let mut summary = am_core::format_song_count(track_count);
        if track_count == col.tracks.len()
            && let Some(duration_ms) = duration_ms.filter(|&duration| duration > 0)
        {
            summary.push_str(" · ");
            summary.push_str(&format_duration_ms(duration_ms));
        }
        let metadata = [
            release_date,
            (track_count != 0).then_some(summary.as_str()),
            copyright,
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
        imp.collection_footer_meta.set_label(&metadata);
        imp.collection_footer_meta.set_visible(!metadata.is_empty());
        let complete = album.and_then(|album| album.complete_album_id.clone());
        imp.collection_complete_btn.set_visible(complete.is_some());
        *imp.collection_complete_album.borrow_mut() = complete;
    }

    pub fn set_album_in_library(&self, album_id: &str, in_library: bool) {
        let imp = self.imp();
        if imp.current_collection_id.borrow().as_deref() == Some(album_id) {
            Self::sync_album_library_button(&imp.collection_library_btn, in_library);
        }
        if imp
            .current_artist_latest_album
            .borrow()
            .as_ref()
            .is_some_and(|album| album.id == album_id)
        {
            Self::sync_album_library_button(&imp.artist_latest_library_btn, in_library);
        }
    }

    fn sync_album_library_button(button: &gtk::Button, in_library: bool) {
        button.set_icon_name(if in_library {
            "object-select-symbolic"
        } else {
            "list-add-symbolic"
        });
        button.set_tooltip_text(Some(if in_library {
            "Remove Album from Library"
        } else {
            "Add Album to Library"
        }));
        if in_library {
            button.add_css_class("is-in-library");
        } else {
            button.remove_css_class("is-in-library");
        }
    }

    fn sync_playlist_library_button(button: &gtk::Button, in_library: bool, can_remove: bool) {
        button.set_icon_name(if in_library {
            "object-select-symbolic"
        } else {
            "list-add-symbolic"
        });
        button.set_tooltip_text(Some(if in_library {
            "Remove Playlist from Library"
        } else {
            "Add Playlist to Library"
        }));
        if in_library {
            button.add_css_class("is-in-library");
            button.set_sensitive(can_remove);
        } else {
            button.remove_css_class("is-in-library");
        }
    }

    fn emit_album_library_action(&self, button: &gtk::Button, album_id: String) {
        self.emit_action(if button.has_css_class("is-in-library") {
            UiAction::RemoveAlbumFromLibrary { album_id }
        } else {
            UiAction::AddAlbumToLibrary { album_id }
        });
    }

    fn sync_artist_highlights_layout(&self, width: i32) {
        let imp = self.imp();
        let songs = &imp.artist_top_songs_list;
        let columns = match width {
            ARTIST_TOP_SONGS_WIDE_PX.. => 3,
            ARTIST_TOP_SONGS_TWO_COLUMNS_MIN_PX.. => 2,
            _ => 1,
        };
        let child_count = songs.observe_children().n_items() as usize;
        let min_columns = if columns == 2 && child_count > 1 {
            2
        } else {
            1
        };
        if songs.max_children_per_line() != columns {
            songs.set_max_children_per_line(columns);
        }
        if songs.min_children_per_line() != min_columns {
            songs.set_min_children_per_line(min_columns);
        }
        if child_count > 0 {
            // 窄屏 2 列时若为奇数首（如 9 首），隐藏最后 1 首呈现工整的 2×4（8 首），避免右下角缺角。
            let visible_count = if columns == 2 && child_count > 1 && child_count % 2 == 1 {
                child_count - 1
            } else {
                child_count
            };
            for index in 0..child_count {
                let Some(child) = songs.child_at_index(index as i32) else {
                    continue;
                };
                let visible = index < visible_count;
                if child.get_visible() != visible {
                    child.set_visible(visible);
                }
                if visible && index + columns as usize >= visible_count {
                    child.add_css_class("hesper-artist-top-songs-last-row");
                } else {
                    child.remove_css_class("hesper-artist-top-songs-last-row");
                }
            }
        }

        let grid = &imp.artist_highlights;
        let wide = width >= ARTIST_HIGHLIGHTS_SIDE_BY_SIDE_PX
            && imp.artist_latest_release_section.get_visible()
            && imp.artist_top_songs_section.get_visible();
        let layout = grid
            .layout_manager()
            .expect("artist highlights grid layout");
        let top_cell = layout
            .layout_child(&*imp.artist_top_songs_section)
            .downcast::<gtk::GridLayoutChild>()
            .expect("top songs grid layout");
        let top_row = i32::from(!wide);
        let latest_width = if wide {
            ((width as f32 * 0.33).round() as i32).clamp(316, 412)
        } else {
            -1
        };
        imp.artist_latest_release_section
            .set_width_request(latest_width);
        if top_cell.row() == top_row {
            return;
        }
        let latest_cell = layout
            .layout_child(&*imp.artist_latest_release_section)
            .downcast::<gtk::GridLayoutChild>()
            .expect("latest release grid layout");
        latest_cell.set_column_span(if wide { 1 } else { 2 });
        top_cell.set_column(if wide { 1 } else { 0 });
        top_cell.set_column_span(if wide { 1 } else { 2 });
        top_cell.set_row(top_row);
    }

    fn current_artist_viewport_size(&self) -> (i32, f64) {
        let imp = self.imp();
        let adj_w = imp.artist_scroll.hadjustment().page_size().round() as i32;
        let width = if adj_w > 1 {
            adj_w
        } else if imp.artist_scroll.width() > 1 {
            imp.artist_scroll.width()
        } else if imp.artist_stack.width() > 1 {
            imp.artist_stack.width()
        } else if imp.content_stack.width() > 1 {
            imp.content_stack.width()
        } else {
            (self.width() - 250).max(480)
        };

        let adj_h = imp.artist_scroll.vadjustment().page_size();
        let height = if adj_h > 1.0 {
            adj_h
        } else if imp.artist_scroll.height() > 1 {
            f64::from(imp.artist_scroll.height())
        } else if imp.artist_stack.height() > 1 {
            f64::from(imp.artist_stack.height())
        } else if imp.content_stack.height() > 1 {
            f64::from(imp.content_stack.height())
        } else {
            f64::from((self.height() - 84).max(ARTIST_HERO_MIN_HEIGHT))
        };
        (width, height)
    }

    fn sync_artist_hero_height(&self, viewport_height: f64) -> bool {
        let hero = &self.imp().artist_hero;
        let height = artist_hero_target_height(viewport_height);
        if hero.height_request() != height {
            hero.set_height_request(height);
            self.sync_artist_scroll();
            true
        } else {
            false
        }
    }

    fn sync_artist_scroll(&self) {
        let imp = self.imp();
        let offset = imp.artist_scroll.vadjustment().value();
        let height = f64::from(imp.artist_hero.height_request().max(ARTIST_HERO_MIN_HEIGHT));
        let progress = (offset / height).clamp(0.0, 1.0);
        let ease = |value: f64| {
            let t = value.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let parallax = (progress * f64::from(ARTIST_HERO_PARALLAX_PX)) as f32;
        for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
            artwork.set_vertical_parallax(parallax, ARTIST_HERO_PARALLAX_PX);
        }
        imp.artist_blurred_artwork
            .set_opacity(ease(progress / 0.68));
        imp.artist_scroll_shade
            .set_opacity(ease((progress - 0.10) / 0.90));
        let controls = 1.0 - ease(progress / 0.88);
        imp.artist_hero_controls.set_opacity(controls);
        imp.artist_hero_controls.set_can_target(controls > 0.0);
        self.sync_content_header_foreground();
    }

    /// Update the artist favorite control when the corresponding result arrives.
    pub fn set_artist_favorite(&self, artist_id: &str, favorite: Option<bool>) {
        let imp = self.imp();
        let catalog_id = self.artist_catalog_id_for_menu(artist_id);
        let favorite = favorite
            .or_else(|| self.artist_favorite_for_menu(artist_id, catalog_id.as_deref(), None));
        if let Some(favorite) = favorite {
            let aliases = imp
                .artist_catalog_mappings
                .borrow()
                .iter()
                .filter(|(_, mapped)| Some(mapped.as_str()) == catalog_id.as_deref())
                .map(|(alias, _)| alias.clone())
                .collect::<Vec<_>>();
            let mut states = imp.artist_favorite_states.borrow_mut();
            states.insert(artist_id.to_owned(), favorite);
            if let Some(catalog_id) = &catalog_id {
                states.insert(catalog_id.clone(), favorite);
            }
            for alias in aliases {
                states.insert(alias, favorite);
            }
        }
        if imp.library_artist_catalog_id.borrow().as_deref() == catalog_id.as_deref()
            && catalog_id.is_some()
        {
            self.set_library_artist_favorite(favorite);
        }
        if imp.current_artist_catalog_id.borrow().as_deref() == catalog_id.as_deref()
            && catalog_id.is_some()
        {
            self.sync_artist_favorite_button(favorite);
        }
        self.refresh_artist_context_menu(artist_id, catalog_id.as_deref());
    }

    pub fn set_artist_favorite_state(
        &self,
        artist_id: &str,
        catalog_id: Option<&str>,
        favorite: Option<bool>,
    ) {
        let imp = self.imp();
        imp.artist_favorite_pending.borrow_mut().remove(artist_id);
        if let Some(catalog_id) = catalog_id {
            imp.artist_favorite_pending.borrow_mut().remove(catalog_id);
        }
        if favorite.is_none() {
            return;
        }
        if let Some(catalog_id) =
            catalog_id.filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        {
            imp.artist_favorite_pending.borrow_mut().remove(catalog_id);
            imp.artist_catalog_mappings
                .borrow_mut()
                .insert(artist_id.to_owned(), catalog_id.to_owned());
        }
        self.set_artist_favorite(artist_id, favorite);
    }

    pub fn clear_artist_menu_state(&self) {
        let imp = self.imp();
        imp.artist_favorite_states.borrow_mut().clear();
        imp.artist_catalog_mappings.borrow_mut().clear();
        imp.artist_favorite_pending.borrow_mut().clear();
        self.sync_artist_favorite_button(None);
        self.set_library_artist_favorite(None);
        self.refresh_artist_context_menu("", None);
    }

    pub(super) fn artist_catalog_id_for_menu(&self, artist_id: &str) -> Option<String> {
        if !artist_id.is_empty() && artist_id.bytes().all(|byte| byte.is_ascii_digit()) {
            Some(artist_id.to_owned())
        } else {
            self.imp()
                .artist_catalog_mappings
                .borrow()
                .get(artist_id)
                .cloned()
        }
    }

    pub(super) fn artist_favorite_for_menu(
        &self,
        artist_id: &str,
        catalog_id: Option<&str>,
        fallback: Option<bool>,
    ) -> Option<bool> {
        let imp = self.imp();
        let mapped = self.artist_catalog_id_for_menu(artist_id);
        let catalog_id = catalog_id.or(mapped.as_deref());
        let states = imp.artist_favorite_states.borrow();
        let favorite = catalog_id
            .and_then(|id| states.get(id))
            .or_else(|| states.get(artist_id))
            .copied();
        drop(states);
        favorite
            .or_else(|| {
                (catalog_id.is_some()
                    && imp.library_artist_catalog_id.borrow().as_deref() == catalog_id)
                    .then(|| imp.library_artist_is_favorite.get())
                    .flatten()
            })
            .or_else(|| {
                (catalog_id.is_some()
                    && imp.current_artist_catalog_id.borrow().as_deref() == catalog_id)
                    .then(|| imp.current_artist_favorite.get())
                    .flatten()
            })
            .or(fallback)
    }

    pub(super) fn ensure_artist_favorite_state(&self, artist_id: &str, catalog_id: Option<&str>) {
        let imp = self.imp();
        if !imp.signed_in.get() || artist_id.is_empty() || artist_id.contains(['/', '?', '#']) {
            return;
        }
        let catalog_id = catalog_id
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
            .map(ToOwned::to_owned)
            .or_else(|| self.artist_catalog_id_for_menu(artist_id));
        if let Some(catalog_id) = &catalog_id {
            imp.artist_catalog_mappings
                .borrow_mut()
                .insert(artist_id.to_owned(), catalog_id.clone());
        }
        if self
            .artist_favorite_for_menu(artist_id, catalog_id.as_deref(), None)
            .is_some()
            || (catalog_id.is_none() && !artist_id.starts_with("r."))
        {
            return;
        }
        let key = catalog_id.as_deref().unwrap_or(artist_id).to_owned();
        if !imp.artist_favorite_pending.borrow_mut().insert(key) {
            return;
        }
        self.emit_action(UiAction::LoadArtistFavorite {
            artist_id: artist_id.to_owned(),
            catalog_id,
        });
    }

    fn sync_artist_favorite_button(&self, favorite: Option<bool>) {
        let imp = self.imp();
        imp.current_artist_favorite.set(favorite);
        let selected = favorite == Some(true);
        imp.artist_favorite_icon.set_icon_name(Some(if selected {
            "starred-symbolic"
        } else {
            "hesper-artist-star-outline-symbolic"
        }));
        if selected {
            imp.artist_favorite_btn.add_css_class("is-favorited");
        } else {
            imp.artist_favorite_btn.remove_css_class("is-favorited");
        }
        imp.artist_favorite_btn.set_sensitive(favorite.is_some());
        imp.artist_favorite_btn.set_tooltip_text(Some(if selected {
            am_core::tr("Unfavorite Artist")
        } else {
            am_core::tr("Favorite Artist")
        }));
    }

    fn artist_action_button(
        &self,
        icon_name: &str,
        label: &'static str,
        style: &str,
    ) -> gtk::Button {
        let label = am_core::tr(label);
        let contents = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(16);
        contents.append(&icon);
        contents.append(&gtk::Label::new(Some(label)));
        let button = gtk::Button::builder()
            .child(&contents)
            .tooltip_text(label)
            .focus_on_click(false)
            .build();
        button.add_css_class("pill");
        button.add_css_class(style);
        button
    }

    fn present_artist_top_songs(&self) {
        if !self.is_browsing_page(&SidebarPage::Artist)
            || self.imp().current_artist_top_songs.borrow().is_empty()
        {
            return;
        }
        self.push_nav_history(SidebarPage::Artist);
        self.show_artist_top_songs();
    }

    fn show_artist_top_songs(&self) {
        let imp = self.imp();
        let Some(artist_id) = imp.current_artist_id.borrow().clone() else {
            return;
        };
        let artist_name = imp.artist_title_label.label().to_string();
        if imp.artist_top_songs_page.borrow().is_none() {
            let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
            page.add_css_class("hesper-artist-surface");

            let scroll = gtk::ScrolledWindow::builder()
                .vexpand(true)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .build();
            let weak_scroll = self.downgrade();
            scroll.vadjustment().connect_value_changed(move |_| {
                if let Some(win) = weak_scroll.upgrade() {
                    win.sync_content_header_foreground();
                }
            });
            let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
            content.set_margin_top(56);
            content.set_margin_bottom(24);
            content.set_margin_start(TRACK_TABLE_LIST_MARGIN_START);
            content.set_margin_end(TRACK_TABLE_LIST_MARGIN_END);

            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 16);
            heading.set_margin_start(TRACK_TABLE_DIVIDER_START_IN_ROW);
            heading.set_margin_end(TRACK_TABLE_DIVIDER_END_IN_ROW);
            let title_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
            title_box.set_hexpand(true);
            let title = gtk::Label::new(Some(am_core::tr("Top Songs")));
            title.set_xalign(0.0);
            title.add_css_class("title-1");
            let subtitle = gtk::Label::new(Some(&artist_name));
            subtitle.set_xalign(0.0);
            subtitle.add_css_class("dim-label");
            title_box.append(&title);
            title_box.append(&subtitle);
            *imp.artist_top_songs_artist_label.borrow_mut() = Some(subtitle);
            heading.append(&title_box);

            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            actions.set_valign(gtk::Align::Center);
            for (icon, label, style, shuffle) in [
                (
                    "media-playback-start-symbolic",
                    "Play",
                    "suggested-action",
                    false,
                ),
                ("media-playlist-shuffle-symbolic", "Shuffle", "flat", true),
            ] {
                let button = self.artist_action_button(icon, label, style);
                let weak = self.downgrade();
                button.connect_clicked(move |_| {
                    if let Some(win) = weak.upgrade()
                        && let Some(artist_id) = win.imp().current_artist_id.borrow().clone()
                    {
                        win.emit_action(UiAction::PlayArtistTopSongsPage {
                            artist_id,
                            request: win.imp().artist_top_songs_request.get(),
                            shuffle,
                            track_index: None,
                        });
                    }
                });
                actions.append(&button);
            }
            heading.append(&actions);
            content.append(&heading);

            let status = gtk::Label::builder().wrap(true).xalign(0.0).build();
            status.set_margin_start(TRACK_TABLE_DIVIDER_START_IN_ROW);
            status.set_margin_end(TRACK_TABLE_DIVIDER_END_IN_ROW);
            status.add_css_class("dim-label");
            content.append(&status);
            let table = gtk::ListBox::new();
            table.set_selection_mode(gtk::SelectionMode::None);
            table.add_css_class("hesper-track-table");
            scroll.set_child(Some(&content));
            content.append(&table);
            page.append(&scroll);
            imp.content_stack.add_named(&page, Some("artist_top_songs"));
            *imp.artist_top_songs_page.borrow_mut() = Some(page);
            *imp.artist_top_songs_scroll.borrow_mut() = Some(scroll);
            *imp.artist_top_songs_table.borrow_mut() = Some(table);
            *imp.artist_top_songs_actions.borrow_mut() = Some(actions);
            *imp.artist_top_songs_status.borrow_mut() = Some(status);
        }

        if let Some(scroll) = imp.artist_top_songs_scroll.borrow().as_ref() {
            scroll.vadjustment().set_value(0.0);
        }

        if let Some(label) = imp.artist_top_songs_artist_label.borrow().as_ref() {
            label.set_label(&artist_name);
        }
        *imp.current_page.borrow_mut() = SidebarPage::ArtistTopSongs;
        imp.content_nav_page.set_title(am_core::tr("Top Songs"));
        imp.header_title.set_subtitle(&artist_name);
        switch_stack_page(&imp.content_stack, "artist_top_songs", 200);
        self.sync_sidebar_selection(&SidebarPage::ArtistTopSongs);
        self.close_navigation_drawer();
        self.sync_content_header();

        let request = imp.artist_top_songs_request.get().wrapping_add(1);
        imp.artist_top_songs_request.set(request);
        self.render_artist_top_songs(&artist_id, request, &[], Some("Loading top songs…"));
        if let Some(catalog_id) = imp.current_artist_catalog_id.borrow().clone() {
            self.emit_action(UiAction::LoadArtistTopSongs {
                artist_id,
                artist_name,
                catalog_id,
                request,
            });
        } else {
            self.set_artist_top_songs(&artist_id, request, None);
        }
    }

    pub fn set_artist_top_songs(
        &self,
        artist_id: &str,
        request: u64,
        tracks: Option<&[TrackListItem]>,
    ) -> bool {
        let imp = self.imp();
        if imp.artist_top_songs_request.get() != request
            || imp.current_artist_id.borrow().as_deref() != Some(artist_id)
        {
            return false;
        }
        let status = match tracks {
            None => Some("Top songs could not be loaded."),
            Some([]) => Some("No top songs available."),
            Some(_) => None,
        };
        self.render_artist_top_songs(artist_id, request, tracks.unwrap_or_default(), status);
        true
    }

    fn render_artist_top_songs(
        &self,
        artist_id: &str,
        request: u64,
        tracks: &[TrackListItem],
        status: Option<&'static str>,
    ) {
        let imp = self.imp();
        if let Some(actions) = imp.artist_top_songs_actions.borrow().as_ref() {
            actions.set_sensitive(!tracks.is_empty());
        }
        if let Some(label) = imp.artist_top_songs_status.borrow().as_ref() {
            label.set_visible(status.is_some());
            label.set_label(status.map(am_core::tr).unwrap_or_default());
        }
        if let Some(table) = imp.artist_top_songs_table.borrow().as_ref() {
            clear_list_box(table);
            self.prune_dead_thumb_slots();
            self.prune_track_table_widgets();
            self.prune_dead_track_row_refs();
            if !tracks.is_empty() {
                self.append_artist_top_songs_header(table);
            }
            for (track_index, track) in tracks.iter().enumerate() {
                table.append(&self.build_track_table_row(
                    track.into(),
                    TrackTableLayout::ArtistTopSongs,
                    UiAction::PlayArtistTopSongsPage {
                        artist_id: artist_id.to_owned(),
                        request,
                        shuffle: false,
                        track_index: Some(track_index),
                    },
                ));
            }
        }
    }

    /// 更新专辑/歌单详情视图（点播列表内任一曲目自动将该合集余曲加入队列）。
    ///
    /// 对大歌单采用首屏同步挂载（36 行）+ 滚动按需增量挂载（每批 36 行），彻底消除冷进入时的主线程空转与掉帧。
    pub fn set_collection(&self, collection: Option<&CollectionViewModel>) {
        let imp = self.imp();
        let render_gen = imp.collection_render_gen.get().wrapping_add(1);
        imp.collection_render_gen.set(render_gen);
        *imp.collection_pending_rows.borrow_mut() = None;
        imp.collection_library_btn.set_sensitive(true);
        clear_list_box(&imp.collection_tracks_list);
        self.prune_dead_thumb_slots();
        self.prune_track_table_widgets();
        self.prune_dead_track_row_refs();

        let Some(col) = collection else {
            *imp.current_collection_id.borrow_mut() = None;
            imp.current_collection_is_playlist.set(false);
            imp.current_collection_in_library.set(false);
            imp.current_collection_can_edit.set(None);
            imp.current_collection_can_delete.set(None);
            *imp.current_collection_catalog_id.borrow_mut() = None;
            *imp.current_collection_description.borrow_mut() = None;
            imp.current_collection_is_favorite_songs.set(false);
            imp.collection_library_btn.set_visible(false);
            imp.collection_more_btn.set_visible(false);
            self.update_collection_description(None);
            imp.collection_subtitle_label.set_visible(false);
            *imp.current_collection_meta_items.borrow_mut() = (Vec::new(), Vec::new());
            clear_flow_box(&imp.collection_metadata_flow);
            imp.collection_metadata_flow.set_visible(false);
            self.bind_static_artwork_url(&imp.collection_artwork, None);
            imp.collection_play_all_btn.set_sensitive(false);
            imp.collection_shuffle_btn.set_sensitive(false);
            imp.collection_queue_all_btn.set_sensitive(false);
            switch_stack_page(&imp.collection_stack, "empty", 0);
            return;
        };

        if imp.current_collection_id.borrow().as_deref() != Some(col.id.as_str()) {
            imp.collection_scroll.vadjustment().set_value(0.0);
        }
        *imp.current_collection_id.borrow_mut() = Some(col.id.clone());
        imp.current_collection_is_playlist.set(col.album.is_none());
        imp.current_collection_in_library.set(
            col.id.starts_with("l.")
                || col.id.starts_with("p.")
                || col.album.as_ref().is_some_and(|a| a.in_library),
        );
        imp.current_collection_can_edit.set(col.can_edit);
        imp.current_collection_can_delete.set(col.can_delete);
        *imp.current_collection_catalog_id.borrow_mut() = col.catalog_id.clone();
        *imp.current_collection_description.borrow_mut() = col.description.clone();
        if col.album.is_none() {
            let mut updated = false;
            if let Some(entry) = imp
                .sidebar_playlists
                .borrow_mut()
                .iter_mut()
                .find(|item| item.id == col.id)
            {
                if col.can_edit.is_some() && entry.can_edit != col.can_edit {
                    entry.can_edit = col.can_edit;
                    updated = true;
                }
                if col.can_delete.is_some() && entry.can_delete != col.can_delete {
                    entry.can_delete = col.can_delete;
                    updated = true;
                }
                if col.catalog_id.is_some() && entry.catalog_id != col.catalog_id {
                    entry.catalog_id.clone_from(&col.catalog_id);
                    updated = true;
                }
            }
            if updated {
                self.refresh_track_menu_playlists();
            }
        }
        let is_fav_playlist = col.is_favorite_songs
            || imp.favorite_playlist_id.borrow().as_deref() == Some(col.id.as_str())
            || matches!(
                col.title.trim().to_ascii_lowercase().as_str(),
                "favorite songs" | "favourite songs" | "喜爱歌曲" | "喜爱的歌曲" | "喜愛的歌曲"
            );
        imp.current_collection_is_favorite_songs
            .set(is_fav_playlist);
        imp.collection_more_btn.set_visible(false);
        self.bind_static_artwork_url(&imp.collection_artwork, col.artwork_url.as_deref());
        let display_title = if is_fav_playlist {
            am_core::tr("Favorite Songs")
        } else {
            col.title.as_str()
        };
        imp.collection_title_label.set_label(display_title);
        imp.collection_title_label
            .set_tooltip_text(Some(display_title));
        self.set_collection_header(col);
        self.set_collection_footer(col);

        let has_tracks = !col.tracks.is_empty();
        imp.collection_play_all_btn.set_sensitive(has_tracks);
        imp.collection_shuffle_btn.set_sensitive(has_tracks);
        imp.collection_queue_all_btn.set_sensitive(has_tracks);

        let album_number_width = col.album.as_ref().map(|_| {
            let max_number = col
                .tracks
                .iter()
                .enumerate()
                .map(|(idx, track)| album_track_number(track, idx))
                .max()
                .unwrap_or_default();
            self.album_number_width(max_number)
        });
        if has_tracks {
            if let Some(width) = album_number_width {
                self.append_album_track_table_header(&imp.collection_tracks_list, width);
            } else {
                self.append_track_table_header(&imp.collection_tracks_list);
            }
        }
        let initial_end = col.tracks.len().min(COLLECTION_INITIAL_BATCH);
        for (idx, track) in col.tracks[..initial_end].iter().enumerate() {
            let row = self.build_track_table_row(
                track.into(),
                album_number_width.map_or(TrackTableLayout::Songs, |width| {
                    TrackTableLayout::Album {
                        number: album_track_number(track, idx),
                        width,
                    }
                }),
                UiAction::PlayCollectionTrack {
                    collection_id: col.id.clone(),
                    track_index: idx,
                },
            );
            imp.collection_tracks_list.append(&row);
        }
        if col.tracks.len() > initial_end {
            *imp.collection_pending_rows.borrow_mut() = Some(CollectionPendingRows {
                collection_id: col.id.clone(),
                album_number_width,
                tracks: col.tracks.clone(),
                base_index: 0,
                next_index: initial_end,
            });
        }
        switch_stack_page(&imp.collection_stack, "loaded", 140);
    }

    /// Append a fetched collection page without clearing mounted rows or moving
    /// the collection scroll position. The existing idle batcher still mounts
    /// rows in fixed-size groups.
    pub fn append_collection_tracks(
        &self,
        collection_id: &str,
        start_index: usize,
        tracks: &[TrackListItem],
    ) {
        let imp = self.imp();
        if imp.current_collection_id.borrow().as_deref() != Some(collection_id) {
            return;
        }
        if tracks.is_empty() {
            return;
        }
        let mapped_start = imp
            .collection_pending_rows
            .borrow()
            .as_ref()
            .filter(|pending| pending.collection_id == collection_id)
            .map_or(start_index, |pending| {
                pending.base_index + pending.tracks.len()
            });
        if mapped_start != start_index {
            return;
        }
        let album_number_width = if imp.current_collection_is_playlist.get() {
            None
        } else {
            let max_number = tracks
                .iter()
                .enumerate()
                .map(|(offset, track)| album_track_number(track, start_index + offset))
                .max()
                .unwrap_or_default();
            Some(self.album_number_width(max_number))
        };
        {
            let mut pending = imp.collection_pending_rows.borrow_mut();
            if let Some(pending) = pending.as_mut()
                && pending.collection_id == collection_id
                && pending.base_index + pending.tracks.len() == start_index
            {
                pending.tracks.extend_from_slice(tracks);
            } else {
                if imp.collection_tracks_list.first_child().is_none() {
                    if let Some(width) = album_number_width {
                        self.append_album_track_table_header(&imp.collection_tracks_list, width);
                    } else {
                        self.append_track_table_header(&imp.collection_tracks_list);
                    }
                }
                *pending = Some(CollectionPendingRows {
                    collection_id: collection_id.to_owned(),
                    album_number_width,
                    tracks: tracks.to_vec(),
                    base_index: start_index,
                    next_index: 0,
                });
            }
        }
        self.schedule_collection_rows_append();
    }

    fn schedule_collection_rows_append(&self) {
        let imp = self.imp();
        if imp.collection_pending_rows.borrow().is_none()
            || imp.collection_append_queued.replace(true)
        {
            return;
        }
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(win) = weak.upgrade() {
                win.imp().collection_append_queued.set(false);
                win.maybe_append_collection_rows();
            }
        });
    }

    fn maybe_append_collection_rows(&self) -> usize {
        let imp = self.imp();
        if imp.collection_pending_rows.borrow().is_none() {
            return 0;
        }
        let adj = imp.collection_scroll.vadjustment();
        if adj.page_size() <= 0.0
            || adj.upper() - (adj.value() + adj.page_size()) > TRACK_SCROLL_PREFETCH_PX
        {
            return 0;
        }
        self.append_next_collection_rows_batch()
    }

    fn append_next_collection_rows_batch(&self) -> usize {
        let imp = self.imp();
        let (collection_id, album_number_width, base_index, start_idx, batch) = {
            let mut slot = imp.collection_pending_rows.borrow_mut();
            let Some(pending) = slot.as_mut() else {
                return 0;
            };
            let start = pending.next_index;
            let end = (start + COLLECTION_SCROLL_BATCH).min(pending.tracks.len());
            let batch = pending.tracks[start..end].to_vec();
            pending.next_index = end;
            let cid = pending.collection_id.clone();
            let width = pending.album_number_width;
            let base_index = pending.base_index;
            if pending.next_index >= pending.tracks.len() {
                *slot = None;
            }
            (cid, width, base_index, start, batch)
        };
        let list = &imp.collection_tracks_list;
        for (offset, track) in batch.iter().enumerate() {
            let global_idx = base_index + start_idx + offset;
            let row = self.build_track_table_row(
                track.into(),
                album_number_width.map_or(TrackTableLayout::Songs, |width| {
                    TrackTableLayout::Album {
                        number: album_track_number(track, global_idx),
                        width,
                    }
                }),
                UiAction::PlayCollectionTrack {
                    collection_id: collection_id.clone(),
                    track_index: global_idx,
                },
            );
            list.append(&row);
        }
        batch.len()
    }

    fn enqueue_library_track_rows(&self, list: &gtk::ListBox, items: &[SearchResultItem]) {
        let imp = self.imp();
        {
            let mut pending = imp.library_songs_pending_rows.borrow_mut();
            pending.extend(items.iter().cloned());
        }
        let existing_rows = list.observe_children().n_items();
        if existing_rows == 0 {
            self.append_next_library_songs_batch(COLLECTION_INITIAL_BATCH);
        } else {
            self.maybe_append_library_songs_rows();
        }
    }

    pub(super) fn has_pending_library_songs_rows(&self) -> bool {
        !self.imp().library_songs_pending_rows.borrow().is_empty()
    }

    pub(super) fn maybe_append_library_songs_rows(&self) -> usize {
        let imp = self.imp();
        if imp.library_songs_pending_rows.borrow().is_empty() {
            return 0;
        }
        let adj = imp.library_songs_scroll.vadjustment();
        if adj.page_size() <= 0.0
            || adj.upper() - (adj.value() + adj.page_size()) > TRACK_SCROLL_PREFETCH_PX
        {
            return 0;
        }
        self.append_next_library_songs_batch(COLLECTION_SCROLL_BATCH)
    }

    fn append_next_library_songs_batch(&self, limit: usize) -> usize {
        let imp = self.imp();
        let batch: Vec<SearchResultItem> = {
            let mut pending = imp.library_songs_pending_rows.borrow_mut();
            let count = pending.len().min(limit);
            pending.drain(..count).collect()
        };
        if batch.is_empty() {
            return 0;
        }
        self.append_library_track_rows(&imp.library_songs_list, &batch);
        batch.len()
    }

    /// 设置集合详情空状态文案（用于「喜爱歌曲」缺省等优雅占位，严禁复用全局无选中文案）。
    pub fn set_collection_empty_state(&self, icon_name: &str, title: &str, description: &str) {
        let imp = self.imp();
        *imp.current_collection_id.borrow_mut() = None;
        self.bind_static_artwork_url(&imp.collection_artwork, None);
        imp.collection_empty_status.set_icon_name(Some(icon_name));
        imp.collection_empty_status.set_title(title);
        imp.collection_empty_status
            .set_description(Some(description));
        imp.collection_stack.set_visible_child_name("empty");
    }

    /// 绑定并展示已加载的专辑/歌单详情页，按 `target_page` 维护导航返回栈与侧边栏选中态。
    pub fn present_loaded_collection(&self, col: &CollectionViewModel, target_page: SidebarPage) {
        let imp = self.imp();
        self.set_collection(Some(col));
        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        match &target_page {
            SidebarPage::Collection => {
                if prev != SidebarPage::Collection {
                    self.push_nav_history(prev);
                }
            }
            SidebarPage::PlaylistsFavorites | SidebarPage::UserPlaylist(_) => {
                *imp.last_browse_page.borrow_mut() = target_page.clone();
            }
            _ => {}
        }
        *imp.current_page.borrow_mut() = target_page.clone();
        imp.content_stack.set_visible_child_name("collection");
        imp.content_nav_page.set_title(&col.title);
        imp.header_title.set_subtitle(&col.subtitle);
        self.sync_sidebar_selection(&target_page);
        self.close_navigation_drawer();
        self.sync_content_header();
        if !imp.suppress_page_persist.get()
            && let Some(key) = target_page.persist_key()
        {
            self.emit_action(UiAction::PersistLastPage(key.to_string()));
        }
    }

    /// 更新艺人详情页（资料库内专辑 + 热门歌曲 + Catalog 专辑 + 单曲）。
    pub fn set_artist_detail(&self, detail: Option<&ArtistDetailViewModel>) {
        let imp = self.imp();
        imp.loaded_artist_history_id
            .set(detail.and(imp.current_detail.get()));
        clear_box_children(imp.artist_library_albums_grid.upcast_ref());
        clear_flow_box(&imp.artist_top_songs_list);
        clear_box_children(imp.artist_catalog_albums_grid.upcast_ref());
        clear_box_children(imp.artist_singles_grid.upcast_ref());
        clear_box_children(imp.artist_appears_on_grid.upcast_ref());
        self.prune_dead_thumb_slots();
        self.set_artist_latest_release(detail);

        let Some(artist) = detail else {
            *imp.current_artist_id.borrow_mut() = None;
            *imp.current_artist_catalog_id.borrow_mut() = None;
            imp.current_artist_bio.borrow_mut().take();
            imp.current_artist_top_songs.borrow_mut().clear();
            self.bind_static_artwork_url(&imp.artist_artwork, None);
            self.bind_static_artwork_url(&imp.artist_blurred_artwork, None);
            imp.artist_play_btn.set_sensitive(false);
            self.sync_artist_favorite_button(None);
            imp.artist_stack.set_visible_child_name("empty");
            return;
        };

        if imp.current_artist_id.borrow().as_deref() != Some(artist.id.as_str()) {
            imp.artist_scroll.vadjustment().set_value(0.0);
        }
        let (viewport_w, viewport_h) = self.current_artist_viewport_size();
        self.sync_artist_hero_height(viewport_h);
        self.sync_artist_scroll();
        *imp.current_artist_id.borrow_mut() = Some(artist.id.clone());
        let catalog_id = artist.catalog_id.as_ref().or_else(|| {
            (!artist.id.is_empty() && artist.id.bytes().all(|byte| byte.is_ascii_digit()))
                .then_some(&artist.id)
        });
        if imp.current_artist_catalog_id.borrow().as_ref() != catalog_id {
            self.sync_artist_favorite_button(None);
        }
        *imp.current_artist_catalog_id.borrow_mut() = catalog_id.cloned();
        *imp.current_artist_bio.borrow_mut() = artist.biography.clone();
        imp.current_artist_top_songs
            .replace(artist.top_songs.clone());
        let focal_y = artist
            .artwork_focal_y_permille
            .map_or(ARTIST_HERO_DEFAULT_FOCAL_Y, |permille| {
                (f32::from(permille.min(1000)) / 1000.0).clamp(0.0, 1.0)
            });
        for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
            artwork.set_vertical_focal_point(focal_y);
        }
        self.bind_static_artwork_url_with_size(
            &imp.artist_artwork,
            artist.artwork_url.as_deref(),
            ARTIST_HERO_THUMBNAIL_PX,
        );
        self.bind_static_artwork_url_with_size(
            &imp.artist_blurred_artwork,
            artist.artwork_url.as_deref(),
            ARTIST_BLUR_THUMBNAIL_PX,
        );
        imp.artist_title_label.set_label(&artist.name);
        imp.artist_bio_btn.set_sensitive(artist.biography.is_some());

        let has_top_songs = !artist.top_songs.is_empty();
        imp.artist_play_btn.set_sensitive(has_top_songs);

        imp.artist_library_albums_section
            .set_visible(!artist.library_albums.is_empty());
        if !artist.library_albums.is_empty() {
            self.append_square_cover_cards(
                &imp.artist_library_albums_grid,
                &artist.library_albums,
                UiAction::OpenLibraryItem,
            );
        }

        imp.artist_top_songs_section.set_visible(has_top_songs);
        imp.artist_highlights
            .set_visible(has_top_songs || artist.latest_release.is_some());
        for (idx, track) in artist
            .top_songs
            .iter()
            .take(ARTIST_TOP_SONGS_PREVIEW)
            .enumerate()
        {
            let row = self.build_compact_track(
                track,
                UiAction::PlayArtistTrack {
                    artist_id: artist.id.clone(),
                    track_index: idx,
                },
            );
            imp.artist_top_songs_list.insert(&row, -1);
            if let Some(child) = row.parent().and_downcast::<gtk::FlowBoxChild>() {
                child.set_focusable(false);
            }
        }
        self.sync_artist_highlights_layout(viewport_w - 2 * TRACK_TABLE_CONTENT_MARGIN);

        imp.artist_catalog_albums_section
            .set_visible(!artist.catalog_albums.is_empty());
        if !artist.catalog_albums.is_empty() {
            self.append_square_cover_cards(
                &imp.artist_catalog_albums_grid,
                &artist.catalog_albums,
                UiAction::OpenSearchResult,
            );
        }

        imp.artist_singles_section
            .set_visible(!artist.singles.is_empty());
        if !artist.singles.is_empty() {
            self.append_square_cover_cards(
                &imp.artist_singles_grid,
                &artist.singles,
                UiAction::OpenSearchResult,
            );
        }

        imp.artist_appears_on_section
            .set_visible(!artist.appears_on.is_empty());
        self.append_square_cover_cards(
            &imp.artist_appears_on_grid,
            &artist.appears_on,
            UiAction::OpenSearchResult,
        );

        let all_empty = artist.library_albums.is_empty()
            && artist.top_songs.is_empty()
            && artist.catalog_albums.is_empty()
            && artist.singles.is_empty()
            && artist.latest_release.is_none()
            && artist.appears_on.is_empty();
        imp.artist_empty_content_status.set_visible(all_empty);
        switch_stack_page(&imp.artist_stack, "loaded", 140);
    }

    fn set_artist_latest_release(&self, artist: Option<&ArtistDetailViewModel>) {
        let imp = self.imp();
        let release = artist.and_then(|artist| artist.latest_release.as_ref());
        *imp.current_artist_latest_album.borrow_mut() =
            release.map(|release| release.album.clone());
        imp.artist_latest_release_section
            .set_visible(release.is_some());
        if let Some(release) = release {
            imp.artist_latest_album_btn
                .set_tooltip_text(Some(&release.album.title));
            imp.artist_latest_title.set_label(&release.album.title);
            imp.artist_latest_explicit.set_visible(release.is_explicit);
            imp.artist_latest_date
                .set_label(release.release_date.as_deref().unwrap_or_default());
            imp.artist_latest_date
                .set_visible(release.release_date.is_some());
            let count = release
                .track_count
                .map(|count| am_core::format_song_count(count as usize))
                .unwrap_or_default();
            imp.artist_latest_track_count.set_label(&count);
            imp.artist_latest_track_count
                .set_visible(release.track_count.is_some());
            imp.artist_latest_meta_row
                .set_visible(release.is_explicit || release.track_count.is_some());
            Self::sync_album_library_button(&imp.artist_latest_library_btn, release.in_library);
        }
        self.bind_static_artwork_url(
            &imp.artist_latest_artwork,
            release.and_then(|release| release.album.artwork_url.as_deref()),
        );
    }

    /// 绑定并导航至艺人详情页，将上一页压入 `nav_history` 返回栈（保留当前侧边栏高亮）。
    pub fn present_artist_detail(&self, detail: &ArtistDetailViewModel) {
        let imp = self.imp();
        self.set_artist_detail(Some(detail));
        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        if prev == SidebarPage::ArtistTopSongs {
            self.show_artist_top_songs();
            return;
        }
        if prev != SidebarPage::Artist {
            self.push_nav_history(prev);
        }
        *imp.current_page.borrow_mut() = SidebarPage::Artist;
        self.sync_sidebar_selection(&SidebarPage::Artist);
        imp.content_stack.set_visible_child_name("artist");
        imp.content_nav_page.set_title(&detail.name);
        imp.header_title
            .set_subtitle(if detail.genre.trim().is_empty() {
                "Artist"
            } else {
                &detail.genre
            });
        self.close_navigation_drawer();
        let (viewport_w, viewport_h) = self.current_artist_viewport_size();
        self.sync_artist_hero_height(viewport_h);
        self.sync_artist_highlights_layout(viewport_w - 2 * TRACK_TABLE_CONTENT_MARGIN);
        self.sync_content_header();
    }

    /// 同步待播队列至右侧柔和抽屉 Up Next 视图（含来源标题与 `∞` 自动推荐分割行）。
    pub fn set_queue(&self, tracks: &[TrackListItem], source_header: Option<&str>) {
        let imp = self.imp();
        let has_manual = tracks.iter().any(|track| !track.is_autoplay);
        let has_autoplay = tracks.iter().any(|track| track.is_autoplay);
        imp.queue_count.set(tracks.len());
        imp.queue_has_manual.set(has_manual);
        imp.queue_has_autoplay.set(has_autoplay);
        *imp.queue_source_header.borrow_mut() = if has_manual {
            source_header
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        } else {
            None
        };
        // A successful reorder is already visible. Acknowledge it without
        // unparenting rows, rebinding thumbnails or resetting the scroll position.
        let can_drag = !imp.playback_controls.get().shuffle;
        if can_drag
            && imp
                .active_queue_drag_group
                .borrow()
                .as_ref()
                .is_some_and(|group| group.matches_tracks(tracks))
        {
            self.sync_drawer_subtitle();
            return;
        }
        if let Some(scroller) = imp.queue_drag_scroller.get() {
            scroller.stop();
        }
        if let Some(group) = imp.active_queue_drag_group.take() {
            group.finish_drag();
        }
        clear_list_box(&imp.drawer_up_next_list);
        self.prune_dead_thumb_slots();

        if tracks.is_empty() {
            imp.drawer_up_next_stack.set_visible_child_name("empty");
        } else {
            let scroll_stop: Option<Rc<dyn Fn()>> = imp.queue_drag_scroller.get().map(|scroller| {
                let scroller = Rc::clone(scroller);
                Rc::new(move || scroller.stop()) as Rc<dyn Fn()>
            });
            let drag_group = Rc::new(QueueDragGroup::new(
                tracks.to_vec(),
                scroll_stop,
                &imp.drawer_up_next_list,
            ));
            let mut autoplay_divider_inserted = false;
            for track in tracks {
                // A manual “Play Next” can follow an autoplay current track.
                // In that case the divider belongs to the upcoming recommendations.
                if track.is_autoplay
                    && !(track.is_current && has_manual)
                    && !autoplay_divider_inserted
                {
                    autoplay_divider_inserted = true;
                    let divider = build_drawer_autoplay_divider_row();
                    drag_group.register(
                        &divider,
                        Rc::new(Cell::new(QueueDropRowKind::AutoplayDivider {
                            first_autoplay_index: track.queue_index,
                        })),
                    );
                    imp.drawer_up_next_list.append(&divider);
                }
                let thumb = self.create_bound_thumb(
                    track.artwork_url.as_deref(),
                    40,
                    "hesper-drawer-thumb",
                );
                let kind = Rc::new(Cell::new(if track.is_current {
                    QueueDropRowKind::Current {
                        queue_index: track.queue_index,
                    }
                } else {
                    QueueDropRowKind::Track {
                        queue_index: track.queue_index,
                        is_autoplay: track.is_autoplay,
                    }
                }));
                let drawer_row = build_drawer_queue_row(track, self, thumb, &drag_group, &kind);
                drag_group.register(&drawer_row, kind);
                imp.drawer_up_next_list.append(&drawer_row);
            }
            if can_drag {
                *imp.active_queue_drag_group.borrow_mut() = Some(drag_group);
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
                let thumb = self.create_bound_thumb(
                    track.artwork_url.as_deref(),
                    40,
                    "hesper-drawer-thumb",
                );
                let row = build_drawer_history_row(idx, track, self, thumb);
                imp.drawer_history_list.append(&row);
            }
            imp.drawer_history_stack.set_visible_child_name("list");
        }
        self.sync_drawer_subtitle();
    }

    /// 将后台线程解码好的封面缩略图按目标分辨率桶注入内存缓存并刷新对应 URL 槽位封面。
    pub fn set_artwork_thumbnail(&self, url: &str, target_px: u32, texture: &gdk::Texture) {
        self.set_artwork_thumbnail_with_luminance(url, target_px, texture, None);
    }

    pub fn set_artwork_thumbnail_with_luminance(
        &self,
        url: &str,
        target_px: u32,
        texture: &gdk::Texture,
        luminance: Option<ArtworkLuminance>,
    ) {
        let imp = self.imp();
        let cache_key = thumb_cache_key(url, target_px);
        imp.pending_thumbs.borrow_mut().remove(&cache_key);
        {
            let mut cache = imp.thumbnail_cache.borrow_mut();
            let mut order = imp.thumbnail_order.borrow_mut();
            order.retain(|key| key != &cache_key);
            while !cache.contains_key(&cache_key) && cache.len() >= 256 {
                if let Some(oldest) = order.pop_front() {
                    cache.remove(&oldest);
                    imp.artwork_luminance.borrow_mut().remove(&oldest);
                } else {
                    break;
                }
            }
            order.push_back(cache_key.clone());
            cache.insert(cache_key.clone(), texture.clone());
        }
        if let Some(luminance) = luminance {
            imp.artwork_luminance
                .borrow_mut()
                .insert(cache_key.clone(), luminance);
        }

        if let Some(slots) = imp.thumb_slots.borrow_mut().get_mut(&cache_key) {
            slots.retain(|weak| {
                if let Some(frame) = weak.upgrade() {
                    frame.set_texture(Some(texture));
                    true
                } else {
                    false
                }
            });
        }
        // When a high-res texture (>= 600px) arrives (e.g. from detail view), also illuminate
        // any live thumbnail slots waiting on smaller resolution buckets of the exact same URL.
        if target_px >= 600 {
            let suffix = format!(":{url}");
            let mut thumb_slots = imp.thumb_slots.borrow_mut();
            for (slot_key, slots) in thumb_slots.iter_mut() {
                if slot_key != &cache_key && slot_key.ends_with(&suffix) {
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
        }
        if imp.artist_artwork_url.borrow().as_deref() == Some(url) {
            self.sync_content_header_foreground();
        }
    }

    /// 封面下载或解码失败时释放 `pending_thumbs` 占位，防止永久跳过后续重试与回填。
    pub fn mark_artwork_thumbnail_failed(&self, url: &str, target_px: u32) {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        let cache_key = thumb_cache_key(trimmed, target_px);
        self.imp().pending_thumbs.borrow_mut().remove(&cache_key);
    }

    /// 详情页成功拉取到专辑/歌单封面后，同步回填资料库内存缓存并刷新对应网格卡片封面。
    pub fn backfill_collection_artwork(&self, collection_id: &str, artwork_url: &str) {
        let cid = collection_id.trim();
        let url = artwork_url.trim();
        if cid.is_empty() || url.is_empty() {
            return;
        }
        let imp = self.imp();
        {
            let mut caches = imp.library_tab_caches.borrow_mut();
            for slot in caches.iter_mut() {
                for item in &mut slot.items {
                    if item.id == cid && item.artwork_url.as_deref() != Some(url) {
                        item.artwork_url = Some(url.to_owned());
                    }
                }
            }
        }
        let live_frames: Vec<HesperArtworkFrame> = {
            let mut map = imp.collection_thumb_slots.borrow_mut();
            if let Some(slots) = map.get_mut(cid) {
                let mut frames = Vec::new();
                slots.retain(|weak| {
                    if let Some(frame) = weak.upgrade() {
                        frames.push(frame);
                        true
                    } else {
                        false
                    }
                });
                frames
            } else {
                Vec::new()
            }
        };
        for frame in live_frames {
            self.bind_frame_to_url(&frame, url, 600);
        }
    }

    /// 清理内存中的缩略图缓存（供用户清空 XDG 磁盘缓存时同步调用）。
    pub fn clear_thumbnail_cache(&self) {
        let imp = self.imp();
        imp.thumbnail_cache.borrow_mut().clear();
        imp.artwork_luminance.borrow_mut().clear();
        imp.thumbnail_order.borrow_mut().clear();
        imp.pending_thumbs.borrow_mut().clear();
        imp.detail_artwork_palettes.borrow_mut().clear();
        self.refresh_palettes();
    }

    fn bind_frame_to_url(&self, frame: &HesperArtworkFrame, url: &str, target_px: u32) {
        let imp = self.imp();
        let cache_key = thumb_cache_key(url, target_px);
        let cached = imp.thumbnail_cache.borrow().get(&cache_key).cloned();
        if let Some(tex) = cached {
            let mut order = imp.thumbnail_order.borrow_mut();
            order.retain(|key| key != &cache_key);
            order.push_back(cache_key.clone());
            drop(order);
            frame.set_texture(Some(&tex));
        } else {
            imp.thumb_slots
                .borrow_mut()
                .entry(cache_key.clone())
                .or_default()
                .push(frame.downgrade());
            if imp.pending_thumbs.borrow_mut().insert(cache_key) {
                self.emit_action(UiAction::RequestArtworkThumbnail {
                    url: url.to_string(),
                    target_px,
                });
            }
        }
    }

    fn create_bound_thumb(
        &self,
        artwork_url: Option<&str>,
        size_px: i32,
        css_class: &str,
    ) -> HesperArtworkFrame {
        self.create_bound_thumb_dimensions(artwork_url, size_px, size_px, css_class)
    }

    fn create_track_row_thumb(&self, track_id: &str, artwork_url: Option<&str>) -> gtk::Overlay {
        let art = self.create_bound_thumb(artwork_url, 40, "hesper-drawer-thumb");
        let thumb = gtk::Overlay::builder()
            .child(&art)
            .valign(gtk::Align::Center)
            .build();
        let indicator = crate::HesperEqIndicator::new();
        indicator.add_css_class("hesper-track-row-playback");
        self.register_track_row_indicator(track_id, &indicator, false);
        thumb.add_overlay(&indicator);
        thumb
    }

    pub(super) fn register_track_row_widget(&self, track_id: &str, row: &gtk::Widget) {
        let imp = self.imp();
        if imp
            .active_track_row
            .borrow()
            .as_ref()
            .is_some_and(|(id, _, _)| id == track_id)
        {
            row.add_css_class("is-active-track");
        }
        if imp.loading_track_row.borrow().as_deref() == Some(track_id) {
            row.add_css_class("is-loading-track");
        }
        imp.track_row_widgets
            .borrow_mut()
            .entry(track_id.to_owned())
            .or_default()
            .push(row.downgrade());
    }

    pub(super) fn mark_track_loading(&self, track_id: &str) {
        self.set_loading_track_row(Some(track_id));
        self.set_status_text(am_core::tr("Loading track…"));
    }

    fn set_loading_track_row(&self, next: Option<&str>) {
        let imp = self.imp();
        let prev = {
            let mut slot = imp.loading_track_row.borrow_mut();
            if slot.as_deref() == next {
                return;
            }
            std::mem::replace(&mut *slot, next.map(str::to_owned))
        };
        let set_class = |id: &str, active: bool| {
            let rows: Vec<_> = imp
                .track_row_widgets
                .borrow()
                .get(id)
                .into_iter()
                .flatten()
                .filter_map(glib::WeakRef::upgrade)
                .collect();
            for row in rows {
                if active {
                    row.add_css_class("is-loading-track");
                } else {
                    row.remove_css_class("is-loading-track");
                }
            }
        };
        if let Some(prev_id) = prev {
            set_class(&prev_id, false);
        }
        if let Some(next_id) = next {
            set_class(next_id, true);
        }
    }

    fn register_track_row_indicator(
        &self,
        track_id: &str,
        indicator: &crate::HesperEqIndicator,
        wave: bool,
    ) {
        if wave {
            indicator.add_css_class("hesper-track-table-indicator");
        }
        let imp = self.imp();
        let state = imp
            .active_track_row
            .borrow()
            .as_ref()
            .and_then(|(id, icon, playing)| (id == track_id).then_some((*icon, *playing)));
        Self::update_track_row_indicator(indicator, state);
        imp.track_row_indicators
            .borrow_mut()
            .entry(track_id.to_owned())
            .or_default()
            .push(indicator.downgrade());
    }

    fn update_track_row_indicator(
        indicator: &crate::HesperEqIndicator,
        state: Option<(&str, bool)>,
    ) {
        let (icon, playing) = match state {
            Some((icon, playing)) => {
                let effective_icon = if indicator.has_css_class("hesper-track-table-indicator") {
                    Some(crate::TRACK_PLAYING_EQ_ICON)
                } else {
                    Some(icon)
                };
                (effective_icon, playing)
            }
            None => (None, false),
        };
        indicator.set_icon_name(icon);
        indicator.set_playing(playing);
        indicator.set_visible(icon.is_some());
    }

    fn set_track_row_indicator(&self, next: Option<(&str, &'static str)>) {
        self.set_track_row_indicator_state(
            next.map(|(id, icon)| (id, icon, icon == "media-playback-pause-symbolic")),
        );
    }

    fn set_track_row_indicator_state(&self, next: Option<(&str, &'static str, bool)>) {
        let imp = self.imp();
        let prev = {
            let mut active = imp.active_track_row.borrow_mut();
            if active
                .as_ref()
                .map(|(id, icon, playing)| (id.as_str(), *icon, *playing))
                == next
            {
                return;
            }
            std::mem::replace(
                &mut *active,
                next.map(|(id, icon, playing)| (id.to_owned(), icon, playing)),
            )
        };
        let update = |id: &str, state: Option<(&str, bool)>| {
            let indicators: Vec<_> = imp
                .track_row_indicators
                .borrow()
                .get(id)
                .into_iter()
                .flatten()
                .filter_map(glib::WeakRef::upgrade)
                .collect();
            for indicator in indicators {
                Self::update_track_row_indicator(&indicator, state);
            }
            let rows: Vec<_> = imp
                .track_row_widgets
                .borrow()
                .get(id)
                .into_iter()
                .flatten()
                .filter_map(glib::WeakRef::upgrade)
                .collect();
            for row in rows {
                if state.is_some() {
                    row.add_css_class("is-active-track");
                } else {
                    row.remove_css_class("is-active-track");
                }
            }
        };
        if let Some((id, _, _)) = prev
            && next.is_none_or(|(next_id, _, _)| next_id != id)
        {
            update(&id, None);
        }
        if let Some((id, icon, playing)) = next {
            update(id, Some((icon, playing)));
        }
    }

    fn prune_dead_track_row_refs(&self) {
        let imp = self.imp();
        imp.track_row_indicators.borrow_mut().retain(|_, list| {
            list.retain(|w| w.upgrade().is_some());
            !list.is_empty()
        });
        imp.track_row_widgets.borrow_mut().retain(|_, list| {
            list.retain(|w| w.upgrade().is_some());
            !list.is_empty()
        });
    }

    fn create_bound_thumb_dimensions(
        &self,
        artwork_url: Option<&str>,
        width_px: i32,
        height_px: i32,
        css_class: &str,
    ) -> HesperArtworkFrame {
        let frame = HesperArtworkFrame::new();
        frame.set_fixed_dimensions(width_px, height_px);
        if width_px.max(height_px) <= 48 {
            frame.set_transition_enabled(false);
        }
        frame.add_css_class(css_class);
        frame.set_valign(gtk::Align::Center);

        let target_px = thumbnail_bucket_px(width_px, height_px);
        if let Some(url) = artwork_url.map(str::trim).filter(|s| !s.is_empty()) {
            self.bind_frame_to_url(&frame, url, target_px);
        }
        frame
    }

    fn bind_static_artwork_url(&self, frame: &HesperArtworkFrame, artwork_url: Option<&str>) {
        self.bind_static_artwork_url_with_size(frame, artwork_url, 600);
    }

    fn bind_static_artwork_url_with_size(
        &self,
        frame: &HesperArtworkFrame,
        artwork_url: Option<&str>,
        target_px: u32,
    ) {
        let imp = self.imp();
        let url = artwork_url.map(str::trim).filter(|s| !s.is_empty());
        let tint_source = if frame == &*imp.artist_artwork {
            *imp.artist_artwork_keys.borrow_mut() = url.map(|url| {
                (
                    thumb_cache_key(url, ARTIST_HERO_THUMBNAIL_PX),
                    thumb_cache_key(url, ARTIST_BLUR_THUMBNAIL_PX),
                )
            });
            Some(&imp.artist_artwork_url)
        } else if frame == &*imp.collection_artwork {
            Some(&imp.collection_artwork_url)
        } else {
            None
        };
        if let Some(tint_source) = tint_source
            && tint_source.borrow().as_deref() != url
        {
            *tint_source.borrow_mut() = url.map(str::to_owned);
            self.refresh_palettes();
        }
        frame.set_texture(None);
        let frame_ptr = frame.as_ptr();
        imp.thumb_slots.borrow_mut().retain(|_, list| {
            list.retain(|weak| weak.upgrade().is_some_and(|w| w.as_ptr() != frame_ptr));
            !list.is_empty()
        });
        if let Some(url) = url {
            self.bind_frame_to_url(frame, url, target_px);
        }
    }

    fn prune_dead_thumb_slots(&self) {
        self.prune_track_table_widgets();
        self.imp().thumb_slots.borrow_mut().retain(|_, list| {
            list.retain(|weak| weak.upgrade().is_some());
            !list.is_empty()
        });
        self.imp()
            .collection_thumb_slots
            .borrow_mut()
            .retain(|_, list| {
                list.retain(|weak| weak.upgrade().is_some());
                !list.is_empty()
            });
        self.imp()
            .track_row_indicators
            .borrow_mut()
            .retain(|_, indicators| {
                indicators.retain(|weak| weak.upgrade().is_some());
                !indicators.is_empty()
            });
        self.imp().track_row_widgets.borrow_mut().retain(|_, rows| {
            rows.retain(|weak| weak.upgrade().is_some());
            !rows.is_empty()
        });
    }

    fn sync_drawer_subtitle(&self) {
        let imp = self.imp();
        let src_header = imp.queue_source_header.borrow().clone();
        let q_n = imp.queue_count.get();
        let h_n = imp.history_count.get();
        let autoplay_only = q_n > 0 && !imp.queue_has_manual.get() && imp.queue_has_autoplay.get();

        // 同步「待播清单」ScrolledWindow 内的来源/计数行
        if autoplay_only {
            imp.drawer_meta_box.set_visible(false);
            imp.drawer_source_label.set_visible(false);
        } else {
            imp.drawer_meta_box.set_visible(true);
            let count_label = if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
                format!("{q_n} 首歌曲")
            } else {
                let noun = if q_n == 1 { "track" } else { "tracks" };
                format!("{q_n} {noun}")
            };
            if let Some(src) = src_header {
                imp.drawer_source_label.set_label(&src);
                imp.drawer_source_label.set_visible(true);
                imp.drawer_subtitle_label
                    .set_label(&format!(" · {count_label}"));
            } else {
                imp.drawer_source_label.set_visible(false);
                imp.drawer_subtitle_label.set_label(&count_label);
            }
        }

        // 同步「播放历史」ScrolledWindow 内的计数行（与待播清单完全对称）
        let history_label = if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
            format!("{h_n} 条播放历史")
        } else {
            let noun = if h_n == 1 { "track" } else { "tracks" };
            format!("{h_n} {noun} in History")
        };
        imp.drawer_history_subtitle_label.set_label(&history_label);
        imp.drawer_history_meta_box.set_visible(h_n > 0);

        match imp.active_drawer_tab.get() {
            DrawerTab::UpNext => {
                imp.drawer_clear_btn.set_sensitive(q_n > 0);
                imp.drawer_clear_btn
                    .set_tooltip_text(Some(am_core::tr("Clear Up Next")));
            }
            DrawerTab::History => {
                imp.drawer_clear_btn.set_sensitive(h_n > 0);
                imp.drawer_clear_btn
                    .set_tooltip_text(Some(am_core::tr("Clear History")));
            }
        }
    }

    fn sync_settings_account_summary(&self) {
        let imp = self.imp();
        let summary = crate::dialogs::format_settings_account_summary(
            &imp.auth_status.borrow(),
            &imp.wrapper_health.borrow(),
        );
        imp.settings_page.set_account_summary(&summary);
    }

    fn showing_account_subpage(&self) -> bool {
        let imp = self.imp();
        imp.content_stack.visible_child_name().as_deref() == Some("settings")
            && imp.settings_page.is_account_subpage_visible()
    }

    fn active_page_refresh_tooltip(&self) -> Option<&'static str> {
        let imp = self.imp();
        match imp.content_stack.visible_child_name().as_deref() {
            Some("home") if imp.home_stack.visible_child_name().as_deref() == Some("content") => {
                Some(am_core::tr("Refresh Home"))
            }
            Some("new") if imp.new_stack.visible_child_name().as_deref() == Some("content") => {
                Some(am_core::tr("Refresh New"))
            }
            Some("radio") if imp.radio_stack.visible_child_name().as_deref() == Some("content") => {
                Some(am_core::tr("Refresh Radio"))
            }
            Some("library")
                if imp.library_stack.visible_child_name().as_deref() == Some("tabs") =>
            {
                Some(am_core::tr("Refresh Library"))
            }
            _ => None,
        }
    }

    fn trigger_active_page_refresh(&self) {
        let imp = self.imp();
        match imp.content_stack.visible_child_name().as_deref() {
            Some("home") => self.emit_action(UiAction::LoadHome { force: true }),
            Some("new") => {
                let genre_id = imp.selected_new_genre_id.borrow().clone();
                self.emit_action(UiAction::LoadNew {
                    force: true,
                    genre_id,
                });
            }
            Some("radio") => self.emit_action(UiAction::LoadRadio { force: true }),
            Some("library") => {
                let tab = imp.active_library_tab.get();
                self.emit_action(UiAction::LoadLibrary { tab, reset: true });
            }
            _ => {}
        }
    }

    fn close_navigation_drawer(&self) {
        let split = &self.imp().split_view;
        if split.is_collapsed() {
            split.set_show_sidebar(false);
        }
    }

    fn sync_content_header(&self) {
        let imp = self.imp();
        let settings_visible =
            imp.content_stack.visible_child_name().as_deref() == Some("settings");
        let account_visible = settings_visible && imp.settings_page.is_account_subpage_visible();
        if account_visible {
            let title = imp
                .settings_page
                .account_page()
                .expect("embedded account subpage")
                .title();
            imp.header_title.set_title(&title);
            imp.header_title.set_subtitle("");
        } else if settings_visible {
            imp.header_title.set_title("Settings");
            imp.header_title.set_subtitle("Preferences");
        } else {
            let title = imp.content_nav_page.title();
            imp.header_title.set_title(if title.as_str() == "Hesper" {
                ""
            } else {
                &title
            });
        }
        let back_visible = account_visible || self.can_navigate_back();
        let menu_visible = imp.split_view.is_collapsed();
        imp.content_menu_button.set_visible(menu_visible);
        imp.content_back_button.set_visible(back_visible);
        if back_visible || menu_visible {
            imp.content_stack.add_css_class("hesper-has-top-back");
        } else {
            imp.content_stack.remove_css_class("hesper-has-top-back");
        }
        imp.content_back_button
            .set_tooltip_text(Some(if account_visible {
                am_core::tr("Back to Settings")
            } else {
                am_core::tr("Back")
            }));
        let artist_loaded = imp.content_stack.visible_child_name().as_deref() == Some("artist")
            && imp.artist_stack.visible_child_name().as_deref() == Some("loaded")
            && imp.current_artist_id.borrow().is_some();
        let collection_loaded = imp.content_stack.visible_child_name().as_deref()
            == Some("collection")
            && imp.collection_stack.visible_child_name().as_deref() == Some("loaded")
            && imp.current_collection_id.borrow().is_some();
        imp.artist_more_btn
            .set_visible(artist_loaded || collection_loaded);
        imp.artist_more_btn
            .set_tooltip_text(Some(if collection_loaded {
                am_core::tr("More Actions")
            } else {
                am_core::tr("More Artist Actions")
            }));
        if let Some(tooltip) = self.active_page_refresh_tooltip() {
            imp.content_refresh_btn.set_tooltip_text(Some(tooltip));
            imp.content_refresh_btn.set_visible(true);
        } else {
            imp.content_refresh_btn.set_visible(false);
        }
        self.sync_content_header_foreground();
    }

    fn can_navigate_back(&self) -> bool {
        let imp = self.imp();
        self.in_search_section()
            || !imp.nav_history.borrow().is_empty()
            || matches!(
                &*imp.current_page.borrow(),
                SidebarPage::Artist
                    | SidebarPage::ArtistTopSongs
                    | SidebarPage::Collection
                    | SidebarPage::BrowseDrilldown
                    | SidebarPage::PlaylistsFavorites
                    | SidebarPage::UserPlaylist(_)
            )
    }

    fn sync_content_header_foreground(&self) {
        let imp = self.imp();
        if !imp.content_toolbar_view.is_extend_content_to_top_edge() {
            imp.content_toolbar_view
                .set_extend_content_to_top_edge(true);
        }
        let page = imp.content_stack.visible_child_name();
        let over_artist = page.as_deref() == Some("artist")
            && imp.artist_stack.visible_child_name().as_deref() == Some("loaded");
        if over_artist {
            imp.content_header.add_css_class("over-artist");
        } else {
            imp.content_header.remove_css_class("over-artist");
        }

        // 全站保持通透无顶栏：不渲染实体底色横条与居中滚动标题，仅保留悬浮玻璃圆钮（< / ⋮ / ×）
        imp.content_header_backdrop.set_opacity(0.0);
        imp.content_header_backdrop.set_visible(false);
        imp.header_title.set_opacity(0.0);
        imp.header_title.set_visible(false);

        let background = imp.page_luminance.get();
        let brightness = if over_artist {
            self.artist_header_luminance(background)
                .unwrap_or(background)
        } else {
            background
        };
        // A small dead band avoids changing the foreground repeatedly near a threshold.
        if imp.content_header.has_css_class("on-light") {
            if brightness < 0.49 {
                imp.content_header.remove_css_class("on-light");
            }
        } else if brightness >= 0.54 {
            imp.content_header.add_css_class("on-light");
        }
    }

    fn artist_header_luminance(&self, background: f32) -> Option<f32> {
        let imp = self.imp();
        let keys = imp.artist_artwork_keys.borrow();
        let (sharp_key, blur_key) = keys.as_ref()?;
        let profiles = imp.artwork_luminance.borrow();
        let sharp = profiles.get(sharp_key)?;
        let adjustment = imp.artist_scroll.vadjustment();
        let scroll = adjustment.value() as f32;
        let allocated_height = imp.artist_artwork.height();
        let height = if allocated_height > 1 {
            allocated_height
        } else {
            imp.artist_hero.height_request().max(ARTIST_HERO_MIN_HEIGHT)
        } as f32;
        let width = imp.artist_artwork.width().max(1) as f32;
        let progress = (scroll / height).clamp(0.0, 1.0);
        let overscan = (ARTIST_HERO_PARALLAX_PX as f32).min(height - 1.0);
        let header_height = imp.content_header.height().max(32) as f32;
        let focal_y = imp.artist_artwork.vertical_focal_point();
        let sample = |profile: &ArtworkLuminance| {
            profile.behind_header(
                width,
                height,
                overscan,
                scroll,
                progress,
                header_height,
                focal_y,
                background,
            )
        };
        let sharp_luminance = sample(sharp);
        let blurred_luminance = profiles.get(blur_key).map_or(sharp_luminance, sample);
        let blurred = imp.artist_blurred_artwork.opacity() as f32;
        let image = sharp_luminance + (blurred_luminance - sharp_luminance) * blurred;
        let fade_progress = ((scroll + header_height * 0.5) / height - 0.45) / 0.55;
        let fade_progress = fade_progress.clamp(0.0, 1.0);
        let gradient = fade_progress * fade_progress * (3.0 - 2.0 * fade_progress);
        let shade = imp.artist_scroll_shade.opacity() as f32;
        let shade = shade + (1.0 - shade) * gradient;
        Some(image + (background - image) * shade)
    }

    /// 同步用户置顶播放列表 ID 集合并刷新侧边栏顺序与置顶图标。
    pub fn set_pinned_playlists(&self, ids: &[String]) {
        let imp = self.imp();
        *imp.pinned_playlist_ids.borrow_mut() = ids.iter().cloned().collect();
        let existing: Vec<SidebarPlaylistItem> = imp.sidebar_playlists.borrow().clone();
        if !existing.is_empty() {
            let mut full = Vec::with_capacity(existing.len() + 1);
            if let Some(fav_id) = imp.favorite_playlist_id.borrow().clone() {
                full.push(SidebarPlaylistItem {
                    id: fav_id,
                    name: "Favorite Songs".to_string(),
                    description: None,
                    is_favorite_songs: true,
                    can_edit: Some(false),
                    can_delete: Some(false),
                    catalog_id: None,
                });
            }
            full.extend(existing);
            self.set_sidebar_playlists(&full);
        }
    }

    pub(super) fn playlist_metadata(
        &self,
        playlist_id: &str,
    ) -> Option<(Option<bool>, Option<bool>, Option<String>)> {
        let imp = self.imp();
        if imp.current_collection_is_playlist.get()
            && imp.current_collection_id.borrow().as_deref() == Some(playlist_id)
        {
            return Some((
                imp.current_collection_can_edit.get(),
                imp.current_collection_can_delete.get(),
                imp.current_collection_catalog_id.borrow().clone(),
            ));
        }
        imp.sidebar_playlists
            .borrow()
            .iter()
            .find(|item| item.id == playlist_id)
            .map(|item| (item.can_edit, item.can_delete, item.catalog_id.clone()))
    }

    pub(super) fn playlist_description(&self, playlist_id: &str) -> Option<String> {
        let imp = self.imp();
        if imp.current_collection_is_playlist.get()
            && imp.current_collection_id.borrow().as_deref() == Some(playlist_id)
        {
            return imp.current_collection_description.borrow().clone();
        }
        imp.sidebar_playlists
            .borrow()
            .iter()
            .find(|item| item.id == playlist_id)
            .and_then(|item| item.description.clone())
    }

    pub(super) fn current_collection_catalog_id(&self) -> Option<String> {
        self.imp().current_collection_catalog_id.borrow().clone()
    }

    pub fn apply_playlist_edit(&self, playlist_id: &str, name: &str, description: &str) {
        let imp = self.imp();
        let mut items = imp.sidebar_playlists.borrow().clone();
        if let Some(item) = items.iter_mut().find(|item| item.id == playlist_id) {
            item.name = name.to_owned();
            item.description = Some(description.to_owned());
        }
        self.set_sidebar_playlists(&items);
        if imp.current_collection_id.borrow().as_deref() == Some(playlist_id) {
            imp.collection_title_label.set_label(name);
            let trimmed = description.trim();
            *imp.current_collection_description.borrow_mut() =
                (!trimmed.is_empty()).then(|| trimmed.to_owned());
            self.update_collection_description((!trimmed.is_empty()).then_some(trimmed));
        }
    }

    pub fn remove_playlist_from_library(&self, playlist_id: &str) {
        let imp = self.imp();
        let items: Vec<_> = imp
            .sidebar_playlists
            .borrow()
            .iter()
            .filter(|item| item.id != playlist_id)
            .cloned()
            .collect();
        let pinned: Vec<_> = imp
            .pinned_playlist_ids
            .borrow()
            .iter()
            .filter(|id| id.as_str() != playlist_id)
            .cloned()
            .collect();
        self.set_pinned_playlists(&pinned);
        self.set_sidebar_playlists(&items);
        if imp.current_collection_id.borrow().as_deref() == Some(playlist_id) {
            self.navigate_to(SidebarPage::PlaylistsAll);
        }
    }

    pub fn is_playlist_pinned(&self, playlist_id: &str) -> bool {
        self.imp()
            .pinned_playlist_ids
            .borrow()
            .contains(playlist_id)
    }

    /// 同步用户置顶艺人 ID 集合并立即重排资料库艺人列表顺序与置顶标记。
    pub fn set_pinned_artists(&self, ids: &[String]) {
        let imp = self.imp();
        *imp.pinned_artist_ids.borrow_mut() = ids.iter().cloned().collect();
        let existing = imp.library_tab_caches.borrow()[LibraryTab::Artists.index()]
            .items
            .clone();
        if existing.is_empty() {
            return;
        }
        let previous_artist = imp
            .library_artist_selection
            .borrow()
            .as_ref()
            .map(|item| item.id.clone());
        let mut reordered = existing;
        {
            let pinned = imp.pinned_artist_ids.borrow();
            reordered.sort_by_key(|item| !pinned.contains(&item.id));
        }
        imp.library_tab_caches.borrow_mut()[LibraryTab::Artists.index()].items = reordered.clone();
        clear_list_box(&imp.library_artists_list);
        self.prune_dead_thumb_slots();
        self.append_library_artist_rows(&reordered);
        let index = reordered
            .iter()
            .position(|item| Some(&item.id) == previous_artist.as_ref())
            .unwrap_or(0);
        imp.library_artists_list
            .select_row(imp.library_artists_list.row_at_index(index as i32).as_ref());
    }

    pub fn is_artist_pinned(&self, artist_id: &str) -> bool {
        self.imp().pinned_artist_ids.borrow().contains(artist_id)
    }

    /// 同步用户置顶专辑 ID 集合并立即重排资料库专辑网格顺序。
    pub fn set_pinned_albums(&self, ids: &[String]) {
        let imp = self.imp();
        *imp.pinned_album_ids.borrow_mut() = ids.iter().cloned().collect();
        let existing = imp.library_tab_caches.borrow()[LibraryTab::Albums.index()]
            .items
            .clone();
        if existing.is_empty() {
            return;
        }
        let mut reordered = existing;
        {
            let pinned = imp.pinned_album_ids.borrow();
            reordered.sort_by_key(|item| !pinned.contains(&item.id));
        }
        imp.library_tab_caches.borrow_mut()[LibraryTab::Albums.index()].items = reordered.clone();
        clear_box_children(imp.library_albums_grid.upcast_ref());
        self.prune_dead_thumb_slots();
        self.append_square_cover_cards(
            &imp.library_albums_grid,
            &reordered,
            UiAction::OpenLibraryItem,
        );
    }

    pub fn is_album_pinned(&self, album_id: &str) -> bool {
        self.imp().pinned_album_ids.borrow().contains(album_id)
    }

    pub fn set_pinned_songs(&self, ids: &[String]) {
        let imp = self.imp();
        *imp.pinned_song_ids.borrow_mut() = ids.iter().cloned().collect();
        let mut items = imp.library_tab_caches.borrow()[LibraryTab::Songs.index()]
            .items
            .clone();
        if items.is_empty() {
            return;
        }
        {
            let pinned = imp.pinned_song_ids.borrow();
            items.sort_by_key(|item| {
                let library_id = item
                    .track_row
                    .as_ref()
                    .and_then(|row| row.row_metadata.library_id.as_deref())
                    .unwrap_or(&item.id);
                !pinned.contains(library_id)
            });
        }
        imp.library_tab_caches.borrow_mut()[LibraryTab::Songs.index()].items = items.clone();
        imp.library_songs_pending_rows.borrow_mut().clear();
        clear_list_box(&imp.library_songs_list);
        self.prune_dead_thumb_slots();
        self.enqueue_library_track_rows(&imp.library_songs_list, &items);
    }

    pub fn is_song_pinned(&self, song_id: &str) -> bool {
        self.imp().pinned_song_ids.borrow().contains(song_id)
    }

    /// 更新专辑/歌单的个人喜爱状态，供右键与 `...` 菜单同步显示「喜爱 / 取消喜爱」。
    pub fn set_collection_favorite(&self, id: &str, favorite: bool) {
        let mut set = self.imp().favorited_collection_ids.borrow_mut();
        if favorite {
            set.insert(id.to_owned());
        } else {
            set.remove(id);
        }
    }

    pub fn is_collection_favorited(&self, id: &str) -> bool {
        self.imp().favorited_collection_ids.borrow().contains(id)
    }

    fn current_artist_context_target(&self) -> Option<EntityContextTarget> {
        let imp = self.imp();
        let id = imp.current_artist_id.borrow().clone()?;
        let catalog_id = imp.current_artist_catalog_id.borrow().clone();
        let title = imp.artist_title_label.label().to_string();
        let is_favorite = imp.current_artist_favorite.get();
        Some(EntityContextTarget::Artist {
            id,
            catalog_id,
            title,
            is_favorite,
            show_play_actions: false,
            show_go_to_artist: false,
            show_suggest_less: true,
        })
    }

    fn current_collection_context_target(&self) -> Option<EntityContextTarget> {
        let imp = self.imp();
        let id = imp.current_collection_id.borrow().clone()?;
        let title = imp.collection_title_label.label().to_string();
        let subtitle = imp.collection_subtitle_label.label().to_string();
        if imp.current_collection_is_playlist.get() {
            let is_favorite_songs = imp.current_collection_is_favorite_songs.get()
                || imp.favorite_playlist_id.borrow().as_deref() == Some(id.as_str());
            Some(EntityContextTarget::Playlist {
                is_library_playlist: id.starts_with("p."),
                is_favorite_songs,
                show_open_playlist: false,
                id,
                title,
            })
        } else {
            Some(EntityContextTarget::Album {
                in_library: imp.current_collection_in_library.get() || id.starts_with("l."),
                show_go_to_album: false,
                id,
                title,
                subtitle,
            })
        }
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
        self.imp().settings_page.apply_offset_state(state);
        self.imp().lyrics_page.set_device_offset_ms(state.offset_ms);
    }

    /// 设置当前展示的持久化随机 `device_id`。
    pub fn set_device_id(&self, device_id: &str) {
        self.imp().settings_page.set_device_id(device_id);
    }

    /// 同步 Wayland `zwp_idle_inhibit_manager_v1` 防休眠开关。
    pub fn set_idle_inhibit_enabled(&self, enabled: bool) {
        self.imp().settings_page.set_idle_inhibit_enabled(enabled);
    }

    /// 同步在线音质优先级下拉框。
    pub fn set_audio_quality_priority(&self, priority: am_core::AudioQualityPriority) {
        self.imp()
            .settings_page
            .set_audio_quality_priority(priority);
    }

    /// 更新底部音质弹窗中的当前曲目临时音质切换器状态（不影响设置页全局音质优先级）。
    pub fn set_track_quality_state(&self, state: Option<&crate::TrackQualityState>) {
        let imp = self.imp();
        imp.player_bar.set_track_quality_state(state);
        imp.lyrics_page.set_track_quality_state(state);
        imp.settings_page
            .set_current_stream(&imp.player_bar.current_stream_description());
    }

    /// 同步设置页杜比全景声输出模式、自定义 `.sofa` HRTF 与自定义 `.yaml` 扬声器布局状态。
    pub fn set_atmos_output_config(
        &self,
        mode: am_core::AtmosOutputMode,
        custom_hrtf_name: Option<&str>,
        custom_speaker_layout_name: Option<&str>,
    ) {
        self.imp().settings_page.set_atmos_output_config(
            mode,
            custom_hrtf_name,
            custom_speaker_layout_name,
        );
    }

    /// 更新设置页 Atmos 渲染器可用状态提示。
    pub fn set_atmos_renderer_hint(&self, orender_ready: bool) {
        self.imp()
            .settings_page
            .set_atmos_renderer_hint(orender_ready);
    }

    /// M3：同步 HDMI IEC 61937 直通开关。
    pub fn set_hdmi_passthrough_enabled(&self, enabled: bool) {
        self.imp()
            .settings_page
            .set_hdmi_passthrough_enabled(enabled);
    }

    /// M3：按 PipeWire Sink 实时探测结果启用或置灰 HDMI IEC 61937 直通开关。
    pub fn set_hdmi_passthrough_supported(&self, supported: bool) {
        self.imp()
            .settings_page
            .set_hdmi_passthrough_supported(supported);
    }

    /// 同步设置页语言选择器并实时更新整棵 GTK4 控件树的界面文案。
    pub fn set_language(&self, lang: am_core::AppLanguage) {
        let imp = self.imp();
        if imp.applying_language.replace(true) {
            return;
        }
        let resolved = am_core::set_active_language(lang);
        sync_window_language_class(self, resolved);
        imp.settings_page.set_language(lang);
        imp.settings_page.with_signals_suppressed(|| {
            crate::i18n_ui::apply_widget_tree_translations(self, resolved);
            if let Some(account_page) = imp.settings_page.account_page() {
                crate::i18n_ui::apply_widget_tree_translations(account_page, resolved);
            }
            imp.settings_page.refresh_dynamic_translations();
            imp.player_bar.refresh_dynamic_translations();
            imp.settings_page
                .set_output_status(&imp.player_bar.output_status());
            imp.lyrics_page.refresh_dynamic_translations();
            self.sync_settings_account_summary();
            self.sync_drawer_subtitle();
            self.sync_content_header();
            let (meta_items, traits) = imp.current_collection_meta_items.borrow().clone();
            self.render_collection_metadata_flow(&meta_items, &traits);
            imp.collection_description_more_label
                .set_label(am_core::tr("More"));
            self.sync_collection_description_truncation();
        });
        imp.applying_language.set(false);
    }

    /// 更新设置面板的磁盘缓存体积与可清理状态。
    pub fn set_cache_summary(&self, summary: &str, can_clear: bool) {
        self.imp()
            .settings_page
            .set_cache_summary(summary, can_clear);
    }

    fn exit_lyrics_fullscreen(&self) -> bool {
        // 合成器可能还没确认进入全屏，此时第二次点击或 Esc 也要撤回请求。
        if self.imp().lyrics_requested_fullscreen.replace(false) || self.is_fullscreen() {
            self.unfullscreen();
            return true;
        }
        false
    }

    fn dismiss_lyrics_layer(&self) {
        if !self.exit_lyrics_fullscreen() {
            self.set_lyrics_open(false);
        }
    }

    /// 切换主窗口顶层 `GtkStack` 的全屏沉浸歌词页（彻底避免弹窗遮罩掉帧与高度塌陷）。
    pub fn set_lyrics_open(&self, open: bool) {
        let imp = self.imp();
        // 两页共用同一个弹窗及其音质选项、输出诊断和严格模式信号。
        let bar = imp.player_bar.quality_menu_button();
        let page = imp.lyrics_page.quality_badge_button();
        let (from, to) = if open { (bar, page) } else { (page, bar) };
        if let Some(popover) = from.popover() {
            from.popdown();
            from.set_popover(None::<&gtk::Popover>);
            to.set_popover(Some(&popover));
        }
        if open {
            imp.lyrics_page
                .prepare_for_window_size(self.width(), self.height());
            if let Some(lv) = imp.lyrics_view.get() {
                lv.notify_transition_started(380);
            }
        } else if imp.lyrics_requested_fullscreen.replace(false) {
            // 收起歌词时只还原由歌词按钮请求的全屏，保留进页前已有的全屏状态。
            self.unfullscreen();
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

    fn push_nav_history(&self, prev: SidebarPage) {
        let imp = self.imp();
        let entry = (prev, imp.current_detail.get());
        let mut history = imp.nav_history.borrow_mut();
        if history.last() == Some(&entry) {
            return;
        }
        if history.len() >= 32 {
            history.remove(0);
        }
        history.push(entry);
    }

    fn sync_sidebar_selection(&self, page: &SidebarPage) {
        let imp = self.imp();
        let clear = |list: &gtk::ListBox| {
            // GTK 不会因为 selectable 变为 false 自动清除已选行。
            if let Some(row) = list.selected_row() {
                list.unselect_all();
                row.set_selectable(false);
            }
        };
        clear(&imp.nav_footer_list);
        if *page != SidebarPage::Settings && imp.nav_settings_row.has_focus() {
            gtk::prelude::GtkWindowExt::set_focus(self, None::<&gtk::Widget>);
        }
        if matches!(
            page,
            SidebarPage::Collection | SidebarPage::Artist | SidebarPage::ArtistTopSongs
        ) {
            return;
        }
        for lb in [
            &imp.nav_discovery_list,
            &imp.nav_library_list,
            &imp.nav_playlists_static_list,
            &imp.nav_playlists_user_list,
        ] {
            clear(lb);
        }
        let select = |list: &gtk::ListBox, row: &gtk::ListBoxRow| {
            row.set_selectable(true);
            list.select_row(Some(row));
        };
        match page {
            SidebarPage::Search => select(&imp.nav_discovery_list, &imp.nav_search_row),
            SidebarPage::Home => select(&imp.nav_discovery_list, &imp.nav_home_row),
            SidebarPage::New => select(&imp.nav_discovery_list, &imp.nav_new_row),
            SidebarPage::Radio => select(&imp.nav_discovery_list, &imp.nav_radio_row),
            SidebarPage::LibraryRecentlyAdded => {
                select(&imp.nav_library_list, &imp.nav_library_recently_added_row)
            }
            SidebarPage::LibraryArtists => {
                select(&imp.nav_library_list, &imp.nav_library_artists_row)
            }
            SidebarPage::LibraryAlbums => {
                select(&imp.nav_library_list, &imp.nav_library_albums_row)
            }
            SidebarPage::LibrarySongs => select(&imp.nav_library_list, &imp.nav_library_songs_row),
            SidebarPage::LibraryMadeForYou => {
                select(&imp.nav_library_list, &imp.nav_library_made_for_you_row)
            }
            SidebarPage::PlaylistsAll => {
                select(&imp.nav_playlists_static_list, &imp.nav_playlists_all_row)
            }
            SidebarPage::PlaylistsFavorites => select(
                &imp.nav_playlists_static_list,
                &imp.nav_playlists_favorites_row,
            ),
            SidebarPage::UserPlaylist(pid) => {
                let target_name = format!("user_playlist:{pid}");
                let mut idx = 0i32;
                while let Some(row) = imp.nav_playlists_user_list.row_at_index(idx) {
                    if row.widget_name() == target_name {
                        select(&imp.nav_playlists_user_list, &row);
                        break;
                    }
                    idx += 1;
                }
            }
            SidebarPage::Settings => select(&imp.nav_footer_list, &imp.nav_settings_row),
            SidebarPage::Collection
            | SidebarPage::Artist
            | SidebarPage::ArtistTopSongs
            | SidebarPage::BrowseDrilldown => {}
        }
    }

    fn apply_page_transition(&self, page: SidebarPage, preserve_history: bool) {
        self.begin_detail_request();
        let imp = self.imp();
        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        if !preserve_history {
            match &page {
                SidebarPage::Collection
                | SidebarPage::Artist
                | SidebarPage::ArtistTopSongs
                | SidebarPage::BrowseDrilldown => {
                    if prev != page {
                        self.push_nav_history(prev);
                    }
                }
                SidebarPage::Settings => {
                    imp.nav_history.borrow_mut().clear();
                }
                other => {
                    imp.nav_history.borrow_mut().clear();
                    *imp.last_browse_page.borrow_mut() = other.clone();
                }
            }
        }

        imp.current_detail.set(None);
        match &page {
            SidebarPage::Search => {
                imp.content_stack.set_visible_child_name("search");
                imp.content_nav_page.set_title("Search");
                imp.header_title.set_subtitle(am_core::tr("Search"));
                if !preserve_history {
                    self.emit_action(UiAction::LoadSearchLanding { force: false });
                }
            }
            SidebarPage::Home => {
                self.set_signed_in(imp.signed_in.get());
                imp.content_stack.set_visible_child_name("home");
                imp.content_nav_page.set_title("Home");
                imp.header_title.set_subtitle("For You");
                if !preserve_history && imp.signed_in.get() {
                    self.emit_action(UiAction::LoadHome { force: false });
                }
            }
            SidebarPage::New => {
                imp.content_stack.set_visible_child_name("new");
                imp.content_nav_page.set_title("New");
                imp.header_title.set_subtitle("Browse Music");
                if !preserve_history {
                    let genre_id = imp.selected_new_genre_id.borrow().clone();
                    self.emit_action(UiAction::LoadNew {
                        force: false,
                        genre_id,
                    });
                }
            }
            SidebarPage::Radio => {
                imp.radio_guest_banner.set_visible(!imp.signed_in.get());
                imp.content_stack.set_visible_child_name("radio");
                imp.content_nav_page.set_title("Radio");
                imp.header_title.set_subtitle("On-Demand Radio");
                if !preserve_history {
                    self.emit_action(UiAction::LoadRadio { force: false });
                }
            }
            SidebarPage::LibraryRecentlyAdded
            | SidebarPage::LibraryArtists
            | SidebarPage::LibraryAlbums
            | SidebarPage::LibrarySongs
            | SidebarPage::LibraryMadeForYou
            | SidebarPage::PlaylistsAll => {
                let tab = page.library_tab().expect("library tab");
                imp.content_stack.set_visible_child_name("library");
                imp.content_nav_page.set_title(tab.title());
                imp.header_title
                    .set_subtitle(if tab == LibraryTab::Playlists {
                        "Playlists"
                    } else {
                        "Personal Library"
                    });
                self.switch_library_tab_immediate(tab);
                if !preserve_history {
                    self.emit_action(UiAction::LoadLibrary { tab, reset: false });
                }
            }
            SidebarPage::PlaylistsFavorites => {
                if !imp.signed_in.get() {
                    imp.content_stack.set_visible_child_name("collection");
                    imp.content_nav_page.set_title("Favorite Songs");
                    imp.header_title.set_subtitle("Playlists");
                    imp.collection_stack.set_visible_child_name("signed_out");
                } else if !preserve_history {
                    self.emit_action(UiAction::OpenFavoriteSongs);
                }
            }
            SidebarPage::UserPlaylist(pid) => {
                let title = imp
                    .sidebar_playlists
                    .borrow()
                    .iter()
                    .find(|p| p.id == *pid)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "Playlist".to_string());
                if preserve_history {
                    imp.content_stack.set_visible_child_name("collection");
                    imp.content_nav_page.set_title(&title);
                    imp.header_title.set_subtitle("Playlist");
                } else {
                    self.emit_action(UiAction::OpenLibraryPlaylist {
                        playlist_id: pid.clone(),
                        title,
                    });
                }
            }
            SidebarPage::Artist => {
                switch_stack_page(&imp.content_stack, "artist", 200);
                if preserve_history && imp.current_artist_id.borrow().is_some() {
                    imp.content_nav_page
                        .set_title(&imp.artist_title_label.label());
                } else {
                    imp.content_nav_page.set_title("Artist");
                }
                imp.header_title.set_subtitle("Artist Detail");
            }
            SidebarPage::ArtistTopSongs => {
                switch_stack_page(&imp.content_stack, "artist_top_songs", 200);
                imp.content_nav_page.set_title(am_core::tr("Top Songs"));
                imp.header_title
                    .set_subtitle(imp.artist_title_label.label().as_str());
            }
            SidebarPage::Collection => {
                imp.content_stack.set_visible_child_name("collection");
                if preserve_history && imp.current_collection_id.borrow().is_some() {
                    imp.content_nav_page
                        .set_title(&imp.collection_title_label.label());
                } else {
                    imp.content_nav_page.set_title("Album / Playlist");
                }
                imp.header_title.set_subtitle("Collection");
            }
            SidebarPage::BrowseDrilldown => {
                imp.content_stack.set_visible_child_name("browse_drilldown");
                imp.content_nav_page.set_title("Browse");
                imp.header_title.set_subtitle("Discovery");
            }
            SidebarPage::Settings => {
                imp.settings_page.pop_to_root();
                imp.content_stack.set_visible_child_name("settings");
                imp.content_nav_page.set_title("Settings");
                self.emit_action(UiAction::RefreshCacheStats);
            }
        }

        *imp.current_page.borrow_mut() = page.clone();
        self.sync_sidebar_selection(&page);
        self.close_navigation_drawer();
        self.sync_content_header();
        if !imp.suppress_page_persist.get()
            && !preserve_history
            && let Some(key) = page.persist_key()
        {
            self.emit_action(UiAction::PersistLastPage(key.to_string()));
        }
    }

    /// 切换主内容区页面（记忆顶层大页供下次启动自动恢复）。
    pub fn navigate_to(&self, page: SidebarPage) {
        self.apply_page_transition(page, false);
    }

    pub fn begin_detail_request(&self) -> u64 {
        self.finish_detail_loading();
        self.imp().artist_top_songs_restore_request.set(None);
        let request = self.imp().detail_request.get().wrapping_add(1);
        self.imp().detail_request.set(request);
        request
    }

    pub fn is_detail_request_current(&self, request: u64) -> bool {
        self.imp().detail_request.get() == request
    }

    pub fn begin_detail_navigation(&self, page: &SidebarPage) -> u64 {
        let imp = self.imp();
        if imp.current_detail.get().is_some() && self.is_browsing_page(page) {
            self.push_nav_history(page.clone());
        }
        self.begin_detail_request()
    }

    pub fn remember_detail_navigation(&self, request: u64) {
        self.imp().current_detail.set(Some(request));
    }

    pub fn has_detail_history(&self, request: u64) -> bool {
        let imp = self.imp();
        imp.current_detail.get() == Some(request)
            || imp
                .nav_history
                .borrow()
                .iter()
                .any(|(_, previous)| *previous == Some(request))
    }

    pub fn is_browsing_page(&self, page: &SidebarPage) -> bool {
        *self.imp().current_page.borrow() == *page
    }

    pub fn set_detail_load_status(&self, message: &str) {
        self.finish_detail_loading();
        self.set_status_text(message);
        self.imp().header_title.set_subtitle(message);
        self.imp().artist_loading_spinner.set_visible(false);
        self.imp().collection_loading_spinner.set_visible(false);
    }

    pub fn finish_detail_loading(&self) {
        self.imp().detail_loading_pending.set(false);
    }

    pub fn present_empty_favorite_songs(&self) {
        let imp = self.imp();
        self.set_collection_empty_state(
            "starred-symbolic",
            am_core::tr("No Favorite Songs"),
            am_core::tr("Mark songs with ★ to create and populate your Favorite Songs playlist."),
        );
        imp.content_stack.set_visible_child_name("collection");
        imp.content_nav_page
            .set_title(am_core::tr("Favorite Songs"));
        imp.header_title.set_subtitle(am_core::tr("Playlists"));
        self.sync_content_header();
    }

    pub fn complete_album_preview(&self, id: &str) -> Option<SearchResultItem> {
        let imp = self.imp();
        if imp.collection_complete_album.borrow().as_deref() != Some(id) {
            return None;
        }
        Some(SearchResultItem {
            id: id.to_owned(),
            kind: SearchResultKind::Album,
            title: imp.collection_title_label.label().to_string(),
            subtitle: imp.collection_subtitle_label.label().to_string(),
            artwork_url: imp.collection_artwork_url.borrow().clone(),
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        })
    }

    pub fn present_detail_loading(&self, item: &SearchResultItem, target: SidebarPage) {
        let imp = self.imp();
        let request = imp.detail_request.get();
        let target = if target == SidebarPage::Artist
            && imp.artist_top_songs_restore_request.take() == Some(request)
        {
            SidebarPage::ArtistTopSongs
        } else {
            target
        };
        let artist = item.kind == SearchResultKind::Artist;
        let previous = imp.current_page.borrow().clone();
        if previous != target && matches!(target, SidebarPage::Artist | SidebarPage::Collection) {
            self.push_nav_history(previous);
        }
        *imp.current_page.borrow_mut() = target.clone();
        imp.detail_loading_pending.set(true);
        let title = item.title.clone();
        let weak = self.downgrade();
        glib::timeout_add_local_once(Duration::from_millis(120), move || {
            if let Some(win) = weak.upgrade()
                && win.is_detail_request_current(request)
                && win.imp().detail_loading_pending.get()
            {
                let imp = win.imp();
                let (stack, spinner, child) = if artist {
                    (&imp.artist_stack, &imp.artist_loading_spinner, "artist")
                } else {
                    (
                        &imp.collection_stack,
                        &imp.collection_loading_spinner,
                        "collection",
                    )
                };
                stack.set_transition_type(gtk::StackTransitionType::None);
                spinner.set_visible(true);
                stack.set_visible_child_name("loading");
                win.sync_sidebar_selection(&target);
                imp.content_nav_page.set_title(&title);
                imp.header_title.set_subtitle("");
                imp.content_stack.set_visible_child_name(child);
                win.close_navigation_drawer();
                win.sync_content_header();
            }
        });
    }

    pub fn last_page_key(&self) -> Option<&'static str> {
        let imp = self.imp();
        match &*imp.current_page.borrow() {
            SidebarPage::UserPlaylist(_) | SidebarPage::PlaylistsFavorites => {
                Some("playlist_detail")
            }
            SidebarPage::Collection if imp.current_collection_is_playlist.get() => {
                Some("playlist_detail")
            }
            page => page
                .persist_key()
                .or_else(|| imp.last_browse_page.borrow().persist_key()),
        }
    }

    fn open_sidebar_user_playlist(&self, playlist_id: String, _title: String) {
        self.navigate_to(SidebarPage::UserPlaylist(playlist_id));
    }

    /// 返回上一浏览页面（支持多级 `LibraryArtists -> Artist -> Collection` 返回栈）。
    pub fn navigate_back(&self) {
        let imp = self.imp();
        if self.in_search_section() {
            self.close_search_section();
            return;
        }
        let popped = imp.nav_history.borrow_mut().pop();
        if let Some((target, request)) = popped {
            let top_songs = target == SidebarPage::ArtistTopSongs;
            let artist_page = matches!(target, SidebarPage::Artist | SidebarPage::ArtistTopSongs);
            let artist_is_loaded = artist_page && request == imp.loaded_artist_history_id.get();
            if artist_page && request.is_some() && !artist_is_loaded {
                // Keep the visible page through the loading grace period until
                // the referenced artist can replace the shared detail widgets.
                *imp.current_page.borrow_mut() = target;
            } else {
                let prev = imp.suppress_page_persist.replace(true);
                if artist_is_loaded && imp.current_artist_id.borrow().is_some() {
                    imp.artist_stack.set_visible_child_name("loaded");
                }
                self.apply_page_transition(target, true);
                imp.suppress_page_persist.set(prev);
            }
            if let Some(history_id) = request {
                self.remember_detail_navigation(history_id);
                if !artist_is_loaded {
                    let request = self.begin_detail_request();
                    if top_songs {
                        imp.artist_top_songs_restore_request.set(Some(request));
                    }
                    self.emit_action(UiAction::RestoreDetail {
                        history_id,
                        request,
                    });
                }
            }
            return;
        }
        let current = self.imp().current_page.borrow().clone();
        let fallback = if matches!(
            current,
            SidebarPage::UserPlaylist(_) | SidebarPage::PlaylistsFavorites
        ) {
            SidebarPage::PlaylistsAll
        } else {
            let last = self.imp().last_browse_page.borrow().clone();
            if last == current {
                SidebarPage::Search
            } else {
                last
            }
        };
        let prev = self.imp().suppress_page_persist.replace(true);
        self.navigate_to(fallback);
        self.imp().suppress_page_persist.set(prev);
    }

    /// 启动时恢复上次关闭前所在的顶层页面（不会反写配置，也不锁定用户导航标志）。
    pub fn restore_startup_page(&self, page: SidebarPage) {
        let signed_in = self.imp().signed_in.get();
        let target = match page {
            SidebarPage::Collection
            | SidebarPage::Artist
            | SidebarPage::ArtistTopSongs
            | SidebarPage::UserPlaylist(_) => SidebarPage::for_startup(None, signed_in),
            other => other,
        };
        let prev = self.imp().suppress_page_persist.replace(true);
        self.navigate_to(target);
        self.imp().suppress_page_persist.set(prev);
    }

    /// 切换至主内容区 Settings 页并压入内置 `Account & Wrapper v2` 子页面（零全窗对话框遮罩）。
    pub fn navigate_to_account_settings(&self) {
        self.begin_detail_request();
        let imp = self.imp();
        self.set_lyrics_open(false);
        imp.nav_history.borrow_mut().clear();
        imp.current_detail.set(None);
        *imp.current_page.borrow_mut() = SidebarPage::Settings;
        imp.content_stack.set_visible_child_name("settings");
        imp.content_nav_page.set_title("Settings");
        self.sync_sidebar_selection(&SidebarPage::Settings);
        self.close_navigation_drawer();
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

enum LibraryContainer<'a> {
    List(&'a gtk::ListBox),
    Grid(&'a CoverGrid),
}

/// Clear `AdwHeaderBar`'s hardcoded 6px `GtkBox::spacing` on `.start`/`.end` so CSS `border-spacing: 8px` controls the exact gap.
fn clear_adw_header_box_spacing(root: &gtk::Widget) {
    if let Some(bx) = root.downcast_ref::<gtk::Box>()
        && (bx.has_css_class("start") || bx.has_css_class("end"))
    {
        bx.set_spacing(0);
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        clear_adw_header_box_spacing(&c);
        child = c.next_sibling();
    }
}

fn clear_list_box(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn clear_flow_box(flow: &gtk::FlowBox) {
    while let Some(child) = flow.first_child() {
        flow.remove(&child);
    }
}

fn clear_box_children(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardGeometry {
    GridSquare,
    HeroPoster,
    HeroSquareComposite,
    WideHero,
}

fn detail_prefetch_for_open(action: UiAction) -> Option<UiAction> {
    let (item, library) = match action {
        UiAction::OpenSearchResult(item) => (item, false),
        UiAction::OpenLibraryItem(item) => (item, true),
        UiAction::OpenDiscoveryItem(card) => {
            let kind = match card.kind {
                DiscoveryCardKind::Album => SearchResultKind::Album,
                DiscoveryCardKind::Artist => SearchResultKind::Artist,
                DiscoveryCardKind::Playlist => SearchResultKind::Playlist,
                DiscoveryCardKind::Song | DiscoveryCardKind::Station => return None,
            };
            (
                SearchResultItem {
                    id: card.id,
                    kind,
                    title: card.title,
                    subtitle: card.subtitle,
                    artwork_url: card.artwork_url,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                },
                card.is_library,
            )
        }
        _ => return None,
    };
    (item.kind != SearchResultKind::Song).then_some(UiAction::PrefetchDetail { item, library })
}

fn sidebar_playlist_prefetch(id: String, title: String) -> UiAction {
    UiAction::PrefetchDetail {
        item: SearchResultItem {
            id,
            kind: SearchResultKind::Playlist,
            title,
            subtitle: String::new(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        },
        library: true,
    }
}

fn thumbnail_bucket_px(width_px: i32, height_px: i32) -> u32 {
    let max_side = width_px.max(height_px);
    if max_side <= 64 {
        160
    } else if max_side <= 300 {
        600
    } else {
        800
    }
}

fn thumb_cache_key(url: &str, target_px: u32) -> String {
    format!("{target_px}:{url}")
}

fn shelf_click_step_px(page_size: f64) -> f64 {
    (page_size * 0.45).clamp(240.0, 440.0)
}

fn radial_pager_alpha(
    pointer: Option<(f64, f64)>,
    center: Option<(f64, f64)>,
    can_scroll_dir: bool,
) -> f64 {
    if !can_scroll_dir {
        return 0.0;
    }
    let (Some((mx, my)), Some((bx, by))) = (pointer, center) else {
        return 0.0;
    };
    const R_OUT: f64 = 140.0;
    const R_IN: f64 = 36.0;
    let d = ((mx - bx).powi(2) + (my - by).powi(2)).sqrt();
    let t = ((R_OUT - d) / (R_OUT - R_IN)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hold_scroll_step(
    cur: f64,
    lower: f64,
    max_val: f64,
    direction: f64,
    dt_sec: f64,
) -> Option<(f64, bool)> {
    if dt_sec <= 0.0 {
        return None;
    }
    let next = (cur + direction * 720.0 * dt_sec).clamp(lower, max_val);
    let at_edge =
        (direction < 0.0 && next <= lower + 0.5) || (direction > 0.0 && next >= max_val - 0.5);
    Some((next, at_edge))
}

fn attach_horizontal_edge_pagers(
    overlay: &gtk::Overlay,
    scroll: &gtk::ScrolledWindow,
    compact: bool,
) {
    let build_btn = |is_start: bool| -> gtk::Button {
        let btn = gtk::Button::builder()
            .icon_name(if is_start {
                "go-previous-symbolic"
            } else {
                "go-next-symbolic"
            })
            .tooltip_text(if is_start { "Previous" } else { "Next" })
            .halign(if is_start {
                gtk::Align::Start
            } else {
                gtk::Align::End
            })
            .valign(gtk::Align::Center)
            .opacity(0.0)
            .can_target(false)
            .focus_on_click(false)
            .focusable(false)
            .build();
        if is_start {
            btn.set_margin_start(12);
        } else {
            // 右侧避让主页面纵向滚动条
            btn.set_margin_end(12);
        }
        if !compact {
            // 卡片货架按钮垂直对齐封面视觉中心
            btn.set_margin_bottom(36);
        }
        btn.add_css_class("flat");
        btn.add_css_class("circular");
        btn.add_css_class("hesper-shelf-pager-btn");
        btn.add_css_class(if is_start {
            "hesper-shelf-pager-start"
        } else {
            "hesper-shelf-pager-end"
        });
        if compact {
            btn.add_css_class("hesper-shelf-pager-btn-compact");
        }
        btn
    };

    overlay.add_css_class("hesper-horizontal-pager");
    let prev_btn = build_btn(true);
    let next_btn = build_btn(false);
    overlay.add_overlay(&prev_btn);
    overlay.add_overlay(&next_btn);

    let hadj = scroll.hadjustment();
    let pointer_pos: std::rc::Rc<std::cell::Cell<Option<(f64, f64)>>> =
        std::rc::Rc::new(std::cell::Cell::new(None));
    let prev_pressed = std::rc::Rc::new(std::cell::Cell::new(false));
    let next_pressed = std::rc::Rc::new(std::cell::Cell::new(false));
    let prev_target_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let prev_current_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let next_target_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let next_current_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let fade_tick_active = std::rc::Rc::new(std::cell::Cell::new(false));

    let button_center = |btn: &gtk::Button, ov: &gtk::Overlay| -> Option<(f64, f64)> {
        let bounds = btn.compute_bounds(ov)?;
        let w = bounds.width() as f64;
        let h = bounds.height() as f64;
        if w > 0.0 && h > 0.0 {
            Some((bounds.x() as f64 + w * 0.5, bounds.y() as f64 + h * 0.5))
        } else {
            None
        }
    };

    let sync_buttons = {
        let overlay_w = overlay.downgrade();
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let prev_pressed_c = std::rc::Rc::clone(&prev_pressed);
        let next_pressed_c = std::rc::Rc::clone(&next_pressed);
        let prev_target_c = std::rc::Rc::clone(&prev_target_alpha);
        let prev_curr_c = std::rc::Rc::clone(&prev_current_alpha);
        let next_target_c = std::rc::Rc::clone(&next_target_alpha);
        let next_curr_c = std::rc::Rc::clone(&next_current_alpha);
        let fade_active_c = std::rc::Rc::clone(&fade_tick_active);
        let adj_c = hadj.clone();
        let prev_c = prev_btn.clone();
        let next_c = next_btn.clone();
        move || {
            let max_val = (adj_c.upper() - adj_c.page_size()).max(adj_c.lower());
            let scrollable = max_val > adj_c.lower() + 2.0;
            let can_left = scrollable && adj_c.value() > adj_c.lower() + 1.0;
            let can_right = scrollable && adj_c.value() + adj_c.page_size() < adj_c.upper() - 1.0;

            let ov_opt = overlay_w.upgrade();
            let (left_center, right_center) = if let Some(ref ov) = ov_opt {
                (button_center(&prev_c, ov), button_center(&next_c, ov))
            } else {
                (None, None)
            };

            let ptr = pointer_c.get();
            let left_alpha = if can_left && prev_pressed_c.get() {
                1.0
            } else {
                radial_pager_alpha(ptr, left_center, can_left)
            };
            let right_alpha = if can_right && next_pressed_c.get() {
                1.0
            } else {
                radial_pager_alpha(ptr, right_center, can_right)
            };

            prev_target_c.set(left_alpha);
            next_target_c.set(right_alpha);
            prev_c.set_can_target(left_alpha > 0.05);
            next_c.set_can_target(right_alpha > 0.05);

            if (prev_curr_c.get() - left_alpha).abs() <= 0.005
                && (next_curr_c.get() - right_alpha).abs() <= 0.005
            {
                prev_curr_c.set(left_alpha);
                next_curr_c.set(right_alpha);
                prev_c.set_opacity(left_alpha);
                next_c.set_opacity(right_alpha);
                return;
            }

            if !fade_active_c.get()
                && let Some(ov) = ov_opt
            {
                fade_active_c.set(true);
                let prev_w = prev_c.downgrade();
                let next_w = next_c.downgrade();
                let pt_c = std::rc::Rc::clone(&prev_target_c);
                let pc_c = std::rc::Rc::clone(&prev_curr_c);
                let nt_c = std::rc::Rc::clone(&next_target_c);
                let nc_c = std::rc::Rc::clone(&next_curr_c);
                let active_c = std::rc::Rc::clone(&fade_active_c);
                let last_time: std::cell::Cell<Option<i64>> = std::cell::Cell::new(None);
                ov.add_tick_callback(move |ov, clock| {
                    let (Some(pb), Some(nb)) = (prev_w.upgrade(), next_w.upgrade()) else {
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    };
                    if !ov.is_mapped() {
                        let p_val = pt_c.get();
                        let n_val = nt_c.get();
                        pc_c.set(p_val);
                        nc_c.set(n_val);
                        pb.set_opacity(p_val);
                        nb.set_opacity(n_val);
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    }
                    let now = clock.frame_time();
                    let prev_t = match last_time.get() {
                        Some(t) => t,
                        None => {
                            last_time.set(Some(now));
                            return glib::ControlFlow::Continue;
                        }
                    };
                    last_time.set(Some(now));
                    let dt_sec = ((now - prev_t) as f64 / 1_000_000.0).clamp(0.0, 0.05);
                    if dt_sec <= 0.0 {
                        return glib::ControlFlow::Continue;
                    }
                    let k = 1.0 - (-dt_sec / 0.045).exp();
                    let step_alpha =
                        |curr_cell: &std::cell::Cell<f64>, target: f64| -> (f64, bool) {
                            let cur = curr_cell.get();
                            let next_val = cur + (target - cur) * k;
                            if (target - next_val).abs() <= 0.005 {
                                curr_cell.set(target);
                                (target, true)
                            } else {
                                curr_cell.set(next_val);
                                (next_val, false)
                            }
                        };
                    let (p_val, p_done) = step_alpha(&pc_c, pt_c.get());
                    let (n_val, n_done) = step_alpha(&nc_c, nt_c.get());
                    pb.set_opacity(p_val);
                    nb.set_opacity(n_val);
                    if p_done && n_done {
                        active_c.set(false);
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                });
            }
        }
    };
    sync_buttons();

    {
        let sync_c = sync_buttons.clone();
        hadj.connect_changed(move |_| sync_c());
    }
    {
        let sync_c = sync_buttons.clone();
        hadj.connect_value_changed(move |_| sync_c());
    }

    let motion = gtk::EventControllerMotion::new();
    motion.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let sync_c = sync_buttons.clone();
        motion.connect_enter(move |_, x, y| {
            pointer_c.set(Some((x, y)));
            sync_c();
        });
    }
    {
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let sync_c = sync_buttons.clone();
        motion.connect_motion(move |_, x, y| {
            pointer_c.set(Some((x, y)));
            sync_c();
        });
    }
    {
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let sync_c = sync_buttons;
        motion.connect_leave(move |_| {
            pointer_c.set(None);
            sync_c();
        });
    }
    overlay.add_controller(motion);

    let anim_gen = std::rc::Rc::new(std::cell::Cell::new(0u64));
    let wire_step = |btn: &gtk::Button,
                     direction: f64,
                     press_active: std::rc::Rc<std::cell::Cell<bool>>| {
        let is_holding = std::rc::Rc::new(std::cell::Cell::new(false));
        let hold_timer: std::rc::Rc<std::cell::RefCell<Option<glib::SourceId>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));

        let gesture = gtk::GestureClick::new();
        gesture.set_button(1);
        gesture.set_propagation_phase(gtk::PropagationPhase::Capture);

        let make_stop_hold = || {
            let press_c = std::rc::Rc::clone(&press_active);
            let hold_c = std::rc::Rc::clone(&is_holding);
            let timer_c = std::rc::Rc::clone(&hold_timer);
            let gen_c = std::rc::Rc::clone(&anim_gen);
            let btn_w = btn.downgrade();
            move || {
                press_c.set(false);
                if let Some(b) = btn_w.upgrade() {
                    b.remove_css_class("is-pressed");
                }
                if let Some(id) = timer_c.borrow_mut().take() {
                    id.remove();
                }
                if hold_c.replace(false) {
                    gen_c.set(gen_c.get().wrapping_add(1));
                }
            }
        };

        {
            let scroll_w = scroll.downgrade();
            let adj_c = hadj.clone();
            let gen_c = std::rc::Rc::clone(&anim_gen);
            let press_c = std::rc::Rc::clone(&press_active);
            let hold_c = std::rc::Rc::clone(&is_holding);
            let timer_c = std::rc::Rc::clone(&hold_timer);
            let btn_w = btn.downgrade();
            gesture.connect_pressed(move |g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
                press_c.set(true);
                hold_c.set(false);
                if let Some(b) = btn_w.upgrade() {
                    b.add_css_class("is-pressed");
                }
                if let Some(id) = timer_c.borrow_mut().take() {
                    id.remove();
                }

                let scroll_w2 = scroll_w.clone();
                let adj2 = adj_c.clone();
                let gen2 = std::rc::Rc::clone(&gen_c);
                let press2 = std::rc::Rc::clone(&press_c);
                let hold2 = std::rc::Rc::clone(&hold_c);
                let timer2 = std::rc::Rc::clone(&timer_c);
                let btn_w2 = btn_w.clone();

                let sid = glib::timeout_add_local_once(
                    std::time::Duration::from_millis(220),
                    move || {
                        *timer2.borrow_mut() = None;
                        let (Some(sc), Some(b)) = (scroll_w2.upgrade(), btn_w2.upgrade()) else {
                            press2.set(false);
                            return;
                        };
                        if !press2.get() || !b.can_target() {
                            return;
                        }
                        hold2.set(true);
                        let my_gen = gen2.get().wrapping_add(1);
                        gen2.set(my_gen);
                        let last_time: std::cell::Cell<Option<i64>> = std::cell::Cell::new(None);
                        let btn_tick_w = btn_w2.clone();
                        sc.add_tick_callback(move |sc, clock| {
                            if !sc.is_mapped()
                                || !press2.get()
                                || !hold2.get()
                                || gen2.get() != my_gen
                            {
                                press2.set(false);
                                hold2.set(false);
                                if let Some(b) = btn_tick_w.upgrade() {
                                    b.remove_css_class("is-pressed");
                                }
                                return glib::ControlFlow::Break;
                            }
                            let now = clock.frame_time();
                            let prev_t = match last_time.get() {
                                Some(t) => t,
                                None => {
                                    last_time.set(Some(now));
                                    return glib::ControlFlow::Continue;
                                }
                            };
                            last_time.set(Some(now));
                            let dt_sec = ((now - prev_t) as f64 / 1_000_000.0).clamp(0.0, 0.05);
                            let lower = adj2.lower();
                            let max_val = (adj2.upper() - adj2.page_size()).max(lower);
                            let cur = adj2.value();
                            let Some((next, at_edge)) =
                                hold_scroll_step(cur, lower, max_val, direction, dt_sec)
                            else {
                                return glib::ControlFlow::Continue;
                            };
                            adj2.set_value(next);
                            if at_edge {
                                press2.set(false);
                                hold2.set(false);
                                if let Some(b) = btn_tick_w.upgrade() {
                                    b.remove_css_class("is-pressed");
                                }
                                glib::ControlFlow::Break
                            } else {
                                glib::ControlFlow::Continue
                            }
                        });
                    },
                );
                *timer_c.borrow_mut() = Some(sid);
            });
        }

        {
            let stop = make_stop_hold();
            let hold_c = std::rc::Rc::clone(&is_holding);
            let scroll_w = scroll.downgrade();
            let adj_c = hadj.clone();
            let gen_c = std::rc::Rc::clone(&anim_gen);
            let btn_w = btn.downgrade();
            gesture.connect_released(move |_, _, x, y| {
                let was_holding = hold_c.get();
                stop();
                if was_holding {
                    return;
                }
                let Some(b) = btn_w.upgrade() else {
                    return;
                };
                if x < 0.0 || y < 0.0 || x > b.width() as f64 || y > b.height() as f64 {
                    return;
                }
                let Some(sc) = scroll_w.upgrade() else {
                    return;
                };
                let start = adj_c.value();
                let step = shelf_click_step_px(adj_c.page_size());
                let max_val = (adj_c.upper() - adj_c.page_size()).max(adj_c.lower());
                let target = (start + direction * step).clamp(adj_c.lower(), max_val);
                if (target - start).abs() < 0.5 {
                    return;
                }
                let my_gen = gen_c.get().wrapping_add(1);
                gen_c.set(my_gen);
                let start_time: std::cell::Cell<Option<i64>> = std::cell::Cell::new(None);
                let adj_anim = adj_c.clone();
                let gen_anim = std::rc::Rc::clone(&gen_c);
                sc.add_tick_callback(move |sc, clock| {
                    if !sc.is_mapped() || gen_anim.get() != my_gen {
                        return glib::ControlFlow::Break;
                    }
                    let now = clock.frame_time();
                    let t0 = match start_time.get() {
                        Some(v) => v,
                        None => {
                            start_time.set(Some(now));
                            now
                        }
                    };
                    let progress = ((now - t0) as f64 / 220_000.0).clamp(0.0, 1.0);
                    let eased = 1.0 - (1.0 - progress).powi(3);
                    adj_anim.set_value(start + (target - start) * eased);
                    if progress >= 1.0 {
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                });
            });
        }
        {
            let stop = make_stop_hold();
            gesture.connect_unpaired_release(move |_, _, _, _, _| stop());
        }
        {
            let stop = make_stop_hold();
            gesture.connect_cancel(move |_, _| stop());
        }
        {
            let stop = make_stop_hold();
            btn.connect_unmap(move |_| stop());
        }
        btn.add_controller(gesture);
    };
    wire_step(&prev_btn, -1.0, prev_pressed);
    wire_step(&next_btn, 1.0, next_pressed);
}

fn build_horizontal_edge_pager_overlay(
    scroll: &gtk::ScrolledWindow,
    compact: bool,
) -> gtk::Overlay {
    let overlay = gtk::Overlay::builder().child(scroll).build();
    attach_horizontal_edge_pagers(&overlay, scroll, compact);
    overlay
}

fn build_sidebar_user_playlist_row(item: &SidebarPlaylistItem, is_pinned: bool) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_widget_name(&format!("user_playlist:{}", item.id));

    let hbox = glib::Object::new::<nav_row::NavRowBox>();
    hbox.set_spacing(10);
    hbox.set_valign(gtk::Align::Center);

    let icon = gtk::Image::from_icon_name("folder-music-symbolic");
    icon.set_pixel_size(16);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    icon.add_css_class("hesper-nav-icon");

    let label = gtk::Label::new(Some(&item.name));
    label.set_hexpand(true);
    label.set_xalign(0.0);
    label.set_valign(gtk::Align::Center);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_single_line_mode(true);
    label.add_css_class("hesper-nav-label");

    hbox.append(&icon);
    hbox.append(&label);
    if is_pinned {
        let pin = gtk::Image::from_icon_name("view-pin-symbolic");
        pin.set_pixel_size(12);
        pin.set_valign(gtk::Align::Center);
        pin.add_css_class("dim-label");
        hbox.append(&pin);
    }
    row.set_child(Some(&hbox));
    row
}

impl HesperWindow {
    fn append_catalog_result_rows(
        &self,
        list: &gtk::ListBox,
        items: &[SearchResultItem],
        make_action: fn(SearchResultItem) -> UiAction,
    ) {
        let tx = &self.imp().action_tx;
        for item in items {
            // 必须先关闭 use_markup 再设置 title/subtitle，防止含 `&` 的艺人/曲目名触发 Pango 解析错误并变空白
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(&item.title);
            row.set_subtitle(&item.subtitle);
            row.set_activatable(true);

            if item.kind == SearchResultKind::Song {
                row.add_css_class("hesper-song-action-row");
                row.set_title_lines(1);
                row.set_subtitle_lines(1);
                if let Some(header) = row.first_child() {
                    let mut sibling = header.first_child();
                    while let Some(part) = sibling {
                        sibling = part.next_sibling();
                        if part.has_css_class("title") {
                            let mut child = part.first_child();
                            while let Some(node) = child {
                                child = node.next_sibling();
                                if let Some(label) = node.downcast_ref::<gtk::Label>() {
                                    label.set_single_line_mode(true);
                                    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                                    label.set_wrap(false);
                                    label.set_lines(1);
                                }
                            }
                            break;
                        }
                    }
                }
                self.register_track_row_widget(&item.id, row.upcast_ref());
                let thumb = self.create_track_row_thumb(&item.id, item.artwork_url.as_deref());
                row.add_prefix(&thumb);
            } else if item.artwork_url.is_some() {
                let thumb =
                    self.create_bound_thumb(item.artwork_url.as_deref(), 40, "hesper-drawer-thumb");
                row.add_prefix(&thumb);
            } else {
                let icon_name = match item.kind {
                    SearchResultKind::Song => "audio-x-generic-symbolic",
                    SearchResultKind::Album => "media-optical-symbolic",
                    SearchResultKind::Playlist => "view-list-symbolic",
                    SearchResultKind::Artist => "audio-input-microphone-symbolic",
                };
                row.add_prefix(&gtk::Image::from_icon_name(icon_name));
            }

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
                    .label(am_core::tr("Preview"))
                    .valign(gtk::Align::Center)
                    .halign(gtk::Align::Center)
                    .vexpand(false)
                    .hexpand(false)
                    .build();
                badge.add_css_class("hesper-preview-badge");
                row.add_suffix(&badge);
            }

            if item.kind == SearchResultKind::Song {
                let default_metadata = TrackRowMetadata::default();
                let target = self.track_menu_target(&track_table::TrackTableRow {
                    track_id: &item.id,
                    title: &item.title,
                    artist: &item.subtitle,
                    album: item.track_row.as_ref().map_or("", |r| r.album.as_str()),
                    duration_ms: item.duration_ms,
                    artwork_url: item.artwork_url.as_deref(),
                    metadata: item
                        .track_row
                        .as_ref()
                        .map_or(&default_metadata, |r| &r.row_metadata),
                });
                let more_btn = self.build_track_menu(target.clone(), None);
                row.add_suffix(&more_btn);
                let row_weak = row.downgrade();
                self.attach_right_click_menu(&row, move |win, rect| {
                    let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
                    win.open_track_menu_at(anchor.as_ref(), rect, &target);
                });
            } else {
                let ctx_item = item.clone();
                self.attach_right_click_menu(&row, move |win, rect| {
                    if let Some(target) = win.entity_target_from_item(&ctx_item) {
                        win.open_entity_context_menu_at(rect, target);
                    }
                });
            }

            if item.kind != SearchResultKind::Song {
                let action_btn = gtk::Button::builder()
                    .icon_name("go-next-symbolic")
                    .valign(gtk::Align::Center)
                    .focus_on_click(false)
                    .build();
                action_btn.add_css_class("flat");
                action_btn.add_css_class("circular");
                action_btn.add_css_class("hesper-utility-btn");
                row.add_suffix(&action_btn);

                let tx_btn = tx.clone();
                let item_btn = item.clone();
                action_btn.connect_clicked(move |_| {
                    let _ = tx_btn.try_send(make_action(item_btn.clone()));
                });
            }

            if let Some(prefetch) = detail_prefetch_for_open(make_action(item.clone())) {
                self.wire_detail_prefetch(&row, move || Some(prefetch.clone()));
            }
            let tx_row = tx.clone();
            let item_row = item.clone();
            row.connect_activated(move |_| {
                let _ = tx_row.try_send(make_action(item_row.clone()));
            });

            list.append(&row);
        }
    }

    fn build_cover_card_button<F>(
        &self,
        artwork_url: Option<&str>,
        title: &str,
        subtitle: &str,
        geometry: CardGeometry,
        make_action: F,
    ) -> gtk::Button
    where
        F: Fn() -> UiAction + 'static,
    {
        self.build_cover_card_button_with_frame(artwork_url, title, subtitle, geometry, make_action)
            .0
    }

    fn build_cover_card_button_with_frame<F>(
        &self,
        artwork_url: Option<&str>,
        title: &str,
        subtitle: &str,
        geometry: CardGeometry,
        make_action: F,
    ) -> (gtk::Button, HesperArtworkFrame)
    where
        F: Fn() -> UiAction + 'static,
    {
        let (art_w, art_h, art_css, max_chars) = match geometry {
            CardGeometry::GridSquare => (COVER_CARD_PX, COVER_CARD_PX, "hesper-cover-card-art", 18),
            CardGeometry::HeroPoster => (224, 298, "hesper-hero-card-art", 22),
            CardGeometry::HeroSquareComposite => (224, 224, "hesper-hero-composite-art", 20),
            CardGeometry::WideHero => (
                WIDE_ARTWORK_WIDTH,
                WIDE_ARTWORK_HEIGHT,
                "hesper-wide-hero-art",
                32,
            ),
        };

        let is_grid = geometry == CardGeometry::GridSquare;
        let is_wide_hero = geometry == CardGeometry::WideHero;
        let is_flexible = is_grid || is_wide_hero;
        let is_composite = geometry == CardGeometry::HeroSquareComposite;
        let card_box = gtk::Box::new(gtk::Orientation::Vertical, if is_composite { 0 } else { 8 });
        if !is_flexible {
            card_box.set_size_request(art_w, -1);
            card_box.set_halign(gtk::Align::Start);
            card_box.set_hexpand(false);
        }
        if is_composite {
            card_box.add_css_class("hesper-hero-composite-card");
        }

        let thumb = self.create_bound_thumb_dimensions(artwork_url, art_w, art_h, art_css);
        if is_grid {
            thumb.set_responsive_dimensions(
                COVER_MIN_SIDE,
                art_w,
                COVER_MIN_SIDE,
                art_h,
                Some(1.0),
            );
            thumb.set_halign(gtk::Align::Fill);
            thumb.set_valign(gtk::Align::Start);
        } else if is_wide_hero {
            thumb.set_responsive_dimensions(160, art_w, 1, art_h, Some(WIDE_ARTWORK_ASPECT));
            thumb.set_halign(gtk::Align::Fill);
            thumb.set_valign(gtk::Align::Start);
        } else {
            thumb.set_halign(gtk::Align::Start);
        }
        card_box.append(&thumb);

        let text_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        if is_composite {
            text_box.add_css_class("hesper-hero-composite-footer");
        }

        let title_lbl = gtk::Label::new(Some(title));
        title_lbl.set_xalign(0.0);
        title_lbl.set_halign(gtk::Align::Fill);
        title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_lbl.set_single_line_mode(true);
        title_lbl.set_width_chars(1);
        title_lbl.set_max_width_chars(if is_flexible { 1 } else { max_chars });
        title_lbl.add_css_class("hesper-card-title");
        text_box.append(&title_lbl);

        if !subtitle.trim().is_empty() {
            let localized_sub = am_core::translate_ui_text(subtitle, am_core::active_language())
                .unwrap_or(subtitle);
            let sub_lbl = gtk::Label::new(Some(localized_sub));
            sub_lbl.set_xalign(0.0);
            sub_lbl.set_halign(gtk::Align::Fill);
            sub_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            sub_lbl.set_single_line_mode(true);
            sub_lbl.set_width_chars(1);
            sub_lbl.set_max_width_chars(if is_flexible { 1 } else { max_chars });
            sub_lbl.add_css_class("hesper-card-subtitle");
            text_box.append(&sub_lbl);
        }

        card_box.append(&text_box);

        let btn = gtk::Button::builder()
            .focus_on_click(false)
            .valign(gtk::Align::Start)
            .build();
        if is_flexible {
            btn.set_child(Some(&card_box));
        } else {
            let clamped = adw::Clamp::builder()
                .maximum_size(art_w)
                .tightening_threshold(art_w)
                .halign(gtk::Align::Start)
                .hexpand(false)
                .child(&card_box)
                .build();
            btn.set_child(Some(&clamped));
            btn.set_halign(gtk::Align::Start);
            btn.set_hexpand(false);
        }
        btn.add_css_class("flat");
        btn.add_css_class("hesper-cover-card");
        match geometry {
            CardGeometry::GridSquare => {}
            CardGeometry::HeroPoster | CardGeometry::WideHero => {
                btn.add_css_class("hesper-cover-card-hero");
            }
            CardGeometry::HeroSquareComposite => {
                btn.add_css_class("hesper-cover-card-composite");
            }
        }

        if let Some(prefetch) = detail_prefetch_for_open(make_action()) {
            self.wire_detail_prefetch(&btn, move || Some(prefetch.clone()));
        }
        let tx_btn = self.imp().action_tx.clone();
        btn.connect_clicked(move |_| {
            let _ = tx_btn.try_send(make_action());
        });
        (btn, thumb)
    }

    fn build_category_card_button(&self, cat: &BrowseCategoryViewModel) -> gtk::Button {
        let frame = HesperArtworkFrame::new();
        frame.set_responsive_dimensions(132, 208, 74, 117, Some(CATEGORY_ARTWORK_ASPECT));
        frame.add_css_class("hesper-category-card-frame");
        frame.set_hexpand(true);
        frame.set_halign(gtk::Align::Fill);
        frame.set_valign(gtk::Align::Fill);
        if let Some(url) = cat
            .artwork_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.bind_frame_to_url(&frame, url, 640);
        }

        let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
        scrim.set_valign(gtk::Align::Fill);
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        scrim.set_can_target(false);
        scrim.add_css_class("hesper-category-card-scrim");

        let title_lbl = gtk::Label::new(Some(&cat.name));
        title_lbl.set_xalign(0.0);
        title_lbl.set_halign(gtk::Align::Fill);
        title_lbl.set_valign(gtk::Align::End);
        title_lbl.set_vexpand(true);
        title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_lbl.set_single_line_mode(true);
        title_lbl.set_width_chars(1);
        title_lbl.add_css_class("hesper-category-card-title");
        scrim.append(&title_lbl);

        let overlay = gtk::Overlay::new();
        overlay.set_overflow(gtk::Overflow::Hidden);
        overlay.set_hexpand(true);
        overlay.set_child(Some(&frame));
        overlay.add_overlay(&scrim);
        // Keep the inset stroke above both the artwork and the title gradient.
        let rim = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        rim.set_can_target(false);
        rim.add_css_class("hesper-category-card-rim");
        overlay.add_overlay(&rim);

        let btn = gtk::Button::builder()
            .child(&overlay)
            .focus_on_click(false)
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        btn.add_css_class("flat");
        btn.add_css_class("hesper-category-card");
        btn.set_overflow(gtk::Overflow::Hidden);

        let tx_btn = self.imp().action_tx.clone();
        let title = cat.name.clone();
        let target = cat.target.clone();
        btn.connect_clicked(move |_| {
            let _ = tx_btn.try_send(UiAction::OpenBrowseCategory {
                title: title.clone(),
                target: target.clone(),
            });
        });
        btn
    }

    fn build_wide_square_composite_card(&self, item: &DiscoveryCardItem) -> gtk::Button {
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 8);
        outer.set_halign(gtk::Align::Fill);
        outer.set_hexpand(true);

        let banner_wrap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        banner_wrap.set_layout_manager(Some(glib::Object::new::<cover_grid::WideBannerLayout>()));
        banner_wrap.set_halign(gtk::Align::Fill);
        banner_wrap.set_hexpand(true);
        banner_wrap.set_valign(gtk::Align::Start);

        let banner = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        banner.set_halign(gtk::Align::Fill);
        banner.set_hexpand(true);
        banner.set_valign(gtk::Align::Fill);
        banner.set_vexpand(true);
        banner.add_css_class("hesper-wide-composite-banner");

        let thumb = self.create_bound_thumb_dimensions(
            item.artwork_url.as_deref(),
            175,
            175,
            "hesper-wide-composite-art",
        );
        // The artwork slot must shrink with the 68:39 banner. A fixed
        // 175px thumbnail overflows the banner on smaller screens.
        thumb.set_responsive_size(COVER_MIN_SIDE, 175);
        thumb.set_halign(gtk::Align::Fill);
        thumb.set_valign(gtk::Align::Fill);
        let slot = gtk::AspectFrame::new(0.0, 0.5, 1.0, false);
        slot.set_child(Some(&thumb));
        banner.append(&slot);

        let meta_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        meta_box.set_hexpand(true);
        meta_box.set_valign(gtk::Align::Center);

        let localized_item_subtitle =
            am_core::translate_ui_text(&item.subtitle, am_core::active_language())
                .unwrap_or(&item.subtitle);
        if !localized_item_subtitle.trim().is_empty() {
            let badge_lbl = gtk::Label::new(Some(localized_item_subtitle));
            badge_lbl.set_xalign(0.0);
            badge_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            badge_lbl.set_single_line_mode(true);
            badge_lbl.set_width_chars(1);
            badge_lbl.add_css_class("hesper-wide-composite-badge");
            meta_box.append(&badge_lbl);
        }

        let inner_title = gtk::Label::new(Some(&item.title));
        inner_title.set_xalign(0.0);
        inner_title.set_wrap(true);
        inner_title.set_lines(2);
        inner_title.set_width_chars(1);
        inner_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        inner_title.add_css_class("hesper-card-title");
        meta_box.append(&inner_title);

        banner.append(&meta_box);
        banner_wrap.append(&banner);
        outer.append(&banner_wrap);

        let caption_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let caption_title = gtk::Label::new(Some(&item.title));
        caption_title.set_xalign(0.0);
        caption_title.set_halign(gtk::Align::Fill);
        caption_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        caption_title.set_single_line_mode(true);
        caption_title.set_width_chars(1);
        caption_title.set_max_width_chars(1);
        caption_title.add_css_class("hesper-card-title");
        caption_box.append(&caption_title);

        if !localized_item_subtitle.trim().is_empty() {
            let caption_sub = gtk::Label::new(Some(localized_item_subtitle));
            caption_sub.set_xalign(0.0);
            caption_sub.set_halign(gtk::Align::Fill);
            caption_sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
            caption_sub.set_single_line_mode(true);
            caption_sub.set_width_chars(1);
            caption_sub.set_max_width_chars(1);
            caption_sub.add_css_class("hesper-card-subtitle");
            caption_box.append(&caption_sub);
        }
        outer.append(&caption_box);

        let btn = gtk::Button::builder()
            .child(&outer)
            .focus_on_click(false)
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        btn.add_css_class("flat");
        btn.add_css_class("hesper-cover-card");
        btn.add_css_class("hesper-cover-card-wide-composite");

        let tx_btn = self.imp().action_tx.clone();
        let item_clone = item.clone();
        if let Some(prefetch) = detail_prefetch_for_open(UiAction::OpenDiscoveryItem(item.clone()))
        {
            self.wire_detail_prefetch(&btn, move || Some(prefetch.clone()));
        }
        btn.connect_clicked(move |_| {
            let _ = tx_btn.try_send(UiAction::OpenDiscoveryItem(item_clone.clone()));
        });
        self.attach_discovery_card_context_menu(&btn, item);
        btn
    }

    fn append_horizontal_discovery_cards(
        &self,
        container: &gtk::Box,
        items: &[DiscoveryCardItem],
        is_hero: bool,
        is_wide_hero: bool,
    ) {
        for item in items {
            if is_wide_hero && !item.has_wide_artwork {
                container.append(&self.build_wide_square_composite_card(item));
                continue;
            }
            let geom = if is_wide_hero {
                CardGeometry::WideHero
            } else if is_hero {
                if item.has_portrait_artwork {
                    CardGeometry::HeroPoster
                } else {
                    CardGeometry::HeroSquareComposite
                }
            } else {
                CardGeometry::GridSquare
            };
            let item_clone = item.clone();
            let btn = self.build_cover_card_button(
                item.artwork_url.as_deref(),
                &item.title,
                &item.subtitle,
                geom,
                move || UiAction::OpenDiscoveryItem(item_clone.clone()),
            );
            self.attach_discovery_card_context_menu(&btn, item);
            container.append(&btn);
        }
    }

    fn populate_discovery_shelves(
        &self,
        container: &gtk::Box,
        shelves: &[DiscoveryShelfViewModel],
    ) {
        for shelf in shelves {
            if shelf.items.is_empty() {
                continue;
            }
            let section = gtk::Box::new(gtk::Orientation::Vertical, 10);
            let shelf_title = am_core::translate_ui_text(&shelf.title, am_core::active_language())
                .unwrap_or(&shelf.title);
            let title_lbl = gtk::Label::new(Some(shelf_title));
            title_lbl.set_xalign(0.0);
            title_lbl.set_valign(gtk::Align::Center);
            title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            title_lbl.set_width_chars(1);
            title_lbl.set_max_width_chars(48);
            title_lbl.add_css_class("hesper-shelf-title");
            section.append(&title_lbl);

            let scroll = if shelf.is_wide_hero {
                let rail = CoverRail::new();
                rail.set_wide(true);
                self.append_horizontal_discovery_cards(
                    rail.upcast_ref(),
                    &shelf.items,
                    shelf.is_hero,
                    true,
                );
                let scroll = gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::External)
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .child(&rail)
                    .build();
                rail.bind_scrolled_window(&scroll);
                scroll
            } else if shelf.is_hero {
                let row_box = gtk::Box::new(
                    gtk::Orientation::Horizontal,
                    cover_grid::COVER_CARD_COLUMN_SPACING,
                );
                self.append_horizontal_discovery_cards(
                    &row_box,
                    &shelf.items,
                    shelf.is_hero,
                    false,
                );
                gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::External)
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .child(&row_box)
                    .build()
            } else {
                let rail = CoverRail::new();
                self.append_horizontal_discovery_cards(
                    rail.upcast_ref(),
                    &shelf.items,
                    false,
                    false,
                );
                let scroll = gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::External)
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .child(&rail)
                    .build();
                rail.bind_scrolled_window(&scroll);
                scroll
            };
            let overlay = build_horizontal_edge_pager_overlay(&scroll, false);
            overlay.add_css_class("hesper-cover-rail");
            section.append(&overlay);
            container.append(&section);
        }
    }

    fn append_square_cover_cards(
        &self,
        grid: &CoverGrid,
        items: &[SearchResultItem],
        make_action: fn(SearchResultItem) -> UiAction,
    ) {
        grid.add_css_class("hesper-cover-grid");
        self.append_cover_buttons(grid.upcast_ref(), items, make_action);
    }

    fn append_cover_buttons(
        &self,
        grid: &gtk::Box,
        items: &[SearchResultItem],
        make_action: fn(SearchResultItem) -> UiAction,
    ) {
        for item in items {
            let item_clone = item.clone();
            let (btn, thumb) = self.build_cover_card_button_with_frame(
                item.artwork_url.as_deref(),
                &item.title,
                &item.subtitle,
                CardGeometry::GridSquare,
                move || make_action(item_clone.clone()),
            );
            if item.kind == SearchResultKind::Artist {
                thumb.add_css_class("hesper-search-avatar");
            }
            if matches!(
                item.kind,
                SearchResultKind::Album | SearchResultKind::Playlist
            ) {
                self.imp()
                    .collection_thumb_slots
                    .borrow_mut()
                    .entry(item.id.clone())
                    .or_default()
                    .push(thumb.downgrade());
            }
            let ctx_item = item.clone();
            self.attach_right_click_menu(&btn, move |win, rect| {
                if let Some(target) = win.entity_target_from_item(&ctx_item) {
                    win.open_entity_context_menu_at(rect, target);
                }
            });
            grid.append(&btn);
        }
    }
}

fn build_track_list_row(
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: gtk::Overlay,
    activate_action: UiAction,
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
    row.add_css_class("hesper-song-action-row");
    row.set_use_markup(false);
    row.set_title(&track.title);
    row.set_subtitle(&subtitle);
    row.set_activatable(true);

    row.add_prefix(&win.build_track_star_lead(&track.track_id, &thumb));

    let dur_label = gtk::Label::new(Some(&format_duration_ms(track.duration_ms)));
    dur_label.add_css_class("caption");
    dur_label.add_css_class("dim-label");
    row.add_suffix(&dur_label);

    let queue_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(am_core::tr("Add to Queue"))
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .build();
    queue_btn.add_css_class("flat");
    queue_btn.add_css_class("circular");
    queue_btn.add_css_class("hesper-utility-btn");
    let tx_q = win.imp().action_tx.clone();
    let id_q = track.track_id.clone();
    queue_btn.connect_clicked(move |_| {
        let _ = tx_q.try_send(UiAction::EnqueueTrack {
            track_id: id_q.clone(),
        });
    });
    row.add_suffix(&queue_btn);

    win.register_track_row_widget(&track.track_id, row.upcast_ref());
    let menu_target = win.track_menu_target(&track.into());
    let more_btn = win.build_track_menu(menu_target.clone(), None);
    row.add_suffix(&more_btn);
    let row_weak = row.downgrade();
    win.attach_right_click_menu(&row, move |win, rect| {
        let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
        win.open_track_menu_at(anchor.as_ref(), rect, &menu_target);
    });
    let tx = win.imp().action_tx.clone();
    let win_weak = win.downgrade();
    let clicked_track_id = track.track_id.clone();
    row.connect_activated(move |_| {
        if let Some(win) = win_weak.upgrade() {
            win.mark_track_loading(&clicked_track_id);
        }
        let _ = tx.try_send(activate_action.clone());
    });

    row
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CollectionAudioBadgeKind {
    DolbyAtmos,
    HiResLossless,
    Lossless,
}

impl CollectionAudioBadgeKind {
    fn icon_name(self) -> &'static str {
        match self {
            Self::DolbyAtmos => "hesper-dolby-atmos-symbolic",
            Self::HiResLossless | Self::Lossless => "hesper-lossless-symbolic",
        }
    }

    fn icon_size(self) -> (i32, i32) {
        match self {
            Self::DolbyAtmos => (17, 12),
            Self::HiResLossless | Self::Lossless => (19, 12),
        }
    }

    fn label_for(self, lang: am_core::ResolvedLanguage) -> &'static str {
        match self {
            Self::DolbyAtmos => "Dolby Atmos",
            Self::HiResLossless => match lang {
                am_core::ResolvedLanguage::ZhCn => "高解析度无损",
                am_core::ResolvedLanguage::En => "Hi-Res Lossless",
            },
            Self::Lossless => match lang {
                am_core::ResolvedLanguage::ZhCn => "无损",
                am_core::ResolvedLanguage::En => "Lossless",
            },
        }
    }
}

fn collect_collection_audio_traits(col: &CollectionViewModel) -> Vec<String> {
    let Some(album) = col.album.as_ref() else {
        return Vec::new();
    };
    let mut traits = Vec::new();
    let mut push_unique = |trait_name: &str| {
        let trimmed = trait_name.trim();
        if !trimmed.is_empty() && !traits.iter().any(|existing: &String| existing == trimmed) {
            traits.push(trimmed.to_owned());
        }
    };
    for trait_name in &album.audio_traits {
        push_unique(trait_name);
    }
    for track in &col.tracks {
        for trait_name in &track.row_metadata.audio_traits {
            push_unique(trait_name);
        }
    }
    traits
}

fn resolve_collection_audio_badges(traits: &[String]) -> Vec<CollectionAudioBadgeKind> {
    let mut has_atmos = false;
    let mut has_hi_res = false;
    let mut has_lossless = false;
    for trait_name in traits {
        match trait_name.as_str() {
            "atmos" => has_atmos = true,
            "hi-res-lossless" => has_hi_res = true,
            "lossless" => has_lossless = true,
            _ => {}
        }
    }
    let mut badges = Vec::new();
    if has_atmos {
        badges.push(CollectionAudioBadgeKind::DolbyAtmos);
    }
    if has_hi_res {
        badges.push(CollectionAudioBadgeKind::HiResLossless);
    } else if has_lossless {
        badges.push(CollectionAudioBadgeKind::Lossless);
    }
    badges
}

fn format_collection_duration_ms(ms: u64) -> String {
    let total_mins = (ms + 30_000) / 60_000;
    if total_mins == 0 {
        return format_duration_ms(ms);
    }
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
        if hours > 0 && mins > 0 {
            format!("{hours} 小时 {mins} 分钟")
        } else if hours > 0 {
            format!("{hours} 小时")
        } else {
            format!("{mins} 分钟")
        }
    } else if hours > 0 && mins > 0 {
        format!("{hours} hr {mins} min")
    } else if hours > 0 {
        format!("{hours} hr")
    } else {
        format!("{mins} min")
    }
}

fn build_drawer_autoplay_divider_row() -> gtk::ListBoxRow {
    let row = QueueRow::create();
    row.set_activatable(false);
    row.set_selectable(false);
    row.add_css_class("hesper-drawer-divider");

    let box_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    box_row.set_valign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name("hesper-autoplay-symbolic");
    icon.set_pixel_size(14);
    icon.set_valign(gtk::Align::Center);
    icon.add_css_class("hesper-drawer-autoplay-icon");
    let label = gtk::Label::new(Some(am_core::tr("Continue Playing Similar Music")));
    label.set_xalign(0.0);
    label.set_yalign(0.5);
    label.set_valign(gtk::Align::Center);
    label.set_single_line_mode(true);
    label.add_css_class("caption-heading");
    label.add_css_class("dim-label");
    label.add_css_class("hesper-drawer-divider-label");
    let label_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    label_slot.append(&label);
    label_slot.set_layout_manager(Some(glib::Object::new::<OpticalCenterLayout>()));
    let rule = gtk::Separator::new(gtk::Orientation::Horizontal);
    rule.set_hexpand(true);
    rule.set_valign(gtk::Align::Center);
    rule.add_css_class("hesper-drawer-divider-rule");
    box_row.append(&icon);
    box_row.append(&label_slot);
    box_row.append(&rule);
    row.set_child(Some(&box_row));
    row
}

fn build_drawer_track_row(
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: HesperArtworkFrame,
    drag_group: Option<&Rc<QueueDragGroup>>,
    actions_widget: &impl IsA<gtk::Widget>,
    on_activate: impl Fn() + 'static,
) -> gtk::ListBoxRow {
    let row = if drag_group.is_some() {
        QueueRow::create()
    } else {
        gtk::ListBoxRow::new()
    };
    row.set_activatable(true);
    row.set_selectable(false);
    row.add_css_class("hesper-drawer-row");
    if track.is_current {
        row.add_css_class("hesper-drawer-row-current");
    }

    let outer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    outer.add_css_class("hesper-drawer-row-content");
    outer.set_valign(gtk::Align::Center);
    thumb.set_valign(gtk::Align::Center);
    outer.append(&thumb);

    let meta_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    meta_box.add_css_class("hesper-drawer-meta");
    meta_box.set_hexpand(true);
    meta_box.set_valign(gtk::Align::Center);

    let title =
        track_table::track_title_cell(&track.title, track.row_metadata.explicit, Some("heading"));

    let artist_lbl = gtk::Label::new(Some(&track.artist));
    artist_lbl.set_xalign(0.0);
    artist_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    artist_lbl.set_single_line_mode(true);
    artist_lbl.add_css_class("caption");
    artist_lbl.add_css_class("dim-label");

    meta_box.append(&title);
    meta_box.append(&artist_lbl);
    outer.append(&meta_box);

    let trail_stack = gtk::Stack::new();
    let is_queue_row = drag_group.is_some();
    trail_stack.set_hhomogeneous(is_queue_row);
    trail_stack.set_vhomogeneous(true);
    if is_queue_row {
        trail_stack.set_width_request(38);
    }
    trail_stack.set_halign(gtk::Align::End);
    trail_stack.set_valign(gtk::Align::Center);
    trail_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    trail_stack.set_transition_duration(110);

    let dur_label = gtk::Label::new(Some(&format_duration_ms(track.duration_ms)));
    dur_label.set_width_request(38);
    dur_label.set_halign(gtk::Align::End);
    dur_label.set_valign(gtk::Align::Center);
    dur_label.set_xalign(1.0);
    dur_label.add_css_class("caption");
    dur_label.add_css_class("numeric");
    dur_label.add_css_class("dim-label");
    dur_label.add_css_class("hesper-drawer-duration");
    trail_stack.add_named(&dur_label, Some("duration"));

    actions_widget.as_ref().set_halign(gtk::Align::End);
    actions_widget.as_ref().set_valign(gtk::Align::Center);
    trail_stack.add_named(actions_widget, Some("actions"));
    trail_stack.set_visible_child_name("duration");
    outer.append(&trail_stack);

    let motion = gtk::EventControllerMotion::new();
    let menu_open = Rc::new(Cell::new(false));
    let pointer_inside = Rc::new(Cell::new(false));
    let drag_group_hover = drag_group.cloned();
    let sync_hover: Rc<dyn Fn()> = Rc::new({
        let row_weak = row.downgrade();
        let stack_weak = trail_stack.downgrade();
        let menu_open = Rc::clone(&menu_open);
        let pointer_inside = Rc::clone(&pointer_inside);
        move || {
            let dragging = drag_group_hover
                .as_ref()
                .is_some_and(|g| g.is_dragging.get());
            let held = menu_open.get() && !dragging;
            let hovered = pointer_inside.get() && !dragging;
            let active = held || hovered;
            if let Some(row) = row_weak.upgrade() {
                if hovered {
                    row.add_css_class("is-hovered");
                } else {
                    row.remove_css_class("is-hovered");
                }
                if held {
                    row.add_css_class("is-menu-open");
                } else {
                    row.remove_css_class("is-menu-open");
                }
            }
            if let Some(s) = stack_weak.upgrade() {
                s.set_visible_child_name(if active { "actions" } else { "duration" });
            }
        }
    });
    motion.connect_enter({
        let pointer_inside = Rc::clone(&pointer_inside);
        let sync = Rc::clone(&sync_hover);
        move |_, _, _| {
            pointer_inside.set(true);
            sync();
        }
    });
    motion.connect_leave({
        let pointer_inside = Rc::clone(&pointer_inside);
        let sync = Rc::clone(&sync_hover);
        move |_| {
            pointer_inside.set(false);
            sync();
        }
    });
    let motion_weak = motion.downgrade();
    row.add_controller(motion);

    row.set_child(Some(&outer));
    let hover_hold = track_table::RowHoverHold {
        menu_open,
        pointer_inside,
        motion: motion_weak,
        sync: sync_hover,
    };
    let menu_target = win.track_menu_target(&track.into());
    let row_weak = row.downgrade();
    win.attach_right_click_menu(&row, move |win, rect| {
        let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
        win.open_track_menu_at_with_hold(
            anchor.as_ref(),
            rect,
            &menu_target,
            Some(hover_hold.clone()),
        );
    });

    let activate_cb = std::rc::Rc::new(on_activate);
    let dbl_click = gtk::GestureClick::builder().button(1).build();
    let trail_for_click = trail_stack.downgrade();
    let row_for_click = row.downgrade();
    let dbl_cb = std::rc::Rc::clone(&activate_cb);
    dbl_click.connect_pressed(move |gesture, n_press, x, y| {
        if n_press != 2 {
            return;
        }
        if let (Some(row_w), Some(trail_w)) = (row_for_click.upgrade(), trail_for_click.upgrade())
            && let Some(picked) = row_w.pick(x, y, gtk::PickFlags::DEFAULT)
            && (picked == *trail_w.upcast_ref::<gtk::Widget>() || picked.is_ancestor(&trail_w))
        {
            return;
        }
        gesture.set_state(gtk::EventSequenceState::Claimed);
        dbl_cb();
    });
    row.add_controller(dbl_click);

    row.connect_activate(move |_| {
        activate_cb();
    });
    row
}

fn build_drawer_queue_row(
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: HesperArtworkFrame,
    drag_group: &Rc<QueueDragGroup>,
    kind: &Rc<Cell<QueueDropRowKind>>,
) -> gtk::ListBoxRow {
    let remove_btn = gtk::Button::builder()
        .icon_name("list-remove-symbolic")
        .tooltip_text(am_core::tr("Remove from Up Next"))
        .valign(gtk::Align::Center)
        .halign(gtk::Align::End)
        .focus_on_click(false)
        .width_request(28)
        .height_request(28)
        .build();
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");
    remove_btn.add_css_class("hesper-drawer-action-btn");
    remove_btn.set_cursor_from_name(Some("default"));
    let remove = Rc::clone(kind);
    let tx_rm = win.imp().action_tx.clone();
    remove_btn.connect_clicked(move |_| {
        let _ = tx_rm.try_send(UiAction::RemoveQueueIndex(remove.get().queue_index()));
    });
    let activate_tx = win.imp().action_tx.clone();
    let activate = Rc::clone(kind);
    let row = build_drawer_track_row(
        track,
        win,
        thumb,
        Some(drag_group),
        &remove_btn,
        move || {
            let _ = activate_tx.try_send(UiAction::PlayQueueIndex(activate.get().queue_index()));
        },
    );
    if !win.imp().playback_controls.get().shuffle && !track.is_current {
        let surface = row.child().unwrap();
        surface.set_cursor_from_name(Some("grab"));
        attach_queue_drag_source(&row, &surface, kind, drag_group);
    }
    row
}

fn build_drawer_history_row(
    index: usize,
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: HesperArtworkFrame,
) -> gtk::ListBoxRow {
    let tx = win.imp().action_tx.clone();
    let actions_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    actions_box.set_halign(gtk::Align::End);
    let enqueue_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(am_core::tr("Add to Up Next"))
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .width_request(28)
        .height_request(28)
        .build();
    enqueue_btn.add_css_class("flat");
    enqueue_btn.add_css_class("circular");
    enqueue_btn.add_css_class("hesper-drawer-action-btn");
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
        .tooltip_text(am_core::tr("Remove from History"))
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .width_request(28)
        .height_request(28)
        .build();
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");
    remove_btn.add_css_class("hesper-drawer-action-btn");
    remove_btn.set_cursor_from_name(Some("default"));
    let tx_rm = tx.clone();
    remove_btn.connect_clicked(move |_| {
        let _ = tx_rm.try_send(UiAction::RemoveHistoryIndex(index));
    });
    actions_box.append(&remove_btn);

    let tid_row = track.track_id.clone();
    build_drawer_track_row(track, win, thumb, None, &actions_box, move || {
        let _ = tx.try_send(UiAction::ReplayHistoryTrack {
            track_id: tid_row.clone(),
        });
    })
}

#[cfg(test)]
fn queue_drop_destination(from: usize, target: usize, drop_below: bool) -> Option<usize> {
    let insertion = target.checked_add(usize::from(drop_below))?;
    let destination = if from < insertion {
        insertion.checked_sub(1)?
    } else {
        insertion
    };
    (destination != from).then_some(destination)
}

const QUEUE_DRAG_SCROLL_EDGE_PX: f64 = 52.0;
const QUEUE_DRAG_SCROLL_MAX_PX_S: f64 = 840.0;

fn queue_drag_scroll_velocity(y: f64, viewport_height: f64) -> f64 {
    if viewport_height <= 1.0 {
        return 0.0;
    }
    let edge = QUEUE_DRAG_SCROLL_EDGE_PX.min(viewport_height * 0.35);
    let distance = y.min(viewport_height - y);
    let depth = (1.0 - distance / edge).clamp(0.0, 1.0);
    let direction = if y < viewport_height * 0.5 { -1.0 } else { 1.0 };
    direction * QUEUE_DRAG_SCROLL_MAX_PX_S * depth * depth
}

struct QueueDragAutoScroller {
    scroll: glib::WeakRef<gtk::ScrolledWindow>,
    velocity: Cell<f64>,
    tick: RefCell<Option<gtk::TickCallbackId>>,
    pointer_y: Cell<f64>,
}

impl QueueDragAutoScroller {
    fn attach(win: &HesperWindow) -> Rc<Self> {
        let scroller = Rc::new(Self {
            scroll: win.imp().drawer_up_next_scroll.downgrade(),
            velocity: Cell::new(0.0),
            tick: RefCell::new(None),
            pointer_y: Cell::default(),
        });
        // Capture over the whole window, including the drawer header and the
        // player bar. On leaving the surface keep the last edge velocity until
        // re-entry, cancellation or drag-end. Wayland supplies no global pointer.
        let motion = gtk::DropControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        let scroller_enter = Rc::clone(&scroller);
        motion.connect_enter(move |_, x, y| scroller_enter.update_pointer(x, y));
        let scroller_motion = Rc::clone(&scroller);
        motion.connect_motion(move |_, x, y| scroller_motion.update_pointer(x, y));
        win.add_controller(motion);
        scroller
    }

    fn update_pointer(self: &Rc<Self>, x: f64, y: f64) {
        let Some(scroll) = self.scroll.upgrade() else {
            self.stop();
            return;
        };
        let Some(win) = scroll.root().and_downcast::<HesperWindow>() else {
            return;
        };
        let Some(group) = win
            .imp()
            .active_queue_drag_group
            .borrow()
            .as_ref()
            .cloned()
            .filter(|group| group.is_dragging.get())
        else {
            return;
        };
        let Some(point) =
            win.compute_point(&scroll, &gtk::graphene::Point::new(x as f32, y as f32))
        else {
            return;
        };
        if point.x() < 0.0 || point.x() > scroll.width() as f32 {
            // Leaving sideways holds the existing preview in place.
            self.stop();
            return;
        }
        let height = f64::from(scroll.height());
        let y = f64::from(point.y()).clamp(0.0, height);
        self.pointer_y.set(y);
        self.update_slot(&scroll, &group);
        let vel = queue_drag_scroll_velocity(y, height);
        if vel == 0.0 {
            self.stop();
            return;
        }
        self.velocity.set(vel);
        if self.tick.borrow().is_some() {
            return;
        }
        let scroller_weak = Rc::downgrade(self);
        let group_weak = Rc::downgrade(&group);
        let last_frame = Cell::new(glib::monotonic_time());
        let id = scroll.add_tick_callback(move |scroll, clock| {
            let Some(scroller) = scroller_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let now = clock.frame_time();
            let dt = (now - last_frame.replace(now)).clamp(0, 50_000) as f64 / 1_000_000.0;
            if scroll.is_mapped()
                && let Some(group) = group_weak.upgrade()
                && group.is_dragging.get()
                && scroller.advance(scroll, &group, dt)
            {
                glib::ControlFlow::Continue
            } else {
                scroller.tick.take();
                glib::ControlFlow::Break
            }
        });
        *self.tick.borrow_mut() = Some(id);
    }

    fn update_slot(&self, scroll: &gtk::ScrolledWindow, group: &QueueDragGroup) {
        // The viewport's transform can still describe the previous frame after
        // set_value(). Add the live adjustment to the fixed content coordinates.
        if let Some(list) = group.list_weak.upgrade()
            && let Some(content) = list.parent()
            && let Some(origin) = list.compute_point(&content, &gtk::graphene::Point::zero())
        {
            let y = self.pointer_y.get() + scroll.vadjustment().value() - f64::from(origin.y());
            group.update_drop_from_y(y);
        }
    }

    fn advance(&self, scroll: &gtk::ScrolledWindow, group: &QueueDragGroup, dt: f64) -> bool {
        let adj = scroll.vadjustment();
        let lower = adj.lower();
        let upper = (adj.upper() - adj.page_size()).max(lower);
        let delta = self.velocity.get() * dt;
        let next = (adj.value() + delta).clamp(lower, upper);
        if next != adj.value() {
            adj.set_value(next);
            self.update_slot(scroll, group);
        }
        (self.velocity.get() < 0.0 && next > lower) || (self.velocity.get() > 0.0 && next < upper)
    }

    fn stop(&self) {
        self.velocity.set(0.0);
        if let Some(id) = self.tick.take() {
            id.remove();
        }
    }
}

const QUEUE_DROP_HYSTERESIS_PX: f64 = 6.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum QueueDropRowKind {
    Current {
        queue_index: usize,
    },
    Track {
        queue_index: usize,
        is_autoplay: bool,
    },
    AutoplayDivider {
        first_autoplay_index: usize,
    },
}

impl QueueDropRowKind {
    fn queue_index(self) -> usize {
        match self {
            Self::Current { queue_index } | Self::Track { queue_index, .. } => queue_index,
            Self::AutoplayDivider {
                first_autoplay_index,
            } => first_autoplay_index,
        }
    }
}

struct QueueDropRowEntry {
    row: glib::WeakRef<QueueRow>,
    kind: Rc<Cell<QueueDropRowKind>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct QueueDropChoice {
    /// 规范插入位（`min_insert..=slots.len()`）：「上一行下半区 / 间隙 / 下一行上半区」统一映射到同一个 `insert_index`。
    insert_index: usize,
    /// 用于解析队列操作的目标行。
    target_slot: usize,
    below: bool,
}

#[derive(Clone, Copy, Debug)]
struct QueueSlotBounds {
    top_y: f64,
    height: f64,
    kind: QueueDropRowKind,
}

fn canonical_drop_choice(
    slots: &[QueueSlotBounds],
    insert_index: usize,
) -> Option<QueueDropChoice> {
    if slots.is_empty() {
        return None;
    }
    let min_insert = usize::from(matches!(slots[0].kind, QueueDropRowKind::Current { .. }));
    let clamped = insert_index.clamp(min_insert, slots.len());
    if clamped < slots.len() {
        Some(QueueDropChoice {
            insert_index: clamped,
            target_slot: clamped,
            below: false,
        })
    } else {
        Some(QueueDropChoice {
            insert_index: slots.len(),
            target_slot: slots.len() - 1,
            below: true,
        })
    }
}

fn queue_insert_index_interval(
    slots: &[QueueSlotBounds],
    insert_index: usize,
) -> Option<(f64, f64)> {
    if slots.is_empty() {
        return None;
    }
    let min_insert = usize::from(matches!(slots[0].kind, QueueDropRowKind::Current { .. }));
    if insert_index < min_insert || insert_index > slots.len() {
        return None;
    }
    let lo = if insert_index == min_insert {
        f64::NEG_INFINITY
    } else {
        let prev = slots[insert_index - 1];
        prev.top_y + prev.height * 0.5
    };
    let hi = if insert_index == slots.len() {
        f64::INFINITY
    } else {
        let cur = slots[insert_index];
        cur.top_y + cur.height * 0.5
    };
    Some((lo, hi))
}

fn resolve_queue_drop_slot(
    slots: &[QueueSlotBounds],
    pointer_y: f64,
    prev: Option<QueueDropChoice>,
    hysteresis_px: f64,
) -> Option<QueueDropChoice> {
    if slots.is_empty() {
        return None;
    }
    if let Some(prev_choice) = prev
        && let Some((lo, hi)) = queue_insert_index_interval(slots, prev_choice.insert_index)
        && pointer_y >= lo - hysteresis_px
        && pointer_y <= hi + hysteresis_px
    {
        return Some(prev_choice);
    }

    let min_insert = usize::from(matches!(slots[0].kind, QueueDropRowKind::Current { .. }));
    let index = slots.partition_point(|row| row.top_y + row.height * 0.5 <= pointer_y);
    canonical_drop_choice(slots, index.max(min_insert))
}

#[derive(Default)]
pub(super) struct QueueDragGroup {
    tracks: RefCell<Vec<TrackListItem>>,
    rows: RefCell<Vec<QueueDropRowEntry>>,
    rest_bounds: RefCell<Vec<QueueSlotBounds>>,
    list_weak: glib::WeakRef<gtk::ListBox>,
    divider: Cell<Option<usize>>,
    active_drop_choice: Cell<Option<QueueDropChoice>>,
    source_slot: Cell<Option<usize>>,
    is_dragging: Cell<bool>,
    scroll_stop: RefCell<Option<Rc<dyn Fn()>>>,
}

impl QueueDragGroup {
    fn new(
        tracks: Vec<TrackListItem>,
        scroll_stop: Option<Rc<dyn Fn()>>,
        list: &gtk::ListBox,
    ) -> Self {
        Self {
            tracks: RefCell::new(tracks),
            rows: RefCell::new(Vec::new()),
            rest_bounds: RefCell::new(Vec::new()),
            list_weak: list.downgrade(),
            divider: Cell::new(None),
            active_drop_choice: Cell::new(None),
            source_slot: Cell::new(None),
            is_dragging: Cell::new(false),
            scroll_stop: RefCell::new(scroll_stop),
        }
    }

    fn matches_tracks(&self, incoming: &[TrackListItem]) -> bool {
        let mut tracks = self.tracks.borrow_mut();
        // Only the current row carries playback state. Its queue presentation
        // does not change when playback pauses or resumes during a drag.
        if let (Some(current), Some(next)) = (tracks.first_mut(), incoming.first())
            && current.is_current
            && next.is_current
        {
            current.is_playing = next.is_playing;
        }
        tracks.as_slice() == incoming
    }

    fn register(&self, row: &gtk::ListBoxRow, kind: Rc<Cell<QueueDropRowKind>>) {
        let row = row.downcast_ref::<QueueRow>().unwrap();
        let mut rows = self.rows.borrow_mut();
        if matches!(kind.get(), QueueDropRowKind::AutoplayDivider { .. }) {
            self.divider.set(Some(rows.len()));
        }
        row.commit_slot(rows.len());
        rows.push(QueueDropRowEntry {
            row: row.downgrade(),
            kind,
        });
    }

    fn snapshot_rest_bounds(&self) {
        let Some(list) = self.list_weak.upgrade() else {
            return;
        };
        let rows = self.rows.borrow();
        let mut bounds = Vec::with_capacity(rows.len());
        for entry in rows.iter() {
            if let Some(row) = entry.row.upgrade()
                && let Some(rect) = row.compute_bounds(&list)
            {
                bounds.push(QueueSlotBounds {
                    top_y: f64::from(rect.y()),
                    height: f64::from(rect.height()),
                    kind: entry.kind.get(),
                });
            }
        }
        if bounds.len() == rows.len() {
            *self.rest_bounds.borrow_mut() = bounds;
        }
    }

    fn begin_drag(&self, row: &gtk::ListBoxRow) {
        let Ok(source) = usize::try_from(row.index()) else {
            return;
        };
        self.source_slot.set(Some(source));
        self.is_dragging.set(true);

        self.active_drop_choice.set(None);
        self.snapshot_rest_bounds();
        row.add_css_class("is-dragging");
    }

    fn update_drop_from_y(&self, pointer_y: f64) -> Option<QueueDropChoice> {
        if !self.is_dragging.get() {
            return None;
        }
        let slots = self.rest_bounds.borrow();
        let source = self.source_slot.get()?;
        let mut choice = resolve_queue_drop_slot(
            &slots,
            pointer_y,
            self.active_drop_choice.get(),
            QUEUE_DROP_HYSTERESIS_PX,
        )?;
        // A manual entry cannot become a recommendation. If the current
        // track itself is autoplay, keep both it and its leading divider fixed.
        let first = if matches!(slots[0].kind, QueueDropRowKind::AutoplayDivider { .. })
            && slots
                .get(1)
                .is_some_and(|s| matches!(s.kind, QueueDropRowKind::Current { .. }))
        {
            2
        } else {
            0
        };
        let last = self
            .divider
            .get()
            .filter(|&divider| source < divider)
            .unwrap_or(slots.len());
        choice = canonical_drop_choice(&slots, choice.insert_index.clamp(first, last))?;
        if self.active_drop_choice.replace(Some(choice)) != Some(choice)
            && let Some(row) = self.rows.borrow()[source].row.upgrade()
        {
            row.preview_slot(source, choice.insert_index);
        }
        Some(choice)
    }

    fn clear_drop_target(&self) {
        self.active_drop_choice.set(None);
        if let Some(source) = self.source_slot.get()
            && let Some(row) = self.rows.borrow()[source].row.upgrade()
        {
            row.commit_slot(source);
            if row.index() != source as i32 {
                row.changed();
            }
        }
    }

    fn commit_drop(&self, from: usize, to: usize, promote: bool) {
        let Some(source) = self.source_slot.get() else {
            return;
        };
        let mut rows = self.rows.borrow_mut();
        let Some(row) = rows[source].row.upgrade() else {
            return;
        };
        let target = row.index() as usize;
        let mut tracks = self.tracks.borrow_mut();
        let base = tracks[0].queue_index;
        // Rotate only the crossed range. Removing and inserting at the head
        // would copy the entire tail twice even for a one-row movement.
        if source < target {
            rows[source..=target].rotate_left(1);
            tracks[from - base..=to - base].rotate_left(1);
        } else {
            rows[target..=source].rotate_right(1);
            tracks[to - base..=from - base].rotate_right(1);
        }
        self.source_slot.set(Some(target));
        if promote {
            tracks[to - base].is_autoplay = false;
        }
        for i in from.min(to)..=from.max(to) {
            tracks[i - base].queue_index = i;
        }
        if promote && let Some(divider) = self.divider.get() {
            let new_divider = divider + 1;
            if new_divider == tracks.len() {
                let old = rows.remove(new_divider);
                if let (Some(list), Some(divider)) = (self.list_weak.upgrade(), old.row.upgrade()) {
                    list.remove(&divider);
                }
                self.divider.set(None);
            } else {
                self.divider.set(Some(new_divider));
            }
        }
        // GTK already has the final order. Normalize ranks without asking it
        // to sort or lay out a second time. All row callbacks share these cells.
        for slot in source.min(target)..=source.max(target).min(rows.len() - 1) {
            let entry = &rows[slot];
            if let Some(row) = entry.row.upgrade() {
                row.commit_slot(slot);
            }
            let divider = self.divider.get();
            entry.kind.set(if divider == Some(slot) {
                QueueDropRowKind::AutoplayDivider {
                    first_autoplay_index: base + slot,
                }
            } else {
                let track = &tracks[slot - usize::from(divider.is_some_and(|d| d < slot))];
                QueueDropRowKind::Track {
                    queue_index: track.queue_index,
                    is_autoplay: track.is_autoplay,
                }
            });
        }
        // The source still owns the ghost until drag-end. Discard the old
        // insertion map so a late motion cannot move the committed rows.
        self.active_drop_choice.set(None);
        self.rest_bounds.borrow_mut().clear();
    }

    fn finish_drag(&self) {
        if !self.is_dragging.replace(false) {
            return;
        }
        self.clear_drop_target();
        self.rest_bounds.borrow_mut().clear();
        if let Some(source) = self.source_slot.take()
            && let Some(row) = self.rows.borrow()[source].row.upgrade()
        {
            row.remove_css_class("is-dragging");
            row.remove_css_class("is-hovered");
        }
        if let Some(stop) = self.scroll_stop.borrow().as_ref() {
            stop();
        }
    }
}

struct QueueDragPayload {
    group: Rc<QueueDragGroup>,
    index: usize,
    is_autoplay: bool,
    expected: Vec<(usize, String)>,
}

impl QueueDragPayload {
    fn new(group: &Rc<QueueDragGroup>, kind: QueueDropRowKind) -> Option<Self> {
        let QueueDropRowKind::Track {
            queue_index,
            is_autoplay,
        } = kind
        else {
            return None;
        };
        // Dragging is only valid for the contiguous, unshuffled queue. Controls
        // and queue snapshots can arrive in separate messages during a shuffle.
        let tracks = group.tracks.borrow();
        let base = tracks.first()?.queue_index;
        if !tracks
            .iter()
            .enumerate()
            .all(|(i, t)| base.checked_add(i) == Some(t.queue_index))
        {
            return None;
        }
        // Build the stale-queue guard at drag preparation, never on release.
        let expected = tracks
            .iter()
            .map(|track| (track.queue_index, track.track_id.clone()))
            .collect();
        Some(Self {
            group: Rc::clone(group),
            index: queue_index,
            is_autoplay,
            expected,
        })
    }

    fn destination(
        &self,
        group: &Rc<QueueDragGroup>,
        target: usize,
        drop_below: bool,
        allow_same_index: bool,
    ) -> Option<usize> {
        if !Rc::ptr_eq(&self.group, group) {
            return None;
        }
        let insertion = target.checked_add(usize::from(drop_below))?;
        let destination = if self.index < insertion {
            insertion.checked_sub(1)?
        } else {
            insertion
        };
        if destination == self.index && !allow_same_index {
            None
        } else {
            Some(destination)
        }
    }
}

fn build_queue_drag_preview(
    surface: &gtk::Widget,
) -> Option<(gdk::Paintable, gtk::graphene::Point)> {
    let win = surface.root().and_downcast::<HesperWindow>()?;
    let color = win
        .imp()
        .global_palette
        .borrow()
        .as_ref()?
        .surface_container;
    // Leave the trailing hover stack out even mid-crossfade, without changing the live row.
    let artwork = surface.first_child()?;
    let metadata = artwork.next_sibling()?;
    // Keep the original card padding and reserve room for the shadow on the drag surface.
    let bounds = surface.compute_bounds(surface)?;
    let pad = 12.0;
    let offset = gtk::graphene::Point::new(pad - bounds.x(), pad - bounds.y());
    let size = gtk::graphene::Size::new(bounds.width() + pad * 2.0, bounds.height() + pad * 2.0);
    let snapshot = gtk::Snapshot::new();
    snapshot.translate(&offset);
    let rounded = gtk::gsk::RoundedRect::from_rect(bounds, 12.0);
    snapshot.append_outset_shadow(
        &rounded,
        &gdk::RGBA::new(0.0, 0.0, 0.0, 0.22),
        0.0,
        3.0,
        0.0,
        10.0,
    );
    snapshot.push_rounded_clip(&rounded);
    snapshot.append_color(&gdk::RGBA::new(color.r, color.g, color.b, 0.96), &bounds);
    // Use the exact texture already bound to the row. A GtkPicture or its stack
    // may not have a paintable frame yet when drag-begin fires.
    if let Some(texture) = artwork
        .downcast_ref::<HesperArtworkFrame>()
        .and_then(HesperArtworkFrame::picture)
        .and_then(|pic| pic.paintable())
        .and_downcast::<gdk::Texture>()
        && let Some(rect) = artwork.compute_bounds(surface)
    {
        let scale =
            (rect.width() / texture.width() as f32).max(rect.height() / texture.height() as f32);
        let w = texture.width() as f32 * scale;
        let h = texture.height() as f32 * scale;
        snapshot.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(rect, 6.0));
        snapshot.append_texture(
            &texture,
            &gtk::graphene::Rect::new(
                rect.center().x() - w * 0.5,
                rect.center().y() - h * 0.5,
                w,
                h,
            ),
        );
        snapshot.pop();
    } else {
        surface.snapshot_child(&artwork, &snapshot);
    }
    surface.snapshot_child(&metadata, &snapshot);
    snapshot.pop();
    Some((snapshot.to_paintable(Some(&size))?, offset))
}

#[cfg(test)]
mod queue_drag_tests {
    use super::*;
    use am_core::AtomicClockStore;

    #[test]
    fn queue_drop_destination_accounts_for_row_half_and_removed_source() {
        assert_eq!(queue_drop_destination(4, 1, false), Some(1));
        assert_eq!(queue_drop_destination(4, 1, true), Some(2));
        assert_eq!(queue_drop_destination(1, 4, false), Some(3));
        assert_eq!(queue_drop_destination(1, 2, true), Some(2));
        assert_eq!(queue_drop_destination(2, 2, false), None);
        assert_eq!(queue_drop_destination(2, 2, true), None);
        assert_eq!(queue_drop_destination(1, usize::MAX, true), None);
    }

    #[test]
    fn queue_drop_destination_matches_before_and_after_insertion() {
        for count in 1..16 {
            for from in 0..count {
                for target in 0..count {
                    for below in [false, true] {
                        let mut expected = (0..count).collect::<Vec<_>>();
                        if from != target {
                            let source = expected.remove(from);
                            let insertion = expected.iter().position(|&i| i == target).unwrap()
                                + usize::from(below);
                            expected.insert(insertion, source);
                        }
                        let mut actual = (0..count).collect::<Vec<_>>();
                        if let Some(destination) = queue_drop_destination(from, target, below) {
                            let source = actual.remove(from);
                            actual.insert(destination, source);
                        }
                        assert_eq!(actual, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn queue_drag_scroll_velocity_and_badge_resolution_rules() {
        // Edge auto-scroll velocity: upward near top, stationary in middle, downward near bottom
        assert!(queue_drag_scroll_velocity(4.0, 400.0) < -600.0);
        assert!(queue_drag_scroll_velocity(40.0, 400.0) < 0.0);
        assert_eq!(queue_drag_scroll_velocity(200.0, 400.0), 0.0);
        assert!(queue_drag_scroll_velocity(360.0, 400.0) > 0.0);
        assert!(queue_drag_scroll_velocity(396.0, 400.0) > 600.0);

        // Dynamic audioTraits badge resolution rules
        assert_eq!(resolve_collection_audio_badges(&[]), Vec::new());
        assert_eq!(
            resolve_collection_audio_badges(&["lossless".into()]),
            vec![CollectionAudioBadgeKind::Lossless]
        );
        assert_eq!(
            resolve_collection_audio_badges(&["lossless".into(), "hi-res-lossless".into()]),
            vec![CollectionAudioBadgeKind::HiResLossless]
        );
        assert_eq!(
            resolve_collection_audio_badges(&[
                "atmos".into(),
                "lossless".into(),
                "hi-res-lossless".into()
            ]),
            vec![
                CollectionAudioBadgeKind::DolbyAtmos,
                CollectionAudioBadgeKind::HiResLossless,
            ]
        );
        assert_eq!(
            CollectionAudioBadgeKind::DolbyAtmos.label_for(am_core::ResolvedLanguage::ZhCn),
            "Dolby Atmos"
        );
        assert_eq!(
            CollectionAudioBadgeKind::HiResLossless.label_for(am_core::ResolvedLanguage::ZhCn),
            "高解析度无损"
        );
        assert_eq!(
            CollectionAudioBadgeKind::Lossless.label_for(am_core::ResolvedLanguage::ZhCn),
            "无损"
        );
    }

    #[test]
    fn resolve_queue_drop_slot_is_continuous_across_gaps_with_hysteresis() {
        let slots = vec![
            QueueSlotBounds {
                top_y: 0.0,
                height: 52.0,
                kind: QueueDropRowKind::Current { queue_index: 0 },
            },
            QueueSlotBounds {
                top_y: 56.0,
                height: 52.0,
                kind: QueueDropRowKind::Track {
                    queue_index: 1,
                    is_autoplay: false,
                },
            },
            QueueSlotBounds {
                top_y: 112.0,
                height: 52.0,
                kind: QueueDropRowKind::Track {
                    queue_index: 2,
                    is_autoplay: false,
                },
            },
            QueueSlotBounds {
                top_y: 168.0,
                height: 32.0,
                kind: QueueDropRowKind::AutoplayDivider {
                    first_autoplay_index: 3,
                },
            },
        ];

        // Current row (slot 0) and top half of slot 1 all map to canonical insert_index=1 (target_slot=1, below=false)
        let after_current = Some(QueueDropChoice {
            insert_index: 1,
            target_slot: 1,
            below: false,
        });
        assert_eq!(
            resolve_queue_drop_slot(&slots, 10.0, None, 6.0),
            after_current
        );
        assert_eq!(
            resolve_queue_drop_slot(&slots, 65.0, after_current, 6.0),
            after_current
        );

        // Row 1 bottom half (mid=82), inter-row gap (108..112), AND Row 2 top half (112..138)
        // MUST all map to the EXACT SAME canonical insert_index=2 (target_slot=2, below=false) with zero flicker!
        let between_1_and_2 = Some(QueueDropChoice {
            insert_index: 2,
            target_slot: 2,
            below: false,
        });
        for y in [96.0, 108.0, 110.0, 112.0, 120.0, 130.0] {
            assert_eq!(
                resolve_queue_drop_slot(&slots, y, between_1_and_2, 6.0),
                between_1_and_2,
                "A-bottom / gap / B-top y={y} must map to the exact same canonical insert_index=2"
            );
        }

        // Hysteresis around row 2 midpoint (138.0) prevents wobble when hovering near center
        assert_eq!(
            resolve_queue_drop_slot(&slots, 142.0, between_1_and_2, 6.0),
            between_1_and_2
        );

        // Moving cleanly below row 2 midpoint switches to insert_index=3 (above autoplay divider)
        let before_divider = Some(QueueDropChoice {
            insert_index: 3,
            target_slot: 3,
            below: false,
        });
        assert_eq!(
            resolve_queue_drop_slot(&slots, 150.0, between_1_and_2, 6.0),
            before_divider
        );

        // Past last slot midpoint maps to canonical tail insert_index=4 (target_slot=3, below=true)
        assert_eq!(
            resolve_queue_drop_slot(&slots, 200.0, None, 6.0),
            Some(QueueDropChoice {
                insert_index: 4,
                target_slot: 3,
                below: true,
            })
        );
    }

    #[test]
    fn collection_action_bar_centering_and_long_description_dialog() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperDetailPolishTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let long_desc = "在这张充满张力的概念专辑中，制作团队将模拟合成器、温润弦乐与现代流行节拍层层交织，\
                以十二首首尾呼应的曲目描绘从黄昏到午夜的情绪流转，并在多声道空间混音中保留了细腻的人声呼吸与器乐层次。\n\n\
                第二段完整编辑评语继续深入拆解每一首关键单曲的编曲脉络与母带制作细节。";
            win.set_collection(Some(&CollectionViewModel {
                id: "l.album_polish".into(),
                catalog_id: Some("10001".into()),
                title: "Midnight Resonance".into(),
                subtitle: "Example Artist".into(),
                description: Some(long_desc.into()),
                artwork_url: None,
                album: Some(AlbumDetailViewModel {
                    artists: vec![ArtistLink {
                        id: "303".into(),
                        name: Some("Example Artist".into()),
                        is_library: false,
                    }],
                    release_date: Some("2025-10-18".into()),
                    track_count: Some(12),
                    copyright: Some("℗ 2025 Example Records".into()),
                    year: Some("2025".into()),
                    genre: Some("Pop".into()),
                    artwork_color: Some("204070".into()),
                    audio_traits: vec!["atmos".into(), "hi-res-lossless".into()],
                    in_library: true,
                    complete_album_id: Some("10001".into()),
                }),
                tracks: vec![],
                can_edit: Some(false),
                can_delete: Some(false),
                is_favorite_songs: false,
            }));
            win.set_track_columns_compact(false);
            let _ = imp
                .collection_header_content
                .measure(gtk::Orientation::Horizontal, -1);
            let _ = imp
                .collection_header_content
                .measure(gtk::Orientation::Vertical, 900);
            imp.collection_scroll.allocate(900, 760, -1, None);
            imp.collection_scroll.allocate(900, 760, -1, None);
            win.sync_collection_description_truncation();

            // Verify X/Y dual-axis centering of all 3 action bar controls
            for btn in [
                &*imp.collection_shuffle_btn,
                &*imp.collection_play_all_btn,
                &*imp.collection_library_btn,
            ] {
                let btn_b = btn.compute_bounds(&*imp.collection_scroll).unwrap();
                let child = btn.child().expect("action button child");
                let child_b = child.compute_bounds(&*imp.collection_scroll).unwrap();
                let dx = (child_b.center().x() - btn_b.center().x()).abs();
                let dy = (child_b.center().y() - btn_b.center().y()).abs();
                assert!(
                    dx <= 0.75 && dy <= 0.75,
                    "button child must center on both axes (dx={dx:.2}, dy={dy:.2}, btn={btn_b:?}, child={child_b:?})"
                );
            }

            // Long description shows expandable "More" trigger and builds full M3 dialog
            assert!(imp.collection_description_row.get_visible());
            assert!(imp.collection_description_expandable.get());
            assert!(imp.collection_description_more_label.get_visible());
            let dialog = win
                .build_collection_description_dialog()
                .expect("full description M3 dialog");
            assert!(dialog.has_css_class("hesper-description-dialog"));
            assert!(dialog.has_css_class("hesper-m3-dialog"));
            let sheet = dialog.child().and_downcast::<gtk::Box>().unwrap();
            assert_eq!(sheet.spacing(), 12);
            let body = sheet
                .last_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap();
            let viewport = body.child().and_downcast::<gtk::Viewport>().unwrap();
            let text = viewport.child().and_downcast::<gtk::Label>().unwrap();
            assert_eq!(text.margin_end(), 12);
            assert!(text.margin_top() > 0 && text.margin_bottom() > 0);

            // Unified DropTarget lives on parent ListBox (not per-row)
            let list_has_drop = (0..imp.drawer_up_next_list.observe_controllers().n_items())
                .filter_map(|i| imp.drawer_up_next_list.observe_controllers().item(i))
                .any(|obj| obj.is::<gtk::DropTarget>());
            assert!(
                list_has_drop,
                "parent ListBox must own the single unified DropTarget"
            );
            win.close();
        });
    }

    #[test]
    fn queue_drag_payload_rejects_replaced_queue_rows() {
        let group = Rc::new(QueueDragGroup::default());
        let payload = QueueDragPayload {
            group: Rc::clone(&group),
            index: 4,
            is_autoplay: false,
            expected: Vec::new(),
        };
        assert_eq!(payload.destination(&group, 1, false, false), Some(1));
        assert_eq!(
            payload.destination(&Rc::new(QueueDragGroup::default()), 1, false, false),
            None
        );
    }

    #[test]
    fn artist_favorite_menu_state_loads_once_and_tracks_catalog_aliases() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperArtistMenuFavoriteTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            win.set_signed_in(true);
            while win.action_receiver().try_recv().is_ok() {}
            win.ensure_artist_favorite_state("r.artist1", Some("12345"));
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::LoadArtistFavorite {
                    artist_id: "r.artist1".into(),
                    catalog_id: Some("12345".into()),
                })
            );
            win.ensure_artist_favorite_state("r.artist1", Some("12345"));
            assert!(win.action_receiver().try_recv().is_err());

            win.set_artist_favorite_state("r.artist1", Some("12345"), Some(true));
            assert_eq!(
                win.artist_favorite_for_menu("r.artist1", Some("12345"), None),
                Some(true)
            );
            win.set_artist_favorite("12345", Some(false));
            assert_eq!(
                win.artist_favorite_for_menu("r.artist1", Some("12345"), None),
                Some(false)
            );
            win.clear_artist_menu_state();
            assert_eq!(
                win.artist_favorite_for_menu("r.artist1", Some("12345"), None),
                None
            );
            win.close();
        });
    }

    #[test]
    fn artist_favorite_from_library_lookup_is_kept_without_public_mapping() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperArtistPrivateFavoriteTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            win.set_signed_in(true);
            win.set_artist_favorite_state("r.private", None, Some(true));
            assert_eq!(
                win.artist_favorite_for_menu("r.private", None, None),
                Some(true)
            );
            assert!(win.artist_catalog_id_for_menu("r.private").is_none());
            win.close();
        });
    }

    #[test]
    fn navigation_drawer_stays_compact_and_closes_queue_only_when_collapsed() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperNarrowDrawerParity")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            for collapsed in [false, true] {
                imp.split_view.set_collapsed(collapsed);
                assert_eq!(
                    imp.split_view.min_sidebar_width(),
                    f64::from(SIDEBAR_WIDTH_PX)
                );
                assert_eq!(
                    imp.split_view.max_sidebar_width(),
                    f64::from(SIDEBAR_WIDTH_PX)
                );
                assert_eq!(imp.queue_drawer_split.min_sidebar_width(), 300.0);
                assert_eq!(imp.queue_drawer_split.max_sidebar_width(), 360.0);
            }
            imp.split_view.set_show_sidebar(true);
            assert!(!win.is_queue_drawer_open());
            win.set_queue_drawer_open(true);
            assert!(!imp.split_view.shows_sidebar());
            imp.split_view.set_show_sidebar(true);
            assert!(!win.is_queue_drawer_open());
            imp.split_view.set_collapsed(false);
            imp.split_view.set_show_sidebar(true);
            win.set_queue_drawer_open(true);
            assert!(imp.split_view.shows_sidebar());
            imp.split_view.set_collapsed(true);
            assert!(!imp.split_view.shows_sidebar());
            assert!(win.is_queue_drawer_open());
            win.close();
        });
    }
}

fn attach_queue_drag_source(
    row: &gtk::ListBoxRow,
    drag_surface: &impl IsA<gtk::Widget>,
    kind: &Rc<Cell<QueueDropRowKind>>,
    group: &Rc<QueueDragGroup>,
) {
    let drag_source = gtk::DragSource::new();
    drag_source.set_actions(gdk::DragAction::MOVE);
    let grab_offset = Rc::new(Cell::new((48.0_f64, 24.0_f64)));
    let payload_group = Rc::clone(group);
    let grab_prepare = Rc::clone(&grab_offset);
    let kind = Rc::clone(kind);
    drag_source.connect_prepare(move |_, x, y| {
        grab_prepare.set((x, y));
        let payload = glib::BoxedAnyObject::new(QueueDragPayload::new(&payload_group, kind.get())?);
        let value = payload.to_value();
        Some(gdk::ContentProvider::for_value(&value))
    });
    let row_begin = row.downgrade();
    let surface_begin = drag_surface.as_ref().downgrade();
    let group_begin = Rc::clone(group);
    let grab_begin = Rc::clone(&grab_offset);
    drag_source.connect_drag_begin(move |source, _| {
        if let Some(row) = row_begin.upgrade() {
            row.remove_css_class("is-hovered");
            if let Some(surface) = surface_begin.upgrade() {
                surface.set_cursor_from_name(Some("grabbing"));
                if let Some((preview, offset)) = build_queue_drag_preview(&surface) {
                    let (gx, gy) = grab_begin.get();
                    let max_x = (surface.width() - 8).max(8);
                    let max_y = (surface.height() - 8).max(8);
                    let hot_x = (gx.round() as i32).clamp(8, max_x) + offset.x().round() as i32;
                    let hot_y = (gy.round() as i32).clamp(8, max_y) + offset.y().round() as i32;
                    source.set_icon(Some(&preview), hot_x, hot_y);
                }
            }
            group_begin.begin_drag(&row);
        }
    });
    let surface_cancel = drag_surface.as_ref().downgrade();
    let group_cancel = Rc::clone(group);
    drag_source.connect_drag_cancel(move |_, _, _| {
        if let Some(surface) = surface_cancel.upgrade() {
            surface.set_cursor_from_name(Some("grab"));
        }
        group_cancel.finish_drag();
        // Suppress GTK4's lingering fly-back drag surface overlay on cancel.
        true
    });
    let surface_end = drag_surface.as_ref().downgrade();
    let group_end = Rc::clone(group);
    drag_source.connect_drag_end(move |_, _, _| {
        if let Some(surface) = surface_end.upgrade() {
            surface.set_cursor_from_name(Some("grab"));
        }
        group_end.finish_drag();
    });
    drag_surface.as_ref().add_controller(drag_source);
}

impl HesperWindow {
    fn setup_queue_list_drop_target(&self) {
        self.imp()
            .drawer_up_next_list
            .set_sort_func(QueueRow::compare);
        let drop_target =
            gtk::DropTarget::new(glib::BoxedAnyObject::static_type(), gdk::DragAction::MOVE);
        // Window capture tracks motion in and beyond the list. Leave can
        // precede a drop, so only drag-end / drag-cancel clear the ghost.
        let win_accept = self.downgrade();
        drop_target.connect_accept(move |_, drop| {
            drop.formats()
                .contains_type(glib::BoxedAnyObject::static_type())
                && win_accept.upgrade().is_some_and(|win| {
                    win.imp()
                        .active_queue_drag_group
                        .borrow()
                        .as_ref()
                        .is_some_and(|group| group.is_dragging.get())
                })
        });
        let win_drop = self.downgrade();
        drop_target.connect_drop(move |_, value, _, y| {
            let Some(win) = win_drop.upgrade() else {
                return false;
            };
            let Some(group) = win.imp().active_queue_drag_group.borrow().as_ref().cloned() else {
                return false;
            };
            let Ok(mut payload) = value.get::<glib::BoxedAnyObject>() else {
                return false;
            };
            let Ok(mut payload) = payload.try_borrow_mut::<QueueDragPayload>() else {
                return false;
            };
            win.drop_queue_row(&group, &mut payload, y)
        });
        self.imp().drawer_up_next_list.add_controller(drop_target);
    }

    fn drop_queue_row(
        &self,
        group: &Rc<QueueDragGroup>,
        payload: &mut QueueDragPayload,
        y: f64,
    ) -> bool {
        if !Rc::ptr_eq(&payload.group, group) {
            return false;
        }
        // A drop received before the next viewport allocation may still
        // report the pre-scroll list coordinate. Commit the displayed slot.
        let Some(choice) = group
            .active_drop_choice
            .get()
            .or_else(|| group.update_drop_from_y(y))
        else {
            return false;
        };
        let target = group.rows.borrow()[choice.target_slot].kind.get();
        let promote_to_manual = payload.is_autoplay
            && !matches!(
                target,
                QueueDropRowKind::Track {
                    is_autoplay: true,
                    ..
                }
            );
        let below = choice.below || matches!(target, QueueDropRowKind::Current { .. });
        let Some(to) = payload.destination(group, target.queue_index(), below, promote_to_manual)
        else {
            // Consume no-op drops to avoid GTK's fly-back animation.
            return true;
        };
        let from = payload.index;
        let action = UiAction::MoveQueueIndex {
            from,
            to,
            promote_to_manual,
            expected: std::mem::take(&mut payload.expected),
        };
        if self.imp().action_tx.try_send(action).is_err() {
            return false;
        }
        group.commit_drop(from, to, promote_to_manual);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_search_widget<T: IsA<gtk::Widget>>(widget: &impl IsA<gtk::Widget>) -> Option<T> {
        let widget = widget.as_ref();
        if let Ok(child) = widget.clone().downcast::<T>() {
            return Some(child);
        }
        std::iter::successors(widget.first_child(), WidgetExt::next_sibling)
            .find_map(|child| find_search_widget::<T>(&child))
    }
    use am_core::AtomicClockStore;

    #[test]
    fn sidebar_page_persist_key_and_fallback_work() {
        assert_eq!(SidebarPage::Search.persist_key(), Some("search"));
        assert_eq!(SidebarPage::Home.persist_key(), Some("home"));
        assert_eq!(SidebarPage::New.persist_key(), Some("new"));
        assert_eq!(SidebarPage::Radio.persist_key(), Some("radio"));
        assert_eq!(
            SidebarPage::LibraryRecentlyAdded.persist_key(),
            Some("library_recently_added")
        );
        assert_eq!(
            SidebarPage::LibraryArtists.persist_key(),
            Some("library_artists")
        );
        assert_eq!(
            SidebarPage::LibraryAlbums.persist_key(),
            Some("library_albums")
        );
        assert_eq!(
            SidebarPage::LibrarySongs.persist_key(),
            Some("library_songs")
        );
        assert_eq!(
            SidebarPage::LibraryMadeForYou.persist_key(),
            Some("library_made_for_you")
        );
        assert_eq!(
            SidebarPage::PlaylistsAll.persist_key(),
            Some("playlists_all")
        );
        assert_eq!(
            SidebarPage::PlaylistsFavorites.persist_key(),
            Some("playlists_favorites")
        );
        assert_eq!(SidebarPage::Settings.persist_key(), None);
        assert_eq!(SidebarPage::Collection.persist_key(), None);
        assert_eq!(SidebarPage::Artist.persist_key(), None);
        assert_eq!(
            SidebarPage::UserPlaylist("p.123".to_string()).persist_key(),
            None
        );

        assert_eq!(
            SidebarPage::from_persist_key("library"),
            SidebarPage::LibrarySongs
        );
        assert_eq!(
            SidebarPage::from_persist_key("library_songs"),
            SidebarPage::LibrarySongs
        );
        assert_eq!(
            SidebarPage::from_persist_key("library_artists"),
            SidebarPage::LibraryArtists
        );
        assert_eq!(
            SidebarPage::from_persist_key("playlists_favorites"),
            SidebarPage::PlaylistsFavorites
        );
        assert_eq!(
            SidebarPage::from_persist_key("settings"),
            SidebarPage::Settings
        );
        assert_eq!(
            SidebarPage::from_persist_key("unknown_page"),
            SidebarPage::New
        );

        assert_eq!(SidebarPage::for_startup(None, true), SidebarPage::Home);
        assert_eq!(SidebarPage::for_startup(None, false), SidebarPage::New);
        assert_eq!(
            SidebarPage::for_startup(Some("settings"), true),
            SidebarPage::Home
        );
        assert_eq!(
            SidebarPage::for_startup(Some("settings"), false),
            SidebarPage::Home
        );
        assert_eq!(
            SidebarPage::for_startup(Some("library"), false),
            SidebarPage::LibrarySongs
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
        crate::run_gtk_test(check_window_and_dialogs_mount_contract_and_bindings);
    }

    #[test]
    fn temporary_offset_resets_on_track_change_and_survives_device_updates() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperSongOffsetTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let view = win.lyrics_view().unwrap();
            let mut state = OffsetState::default();
            state.set_active_ms(-45);
            win.set_offset_state(&state);
            win.set_active_track_id(Some("i.a"));
            assert_eq!(view.offset_ms(), -45);
            let rx = win.action_receiver();
            while rx.try_recv().is_ok() {}
            win.lyrics_page().imp().offset_advance_btn.emit_clicked();
            assert_eq!(view.offset_ms(), 455);
            assert!(rx.is_empty());
            view.emit_seek_requested(3_545);
            assert!(matches!(rx.try_recv(), Ok(UiAction::SeekLyric(3_545))));
            win.set_active_track_id(Some("i.a"));
            assert_eq!(view.offset_ms(), 455);
            state.set_active_ms(20);
            win.set_offset_state(&state);
            assert_eq!(view.offset_ms(), 520);
            win.set_active_track_id(Some("42"));
            assert_eq!(view.offset_ms(), 20);
            win.set_active_track_id(Some("i.a"));
            assert_eq!(view.offset_ms(), 20);
            win.lyrics_page().imp().offset_delay_btn.emit_clicked();
            assert_eq!(view.offset_ms(), -480);
            win.lyrics_page().imp().offset_reset_btn.emit_clicked();
            assert_eq!(view.offset_ms(), 20);
            win.close();
        });
    }

    #[test]
    fn sidebar_icons_and_labels_follow_the_selected_row_despite_host_theme() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperSidebarTintTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let display = WidgetExt::display(&win);
            let host = gtk::CssProvider::new();
            host.load_from_string(".navigation-sidebar row:selected * { color: #ebdfe9; }");
            gtk::style_context_add_provider_for_display(
                &display,
                &host,
                gtk::STYLE_PROVIDER_PRIORITY_USER,
            );
            win.navigate_to(SidebarPage::Home);
            let row = win.imp().nav_discovery_list.selected_row().unwrap();
            let line = row.child().unwrap();
            let icon = line.first_child().unwrap();
            let label = line.last_child().unwrap();
            let pair =
                crate::palette_pair_from_seed(material_colors::color::Rgb::new(25, 180, 100), &[]);
            for palette in [&pair.dark, &pair.light] {
                win.set_palette(palette);
                assert_eq!(icon.color(), row.color());
                assert_eq!(label.color(), row.color());
            }
            gtk::style_context_remove_provider_for_display(&display, &host);
            win.close();
        });
    }

    #[test]
    fn global_tint_uses_visible_detail_then_playback_then_theme() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperTintTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let current = || win.imp().global_palette.borrow().clone().unwrap();
            let default = current();
            let make_palette = |r, g, b| {
                crate::palette_pair_from_seed(material_colors::color::Rgb::new(r, g, b), &[])
            };
            let playing = make_palette(180, 50, 50);
            let artist = make_palette(20, 100, 210);
            let album = make_palette(25, 180, 100);
            let mut snapshot = PlaybackSnapshot {
                current_track: Some(am_core::TrackMetadata {
                    track_id: "playing".into(),
                    title: "Playing Track".into(),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    codec: "ALAC".into(),
                    sample_rate_hz: 44100,
                    bit_depth: 16,
                    channels: 2,
                    duration_ms: 1000,
                }),
                state: PlaybackState::Paused,
                ..Default::default()
            };
            win.set_active_track_id(Some("playing"));
            win.set_palette_pair(Some(playing.clone()));
            assert_eq!(current(), default);
            win.bind_playback_snapshot(&snapshot);
            assert_eq!(&current(), playing.for_scheme(default.is_dark));
            win.set_active_track_id(Some("next-track"));
            assert_eq!(
                &current(),
                playing.for_scheme(default.is_dark),
                "keep the previous playback palette while the next cover is loading"
            );
            let next_track = make_palette(30, 150, 90);
            win.set_palette_pair(Some(next_track.clone()));
            assert_eq!(&current(), next_track.for_scheme(default.is_dark));
            win.set_palette_pair(Some(playing.clone()));

            let artist_url = "https://example.com/artist.jpg";
            win.set_detail_artwork_palette(artist_url, artist.clone());
            win.present_artist_detail(&ArtistDetailViewModel {
                id: "123".into(),
                name: "Artist".into(),
                artwork_url: Some(artist_url.into()),
                ..Default::default()
            });
            assert_eq!(&current(), artist.for_scheme(default.is_dark));
            assert_eq!(win.imp().header_title.title(), "Artist");
            assert!(
                win.imp()
                    .content_toolbar_view
                    .is_extend_content_to_top_edge()
            );
            assert!(win.imp().content_back_button.get_visible());
            let pixels = glib::Bytes::from_owned(vec![255; 16 * 16 * 4]);
            let texture: gdk::Texture =
                gdk::MemoryTexture::new(16, 16, gdk::MemoryFormat::R8g8b8a8, &pixels, 64).upcast();
            for (value, light) in [(255, true), (0, false)] {
                let rgba =
                    image::RgbaImage::from_pixel(16, 16, image::Rgba([value, value, value, 255]));
                win.set_artwork_thumbnail_with_luminance(
                    artist_url,
                    ARTIST_HERO_THUMBNAIL_PX,
                    &texture,
                    Some(ArtworkLuminance::from_rgba(&rgba)),
                );
                assert_eq!(win.imp().content_header.has_css_class("on-light"), light);
            }

            let album_url = "https://example.com/album.jpg";
            win.present_loaded_collection(
                &CollectionViewModel {
                    id: "456".into(),
                    title: "Album".into(),
                    subtitle: "Artist".into(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                    artwork_url: Some(album_url.into()),
                    album: Some(AlbumDetailViewModel::default()),
                    tracks: Vec::new(),
                },
                SidebarPage::Collection,
            );
            win.set_detail_artwork_palette(artist_url, make_palette(140, 110, 220));
            assert_eq!(current(), default);
            win.set_detail_artwork_palette(album_url, album.clone());
            assert_eq!(&current(), album.for_scheme(default.is_dark));
            assert_eq!(win.imp().header_title.title(), "Album");
            assert!(
                win.imp()
                    .content_toolbar_view
                    .is_extend_content_to_top_edge()
            );
            assert_eq!(win.imp().content_header_backdrop.opacity(), 0.0);
            assert_eq!(win.imp().header_title.opacity(), 0.0);
            win.imp()
                .collection_scroll
                .vadjustment()
                .configure(160.0, 0.0, 800.0, 1.0, 100.0, 400.0);
            assert_eq!(
                win.imp().content_header_backdrop.opacity(),
                0.0,
                "scrolled content must keep topbar transparent with no solid strip"
            );
            assert_eq!(
                win.imp().header_title.opacity(),
                0.0,
                "scrolled content must keep centered topbar title hidden"
            );
            assert_eq!(
                win.imp().lyrics_palette.borrow().as_ref(),
                Some(playing.for_scheme(default.is_dark))
            );

            win.navigate_to(SidebarPage::New);
            assert!(
                win.imp()
                    .content_toolbar_view
                    .is_extend_content_to_top_edge()
            );
            assert_eq!(
                win.imp().content_header_backdrop.opacity(),
                0.0,
                "switching pages must reset scrolled header backdrop opacity"
            );
            win.imp().content_nav_page.set_title("Hesper");
            assert_eq!(win.imp().header_title.title(), "");
            assert_eq!(&current(), playing.for_scheme(default.is_dark));
            snapshot.state = PlaybackState::Idle;
            win.bind_playback_snapshot(&snapshot);
            assert_eq!(current(), default);
            win.close();
        });
    }

    #[test]
    fn sidebar_settings_selection_follows_the_open_page() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperSidebarTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            win.restore_startup_page(SidebarPage::LibrarySongs);
            let imp = win.imp();
            assert!(imp.nav_discovery_list.selected_row().is_none());
            assert!(!imp.nav_search_row.is_selectable());
            win.present();
            win.allocate(500, 740, -1, None);
            assert!(imp.split_view.is_collapsed());
            assert!(!imp.split_view.shows_sidebar());
            assert!(imp.content_menu_button.get_visible());
            assert!(!imp.content_back_button.get_visible());
            assert!(win.measure(gtk::Orientation::Horizontal, -1).0 <= 500);
            imp.content_menu_button.emit_clicked();
            win.allocate(500, 740, -1, None);
            assert!(imp.split_view.shows_sidebar());
            let drawer_width = imp.split_view.sidebar().unwrap().width();
            assert_eq!(drawer_width, SIDEBAR_WIDTH_PX);
            let drawer_row_width = imp.nav_search_row.width();
            assert_eq!(imp.content_nav_page.width(), imp.split_view.width());
            assert_eq!(
                imp.library_tabs_stack.visible_child_name().as_deref(),
                Some("songs")
            );
            assert_eq!(
                imp.nav_library_list.selected_row(),
                Some(imp.nav_library_songs_row.get())
            );
            assert!(imp.nav_footer_list.selected_row().is_none());
            assert!(!imp.nav_settings_row.is_selectable());
            assert!(!imp.nav_settings_row.has_focus());

            // Opening the drawer may move keyboard focus to its first row.
            // Focus alone must not select Search alongside the current page.
            assert!(imp.nav_discovery_list.selected_row().is_none());
            imp.nav_search_row.grab_focus();
            imp.nav_discovery_list
                .child_focus(gtk::DirectionType::TabForward);
            assert!(
                imp.nav_discovery_list.selected_row().is_none(),
                "drawer focus selected Search while Library Songs is active"
            );
            assert!(imp.nav_library_songs_row.is_selected());

            imp.nav_settings_row.emit_activate();
            assert!(!imp.split_view.shows_sidebar());
            assert_eq!(
                imp.nav_footer_list.selected_row(),
                Some(imp.nav_settings_row.get())
            );
            assert!(imp.nav_library_list.selected_row().is_none());

            imp.content_menu_button.emit_clicked();
            imp.nav_new_row.emit_activate();
            assert!(!imp.split_view.shows_sidebar());
            imp.content_menu_button.emit_clicked();
            imp.nav_search_row.grab_focus();
            assert_eq!(
                imp.nav_discovery_list.selected_row(),
                Some(imp.nav_new_row.get())
            );
            imp.nav_search_row.emit_activate();
            assert!(imp.nav_search_row.is_selected());
            assert!(!imp.nav_new_row.is_selected());
            assert!(!imp.split_view.shows_sidebar());
            assert!(imp.nav_footer_list.selected_row().is_none());
            assert!(!imp.nav_settings_row.has_focus());
            win.allocate(1024, 740, -1, None);
            assert!(imp.split_view.is_collapsed());
            win.allocate(1120, 740, -1, None);
            assert!(!imp.split_view.is_collapsed());
            assert!(imp.split_view.shows_sidebar());
            assert!(!imp.content_menu_button.get_visible());
            assert_eq!(imp.split_view.sidebar().unwrap().width(), drawer_width);
            assert_eq!(imp.nav_search_row.width(), drawer_row_width);
            win.close();
        });
    }

    fn track_row_grid(row: &gtk::ListBoxRow) -> gtk::Grid {
        let child = row.child().expect("track row child");
        if let Ok(grid) = child.clone().downcast::<gtk::Grid>() {
            return grid;
        }
        child
            .last_child()
            .and_downcast::<gtk::Grid>()
            .expect("track row outer box must contain grid")
    }

    fn track_row_star(row: &gtk::ListBoxRow) -> gtk::Image {
        row.child()
            .expect("track row child")
            .first_child()
            .expect("track row star gutter")
            .first_child()
            .and_downcast::<gtk::Image>()
            .expect("track row star image")
    }

    #[test]
    fn track_table_menu_picks_up_favorite_and_library_changes() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperTrackMenuTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let item = SearchResultItem {
                id: "456".into(),
                kind: SearchResultKind::Song,
                title: "Song".into(),
                subtitle: "Artist A & Artist B".into(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: Some(1000),
                preview_only: false,
                track_row: Some(LibraryTrackRowMetadata {
                    album: "Album".into(),
                    row_metadata: TrackRowMetadata {
                        artists: vec![
                            ArtistLink {
                                id: "420".into(),
                                name: Some("Artist A".into()),
                                is_library: false,
                            },
                            ArtistLink {
                                id: "r.saved".into(),
                                name: Some("Artist B".into()),
                                is_library: true,
                            },
                        ],
                        ..Default::default()
                    },
                }),
            };
            win.set_sidebar_playlists(&[SidebarPlaylistItem {
                id: "p.cached".into(),
                name: "Cached Playlist".into(),
                description: None,
                can_edit: Some(true),
                can_delete: Some(true),
                catalog_id: None,
                is_favorite_songs: false,
            }]);
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Songs,
                signed_in: true,
                items: vec![
                    item.clone(),
                    SearchResultItem {
                        id: "789".into(),
                        ..item
                    },
                ],
                total: Some(2),
                has_more: false,
                page_failed: false,
                status_message: String::new(),
            });
            win.navigate_to(SidebarPage::LibrarySongs);
            let row = win.imp().library_songs_list.row_at_index(1).unwrap();
            let grid = track_row_grid(&row);
            let album = grid.child_at(4, 0).unwrap();
            let menu = grid.child_at(6, 0).and_downcast::<gtk::Button>().unwrap();
            let popover = win.track_menu_popover();
            assert_eq!(menu.icon_name().as_deref(), Some("view-more-symbolic"));
            assert!(
                menu.first_child()
                    .is_some_and(|child| child.is::<gtk::Image>())
            );
            assert_eq!(popover.parent().unwrap(), *win.imp().track_menu_overlay);
            win.allocate(650, 620, -1, None);
            assert_eq!(
                win.current_breakpoint().as_ref(),
                Some(&*win.imp().track_columns_breakpoint)
            );
            assert!(!album.get_visible());
            win.allocate(651, 620, -1, None);
            assert_eq!(
                win.current_breakpoint().as_ref(),
                Some(&*win.imp().narrow_breakpoint)
            );
            assert!(album.get_visible());
            let context = glib::MainContext::default();
            let drain = || {
                while context.pending() {
                    context.iteration(false);
                }
            };
            win.present();
            drain();
            while win.action_receiver().try_recv().is_ok() {}
            row.emit_activate();
            assert!(
                matches!(win.action_receiver().try_recv(), Ok(UiAction::OpenLibraryItem(item)) if item.id == "456")
            );

            let expect_menu =
                |favorite_label: &str, library_label: &str, expect_suggest_less: bool| {
                    menu.emit_clicked();
                    drain();
                    assert_eq!(win.track_menu_popover(), popover);
                    assert!(!popover.has_arrow());
                    assert!(popover.is_mapped());
                    let stack = context_menu::popover_stack(&popover);
                    let mut entry = stack.visible_child().unwrap().first_child();
                    let is_library = library_label == "Remove from Library";
                    let mut expected = Vec::new();
                    if is_library {
                        expected.push("Pin Song");
                    }
                    expected.extend([
                        library_label,
                        "Add to Playlist",
                        "Play Next",
                        "Play Last",
                        "Create Station",
                        favorite_label,
                    ]);
                    if !is_library && expect_suggest_less {
                        expected.push("Suggest Less");
                    }
                    expected.push("View Credits");
                    if !is_library {
                        expected.push("Copy Link");
                    }
                    for text in expected {
                        while let Some(w) = entry.as_ref() {
                            assert!(
                                !w.is::<gtk::Separator>(),
                                "track menu must have zero separators"
                            );
                            if w.is::<gtk::Button>() && w.get_visible() {
                                break;
                            }
                            entry = w.next_sibling();
                        }
                        let button = entry.take().and_downcast::<gtk::Button>().unwrap();
                        assert_eq!(
                            context_menu::button_menu_label(&button).as_deref(),
                            Some(text)
                        );
                        if text == "View Credits" {
                            assert_eq!(
                                context_menu::button_menu_icon_name(&button).as_deref(),
                                Some("hesper-credits-symbolic")
                            );
                        }
                        assert!(
                            context_menu::button_menu_icon_name(&button).is_some(),
                            "track menu entry `{text}` should carry a right-aligned symbolic icon"
                        );
                        if text == library_label {
                            button.emit_clicked();
                        }
                        entry = button.next_sibling();
                    }
                    while let Some(w) = entry.as_ref() {
                        assert!(
                            !(w.is::<gtk::Button>() && w.get_visible()),
                            "unexpected extra visible track menu button"
                        );
                        entry = w.next_sibling();
                    }
                    drain();
                };
            expect_menu("Favorite", "Add to Library", true);
            assert!(
                matches!(win.action_receiver().try_recv(), Ok(UiAction::AddTrackToLibrary { track_id }) if track_id == "456")
            );
            win.set_track_row_favorite("456", true);
            win.set_track_row_library_id("456", Some("i.saved"));
            expect_menu("Undo Favorite", "Remove from Library", false);
            assert!(
                matches!(win.action_receiver().try_recv(), Ok(UiAction::RemoveTrackFromLibrary { track_id, library_id }) if track_id == "456" && library_id == "i.saved")
            );
            win.set_pinned_songs(&["i.saved".into()]);
            drain();
            let row = win.imp().library_songs_list.row_at_index(1).unwrap();
            let grid = track_row_grid(&row);
            grid.child_at(6, 0)
                .and_downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            drain();
            let stack = context_menu::popover_stack(&popover);
            let mut child = stack.visible_child().unwrap().first_child();
            let mut first_visible = None;
            while let Some(widget) = child {
                if let Some(button) = widget.downcast_ref::<gtk::Button>()
                    && button.get_visible()
                {
                    first_visible = context_menu::button_menu_label(button);
                    break;
                }
                child = widget.next_sibling();
            }
            assert_eq!(first_visible.as_deref(), Some("Unpin Song"));
            popover.popdown();
            let other_row = win.imp().library_songs_list.row_at_index(2).unwrap();
            let other_grid = track_row_grid(&other_row);
            let other_menu = other_grid
                .child_at(6, 0)
                .and_downcast::<gtk::Button>()
                .unwrap();
            other_menu.emit_clicked();
            assert_eq!(win.track_menu_popover(), popover);
            let playlist_box = win.track_menu_cascade_playlists();
            let mut playlist_child = playlist_box.first_child();
            let playlist = loop {
                let Some(widget) = playlist_child else {
                    panic!("Cached Playlist target missing from cascade");
                };
                playlist_child = widget.next_sibling();
                if let Some(button) = widget.downcast_ref::<gtk::Button>()
                    && context_menu::button_menu_label(button).as_deref() == Some("Cached Playlist")
                {
                    break button.clone();
                }
            };
            playlist.emit_clicked();
            assert!(matches!(win.action_receiver().try_recv(),
                Ok(UiAction::AddTrackToPlaylistTarget { track_id, playlist_id, playlist_name })
                if track_id == "789" && playlist_id == "p.cached" && playlist_name == "Cached Playlist"
            ));
            drain();
            let open_artist_picker = |grid: &gtk::Grid| {
                grid.child_at(3, 0)
                    .unwrap()
                    .first_child()
                    .and_downcast::<gtk::Button>()
                    .unwrap()
                    .emit_clicked();
                drain();
                win.track_artist_picker().unwrap().clone()
            };
            let picker = open_artist_picker(&grid);
            assert!(picker.is_mapped());
            assert_eq!(picker.parent().unwrap(), *win.imp().track_menu_overlay);
            let choices = picker
                .child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap()
                .child()
                .and_downcast::<gtk::Viewport>()
                .unwrap()
                .child()
                .unwrap();
            let option = choices.last_child().and_downcast::<gtk::Button>().unwrap();
            assert_eq!(
                option.child().and_downcast::<gtk::Label>().unwrap().label(),
                "Artist B"
            );
            option.emit_clicked();
            assert!(matches!(win.action_receiver().try_recv(),
                Ok(UiAction::OpenLibraryItem(item))
                if item.kind == SearchResultKind::Artist && item.id == "r.saved"
            ));
            assert_eq!(open_artist_picker(&other_grid), picker);
            win.close();
        });
    }

    #[test]
    fn album_metadata_keeps_mixed_scripts_on_the_same_baseline() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperAlbumMetaTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let footer = &imp.collection_footer_meta;
            footer.set_visible(true);
            let scale = gtk::pango::SCALE as f32;
            for text in [
                "2025-01-02\n12 首歌曲 · 43:13\n℗ 2025 Example Records",
                "2025-01-02\n12 songs · 43:13\n℗ 2025 Example Records",
                "2025年1月2日\n12 首歌曲 · 43:13\n℗ 2025 中文 Records",
            ] {
                footer.set_label(text);
                footer.allocate(460, 100, -1, None);
                let layout = footer.layout();
                assert_eq!(layout.line_count(), 3);
                let mut iter = layout.iter();
                let first = iter.baseline();
                assert!(iter.next_line());
                let middle = iter.baseline();
                assert!(iter.next_line());
                let last = iter.baseline();
                let delta = ((middle - first) - (last - middle)).abs() as f32 / scale;
                assert!(delta <= 0.5, "uneven leading for {text:?}: {delta}px");
            }
            win.render_collection_metadata_flow(
                &["流派".into(), "2024".into()],
                &["lossless".into()],
            );
            let flow = &imp.collection_metadata_flow;
            let cell = |index| flow.child_at_index(index).unwrap().child().unwrap();
            let genre = cell(0).first_child().and_downcast::<gtk::Label>().unwrap();
            let year = cell(1).first_child().and_downcast::<gtk::Label>().unwrap();
            let icon = cell(2).first_child().unwrap().first_child().unwrap();
            let badge = icon.next_sibling().and_downcast::<gtk::Label>().unwrap();
            let dot = cell(0).last_child().and_downcast::<gtk::Label>().unwrap();
            badge.set_label(
                CollectionAudioBadgeKind::Lossless.label_for(am_core::ResolvedLanguage::ZhCn),
            );
            flow.allocate(
                460,
                flow.measure(gtk::Orientation::Vertical, 460).1,
                -1,
                None,
            );
            let icon_y = icon.compute_bounds(&**flow).unwrap().center().y();
            let baseline = |label: &gtk::Label| {
                label.compute_bounds(&**flow).unwrap().y()
                    + label.layout_offsets().1 as f32
                    + label.layout().baseline() as f32 / scale
            };
            for label in [&genre, &year, &dot, &badge] {
                let layout = label.layout();
                let ink = layout.extents().0;
                let ink_y = baseline(label)
                    + (ink.y() + ink.height() / 2 - layout.baseline()) as f32 / scale;
                assert!((baseline(label) - baseline(&year)).abs() <= 0.5);
                assert!(
                    (ink_y - icon_y).abs() <= 0.75,
                    "{:?}: {ink_y} vs icon {icon_y}",
                    label.label()
                );
            }
            win.close();
        });
    }

    #[test]
    fn album_and_artist_descriptions_keep_the_header_clear_while_scrolling() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperDescriptionScroll")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let title = "A Long Chinese Album 中文测试示例 ".repeat(32);
            let text = "简介开头 A long description 多行长正文，滚动到底部。\n".repeat(40);
            imp.collection_title_label.set_label(&title);
            imp.collection_subtitle_label.set_label("流行 · 2025");
            imp.current_collection_description
                .replace(Some(text.clone()));
            win.present();
            for (width, album) in [(500, true), (500, false), (1280, true)] {
                win.allocate(width, 520, -1, None);
                let dialog = if album {
                    win.build_collection_description_dialog().unwrap()
                } else {
                    win.build_long_text_dialog(&title, None, text.trim())
                };
                dialog.present(Some(&win));
                win.allocate(width, 520, -1, None);
                let root = dialog.child().unwrap();
                let header = root.first_child().unwrap();
                let body = root
                    .last_child()
                    .and_downcast::<gtk::ScrolledWindow>()
                    .unwrap();
                let viewport = body.child().and_downcast::<gtk::Viewport>().unwrap();
                let label = viewport.child().and_downcast::<gtk::Label>().unwrap();
                let bounds = root.compute_bounds(&root).unwrap();
                let head = header.compute_bounds(&root).unwrap();
                let scroll = viewport.compute_bounds(&root).unwrap();
                assert!(bounds.width() <= 540.0 && bounds.height() <= 520.0);
                assert_eq!(head.y() - bounds.y(), 24.0);
                assert_eq!(scroll.x() - bounds.x(), 24.0);
                assert_eq!(bounds.top_right().x() - scroll.top_right().x(), 24.0);
                assert_eq!(bounds.bottom_left().y() - scroll.bottom_left().y(), 24.0);
                assert_eq!(scroll.y() - head.bottom_left().y(), 12.0);
                assert_eq!(viewport.width() - label.width(), 12);
                let adj = body.vadjustment();
                assert_eq!(adj.value(), 0.0);
                assert!(adj.page_size() >= 120.0 && adj.upper() > adj.page_size());
                let text = label.compute_bounds(&viewport).unwrap();
                assert!(text.y() >= 2.0);
                adj.set_value(adj.upper() - adj.page_size());
                assert!(adj.value() > 0.0);
                assert!(text.bottom_left().y() - adj.value() as f32 <= scroll.height() - 2.0);
                assert_eq!(header.compute_bounds(&root).unwrap(), head);
                dialog.force_close();
            }
            win.close();
        });
    }

    #[test]
    fn collection_header_and_song_columns_align_at_tile_widths() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperCollectionTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let mut collection = CollectionViewModel {
                id: "playlist".into(),
                title: "Favorite Songs".into(),
                subtitle: "Apple Music".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
                artwork_url: None,
                album: None,
                tracks: vec![TrackListItem {
                    track_id: "123".into(),
                    title: "Long title ".repeat(12),
                    artist: "Long name ".repeat(12),
                    album: "Long album ".repeat(12),
                    duration_ms: 36_000_000,
                    codec: String::new(),
                    sample_rate_hz: 0,
                    bit_depth: 0,
                    is_playing: false,
                    is_current: false,
                    artwork_url: None,
                    queue_index: 0,
                    is_autoplay: false,
                    row_metadata: TrackRowMetadata {
                        explicit: true,
                        ..Default::default()
                    },
                }],
            };
            win.present_loaded_collection(&collection, SidebarPage::Collection);
            let imp = win.imp();
            assert_eq!(imp.collection_footer_meta.label(), "1 song · 10:00:00");
            let list = &*imp.collection_tracks_list;
            let table_container = list
                .parent()
                .and_downcast::<gtk::Box>()
                .expect("collection table margin container");
            assert_eq!(
                imp.collection_header_content.margin_start(),
                TRACK_TABLE_CONTENT_MARGIN
            );
            assert_eq!(
                imp.collection_header_content.margin_end(),
                TRACK_TABLE_CONTENT_MARGIN
            );
            assert_eq!(
                table_container.margin_start(),
                TRACK_TABLE_LIST_MARGIN_START
            );
            assert_eq!(table_container.margin_end(), TRACK_TABLE_LIST_MARGIN_END);
            let header = track_row_grid(&list.row_at_index(0).unwrap());
            let row = track_row_grid(&list.row_at_index(1).unwrap());
            let visible_title_inset = || {
                let label = &imp.collection_title_label;
                let (ink, _) = label.layout().iter().line_extents();
                label.layout_offsets().1 as f32 + ink.y() as f32 / gtk::pango::SCALE as f32
            };
            for width in [500, 650, 651, 900] {
                win.set_track_columns_compact(width <= 650);
                // Flush unmapped CSS style invalidation before final layout allocation.
                let _ = imp
                    .collection_play_all_btn
                    .measure(gtk::Orientation::Horizontal, -1);
                imp.collection_scroll.allocate(width, 760, -1, None);
                imp.collection_scroll.allocate(width, 760, -1, None);
                let cover = imp
                    .collection_artwork
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap();
                let title_bounds = imp
                    .collection_title_label
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap();
                let cap_inset = visible_title_inset();
                assert!(
                    (title_bounds.y() + cap_inset - cover.y()).abs() <= 1.0,
                    "playlist title cap top ({} + {cap_inset}) must align with cover top ({}) at {width}px",
                    title_bounds.y(),
                    cover.y()
                );
                let table = list.compute_bounds(&*imp.collection_scroll).unwrap();
                assert_eq!(cover.width(), cover.height());
                let gap = table.y() - cover.y() - cover.height();
                assert!(
                    (24.0..=32.0).contains(&gap),
                    "header and table are {gap}px apart at {width}px"
                );
                let play = imp
                    .collection_play_all_btn
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap();
                let shuffle = imp
                    .collection_shuffle_btn
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap();
                assert!(!imp.collection_queue_all_btn.get_visible());
                assert!(!imp.collection_more_btn.get_visible());
                assert!(!imp.collection_library_btn.get_visible());
                assert_eq!(shuffle.height(), 40.0);
                assert_eq!(shuffle.width(), 40.0);
                let play_content = imp.collection_play_all_btn.child().unwrap();
                assert!(
                    play_content.width()
                        >= play_content.measure(gtk::Orientation::Horizontal, -1).0
                );
                assert_eq!(play.height(), 40.0);
                assert_eq!(shuffle.y(), play.y());
                assert!(play.x() > shuffle.x() + shuffle.width());
                let gap_left = play.x() - (shuffle.x() + shuffle.width());
                assert!(
                    (gap_left - 12.0).abs() <= 0.5,
                    "left action gap={gap_left} at width={width}: shuffle={shuffle:?} play={play:?} box_spacing={}",
                    imp.collection_actions_box.spacing()
                );
                let title_b = imp
                    .collection_title_label
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap();
                assert!(
                    (shuffle.x() - title_b.x()).abs() <= 0.5,
                    "Action bar left edge ({}) must align with title x ({})",
                    shuffle.x(),
                    title_b.x()
                );
                assert_eq!(play.y() + play.height(), cover.y() + cover.height());
                assert!(
                    play.x() + play.width()
                        <= width as f32 - TRACK_TABLE_CONTENT_MARGIN as f32 + 0.5,
                    "play button must not clip at {width}px: play={play:?}"
                );
                let song_heading = header.child_at(2, 0).unwrap().first_child().unwrap();
                let row_cover = row.child_at(1, 0).unwrap();
                let row_title = row
                    .child_at(2, 0)
                    .unwrap()
                    .first_child()
                    .unwrap()
                    .first_child()
                    .unwrap();
                assert!(
                    (song_heading.compute_bounds(list).unwrap().x()
                        - row_title.compute_bounds(list).unwrap().x())
                    .abs()
                        <= 0.5,
                    "Song column header must strictly align with track title start X"
                );
                assert_eq!(
                    cover.x(),
                    row_cover
                        .compute_bounds(&*imp.collection_scroll)
                        .unwrap()
                        .x()
                );
                let footer = imp
                    .collection_footer_meta
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap();
                assert_eq!(footer.x(), cover.x());
                assert_eq!(width as f32 - footer.x() - footer.width(), cover.x());
                let title_cell = row.child_at(2, 0).unwrap().last_child().unwrap();
                let title = title_cell
                    .first_child()
                    .unwrap()
                    .compute_bounds(list)
                    .unwrap();
                let badge = title_cell
                    .last_child()
                    .unwrap()
                    .compute_bounds(list)
                    .unwrap();
                assert_eq!(badge.width(), 12.0);
                assert_eq!(badge.height(), 12.0);
                assert_eq!(badge.x() - title.x() - title.width(), 5.0);
                for column in 2..=5 {
                    let header_cell = header.child_at(column, 0).unwrap();
                    let row_cell = row.child_at(column, 0).unwrap();
                    if column == 4 && width <= 650 {
                        assert!(!header_cell.get_visible() && !row_cell.get_visible());
                        continue;
                    }
                    let header_bounds = header_cell.compute_bounds(list).unwrap();
                    let row_bounds = row_cell.compute_bounds(list).unwrap();
                    assert_eq!(
                        (header_bounds.x(), header_bounds.width()),
                        (row_bounds.x(), row_bounds.width()),
                        "column {column} at {width}px, grid widths {} and {}, grid bounds {:?} and {:?}",
                        header.width(),
                        row.width(),
                        header.compute_bounds(list),
                        row.compute_bounds(list),
                    );
                }
            }
            collection.id = "album".into();
            collection.title = "Álbum 专辑".into();
            collection.album = Some(AlbumDetailViewModel {
                release_date: Some("2024-05-31".into()),
                copyright: Some("℗ Example Records".into()),
                complete_album_id: Some("402".into()),
                ..Default::default()
            });
            collection.tracks[0].row_metadata.track_number = Some(7);
            let mut second_track = collection.tracks[0].clone();
            second_track.row_metadata.track_number = Some(112);
            collection.tracks.push(second_track);
            win.present_loaded_collection(&collection, SidebarPage::Collection);
            // The preceding playlist pass ended at 900px. This unmapped test bypasses
            // the breakpoint that normally applies compact play-button padding.
            win.set_track_columns_compact(true);
            imp.collection_scroll.allocate(500, 760, -1, None);
            let cover = imp
                .collection_artwork
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let album_title_bounds = imp
                .collection_title_label
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let album_cap_inset = visible_title_inset();
            assert!(
                (album_title_bounds.y() + album_cap_inset - cover.y()).abs() <= 1.0,
                "album title cap top ({} + {album_cap_inset}) must align with cover top ({})",
                album_title_bounds.y(),
                cover.y()
            );
            // Album action bar: symmetric [Shuffle 40×40] — [Play 40px pill] — [Library 40×40], zero clipping at 500px
            let alb_shuffle = imp
                .collection_shuffle_btn
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let alb_play = imp
                .collection_play_all_btn
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let alb_lib = imp
                .collection_library_btn
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            assert!(!imp.collection_more_btn.get_visible());
            assert_eq!((alb_shuffle.width(), alb_shuffle.height()), (40.0, 40.0));
            assert_eq!(alb_play.height(), 40.0);
            assert_eq!((alb_lib.width(), alb_lib.height()), (40.0, 40.0));
            assert_eq!(alb_shuffle.y(), alb_play.y());
            assert_eq!(alb_play.y(), alb_lib.y());
            assert_eq!(alb_play.y() + alb_play.height(), cover.y() + cover.height());
            assert!(
                ((alb_play.x() - (alb_shuffle.x() + alb_shuffle.width())) - 12.0).abs() <= 0.5
                    && ((alb_lib.x() - (alb_play.x() + alb_play.width())) - 12.0).abs() <= 0.5,
                "album action bar must keep symmetric 12px spacing: shuffle={alb_shuffle:?} play={alb_play:?} lib={alb_lib:?}"
            );
            assert!(
                alb_lib.x() + alb_lib.width() <= 500.0 - TRACK_TABLE_CONTENT_MARGIN as f32 + 0.5,
                "album library button clipped at 500px: {alb_lib:?}"
            );
            let meta_col_b = imp
                .collection_meta_column
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            assert!(
                meta_col_b.height() <= cover.height() + 0.5,
                "album header right column height ({}) must not exceed cover height ({})",
                meta_col_b.height(),
                cover.height()
            );
            for metadata in [
                imp.collection_footer_meta.upcast_ref::<gtk::Widget>(),
                imp.collection_complete_btn.upcast_ref(),
            ] {
                assert_eq!(
                    cover.x(),
                    metadata
                        .compute_bounds(&*imp.collection_scroll)
                        .unwrap()
                        .x()
                );
            }
            let album_header_row = list.row_at_index(0).unwrap();
            assert!(album_header_row.has_css_class("hesper-track-table-header"));
            let album_header_grid = track_row_grid(&album_header_row);
            let album_header_song_x = album_header_grid
                .child_at(2, 0)
                .unwrap()
                .compute_bounds(&*imp.collection_scroll)
                .unwrap()
                .x();
            let mut title_x = None;
            for idx in 1..=2 {
                let row = list.row_at_index(idx).unwrap();
                let grid = track_row_grid(&row);
                let star = track_row_star(&row).upcast::<gtk::Widget>();
                let number = grid
                    .child_at(1, 0)
                    .and_downcast::<gtk::Overlay>()
                    .unwrap()
                    .child()
                    .unwrap();
                let title = grid.child_at(2, 0).unwrap().first_child().unwrap();
                let duration = grid.child_at(5, 0).unwrap();
                let menu = grid.child_at(6, 0).unwrap();
                let bounds =
                    |widget: &gtk::Widget| widget.compute_bounds(&*imp.collection_scroll).unwrap();
                let number_bounds = bounds(&number);
                let star_bounds = bounds(&star);
                let title_bounds = bounds(&title);
                assert!(
                    (album_header_song_x - title_bounds.x()).abs() <= 0.5,
                    "Album Song header X ({album_header_song_x}) must match track title X ({})",
                    title_bounds.x()
                );
                assert_eq!(cover.x(), number_bounds.x());
                assert_eq!(
                    number_bounds.x() - (star_bounds.x() + star_bounds.width()),
                    10.0
                );
                assert_eq!(
                    title_bounds.x() - (number_bounds.x() + number_bounds.width()),
                    10.0
                );
                assert_eq!(*title_x.get_or_insert(title_bounds.x()), title_bounds.x());
                let row_bounds = bounds(row.upcast_ref());
                let row_center = row_bounds.y() + row_bounds.height() / 2.0;
                for child in [star, number, title, duration, menu] {
                    let child_bounds = bounds(&child);
                    let child_center = child_bounds.y() + child_bounds.height() / 2.0;
                    assert!(
                        (row_center - child_center).abs() <= 1.0,
                        "{child:?} at {child_center}px, row center at {row_center}px"
                    );
                }
            }
            win.present();
            // Exercise automatic viewport changes and real rasterization. 0 artists
            // denotes a playlist. The final album has no description.
            for (count, prefix) in [
                (0, "Favorite Songs"),
                (1, "专辑测试"),
                (3, "Álbum"),
                (4, "Orchestra"),
            ] {
                if count == 0 {
                    collection.album = None;
                } else {
                    collection.album = Some(AlbumDetailViewModel {
                        artists: (0..count)
                            .map(|i| ArtistLink {
                                id: i.to_string(),
                                name: Some(format!("Long Example Artist {i}")),
                                is_library: false,
                            })
                            .collect(),
                        genre: Some("Alternative Rock".into()),
                        year: Some("2024".into()),
                        release_date: Some("2024-05-31".into()),
                        copyright: Some("℗ Example Records".into()),
                        complete_album_id: Some("402".into()),
                        audio_traits: vec!["atmos".into(), "hi-res-lossless".into()],
                        ..Default::default()
                    });
                }
                collection.title = format!(
                    "{prefix} {}",
                    "A long title across multiple lines 很长的标题 ".repeat(3)
                );
                collection.description = (count != 4)
                    .then(|| "专辑简介歌曲描述 Multiple lines of text here. ".repeat(20));
                win.present_loaded_collection(&collection, SidebarPage::Collection);
                for width in [500, 650, 651, 900, 1280] {
                    win.set_track_columns_compact(width <= 650);
                    imp.collection_scroll.allocate(width, 760, -1, None);
                    imp.collection_scroll.allocate(width, 760, -1, None);
                    let cover = imp
                        .collection_artwork
                        .compute_bounds(&*imp.collection_scroll)
                        .unwrap();
                    let title = imp
                        .collection_title_label
                        .compute_bounds(&*imp.collection_artwork)
                        .unwrap();
                    let btn = imp
                        .collection_play_all_btn
                        .compute_bounds(&*imp.collection_artwork)
                        .unwrap();
                    let first_ink = title.y() + visible_title_inset();
                    assert!(
                        (0.0..=1.0).contains(&first_ink),
                        "{count}/{width} title at {first_ink}"
                    );
                    assert_eq!(btn.y() + btn.height(), cover.height(), "{count}/{width}");
                    assert_eq!(imp.collection_meta_column.height() as f32, cover.height());
                    assert_eq!(imp.collection_description_expandable.get(), count != 4);
                    assert_eq!(
                        imp.collection_description_more_label.get_visible(),
                        count != 4
                    );
                    let snap = gtk::Snapshot::new();
                    imp.collection_title_slot
                        .snapshot_child(&*imp.collection_title_label, &snap);
                    let mut surface =
                        gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 800, 128)
                            .unwrap();
                    let cr = gtk::cairo::Context::new(&surface).unwrap();
                    cr.translate(0.0, 16.0);
                    snap.to_node().unwrap().draw(&cr);
                    drop(cr);
                    let stride = surface.stride() as usize;
                    let pixels = surface.data().unwrap();
                    let first_row = pixels
                        .chunks_exact(stride)
                        .position(|row| {
                            row.as_chunks::<4>()
                                .0
                                .iter()
                                .any(|pixel| u32::from_ne_bytes(*pixel) >> 24 > 32)
                        })
                        .unwrap() as i32
                        - 16;
                    assert!(
                        (0..=1).contains(&first_row),
                        "{count}/{width} first ink at y={first_row}"
                    );
                    if count > 0 {
                        let layout = imp.collection_footer_meta.layout();
                        assert_eq!(layout.line_count(), 3);
                        let mut iter = layout.iter();
                        let first = iter.baseline();
                        while iter.next_line() {}
                        let line_height =
                            (iter.baseline() - first) as f32 / (2 * gtk::pango::SCALE) as f32;
                        let font = layout.context().metrics(None, None);
                        let em = (font.ascent() + font.descent()) as f32 / gtk::pango::SCALE as f32;
                        assert!(
                            line_height < em * 1.25,
                            "line height {line_height}, font {em}"
                        );
                        let label = imp
                            .collection_footer_meta
                            .compute_bounds(&*imp.collection_tracks_list)
                            .unwrap();
                        let complete = imp
                            .collection_complete_btn
                            .compute_bounds(&*imp.collection_tracks_list)
                            .unwrap();
                        assert_eq!(label.y() - imp.collection_tracks_list.height() as f32, 16.);
                        assert_eq!(complete.y() - label.y() - label.height(), 12.);
                    }
                }
            }
            win.close();
        });
    }

    #[test]
    fn only_headers_allow_window_dragging() {
        fn can_drag_window(widget: &gtk::Widget) -> bool {
            std::iter::successors(widget.parent(), gtk::Widget::parent)
                .filter(|parent| parent.is::<gtk::WindowHandle>())
                .any(|handle| {
                    handle
                        .observe_controllers()
                        .iter::<glib::Object>()
                        .flatten()
                        .filter_map(|obj| obj.downcast::<gtk::GestureDrag>().ok())
                        .any(|drag| drag.propagation_phase() != gtk::PropagationPhase::None)
                })
        }

        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperDragTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            assert!(can_drag_window(imp.sidebar_title_label.upcast_ref()));
            assert!(can_drag_window(imp.header_title.upcast_ref()));
            assert!(!can_drag_window(imp.content_stack.upcast_ref()));
            assert!(!can_drag_window(imp.sidebar_scroll.upcast_ref()));
            assert!(!can_drag_window(imp.player_bar_bin.upcast_ref()));
            let bar = win.player_bar();
            assert!(!can_drag_window(bar.track_title_label().upcast_ref()));
            assert!(!can_drag_window(bar.track_subtitle_label().upcast_ref()));
            win.close();
        });
    }

    #[test]
    fn player_bar_centers_transport_at_responsive_breakpoints() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperPlayerBarTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();

            for width in [500, 639, 640, 799, 800, 899, 900, 1200] {
                let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
                let player_bar = win.player_bar();
                let track_info = &*player_bar.imp().track_info_box;
                player_bar.set_position_ms(3_681_000, 7_323_000);
                player_bar.imp().badge_label.set_label("Lossless");
                player_bar.imp().quality_icon.set_visible(true);
                player_bar.track_title_label().set_label("Short Track");
                player_bar.track_subtitle_label().set_label("Artist");
                let height = win
                    .imp()
                    .player_bar_bin
                    .measure(gtk::Orientation::Vertical, width)
                    .1;
                assert_eq!(height, 86);
                win.imp().player_bar_bin.allocate(width, height, -1, None);
                // The breakpoint bin defers allocating its updated child until the next frame.
                player_bar.allocate(width, height, -1, None);

                let short_width = track_info.width();
                let short_bounds = track_info.compute_bounds(player_bar).unwrap();
                let (_, short_natural, _, _) = track_info.measure(gtk::Orientation::Horizontal, -1);
                assert_eq!(short_bounds.width(), short_natural as f32);
                assert!(short_width < track_info.parent().unwrap().width());

                player_bar
                    .track_title_label()
                    .set_label(&"Long Track Name ".repeat(12));

                player_bar.allocate(width, height, -1, None);

                let (_, long_natural, _, _) = track_info.measure(gtk::Orientation::Horizontal, -1);
                let long_bounds = track_info.compute_bounds(player_bar).unwrap();
                assert!(track_info.width() > short_width);
                assert!(long_bounds.width() < long_natural as f32);
                assert_eq!(
                    player_bar.imp().time_display_box.get_visible(),
                    width >= 900
                );
                assert_eq!(player_bar.quality_menu_button().get_visible(), width >= 800);
                assert_eq!(player_bar.shuffle_button().get_visible(), width >= 640);
                assert_eq!(player_bar.repeat_button().get_visible(), width >= 640);
                let bounds = player_bar
                    .play_pause_button()
                    .compute_bounds(player_bar)
                    .unwrap();
                let center = bounds.x() + bounds.width() / 2.0;
                assert!(
                    (center - width as f32 / 2.0).abs() <= 0.5,
                    "play button is centered at {center}px on a {width}px bar"
                );
                let artwork_bounds = player_bar
                    .artwork_frame()
                    .compute_bounds(player_bar)
                    .unwrap();
                let meta_bounds = player_bar
                    .track_meta_box()
                    .compute_bounds(player_bar)
                    .unwrap();
                let cover_button = player_bar.open_lyrics_button();
                assert_eq!(
                    cover_button.compute_bounds(player_bar).unwrap(),
                    artwork_bounds
                );
                assert_eq!(
                    meta_bounds.x() - artwork_bounds.bottom_right().x(),
                    if width < 640 { 8.0 } else { 12.0 }
                );
                assert_eq!(
                    player_bar.track_meta_box().spacing(),
                    if width < 640 { 2 } else { 4 }
                );
                let card_center_y = short_bounds.y() + short_bounds.height() / 2.0;
                let artwork_center_y = artwork_bounds.y() + artwork_bounds.height() / 2.0;
                let meta_center_y = meta_bounds.y() + meta_bounds.height() / 2.0;
                let play_center_y = bounds.y() + bounds.height() / 2.0;
                // The divider is the first opaque pixel of the 80px body.
                let bar_visible_top_y = 6.0;
                assert_eq!(player_bar.height() as f32 - bar_visible_top_y, 80.0);
                assert_eq!(
                    (artwork_bounds.width(), artwork_bounds.height()),
                    (56.0, 56.0)
                );
                assert_eq!(artwork_bounds.x(), 12.0);
                assert_eq!(artwork_bounds.y() - bar_visible_top_y, 12.0);
                assert_eq!(height as f32 - artwork_bounds.bottom_right().y(), 12.0);
                let controls_center_y = (bar_visible_top_y + player_bar.height() as f32) / 2.0;
                let top_margin = short_bounds.y() - bar_visible_top_y;
                let bottom_margin =
                    player_bar.height() as f32 - (short_bounds.y() + short_bounds.height());
                assert!(
                    (top_margin - bottom_margin).abs() <= 0.5,
                    "player bar top margin ({top_margin}px) != bottom margin ({bottom_margin}px) at {width}px"
                );
                assert!(
                    (card_center_y - controls_center_y).abs() <= 0.5
                        && (artwork_center_y - controls_center_y).abs() <= 0.5
                        && (meta_center_y - controls_center_y).abs() <= 0.5,
                    "left section vertical centers (card={card_center_y}, art={artwork_center_y}, meta={meta_center_y}) deviate from {controls_center_y}px at {width}px"
                );
                assert!(
                    (card_center_y - play_center_y).abs() <= 0.5,
                    "now playing card ({card_center_y}px) and play button ({play_center_y}px) misaligned at {width}px"
                );
                let queue_bounds = player_bar
                    .queue_drawer_button()
                    .compute_bounds(player_bar)
                    .unwrap();
                let icon = player_bar.queue_drawer_button().child().unwrap();
                let icon_size = icon.measure(gtk::Orientation::Horizontal, -1).0;
                assert_eq!(icon_size, 16);
                let icon_right =
                    icon.compute_bounds(player_bar).unwrap().center().x() + icon_size as f32 * 0.5;
                assert_eq!(width as f32 - icon_right, 22.0);
                let right_center_y = queue_bounds.y() + queue_bounds.height() / 2.0;
                assert!(
                    (right_center_y - controls_center_y).abs() <= 0.5,
                    "right control group vertical center {right_center_y}px deviates from {controls_center_y}px at {width}px"
                );
                if width >= 900 {
                    let time_bounds = player_bar
                        .imp()
                        .time_display_box
                        .compute_bounds(player_bar)
                        .unwrap();
                    let quality_bounds = player_bar
                        .quality_menu_button()
                        .compute_bounds(player_bar)
                        .unwrap();
                    assert!(
                        (time_bounds.center().y() - controls_center_y).abs() <= 0.5
                            && (quality_bounds.center().y() - controls_center_y).abs() <= 0.5,
                        "right time ({}) / quality ({}) centers deviate from {controls_center_y}px",
                        time_bounds.center().y(),
                        quality_bounds.center().y()
                    );
                }
                let left_margin = short_bounds.x();
                let right_margin = width as f32 - queue_bounds.bottom_right().x();
                assert!(
                    (left_margin - 12.0).abs() <= 0.5 && (right_margin - 12.0).abs() <= 0.5,
                    "expected 12px track and queue button margins at {width}px, got {left_margin}/{right_margin}"
                );
            }
        });
    }

    #[test]
    fn failed_thumbnail_releases_pending_and_detail_backfills_library_grid_card() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperArtworkBackfillTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let rx = win.action_receiver();
            while rx.try_recv().is_ok() {}

            // 1. A failed thumbnail download must release pending_thumbs so retry can reschedule.
            let flaky_url = "https://cdn.example.com/flaky-600x600bb.jpg";
            let frame = win.create_bound_thumb(Some(flaky_url), 168, "hesper-cover-card-art");
            assert!(matches!(
                rx.try_recv(),
                Ok(UiAction::RequestArtworkThumbnail { ref url, target_px: 600 }) if url == flaky_url
            ));
            // Second bind while pending deduplicates.
            let _frame2 = win.create_bound_thumb(Some(flaky_url), 168, "hesper-cover-card-art");
            assert!(rx.try_recv().is_err());
            // Mark failed -> releases pending_thumbs -> next bind reschedules!
            win.mark_artwork_thumbnail_failed(flaky_url, 600);
            let _frame3 = win.create_bound_thumb(Some(flaky_url), 168, "hesper-cover-card-art");
            assert!(matches!(
                rx.try_recv(),
                Ok(UiAction::RequestArtworkThumbnail { ref url, target_px: 600 }) if url == flaky_url
            ));
            drop(frame);

            // 2. A library album initially missing artwork_url gets backfilled when detail loads its cover.
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Albums,
                signed_in: true,
                items: vec![SearchResultItem {
                    id: "l.jp_single".into(),
                    kind: SearchResultKind::Album,
                    title: "常夏☆サンシャイン / Wish Song 【第8話盤】 - Single".into(),
                    subtitle: "Liella!".into(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                }],
                total: Some(1),
                has_more: false,
                page_failed: false,
                status_message: String::new(),
            });
            let resolved_url = "https://cdn.example.com/resolved-jp-600x600bb.jpg";
            let bytes = glib::Bytes::from_owned(vec![200u8; 4 * 4 * 4]);
            let tex: gdk::Texture =
                gdk::MemoryTexture::new(4, 4, gdk::MemoryFormat::R8g8b8a8, &bytes, 16).upcast();
            win.set_artwork_thumbnail(resolved_url, 600, &tex);
            win.backfill_collection_artwork("l.jp_single", resolved_url);

            // Memory cache updated.
            assert_eq!(
                win.imp().library_tab_caches.borrow()[LibraryTab::Albums.index()].items[0]
                    .artwork_url
                    .as_deref(),
                Some(resolved_url)
            );
            // Live grid card HesperArtworkFrame immediately painted with the resolved texture!
            let card_slots = win.imp().collection_thumb_slots.borrow();
            let card_frame = card_slots
                .get("l.jp_single")
                .and_then(|v| v.first())
                .and_then(glib::WeakRef::upgrade)
                .expect("live grid card frame");
            assert!(
                card_frame.picture().and_then(|p| p.paintable()).is_some(),
                "library album grid card should immediately display detail-resolved artwork"
            );
            win.close();
        });
    }

    fn check_window_and_dialogs_mount_contract_and_bindings() {
        crate::init_resources();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperTest")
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

            // 2. Strict Bit-Perfect 锁音量 100%、收拢开关状态并设置绿标，尚无解码元数据时不猜测档位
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
            assert_eq!(win.player_bar().compact_badge_text(), am_core::tr("Audio"));
            assert!(win.player_bar().seek_scale().hexpands());
            assert!((64..=120).contains(&win.player_bar().seek_scale().width_request()));
            assert!(
                win.player_bar()
                    .play_pause_button()
                    .has_css_class("hesper-play-paused")
            );
            assert!(!win.is_lyrics_open());
            assert!(!win.is_queue_drawer_open());

            // 验证 600x600 高清纹理注入后，底栏封面框严格锁定在 56x56，绝不撑高底栏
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
            assert_eq!((art_min_w, art_nat_w), (56, 56));
            assert_eq!((art_min_h, art_nat_h), (56, 56));
            let (_, bar_nat_h, _, _) = win.player_bar().measure(gtk::Orientation::Vertical, 1100);
            assert!(
                bar_nat_h == 86,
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
            win.set_has_lyrics(true);
            assert_eq!(
                win.player_bar().track_subtitle_label().label(),
                "Berliner Philharmoniker & Herbert von Karajan · Beethoven: Complete Symphonies"
            );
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
                gtk::pango::EllipsizeMode::None
            );
            assert!(!win.lyrics_page().quality_badge_button().hexpands());
            assert_eq!(win.lyrics_page().quality_badge_text(), "Hi-Res");
            assert!(win.lyrics_page().quality_badge_button().has_css_class("hesper-strict-active"));
            assert!(win.player_bar().quality_menu_button().has_css_class("hesper-strict-active"));
            assert_eq!(win.player_bar().compact_badge_text(), "Hi-Res");
            assert!(
                win.player_bar()
                    .quality_menu_button()
                    .has_css_class("hesper-quality-green")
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
            let metrics = crate::compute_fullscreen_layout_metrics(1280, 800);
            assert_eq!(win.lyrics_page().seek_scale().width_request(), metrics.seek_bar_width);
            assert!(
                win.lyrics_page()
                    .top_bar()
                    .has_css_class("hesper-lyrics-controls-wrap")
            );
            assert_eq!(win.lyrics_page().imp().left_width_guide.content_width(), metrics.left_column_width);
            assert_eq!(win.lyrics_page().imp().body_box.spacing(), metrics.column_gap);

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
                        uri.starts_with("resource:///io/github/scsfu/Hesper/icons/"),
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
            win.set_has_lyrics(true);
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
            assert!(!win.player_bar().quality_menu_button().get_visible());
            assert!(win.player_bar().queue_drawer_button().get_visible());
            win.player_bar().set_compact(false);
            assert!(win.player_bar().quality_menu_button().get_visible());
            assert!(win.player_bar().volume_scale().width_request() >= 100);

            let (min_width, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
            assert!(
                min_width <= 500,
                "window min width {min_width}px exceeds 500px narrow tiling budget"
            );

            // 3. 顶层栈全屏歌词页 + 窄屏自适应 + 右侧抽屉
            let bar_badge = win.player_bar().quality_menu_button();
            let page_badge = win.lyrics_page().quality_badge_button();
            let quality = bar_badge.popover().unwrap();
            win.set_lyrics_open(true);
            assert!(win.is_lyrics_open());
            assert_eq!(page_badge.popover().as_ref(), Some(&quality));
            assert!(bar_badge.popover().is_none());
            // 映射前 GTK 直接反映初始全屏请求，测试不依赖窗口管理器的异步响应。
            let fullscreen = win.lyrics_page().fullscreen_button();
            assert_eq!(
                fullscreen.icon_name().as_deref(),
                Some("view-fullscreen-symbolic")
            );
            fullscreen.emit_clicked();
            assert!(win.is_fullscreen());
            assert_eq!(
                fullscreen.icon_name().as_deref(),
                Some("view-restore-symbolic")
            );
            assert_eq!(
                fullscreen.tooltip_text().as_deref(),
                Some(am_core::tr("Exit Fullscreen (Esc)"))
            );
            win.dismiss_lyrics_layer();
            assert!(win.is_lyrics_open());
            assert!(!win.is_fullscreen());
            assert_eq!(
                fullscreen.icon_name().as_deref(),
                Some("view-fullscreen-symbolic")
            );
            win.fullscreen();
            assert_eq!(
                fullscreen.icon_name().as_deref(),
                Some("view-restore-symbolic")
            );
            fullscreen.emit_clicked();
            assert!(!win.is_fullscreen());
            win.lyrics_page().set_narrow(true);
            assert!(win.lyrics_page().is_narrow());
            let (narrow_cov_min, narrow_cov_nat, _, _) = win
                .lyrics_page()
                .cover_frame()
                .measure(gtk::Orientation::Horizontal, -1);
            assert_eq!((narrow_cov_min, narrow_cov_nat), (92, 92));
            let (narrow_lyrics_min, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
            assert!(
                narrow_lyrics_min <= 500,
                "narrow lyrics min_width {narrow_lyrics_min} > 500"
            );
            win.lyrics_page().set_narrow(false);
            assert!(!win.lyrics_page().is_narrow());
            fullscreen.emit_clicked();
            win.set_lyrics_open(false);
            assert!(!win.is_lyrics_open());
            assert_eq!(bar_badge.popover().as_ref(), Some(&quality));
            assert!(page_badge.popover().is_none());
            assert!(!win.is_fullscreen());
            win.fullscreen();
            win.set_lyrics_open(true);
            win.set_lyrics_open(false);
            assert!(win.is_fullscreen());
            win.unfullscreen();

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

            // 应用设置中的背景融合与全屏页翻译开关
            win.set_lyrics_blend_plus_lighter(false);
            assert!(!win.imp().settings_page.imp().blend_mode_row.is_active());
            assert!(!lv.blend_plus_lighter());
            win.set_lyrics_blend_plus_lighter(true);
            assert!(win.imp().settings_page.imp().blend_mode_row.is_active());
            assert!(lv.blend_plus_lighter());
            win.set_lyrics_show_translations(false);
            assert!(!lv.show_translations());
            win.set_lyrics_show_translations(true);
            assert!(lv.show_translations());

            // 验证全屏歌词页体验：SlideUpDown 转场、顶栏无冗余中央小横条、歌词显隐开关/纯音乐居中海报、暂停缩放与静止隐藏光标
            assert_eq!(
                win.imp().root_view_stack.transition_type(),
                gtk::StackTransitionType::SlideUpDown
            );
            assert_eq!(win.imp().root_view_stack.transition_duration(), 360);
            assert!(
                win.lyrics_page().top_bar().center_widget().is_none(),
                "fullscreen top bar must not contain a center collapse pill"
            );

            // 右下角依次为歌词、音量、待播清单。
            assert_eq!(
                win.lyrics_page().lyrics_visibility_toggle().next_sibling().as_ref(),
                Some(win.lyrics_page().volume_menu_button().upcast_ref::<gtk::Widget>())
            );
            assert!(
                win.lyrics_page()
                    .volume_menu_button()
                    .property::<bool>("visible")
            );
            assert!(win.lyrics_page().lyrics_visibility_toggle().is_active());
            assert!(win.lyrics_page().lyrics_visibility_toggle().is_sensitive());
            assert!(!win.lyrics_page().is_poster_mode());
            assert!(
                win.lyrics_page()
                    .lyrics_slot()
                    .property::<bool>("visible")
            );

            win.lyrics_page().prepare_for_window_size(960, 1040);
            win.lyrics_page().lyrics_visibility_toggle().set_active(false);
            assert!(win.lyrics_page().is_poster_mode());
            assert!(
                !win.lyrics_page()
                    .lyrics_slot()
                    .property::<bool>("visible")
            );
            assert_eq!(
                win.lyrics_page().imp().left_column.halign(),
                gtk::Align::Center
            );
            assert_eq!(win.lyrics_page().imp().left_width_guide.content_width(), 0);
            assert_eq!(
                win.lyrics_page().imp().left_inner_box.width_request(),
                crate::compute_poster_cover_side(960, 1040)
            );
            assert!(
                crate::compute_poster_cover_side(960, 1040)
                    > crate::compute_lyrics_cover_side(960, 1040)
            );
            assert!((win.lyrics_page().title_label().xalign() - 0.5).abs() < 1e-4);
            assert_eq!(
                win.lyrics_page().quality_badge_button().halign(),
                gtk::Align::Center
            );
            assert_eq!(
                win.lyrics_page().artist_row().halign(),
                gtk::Align::Center
            );
            assert!((win.lyrics_page().subtitle_label().xalign() - 0.5).abs() < 1e-4);
            assert_eq!(
                win.lyrics_page().album_row().halign(),
                gtk::Align::Center
            );
            assert!((win.lyrics_page().album_label().xalign() - 0.5).abs() < 1e-4);

            // 窗口尺寸实时重算：切至 640×800 窄屏保持 Popover 音量可用与 <= 500px，回到 1280×800 恢复宽屏
            win.lyrics_page().sync_layout_for_size(640, 800);
            assert!(win.lyrics_page().is_narrow());
            assert!(
                win.lyrics_page()
                    .volume_menu_button()
                    .property::<bool>("visible")
            );
            let (narrow_poster_min, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
            assert!(
                narrow_poster_min <= 500,
                "narrow poster min_width {narrow_poster_min} > 500"
            );
            win.lyrics_page().sync_layout_for_size(1280, 800);
            assert!(!win.lyrics_page().is_narrow());

            win.lyrics_page().lyrics_visibility_toggle().set_active(true);
            assert!(!win.lyrics_page().is_poster_mode());
            assert!(
                win.lyrics_page()
                    .lyrics_slot()
                    .property::<bool>("visible")
            );
            assert!((win.lyrics_page().title_label().xalign() - 0.0).abs() < 1e-4);
            assert_eq!(
                win.lyrics_page().quality_badge_button().halign(),
                gtk::Align::Start
            );
            assert_eq!(win.lyrics_page().artist_row().halign(), gtk::Align::Fill);
            assert!((win.lyrics_page().subtitle_label().xalign() - 0.0).abs() < 1e-4);
            assert_eq!(win.lyrics_page().album_row().halign(), gtk::Align::Fill);
            assert!((win.lyrics_page().album_label().xalign() - 0.0).abs() < 1e-4);

            win.set_has_lyrics(false);
            assert!(win.lyrics_page().is_poster_mode());
            assert!(
                !win.lyrics_page()
                    .lyrics_slot()
                    .property::<bool>("visible")
            );
            assert!(!win.lyrics_page().lyrics_visibility_toggle().is_sensitive());
            assert!((win.lyrics_page().title_label().xalign() - 0.5).abs() < 1e-4);
            win.set_has_lyrics(true);
            assert!(!win.lyrics_page().is_poster_mode());
            assert!(
                win.lyrics_page()
                    .lyrics_slot()
                    .property::<bool>("visible")
            );
            assert!(win.lyrics_page().lyrics_visibility_toggle().is_sensitive());
            assert!((win.lyrics_page().title_label().xalign() - 0.0).abs() < 1e-4);

            // 暂停态封面 .is-paused 类与沉浸静止隐藏光标校验
            let mut pause_snap = playing_snap.clone();
            pause_snap.state = PlaybackState::Paused;
            win.bind_playback_snapshot(&pause_snap);
            assert!(win.lyrics_page().cover_frame().has_css_class("is-paused"));
            assert!(!win.lyrics_page().is_cursor_hidden());

            win.bind_playback_snapshot(&playing_snap);
            assert!(!win.lyrics_page().cover_frame().has_css_class("is-paused"));
            assert!(
                win.lyrics_page()
                    .imp()
                    .reveal_state
                    .borrow_mut()
                    .on_idle_timeout()
            );
            win.lyrics_page().apply_controls_reveal_visuals();
            assert!(!win.lyrics_page().is_controls_revealed());
            assert!(win.lyrics_page().is_cursor_hidden());

            win.bind_playback_snapshot(&pause_snap);
            assert!(win.lyrics_page().is_controls_revealed());
            assert!(!win.lyrics_page().is_cursor_hidden());
            win.bind_playback_snapshot(&playing_snap);

            // 4. 列表（含 `&` 字符防腐）与独立三子页 Library 缓存保留校验
            let preview_art_url = "https://example.com/preview-art.jpg";
            win.set_search_results(&[
                SearchResultItem {
                    id: "123".to_string(),
                    kind: SearchResultKind::Song,
                    title: "Test Track & Echo".to_string(),
                    subtitle: "HOYO-MiX & 黄霄雲 — Original".to_string(),
                    artwork_url: Some(preview_art_url.to_owned()),
                    audio_traits: vec!["lossless".to_string()],
                    duration_ms: Some(180_000),
                    preview_only: true,
                    track_row: None,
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
                    track_row: None,
                },
            ]);
            let search_row = find_search_widget::<gtk::ListBox>(&*win.imp().search_results_cards_box)
                .unwrap().row_at_index(0)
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

            let indicator = win.imp().track_row_indicators.borrow()["123"][0]
                .upgrade()
                .expect("preview song playback indicator");
            let cover_overlay = indicator
                .parent()
                .and_downcast::<gtk::Overlay>()
                .expect("playback indicator overlays the album cover");
            let cover = cover_overlay
                .child()
                .and_downcast::<HesperArtworkFrame>()
                .expect("album cover remains underneath");
            let indicator_visible = || indicator.property::<bool>("visible");
            assert!(!indicator_visible());

            let mut preview = playing_snap.clone();
            let track = preview.current_track.as_mut().unwrap();
            track.track_id = "123".to_owned();
            track.title = "Test Track & Echo [Preview]".to_owned();
            win.bind_playback_snapshot(&preview);
            assert!(indicator_visible());
            assert_eq!(
                indicator.icon_name().as_deref(),
                Some("media-playback-pause-symbolic")
            );
            win.set_artwork_thumbnail(preview_art_url, 160, &big_tex);

            let measure = |orientation| {
                let (min, natural, _, _) = cover_overlay.measure(orientation, -1);
                (min, natural)
            };
            assert_eq!(measure(gtk::Orientation::Horizontal), (40, 40));
            assert_eq!(measure(gtk::Orientation::Vertical), (40, 40));
            let artwork_paintable = big_tex.clone().upcast::<gdk::Paintable>();
            assert_eq!(cover.picture().unwrap().paintable(), Some(artwork_paintable.clone()));

            preview.state = PlaybackState::Paused;
            win.bind_playback_snapshot(&preview);
            assert!(indicator_visible());
            assert_eq!(
                indicator.icon_name().as_deref(),
                Some("media-playback-start-symbolic")
            );
            preview.state = PlaybackState::Idle;
            win.bind_playback_snapshot(&preview);
            assert!(!indicator_visible());
            preview.state = PlaybackState::Playing;
            win.bind_playback_snapshot(&preview);
            assert!(indicator_visible());
            win.set_active_track_id(playing_snap.current_track.as_ref().map(|t| t.track_id.as_str()));
            assert!(!indicator_visible());
            win.bind_playback_snapshot(&playing_snap);
            assert_eq!(
                cover_overlay.child().as_ref(),
                Some(cover.upcast_ref::<gtk::Widget>())
            );
            assert_eq!(cover.picture().unwrap().paintable(), Some(artwork_paintable));

            // 校验含 & / < / > 的 Toast 禁用 markup 且完整保留原文，不触发空白药丸
            let raw_toast = "Wrapper v2 not signed in — playing 30s Preview (<Account & Wrapper>)";
            let plain_toast = crate::build_plain_toast(raw_toast);
            assert!(!plain_toast.uses_markup());
            assert_eq!(plain_toast.title().as_deref(), Some(raw_toast));
            win.show_toast(raw_toast);

            let empty_action = |stack: &gtk::Stack| {
                stack
                    .child_by_name("empty")
                    .and_downcast::<adw::StatusPage>()
                    .and_then(|page| page.child())
                    .expect("empty page action")
            };
            let new_action = empty_action(&win.imp().new_stack);
            assert_eq!(new_action, *win.imp().new_refresh_btn);
            assert_eq!(new_action.halign(), gtk::Align::Center);
            let radio_actions = empty_action(&win.imp().radio_stack)
                .downcast::<gtk::FlowBox>()
                .unwrap();
            assert!(radio_actions.is_homogeneous());
            assert!(win.imp().radio_refresh_btn.is_ancestor(&radio_actions));
            assert!(win.imp().radio_open_search_btn.is_ancestor(&radio_actions));

            // 验证双态未登录默认启动页为 New，且窄屏平铺预算 <= 500px，冷启动未触碰用户导航标记
            assert!(!win.has_user_navigated());
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("new")
            );
            win.set_signed_in(false);
            win.navigate_to(SidebarPage::Home);
            assert_eq!(
                win.imp().home_stack.visible_child_name().as_deref(),
                Some("signed_out")
            );
            assert_eq!(
                win.imp().library_stack.visible_child_name().as_deref(),
                Some("signed_out")
            );
            win.imp().home_jump_new_btn.emit_clicked();
            assert!(win.has_user_navigated());
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("new")
            );
            win.navigate_to(SidebarPage::PlaylistsFavorites);
            assert_eq!(
                win.imp().collection_stack.visible_child_name().as_deref(),
                Some("signed_out")
            );
            win.imp().collection_jump_search_btn.emit_clicked();
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("search")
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
                    track_row: Some(LibraryTrackRowMetadata {
                        album: "Album A".to_string(),
                        row_metadata: TrackRowMetadata {
                            artists: vec![ArtistLink {
                                id: "420".to_string(),
                                name: None,
                                is_library: false,
                            }],
                            album_id: Some("421".to_string()),
                            library_id: Some("i.song".to_string()),
                            explicit: true,
                            ..Default::default()
                        },
                    }),
                }],
                total: Some(10),
                has_more: true,
                page_failed: false,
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
                    track_row: None,
                }],
                total: Some(1),
                has_more: false,
                page_failed: false,
                status_message: "Loaded 1 of 1".to_string(),
            });
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::RecentlyAdded,
                signed_in: true,
                items: vec![SearchResultItem {
                    id: "rec-1".to_string(),
                    kind: SearchResultKind::Album,
                    title: "Recent & Drop".to_string(),
                    subtitle: "Recent Artist".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                }],
                total: Some(1),
                has_more: false,
                page_failed: false,
                status_message: "Loaded 1".to_string(),
            });
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::MadeForYou,
                signed_in: true,
                items: vec![SearchResultItem {
                    id: "pl.pm-mix".to_string(),
                    kind: SearchResultKind::Playlist,
                    title: "Get Up! Mix".to_string(),
                    subtitle: "Made For You".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                }],
                total: Some(1),
                has_more: false,
                page_failed: false,
                status_message: "1 personal mixes".to_string(),
            });
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Playlists,
                signed_in: true,
                items: vec![SearchResultItem {
                    id: "pl.fav".to_string(),
                    kind: SearchResultKind::Playlist,
                    title: "Favorite Songs".to_string(),
                    subtitle: "Playlists".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                }],
                total: Some(1),
                has_more: false,
                page_failed: false,
                status_message: "1 playlist".to_string(),
            });
            let header = win.imp().library_songs_list.row_at_index(0).unwrap();
            assert!(header.has_css_class("hesper-track-table-header"));
            assert!(!header.is_activatable());
            let lib_row = win
                .imp()
                .library_songs_list
                .row_at_index(1)
                .expect("first library song row preserved");
            assert!(lib_row.has_css_class("hesper-track-table-row"));
            let song_grid = track_row_grid(&lib_row);
            let artist = song_grid
                .child_at(3, 0)
                .and_downcast::<gtk::Box>()
                .unwrap()
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            let artist_label = artist
                .child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            assert_eq!(artist_label.label(), "Artist A & Artist B");
            while win.action_receiver().try_recv().is_ok() {}
            artist.emit_clicked();
            assert!(matches!(win.action_receiver().try_recv(), Ok(UiAction::OpenSearchResult(item)) if item.id == "420" && item.kind == SearchResultKind::Artist));
            let star = track_row_star(&lib_row);
            assert_eq!(star.opacity(), 0.0);
            win.set_track_row_favorites(&[("456".into(), true)]);
            assert_eq!(star.opacity(), 1.0);
            win.set_track_row_favorite("456", false);
            assert_eq!(star.opacity(), 0.0);
            let explicit = song_grid
                .child_at(2, 0)
                .unwrap()
                .last_child()
                .unwrap()
                .last_child()
                .and_downcast::<gtk::Image>()
                .unwrap();
            assert_eq!(
                explicit.icon_name().as_deref(),
                Some("hesper-explicit-symbolic")
            );
            assert_eq!(explicit.pixel_size(), 12);
            assert!(lib_row.activate_action("track.play", None).is_ok());
            assert!(matches!(win.action_receiver().try_recv(), Ok(UiAction::OpenLibraryItem(item)) if item.id == "456"));
            let album = song_grid.child_at(4, 0).unwrap();
            let header_album = track_row_grid(&header).child_at(4, 0).unwrap();
            assert!(album.get_visible() && header_album.get_visible());
            win.set_track_columns_compact(true);
            assert!(!album.get_visible() && !header_album.get_visible());
            win.set_track_columns_compact(false);
            assert!(album.get_visible() && header_album.get_visible());
            assert!(win.imp().library_albums_grid.first_child().is_some());
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Albums,
                signed_in: true,
                items: vec![
                    SearchResultItem {
                        id: "alb-1".to_string(),
                        kind: SearchResultKind::Album,
                        title: "Album & One".to_string(),
                        subtitle: "Curator & Co".to_string(),
                        artwork_url: None,
                        audio_traits: Vec::new(),
                        duration_ms: None,
                        preview_only: false,
                        track_row: None,
                    },
                    SearchResultItem {
                        id: "alb-2".to_string(),
                        kind: SearchResultKind::Album,
                        title: "Album & Two".to_string(),
                        subtitle: "Curator & Co".to_string(),
                        artwork_url: None,
                        audio_traits: Vec::new(),
                        duration_ms: None,
                        preview_only: false,
                        track_row: None,
                    },
                ],
                total: Some(2),
                has_more: false,
                page_failed: false,
                status_message: "Loaded 2 of 2".to_string(),
            });
            assert_eq!(
                {
                    let mut n = 0usize;
                    let mut cur = win.imp().library_albums_grid.first_child();
                    while let Some(c) = cur {
                        n += 1;
                        cur = c.next_sibling();
                    }
                    n
                },
                2
            );
            assert!(
                win.imp()
                    .library_recently_added_grid
                    .first_child()
                    .is_some()
            );
            assert!(win.imp().library_made_for_you_grid.first_child().is_some());
            assert!(win.imp().library_playlists_grid.first_child().is_some());
            win.switch_library_tab_immediate(LibraryTab::Songs);
            assert_eq!(
                win.imp().library_tabs_stack.visible_child_name().as_deref(),
                Some("songs")
            );

            // 验证侧边栏官方三大分组行数、喜爱歌曲去重与动态歌单点击路由
            fn count_rows(lb: &gtk::ListBox) -> usize {
                let mut count = 0usize;
                while lb.row_at_index(count as i32).is_some() {
                    count += 1;
                }
                count
            }
            assert_eq!(count_rows(&win.imp().nav_discovery_list), 4);
            assert_eq!(count_rows(&win.imp().nav_library_list), 5);
            assert_eq!(count_rows(&win.imp().nav_playlists_static_list), 2);
            assert_eq!(count_rows(&win.imp().nav_footer_list), 1);

            win.set_sidebar_playlists(&[
                SidebarPlaylistItem {
                    id: "p.fav".to_string(),
                    name: "Favorite Songs".to_string(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: true,
                },
                SidebarPlaylistItem {
                    id: "p.u1".to_string(),
                    name: "Late Night & Chill".to_string(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                },
                SidebarPlaylistItem {
                    id: "p.u1".to_string(),
                    name: "Late Night & Chill".to_string(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                },
                SidebarPlaylistItem {
                    id: "p.u2".to_string(),
                    name: "Focus Mix".to_string(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                },
            ]);
            assert_eq!(count_rows(&win.imp().nav_playlists_user_list), 2);
            assert_eq!(
                win.imp().favorite_playlist_id.borrow().as_deref(),
                Some("p.fav")
            );
            while win.action_receiver().try_recv().is_ok() {}
            win.imp()
                .nav_playlists_user_list
                .row_at_index(0)
                .expect("first dynamic playlist row")
                .emit_activate();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::OpenLibraryPlaylist {
                    playlist_id: "p.u1".to_string(),
                    title: "Late Night & Chill".to_string(),
                })
            );
            assert!(win.imp().nav_discovery_list.selected_rows().is_empty());
            assert_eq!(win.imp().nav_playlists_user_list.selected_rows().len(), 1);
            assert_eq!(win.last_page_key(), Some("playlist_detail"));

            win.set_signed_in(true);
            while win.action_receiver().try_recv().is_ok() {}
            win.imp().nav_playlists_favorites_row.emit_activate();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::OpenFavoriteSongs)
            );
            assert_eq!(win.last_page_key(), Some("playlist_detail"));

            // Exercise artist controls and the multi-step detail back stack.
            while win.action_receiver().try_recv().is_ok() {}
            win.navigate_to(SidebarPage::LibraryArtists);
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("library")
            );
            assert_eq!(
                win.imp().library_tabs_stack.visible_child_name().as_deref(),
                Some("artists")
            );

            let top_song = TrackListItem {
                track_id: "ts-1".to_string(),
                title: "Top & Song".to_string(),
                artist: "Artist A".to_string(),
                album: "Album A".to_string(),
                duration_ms: 190_000,
                codec: "ALAC".to_string(),
                sample_rate_hz: 96_000,
                bit_depth: 24,
                is_playing: false,
                is_current: false,
                artwork_url: None,
                queue_index: 0,
                is_autoplay: false,
                row_metadata: TrackRowMetadata {
                    album_id: Some("album.latest".to_string()),
                    explicit: false,
                    release_year: Some("2026".to_string()),
                    track_number: Some(7),
                    ..Default::default()
                },
            };
            let latest_album = SearchResultItem {
                id: "album.latest".to_string(),
                kind: SearchResultKind::Album,
                title: "Latest Album".to_string(),
                subtitle: "Artist & Co".to_string(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            };
            let artist_detail = ArtistDetailViewModel {
                id: "r.artist1".to_string(),
                catalog_id: Some("1001".to_string()),
                name: "Artist & Co".to_string(),
                genre: "Electronic".to_string(),
                artwork_url: None,
                artwork_focal_y_permille: None,
                biography: Some("Artist biography".into()),
                latest_release: Some(ArtistLatestReleaseViewModel {
                    album: latest_album.clone(),
                    release_date: Some("2026-08-01".to_string()),
                    track_count: Some(9),
                    in_library: false,
                    is_explicit: true,
                }),
                library_albums: vec![SearchResultItem {
                    id: "l.alb1".to_string(),
                    kind: SearchResultKind::Album,
                    title: "Saved Album".to_string(),
                    subtitle: "Artist & Co".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                }],
                top_songs: (0..12)
                    .map(|index| TrackListItem {
                        track_id: format!("ts-{index}"),
                        ..top_song.clone()
                    })
                    .collect(),
                catalog_albums: Vec::new(),
                singles: Vec::new(),
                appears_on: vec![latest_album],
            };
            win.present_artist_detail(&artist_detail);
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("artist")
            );
            let (artist_min_w, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
            assert!(
                artist_min_w <= 500,
                "artist detail page min width {artist_min_w}px exceeds 500px"
            );
            assert!(win.imp().artist_bio_btn.get_visible());
            let bio_icon = win
                .imp()
                .artist_bio_btn
                .child()
                .and_downcast::<gtk::Image>()
                .unwrap();
            assert_eq!(bio_icon.icon_name().as_deref(), Some("help-about-symbolic"));
            win.set_artist_favorite("1001", Some(false));
            let favorite_icon = win
                .imp()
                .artist_favorite_btn
                .child()
                .and_downcast::<gtk::Image>()
                .unwrap();
            assert_eq!(favorite_icon.pixel_size(), 24);
            assert!(
                favorite_icon.pixel_size() > bio_icon.pixel_size(),
                "star icon ({}) should have larger pixel-size than circular bio icon ({}) for equal visual weight",
                favorite_icon.pixel_size(),
                bio_icon.pixel_size()
            );
            // First-frame artist hero height must already be locked before scroll/re-entry and
            // stay strictly non-expanding even after a 1200x1200 texture arrives.
            assert!(
                !win.imp().artist_hero.vexpands(),
                "artist hero must not vexpand and stretch over highlights"
            );
            assert!(
                (ARTIST_HERO_MIN_HEIGHT..=ARTIST_HERO_MAX_HEIGHT)
                    .contains(&win.imp().artist_hero.height_request()),
                "first-frame artist hero height {}px out of expected range",
                win.imp().artist_hero.height_request()
            );
            let scroll = win.imp().artist_scroll.vadjustment();
            for viewport_height in [500.0, 760.0, 1200.0] {
                scroll.configure(0.0, 0.0, 2000.0, 1.0, 100.0, viewport_height);
                let height = f64::from(win.imp().artist_hero.height_request());
                let expected = f64::from(artist_hero_target_height(viewport_height));
                assert_eq!(height, expected);
                assert!(
                    height <= f64::from(ARTIST_HERO_MAX_HEIGHT),
                    "artist hero height {height}px exceeds cap at {viewport_height}px viewport"
                );
                assert!(
                    viewport_height - height >= 210.0,
                    "viewport {viewport_height}px minus hero {height}px should expose Latest Release & Top Songs"
                );
                assert_eq!(win.imp().artist_blurred_artwork.opacity(), 0.0);
                scroll.set_value(height / 3.0);
                let light_blur = win.imp().artist_blurred_artwork.opacity();
                let light_shade = win.imp().artist_scroll_shade.opacity();
                assert!(light_blur > 0.0 && light_shade > 0.0);
                scroll.set_value(height * 0.67);
                assert!(win.imp().artist_blurred_artwork.opacity() > light_blur);
                assert!(win.imp().artist_scroll_shade.opacity() > light_shade);
                scroll.set_value(height);
                assert_eq!(win.imp().artist_scroll_shade.opacity(), 1.0);
            }
            scroll.set_value(0.0);
            assert!(win.imp().artist_latest_release_section.get_visible());
            assert!(win.imp().artist_appears_on_section.get_visible());
            let grid = &*win.imp().artist_highlights;
            let songs = &*win.imp().artist_top_songs_list;
            assert_eq!(songs.observe_children().n_items(), 9);
            for (width, expected_columns, side_by_side) in
                [(440, 2, false), (760, 2, false), (960, 3, true)]
            {
                win.sync_artist_highlights_layout(width);
                let (_, height, _, _) = grid.measure(gtk::Orientation::Vertical, width);
                grid.allocate(width, height, -1, None);
                let latest = win.imp().artist_latest_release_section.compute_bounds(grid).unwrap();
                let top = win.imp().artist_top_songs_section.compute_bounds(grid).unwrap();
                if side_by_side {
                    let proportion = latest.width() / width as f32;
                    assert!((0.33..=0.35).contains(&proportion), "{latest:?} at {width}px (proportion={proportion:.3})");
                    assert_eq!(latest.y(), top.y());
                    let artwork = win.imp().artist_latest_artwork.compute_bounds(grid).unwrap();
                    assert!((156.0..=164.0).contains(&artwork.width()));
                    assert_eq!(artwork.width(), artwork.height());
                    let first = songs.child_at_index(0).unwrap();
                    let third_row = songs.child_at_index(6).unwrap();
                    let cover_bounds = |child: &gtk::FlowBoxChild| {
                        let row = child.child().and_downcast::<gtk::ListBox>().unwrap();
                        let row = row.row_at_index(0).unwrap();
                        let content = row.child().and_downcast::<gtk::Grid>().unwrap();
                        content.child_at(1, 0).unwrap().compute_bounds(grid).unwrap()
                    };
                    let first_cover = cover_bounds(&first);
                    let last_cover = cover_bounds(&third_row);
                    assert!(
                        (artwork.y() - first_cover.y()).abs() <= 1.0,
                        "latest cover top {artwork:?} must align with first top-song cover {first_cover:?}"
                    );
                    assert!(
                        ((artwork.y() + artwork.height())
                            - (last_cover.y() + last_cover.height()))
                        .abs()
                            <= 1.0,
                        "latest cover bottom {artwork:?} must align with third-row cover {last_cover:?}"
                    );
                    let net_gap = first_cover.x() - (latest.x() + latest.width());
                    assert!(
                        (net_gap - 32.0).abs() <= 1.0,
                        "net gap between Latest Release right edge and Top Songs col-1 cover must be 32px, got {net_gap}px"
                    );
                    let menu = win.imp().artist_latest_library_btn.compute_bounds(grid).unwrap();
                    let meta_row = win.imp().artist_latest_meta_row.compute_bounds(grid).unwrap();
                    assert_eq!(menu.x(), meta_row.x());
                    assert!(menu.y() >= meta_row.y() + meta_row.height());
                } else {
                    assert_eq!(top.y() - latest.y() - latest.height(), 24.0);
                }
                let visible_count = if expected_columns == 2 && ARTIST_TOP_SONGS_PREVIEW % 2 == 1 {
                    ARTIST_TOP_SONGS_PREVIEW as i32 - 1
                } else {
                    ARTIST_TOP_SONGS_PREVIEW as i32
                };
                let first = songs.child_at_index(0).unwrap();
                let last = songs.child_at_index(expected_columns - 1).unwrap();
                let next = songs.child_at_index(expected_columns).unwrap();
                let last_row_start =
                    ((visible_count - 1) / expected_columns) * expected_columns;
                for index in 0..ARTIST_TOP_SONGS_PREVIEW as i32 {
                    let child = songs.child_at_index(index).unwrap();
                    assert_eq!(child.get_visible(), index < visible_count);
                    assert_eq!(
                        child.has_css_class("hesper-artist-top-songs-last-row"),
                        index < visible_count && index >= last_row_start
                    );
                }
                let row_y = first.compute_bounds(songs).unwrap().y();
                assert_eq!(last.compute_bounds(songs).unwrap().y(), row_y);
                assert!(next.compute_bounds(songs).unwrap().y() > row_y);
                let first_list = first.child().and_downcast::<gtk::ListBox>().unwrap();
                let first_row = first_list.row_at_index(0).unwrap();
                let first_grid = first_row.child().and_downcast::<gtk::Grid>().unwrap();
                let cover = first_grid.child_at(1, 0).unwrap().compute_bounds(grid).unwrap();
                let heading = win.imp().artist_top_songs_more_btn.compute_bounds(grid).unwrap();
                let hover_frame = first_grid.compute_bounds(grid).unwrap();
                assert_eq!(cover.x(), heading.x());
                assert_eq!(cover.x() - hover_frame.x(), 6.0);
                assert_eq!(cover.y() - hover_frame.y(), 6.0);
                assert_eq!(
                    (hover_frame.y() + hover_frame.height()) - (cover.y() + cover.height()),
                    6.0
                );
                let first_bounds = first.compute_bounds(songs).unwrap();
                let next_bounds = next.compute_bounds(songs).unwrap();
                assert_eq!(
                    next_bounds.y(),
                    first_bounds.y() + first_bounds.height(),
                    "3x3 top songs rows must have zero row-spacing so divider sits at exact vertical midpoint"
                );
                // Opening menu on a second-row cell must hide the divider directly above it.
                let next_list = next.child().and_downcast::<gtk::ListBox>().unwrap();
                let next_row = next_list.row_at_index(0).unwrap();
                let next_grid = next_row.child().and_downcast::<gtk::Grid>().unwrap();
                let next_menu_btn = next_grid
                    .child_at(6, 0)
                    .and_downcast::<gtk::Button>()
                    .unwrap();
                next_menu_btn.emit_clicked();
                assert!(
                    first.has_css_class("hesper-hide-bottom-divider"),
                    "hover/menu on row 2 cell must hide bottom divider of cell directly above"
                );
                win.track_menu_popover().popdown();
                assert!(
                    !first.has_css_class("hesper-hide-bottom-divider"),
                    "closing menu must restore bottom divider of cell above"
                );
            }
            assert_eq!(win.imp().artist_latest_title.label(), "Latest Album");
            assert!(
                win.imp().artist_latest_explicit.get_visible(),
                "latest-release E marker must use its album rating without inferring from top songs"
            );
            assert_eq!(win.imp().artist_latest_title.lines(), 2);
            assert_eq!(win.imp().artist_latest_track_count.label(), "9 songs");
            assert_eq!(
                win.imp().artist_latest_library_btn.icon_name().as_deref(),
                Some("list-add-symbolic")
            );
            win.set_album_in_library("album.latest", true);
            assert_eq!(
                win.imp().artist_latest_library_btn.icon_name().as_deref(),
                Some("object-select-symbolic")
            );

            while win.action_receiver().try_recv().is_ok() {}
            win.imp().artist_play_btn.emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::PlayArtistTopSongs {
                    artist_id: "r.artist1".to_string(),
                    shuffle: false,
                })
            );
            win.set_artist_favorite("1001", Some(false));
            win.imp().artist_favorite_btn.emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::ToggleArtistFavorite {
                    artist_id: "1001".to_string(),
                    favorite: true,
                })
            );

            win.present_loaded_collection(
                &CollectionViewModel {
                    id: "l.alb1".to_string(),
                    title: "Saved Album".to_string(),
                    subtitle: "Artist & Co".to_string(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                    artwork_url: None,
                    album: Some(AlbumDetailViewModel {
                        artists: vec![
                            ArtistLink {
                                id: "1001".into(),
                                name: Some("Artist".into()),
                                is_library: false,
                            },
                            ArtistLink {
                                id: "r.collaborator".into(),
                                name: Some("Co".into()),
                                is_library: true,
                            },
                        ],
                        complete_album_id: Some("402".into()),
                        genre: Some("Electronic".into()),
                        year: Some("2024".into()),
                        artwork_color: Some("af5322".into()),
                        in_library: true,
                        release_date: Some("2024-05-31".into()),
                        track_count: Some(9),
                        copyright: Some("℗ 2024 Example Records".into()),
                        audio_traits: vec![
                            "atmos".into(),
                            "lossless".into(),
                            "hi-res-lossless".into(),
                        ],
                    }),
                    tracks: vec![top_song.clone()],
                },
                SidebarPage::Collection,
            );
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("collection")
            );
            let (col_min_w, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
            assert!(
                col_min_w <= 500,
                "collection page min width {col_min_w}px exceeds 500px"
            );
            assert_eq!(
                win.imp().collection_subtitle_label.label(),
                "Electronic · 2024"
            );
            assert!(!win.imp().collection_subtitle_label.get_visible());
            assert!(win.imp().collection_metadata_flow.get_visible());
            let mut rendered_items = Vec::new();
            let mut rendered_badges = Vec::new();
            let mut flow_child = win.imp().collection_metadata_flow.first_child();
            while let Some(child) = flow_child {
                flow_child = child.next_sibling();
                if let Some(fb_child) = child.downcast_ref::<gtk::FlowBoxChild>()
                    && let Some(cell) = fb_child.child().and_downcast::<gtk::Box>()
                    && let Some(first) = cell.first_child()
                {
                    if let Some(lbl) = first.downcast_ref::<gtk::Label>() {
                        rendered_items.push(lbl.label().to_string());
                    } else if let Some(badge_box) = first.downcast_ref::<gtk::Box>()
                        && let Some(icon) = badge_box
                            .first_child()
                            .and_downcast::<SymbolicAspectIcon>()
                        && let Some(lbl) = icon.next_sibling().and_downcast::<gtk::Label>()
                    {
                        let (iw, _, _, _) = icon.measure(gtk::Orientation::Horizontal, -1);
                        let (ih, _, _, _) = icon.measure(gtk::Orientation::Vertical, -1);
                        assert!(
                            iw > ih,
                            "audio badge icon {} must preserve wide aspect ratio, got {iw}x{ih}",
                            icon.icon_name()
                        );
                        rendered_badges.push((icon.icon_name(), lbl.label().to_string(), iw, ih));
                    }
                }
            }
            assert_eq!(
                rendered_items,
                vec!["Electronic".to_string(), "2024".to_string()],
                "album inline metadata flow must contain genre and year dynamically"
            );
            assert_eq!(
                rendered_badges,
                vec![
                    (
                        "hesper-dolby-atmos-symbolic".to_string(),
                        "Dolby Atmos".to_string(),
                        17,
                        12,
                    ),
                    (
                        "hesper-lossless-symbolic".to_string(),
                        "Hi-Res Lossless".to_string(),
                        19,
                        12,
                    ),
                ],
                "Hi-Res Lossless must suppress plain Lossless and keep true aspect-ratio Atmos + Hi-Res badges inline"
            );
            assert!(!win.imp().collection_more_btn.get_visible());
            assert!(win.imp().artist_more_btn.get_visible());
            assert!(win.imp().collection_complete_btn.get_visible());
            assert!(win.imp().collection_library_btn.get_sensitive());
            assert_eq!(
                win.imp().collection_library_btn.icon_name().as_deref(),
                Some("object-select-symbolic")
            );
            win.set_album_in_library("l.alb1", false);
            assert_eq!(
                win.imp().collection_library_btn.icon_name().as_deref(),
                Some("list-add-symbolic")
            );
            win.set_album_in_library("l.alb1", true);
            assert_eq!(
                win.imp().collection_footer_meta.label(),
                "2024-05-31\n9 songs\n℗ 2024 Example Records"
            );
            while win.action_receiver().try_recv().is_ok() {}
            win.imp().collection_library_btn.emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::RemoveAlbumFromLibrary { album_id: "l.alb1".into() })
            );
            win.imp().collection_complete_btn.emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::OpenCollection { collection_id: "402".into() })
            );
            let links = &win.imp().collection_artist_links;
            let artist_button = |index| {
                links.child_at_index(index).unwrap().child().unwrap().first_child()
                    .and_downcast::<gtk::Button>().unwrap()
            };
            artist_button(0).emit_clicked();
            assert!(matches!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::OpenSearchResult(item))
                    if item.kind == SearchResultKind::Artist && item.id == "1001" && item.title == "Artist"
            ));
            artist_button(1).emit_clicked();
            assert!(matches!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::OpenLibraryItem(item))
                    if item.kind == SearchResultKind::Artist && item.id == "r.collaborator" && item.title == "Co"
            ));
            let album_header = win.imp().collection_tracks_list.row_at_index(0).unwrap();
            assert!(album_header.has_css_class("hesper-track-table-header"));
            let album_row = win.imp().collection_tracks_list.row_at_index(1).unwrap();
            assert!(album_row.has_css_class("hesper-track-table-row"));
            let album_grid = track_row_grid(&album_row);
            assert!(album_grid.child_at(3, 0).is_none());
            assert!(album_grid.child_at(4, 0).is_none());
            let number = album_grid.child_at(1, 0).and_downcast::<gtk::Overlay>()
                .unwrap().child().and_downcast::<gtk::Label>().unwrap();
            assert_eq!(number.label(), "7");
            win.set_track_row_indicator(Some(("ts-1", "media-playback-pause-symbolic")));
            let indicator = win.imp().track_row_indicators.borrow()["ts-1"]
                .iter().filter_map(glib::WeakRef::upgrade)
                .find(|indicator| indicator.has_css_class("hesper-track-table-indicator")).unwrap();
            assert_eq!(indicator.icon_name().as_deref(), Some("hesper-track-playing-symbolic"));
            assert_eq!(number.opacity(), 0.0);
            win.set_track_row_indicator(None);
            assert_eq!(number.opacity(), 1.0);

            while win.action_receiver().try_recv().is_ok() {}
            win.imp().collection_shuffle_btn.emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::ShuffleCollection {
                    collection_id: "l.alb1".to_string(),
                })
            );

            win.imp().content_back_button.emit_clicked();
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("artist")
            );
            win.imp().content_back_button.emit_clicked();
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("library")
            );
            assert_eq!(
                win.imp().library_tabs_stack.visible_child_name().as_deref(),
                Some("artists")
            );

            let album_item = &artist_detail.latest_release.as_ref().unwrap().album;
            let artist_item = SearchResultItem {
                id: artist_detail.id.clone(),
                kind: SearchResultKind::Artist,
                title: artist_detail.name.clone(),
                ..album_item.clone()
            };
            let artist_request = win.begin_detail_navigation(&SidebarPage::Artist);
            win.present_detail_loading(&artist_item, SidebarPage::Artist);
            win.remember_detail_navigation(artist_request);
            win.finish_detail_loading();
            win.present_artist_detail(&artist_detail);
            win.imp().artist_top_songs_more_btn.emit_clicked();
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("artist_top_songs")
            );
            assert_eq!(win.imp().header_title.title(), "Top Songs");
            assert_eq!(win.imp().header_title.subtitle(), artist_detail.name);
            assert!(win.imp().content_back_button.get_visible());
            let table = win.imp().artist_top_songs_table.borrow().clone().unwrap();
            let table_content = table
                .parent()
                .and_downcast::<gtk::Box>()
                .expect("top songs content box");
            assert_eq!(table_content.margin_start(), TRACK_TABLE_LIST_MARGIN_START);
            assert_eq!(table_content.margin_end(), TRACK_TABLE_LIST_MARGIN_END);
            assert_eq!(TRACK_TABLE_CONTENT_MARGIN, 36);
            assert_eq!(track_table::TRACK_TABLE_HOVER_MARGIN, 30);
            assert_eq!(track_table::ROW_INSET, 6);
            assert_eq!(track_table::MENU_ICON_RIGHT_INSET, 12);
            assert_eq!(TRACK_TABLE_LIST_MARGIN_START, 12);
            assert_eq!(TRACK_TABLE_LIST_MARGIN_END, 24);
            let actions = win.imp().artist_top_songs_actions.borrow().clone().unwrap();
            assert_eq!(count_rows(&table), 0);
            assert!(!actions.is_sensitive());
            let mut loaded_tracks = artist_detail.top_songs.clone();
            loaded_tracks.push(TrackListItem {
                track_id: "ts-next-page".into(),
                ..loaded_tracks[0].clone()
            });
            let request = win.imp().artist_top_songs_request.get();
            assert!(matches!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::LoadArtistTopSongs { artist_id, catalog_id, request: action_request, .. })
                    if artist_id == artist_detail.id && catalog_id == "1001" && action_request == request
            ));
            assert!(win.set_artist_top_songs(&artist_detail.id, request, Some(&loaded_tracks)));
            assert_eq!(count_rows(&table), 1 + loaded_tracks.len());
            let play = actions.first_child().and_downcast::<gtk::Button>().unwrap();
            let shuffle = actions.last_child().and_downcast::<gtk::Button>().unwrap();
            assert!(actions.is_sensitive());
            play.emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::PlayArtistTopSongsPage {
                    artist_id: artist_detail.id.clone(), request, shuffle: false, track_index: None,
                })
            );
            let button_label = |button: &gtk::Button| {
                button.child().unwrap().last_child().and_downcast::<gtk::Label>().unwrap().label()
            };
            win.set_language(am_core::AppLanguage::ZhCn);
            assert_eq!(win.imp().header_title.title(), "热门歌曲");
            assert_eq!(button_label(&play), "播放");
            assert_eq!(button_label(&shuffle), "随机播放");
            win.set_language(am_core::AppLanguage::En);
            assert_eq!(win.imp().header_title.title(), "Top Songs");
            assert_eq!(button_label(&play), "Play");
            assert_eq!(button_label(&shuffle), "Shuffle");

            let album_request = win.begin_detail_navigation(&SidebarPage::Collection);
            win.present_detail_loading(album_item, SidebarPage::Collection);
            win.remember_detail_navigation(album_request);
            while win.action_receiver().try_recv().is_ok() {}
            win.navigate_back();
            assert!(win.is_browsing_page(&SidebarPage::ArtistTopSongs));
            assert!(win.action_receiver().try_recv().is_err());

            let other_artist = ArtistDetailViewModel {
                id: "2002".into(),
                name: "Other Artist".into(),
                ..Default::default()
            };
            let other_item = SearchResultItem {
                id: other_artist.id.clone(),
                title: other_artist.name.clone(),
                ..artist_item.clone()
            };
            let other_request = win.begin_detail_navigation(&SidebarPage::Artist);
            win.present_detail_loading(&other_item, SidebarPage::Artist);
            win.remember_detail_navigation(other_request);
            win.finish_detail_loading();
            win.present_artist_detail(&other_artist);
            win.navigate_back();
            assert!(matches!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::RestoreDetail { history_id, request })
                    if history_id == artist_request && win.is_detail_request_current(request)
            ));
            assert!(win.is_browsing_page(&SidebarPage::ArtistTopSongs));
            win.present_detail_loading(&artist_item, SidebarPage::Artist);
            assert!(win.is_browsing_page(&SidebarPage::ArtistTopSongs));
            win.finish_detail_loading();
            win.present_artist_detail(&artist_detail);
            assert_eq!(win.imp().header_title.subtitle(), artist_detail.name);
            let newer_request = win.imp().artist_top_songs_request.get();
            assert_ne!(request, newer_request);
            assert!(!win.set_artist_top_songs(&artist_detail.id, request, Some(&loaded_tracks)));
            assert_eq!(count_rows(&table), 0);
            assert!(matches!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::LoadArtistTopSongs { request, .. }) if request == newer_request
            ));
            assert!(win.set_artist_top_songs(&artist_detail.id, newer_request, Some(&loaded_tracks)));
            assert_eq!(count_rows(&table), 1 + loaded_tracks.len());
            win.navigate_back();
            assert!(win.is_browsing_page(&SidebarPage::Artist));
            assert!(win.action_receiver().try_recv().is_err());
            win.navigate_back();
            assert!(win.is_browsing_page(&SidebarPage::LibraryArtists));

            let first = win.begin_detail_navigation(&SidebarPage::Collection);
            let mut album = SearchResultItem {
                id: "first".into(),
                kind: SearchResultKind::Album,
                title: "First album".into(),
                subtitle: String::new(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            };
            win.present_detail_loading(&album, SidebarPage::Collection);
            win.remember_detail_navigation(first);
            let second = win.begin_detail_navigation(&SidebarPage::Collection);
            album.id = "second".into();
            album.title = "Second album".into();
            win.present_detail_loading(&album, SidebarPage::Collection);
            win.remember_detail_navigation(second);
            while win.action_receiver().try_recv().is_ok() {}
            win.navigate_back();
            assert!(matches!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::RestoreDetail { history_id, request })
                    if history_id == first && win.is_detail_request_current(request)
            ));
            assert!(!win.is_detail_request_current(second));
            win.navigate_back();
            assert!(win.is_browsing_page(&SidebarPage::LibraryArtists));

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
                row_metadata: TrackRowMetadata::default(),
            };
            let upcoming_track = TrackListItem {
                track_id: "upcoming".to_string(),
                title: "Upcoming Track".to_string(),
                queue_index: 1,
                is_current: false,
                is_playing: false,
                ..manual_track.clone()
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
                queue_index: 2,
                is_autoplay: true,
                row_metadata: TrackRowMetadata::default(),
            };
            win.set_queue(
                &[manual_track.clone(), upcoming_track, autoplay_track],
                Some("来自 喜爱歌曲"),
            );
            win.set_history(std::slice::from_ref(&manual_track));
            assert!(win.imp().drawer_source_label.property::<bool>("visible"));
            assert_eq!(win.imp().drawer_source_label.label(), "来自 喜爱歌曲");
            assert_eq!(win.imp().drawer_subtitle_label.label(), " · 3 tracks");
            let drawer_meta = win
                .imp()
                .drawer_source_label
                .parent()
                .and_downcast::<gtk::Box>()
                .unwrap();
            assert_eq!(drawer_meta.orientation(), gtk::Orientation::Horizontal);
            assert!(!win.imp().drawer_source_label.hexpands());
            assert_eq!(win.imp().drawer_subtitle_label.xalign(), 0.0);
            assert_eq!(
                win.imp().drawer_source_label.ellipsize(),
                gtk::pango::EllipsizeMode::End
            );
            assert_eq!(
                win.imp().drawer_subtitle_label.ellipsize(),
                gtk::pango::EllipsizeMode::None
            );
            // row 0 = current, row 1 = reorderable manual, row 2 = autoplay divider, row 3 = autoplay.
            assert!(
                win.imp()
                    .drawer_up_next_list
                    .row_at_index(0)
                    .expect("manual drawer row")
                    .has_css_class("hesper-drawer-row-current")
            );
            let reorderable_row = win
                .imp()
                .drawer_up_next_list
                .row_at_index(1)
                .expect("upcoming manual row");
            let row_content = reorderable_row
                .child()
                .and_downcast::<gtk::Box>()
                .expect("queue row content");
            let trail_stack = row_content
                .last_child()
                .and_downcast::<gtk::Stack>()
                .expect("queue trailing stack");
            let remove_btn = trail_stack
                .child_by_name("actions")
                .and_downcast::<gtk::Button>()
                .expect("queue trailing remove button without 6-dot grip");
            assert_eq!(
                remove_btn.icon_name().as_deref(),
                Some("list-remove-symbolic")
            );
            assert_eq!(row_content.observe_controllers().n_items(), 1);
            assert!(
                win.imp()
                    .drawer_up_next_list
                    .row_at_index(2)
                    .expect("autoplay divider row")
                    .has_css_class("hesper-drawer-divider")
            );
            assert!(win.imp().drawer_up_next_list.row_at_index(3).is_some());
            assert!(
                win.imp()
                    .drawer_history_list
                    .row_at_index(0)
                    .expect("first history row")
                    .has_css_class("hesper-drawer-row")
            );
            win.set_queue_drawer_open(true);
            win.imp().drawer_tab_history.set_active(true);
            assert!(!win.imp().drawer_tab_up_next.is_active());
            assert_eq!(
                win.imp().drawer_stack.visible_child_name().as_deref(),
                Some("history")
            );
            assert!(!win.imp().drawer_source_label.is_visible());
            assert!(win.imp().drawer_history_meta_box.get_visible());
            win.imp().drawer_tab_up_next.set_active(true);
            assert!(!win.imp().drawer_tab_history.is_active());
            win.set_queue_drawer_open(false);
            let small_bytes = glib::Bytes::from_owned(vec![128u8; 40 * 40 * 4]);
            let small_tex: gdk::Texture = gdk::MemoryTexture::new(
                40,
                40,
                gdk::MemoryFormat::R8g8b8a8,
                &small_bytes,
                40 * 4,
            )
            .upcast();
            win.set_artwork_thumbnail("https://example.com/art1.jpg", 160, &small_tex);
            win.set_artwork_thumbnail("https://example.com/art1.jpg", 600, &big_tex);
            assert_eq!(
                win.imp()
                    .thumbnail_cache
                    .borrow()
                    .get("160:https://example.com/art1.jpg")
                    .map(|t| t.width()),
                Some(40)
            );
            assert_eq!(
                win.imp()
                    .thumbnail_cache
                    .borrow()
                    .get("600:https://example.com/art1.jpg")
                    .map(|t| t.width()),
                Some(600)
            );

            // 验证双态启动大页恢复（已登录 Home / 历史 LibrarySongs）不额外触发 PersistLastPage 循环
            while win.action_receiver().try_recv().is_ok() {}
            win.restore_startup_page(SidebarPage::for_startup(None, true));
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("home")
            );
            win.restore_startup_page(SidebarPage::for_startup(Some("library"), true));
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("library")
            );
            assert_eq!(
                win.imp().library_tabs_stack.visible_child_name().as_deref(),
                Some("songs")
            );
            let mut saw_persist = false;
            while let Ok(act) = win.action_receiver().try_recv() {
                if matches!(act, UiAction::PersistLastPage(_)) {
                    saw_persist = true;
                }
            }
            assert!(!saw_persist, "restore_startup_page must not re-persist");

            // Account 子页复用主顶栏，窄屏菜单和返回设置各自独立。
            assert!(!win.imp().settings_page.is_account_subpage_visible());
            win.set_auth_status(&AuthStatus::default());
            win.set_wrapper_health(&WrapperHealth::default());
            let account_page = win
                .imp()
                .settings_page
                .account_page()
                .expect("embedded account subpage");
            assert!(account_page.validate_current_wrapper_url().is_ok());
            assert!(account_page.child().and_downcast::<gtk::ScrolledWindow>().is_some());

            let imp = win.imp();
            let split_was_collapsed = imp.split_view.is_collapsed();
            imp.split_view.set_collapsed(true);
            let header = imp
                .header_title
                .ancestor(adw::HeaderBar::static_type())
                .and_downcast::<adw::HeaderBar>()
                .expect("main content header");
            assert!(!header.shows_back_button());
            let back = &imp.content_back_button;
            let menu = &imp.content_menu_button;
            assert!(menu.get_visible());
            let back_visible = || back.property::<bool>("visible");
            assert_eq!(
                back.ancestor(adw::HeaderBar::static_type()).as_ref(),
                Some(header.upcast_ref())
            );

            win.navigate_to_account_settings();
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("settings")
            );
            assert!(win.imp().settings_page.is_account_subpage_visible());
            assert_eq!(imp.header_title.title(), "Account & Wrapper v2");
            assert!(back_visible());
            assert_eq!(back.tooltip_text().as_deref(), Some("Back to Settings"));

            let mut saw_open_account = false;
            while let Ok(act) = win.action_receiver().try_recv() {
                if matches!(act, UiAction::OpenAccountPage) {
                    saw_open_account = true;
                }
            }
            assert!(saw_open_account);

            back.emit_clicked();
            assert!(!imp.settings_page.is_account_subpage_visible());
            assert!(!imp.split_view.shows_sidebar());
            assert_eq!(imp.header_title.title(), "Settings");
            assert_eq!(imp.header_title.subtitle(), "Preferences");
            assert!(!back_visible());
            assert_eq!(menu.tooltip_text().as_deref(), Some("Show Sidebar"));
            menu.emit_clicked();
            assert!(imp.split_view.shows_sidebar());
            menu.emit_clicked();
            assert!(!imp.split_view.shows_sidebar());
            imp.split_view.set_collapsed(false);
            assert!(!back_visible());
            assert!(!menu.get_visible());
            assert!(imp.split_view.shows_sidebar());
            imp.settings_page.open_account_subpage();
            assert!(back_visible());
            assert_eq!(imp.header_title.title(), "Account & Wrapper v2");
            imp.split_view.set_collapsed(split_was_collapsed);

            let settings_page = HesperSettingsPage::new(win.action_sender());
            settings_page.set_strict_bit_perfect(true);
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

            // C3 验证：Home(竖版 Hero + 方卡 / 未登录引导) / New / Radio / Search 空态↔结果切换 / BrowseDrilldown 与紧凑卡片宽度锁死
            win.set_signed_in(false);
            win.set_home_data(&HomePageViewModel {
                signed_in: false,
                shelves: vec![],
                status_message: "Sign in".to_string(),
            });
            assert_eq!(
                win.imp().home_stack.visible_child_name().as_deref(),
                Some("signed_out")
            );

            win.set_signed_in(true);
            win.set_home_data(&HomePageViewModel {
                signed_in: true,
                shelves: vec![
                    DiscoveryShelfViewModel {
                        id: "hero".to_string(),
                        title: "Top Picks for You".to_string(),
                        is_hero: true,
                        is_wide_hero: false,
                        items: vec![
                            DiscoveryCardItem {
                                id: "pl.hero1".to_string(),
                                kind: DiscoveryCardKind::Playlist,
                                title: "Weekly Hero Selection".to_string(),
                                subtitle: "Apple Music & Editors".to_string(),
                                artwork_url: None,
                                is_library: false,
                                has_portrait_artwork: true,
                                has_wide_artwork: false,
                            },
                            DiscoveryCardItem {
                                id: "pl.hero2".to_string(),
                                kind: DiscoveryCardKind::Playlist,
                                title: "Square Hero Composite".to_string(),
                                subtitle: "Apple Music".to_string(),
                                artwork_url: None,
                                is_library: false,
                                has_portrait_artwork: false,
                                has_wide_artwork: false,
                            },
                        ],
                    },
                    DiscoveryShelfViewModel {
                        id: "recent".to_string(),
                        title: "Recently Played".to_string(),
                        is_hero: false,
                        is_wide_hero: false,
                        items: vec![DiscoveryCardItem {
                            id: "ra.u-1".to_string(),
                            kind: DiscoveryCardKind::Station,
                            title: "My Personal Station".to_string(),
                            subtitle: "Personal Radio".to_string(),
                            artwork_url: None,
                            is_library: false,
                            has_portrait_artwork: false,
                            has_wide_artwork: false,
                        }],
                    },
                ],
                status_message: "2 shelves".to_string(),
            });
            assert_eq!(
                win.imp().home_stack.visible_child_name().as_deref(),
                Some("content")
            );
            let hero_section = win
                .imp()
                .home_shelves_box
                .first_child()
                .and_downcast::<gtk::Box>()
                .expect("hero shelf box");
            assert!(
                hero_section.first_child().and_downcast::<gtk::Label>().is_some(),
                "shelf header must be plain title Label without header pager buttons"
            );
            let hero_overlay = hero_section
                .last_child()
                .and_downcast::<gtk::Overlay>()
                .expect("hero GtkOverlay wrapper");
            let hero_scroll = hero_overlay
                .child()
                .and_downcast::<gtk::ScrolledWindow>()
                .expect("hero ScrolledWindow inside GtkOverlay");
            hero_section.allocate(640, 400, -1, None);
            let title = hero_section.first_child().unwrap();
            let first_card = hero_scroll.child().unwrap().first_child().unwrap().first_child().unwrap();
            let art = first_card.first_child().unwrap().first_child().unwrap().first_child().unwrap();
            let bounds = |widget: &gtk::Widget| widget.compute_bounds(&hero_section).unwrap();
            assert_eq!(bounds(&art).x(), bounds(&title).x());
            assert_eq!(bounds(&art).x() - bounds(&first_card).x(), 8.0);
            assert_eq!(bounds(&art).y() - bounds(&first_card).y(), 8.0);
            assert_eq!(hero_scroll.hscrollbar_policy(), gtk::PolicyType::External);
            let mut left_btn_opt = None;
            let mut right_btn_opt = None;
            let mut sibling = hero_overlay.first_child();
            while let Some(child) = sibling {
                sibling = child.next_sibling();
                if child != hero_scroll {
                    let btn = child.downcast::<gtk::Button>().expect("floating pager button");
                    if btn.has_css_class("hesper-shelf-pager-start") {
                        left_btn_opt = Some(btn);
                    } else if btn.has_css_class("hesper-shelf-pager-end") {
                        right_btn_opt = Some(btn);
                    }
                }
            }
            let left_pager_btn = left_btn_opt.expect("left floating pager button");
            let right_pager_btn = right_btn_opt.expect("right floating pager button");
            assert_eq!(left_pager_btn.opacity(), 0.0);
            assert_eq!(right_pager_btn.opacity(), 0.0);
            assert!(!left_pager_btn.can_target());
            assert!(!right_pager_btn.can_target());
            assert_eq!(left_pager_btn.margin_start(), 12);
            assert_eq!(left_pager_btn.margin_bottom(), 36);
            assert_eq!(right_pager_btn.margin_end(), 12);
            assert_eq!(right_pager_btn.margin_bottom(), 36);
            let ctrls = right_pager_btn.observe_controllers();
            let has_capture_click = (0..ctrls.n_items()).any(|idx| {
                ctrls
                    .item(idx)
                    .and_downcast::<gtk::GestureClick>()
                    .is_some_and(|g| g.propagation_phase() == gtk::PropagationPhase::Capture)
            });
            assert!(
                has_capture_click,
                "edge pager button must register GestureClick in Capture phase for hold-to-scroll"
            );
            assert_eq!(
                radial_pager_alpha(None, Some((970.0, 120.0)), true),
                0.0
            );
            assert_eq!(
                radial_pager_alpha(Some((970.0, 120.0)), Some((970.0, 120.0)), false),
                0.0
            );
            assert_eq!(
                radial_pager_alpha(Some((990.0, 120.0)), Some((970.0, 120.0)), true),
                1.0
            );
            let alpha_h_mid =
                radial_pager_alpha(Some((882.0, 120.0)), Some((970.0, 120.0)), true);
            assert!((alpha_h_mid - 0.5).abs() < 1e-6);
            let alpha_v_mid =
                radial_pager_alpha(Some((970.0, 32.0)), Some((970.0, 120.0)), true);
            assert!((alpha_v_mid - 0.5).abs() < 1e-6);
            assert_eq!(
                radial_pager_alpha(Some((830.0, 120.0)), Some((970.0, 120.0)), true),
                0.0
            );
            assert_eq!(
                radial_pager_alpha(Some((970.0, 260.0)), Some((970.0, 120.0)), true),
                0.0
            );
            assert_eq!(hold_scroll_step(100.0, 0.0, 800.0, 1.0, 0.0), None);
            let tiny_dt =
                hold_scroll_step(100.0, 0.0, 800.0, 1.0, 0.00001).expect("positive dt step");
            assert!(!tiny_dt.1);
            assert!(tiny_dt.0 > 100.0 && tiny_dt.0 < 100.05);
            let mid_step =
                hold_scroll_step(100.0, 0.0, 800.0, 1.0, 0.004).expect("normal mid step");
            assert!(!mid_step.1);
            assert!((mid_step.0 - 102.88).abs() < 1e-6);
            let right_edge =
                hold_scroll_step(799.8, 0.0, 800.0, 1.0, 0.016).expect("right edge step");
            assert!(right_edge.1);
            assert_eq!(right_edge.0, 800.0);
            let left_edge =
                hold_scroll_step(0.2, 0.0, 800.0, -1.0, 0.016).expect("left edge step");
            assert!(left_edge.1);
            assert_eq!(left_edge.0, 0.0);
            for refresh in [
                &*win.imp().home_content_refresh_btn,
                &*win.imp().new_content_refresh_btn,
                &*win.imp().radio_content_refresh_btn,
                &*win.imp().library_refresh_btn,
            ] {
                assert!(
                    !refresh.get_visible(),
                    "inline refresh button should stay hidden now that content_refresh_btn lives in top-right header"
                );
            }
            assert!(
                win.imp()
                    .content_refresh_btn
                    .is_ancestor(&*win.imp().content_header)
            );
            let hero_row = hero_scroll
                .child()
                .and_downcast::<gtk::Viewport>()
                .and_then(|vp| vp.child())
                .or_else(|| hero_scroll.child())
                .and_downcast::<gtk::Box>()
                .expect("hero horizontal GtkBox");
            assert_eq!(hero_row.margin_bottom(), 0);
            assert_eq!(
                win.imp().library_heading_label.valign(),
                gtk::Align::BaselineFill
            );
            assert_eq!(
                win.imp().library_summary_label.valign(),
                gtk::Align::BaselineFill
            );
            let first_hero_btn = hero_row
                .first_child()
                .and_downcast::<gtk::Button>()
                .expect("portrait hero button");
            assert!(
                first_hero_btn
                    .child()
                    .and_downcast::<adw::Clamp>()
                    .and_then(|c| c.child())
                    .map(|w| !w.has_css_class("hesper-hero-composite-card"))
                    .unwrap_or(false)
            );
            let second_hero_btn = first_hero_btn
                .next_sibling()
                .and_downcast::<gtk::Button>()
                .expect("composite square hero button");
            assert!(
                second_hero_btn
                    .child()
                    .and_downcast::<adw::Clamp>()
                    .and_then(|c| c.child())
                    .map(|w| w.has_css_class("hesper-hero-composite-card"))
                    .unwrap_or(false)
            );

            for (tab, kind, grid) in [
                (LibraryTab::RecentlyAdded, SearchResultKind::Album, &*win.imp().library_recently_added_grid),
                (LibraryTab::Albums, SearchResultKind::Album, &*win.imp().library_albums_grid),
                (LibraryTab::MadeForYou, SearchResultKind::Playlist, &*win.imp().library_made_for_you_grid),
                (LibraryTab::Playlists, SearchResultKind::Playlist, &*win.imp().library_playlists_grid),
            ] {
                win.set_library(&LibraryViewModel {
                    tab,
                    signed_in: true,
                    items: (0..7).map(|index| SearchResultItem {
                        id: format!("long-{index}"),
                        kind,
                        title: "这是一个非常非常长长长长长长长长长长的中英文混合专辑标题 Deluxe Super Edition (Remastered)".to_string(),
                        subtitle: "Very Long Artist & Featured Collaborators Name That Should Ellipsize".to_string(),
                        artwork_url: None,
                        audio_traits: Vec::new(),
                        duration_ms: None,
                        preview_only: false,
                        track_row: None,
                    }).collect(),
                    total: Some(7),
                    has_more: false,
                    page_failed: false,
                    status_message: "Loaded 7".to_string(),
                });
                // The grid's two -8px CSS margins add 16px inside each allocation.
                for (width, columns) in [(540, 2), (541, 3), (820, 4), (1060, 5)] {
                    let (_, height, _, _) = grid.measure(gtk::Orientation::Vertical, width);
                    grid.allocate(width, height, -1, None);
                    let card = |index| grid.observe_children().item(index).and_downcast::<gtk::Button>().unwrap();
                    let art = |index| {
                        card(index)
                            .first_child()
                            .unwrap()
                            .first_child()
                            .unwrap()
                            .compute_bounds(grid)
                            .unwrap()
                    };
                    let title_x = |index| {
                        card(index)
                            .first_child()
                            .unwrap()
                            .first_child()
                            .unwrap()
                            .next_sibling()
                            .unwrap()
                            .first_child()
                            .unwrap()
                            .compute_bounds(grid)
                            .unwrap()
                            .x()
                    };
                    let first = art(0);
                    let last = art(columns - 1);
                    assert_eq!(first.width(), first.height(), "{tab:?} at {width}px");
                    assert_eq!(
                        first.x(),
                        title_x(0),
                        "{tab:?} cover and title must share a left edge at {width}px"
                    );
                    assert_eq!(last.width(), last.height(), "{tab:?} at {width}px");
                    assert!((first.width() - last.width()).abs() <= 1.0);
                    assert_eq!(first.x(), grid.width() as f32 - last.x() - last.width());
                    assert_eq!(first.y(), last.y(), "{tab:?} at {width}px");
                    assert!(art(columns).y() > last.y(), "{tab:?} at {width}px");
                    let tail_first = art((7 / columns) * columns);
                    let tail_last = art(6);
                    assert_eq!(tail_first.y(), tail_last.y());
                    assert_eq!(tail_first.width(), first.width());
                    assert_eq!(tail_last.width(), first.width());
                    assert_eq!(
                        tail_first.x(),
                        8.0,
                        "{tab:?} short row must stay on the first column at {width}px"
                    );
                    assert_eq!(card(6).width(), card(0).width());
                }
            }

            win.set_new_data(&NewPageViewModel {
                selected_genre_id: Some("21".to_string()),
                genres: vec![GenreChipViewModel {
                    id: "21".to_string(),
                    name: "Rock & Indie".to_string(),
                }],
                shelves: vec![DiscoveryShelfViewModel {
                    id: "ed-1".to_string(),
                    title: "Featured".to_string(),
                    is_hero: true,
                    is_wide_hero: true,
                    items: vec![
                        DiscoveryCardItem {
                            id: "999".to_string(),
                            kind: DiscoveryCardKind::Album,
                            title: "Wide Feature".to_string(),
                            subtitle: "正在巡演中".to_string(),
                            artwork_url: None,
                            is_library: false,
                            has_portrait_artwork: false,
                            has_wide_artwork: true,
                        },
                        DiscoveryCardItem {
                            id: "1000".to_string(),
                            kind: DiscoveryCardKind::Playlist,
                            title: "Square Only Feature".to_string(),
                            subtitle: "现在就听".to_string(),
                            artwork_url: None,
                            is_library: false,
                            has_portrait_artwork: false,
                            has_wide_artwork: false,
                        },
                    ],
                }],
                top_songs: vec![top_song.clone()],
                top_albums: vec![],
                top_playlists: vec![],
                status_message: "Loaded New".to_string(),
            });
            assert_eq!(
                win.imp().new_stack.visible_child_name().as_deref(),
                Some("content")
            );
            assert_eq!(win.imp().new_genres_section.margin_top(), 10);
            assert_eq!(win.imp().new_genres_section.margin_bottom(), 18);
            let mut compact_btns = 0;
            let mut g_sib = win.imp().new_genres_overlay.first_child();
            while let Some(child) = g_sib {
                g_sib = child.next_sibling();
                if let Ok(compact_btn) = child.downcast::<gtk::Button>()
                    && compact_btn.has_css_class("hesper-shelf-pager-btn-compact")
                {
                    compact_btns += 1;
                    assert_eq!(compact_btn.margin_bottom(), 0);
                }
            }
            assert_eq!(compact_btns, 2);
            let new_hero_row = win
                .imp()
                .new_shelves_box
                .first_child()
                .and_downcast::<gtk::Box>()
                .and_then(|s| s.last_child())
                .and_downcast::<gtk::Overlay>()
                .and_then(|ov| ov.child())
                .and_downcast::<gtk::ScrolledWindow>()
                .and_then(|sc| {
                    sc.child()
                        .and_downcast::<gtk::Viewport>()
                        .and_then(|vp| vp.child())
                        .or_else(|| sc.child())
                })
                .and_downcast::<gtk::Box>()
                .expect("new wide hero GtkBox");
            let new_second_btn = new_hero_row
                .last_child()
                .and_downcast::<gtk::Button>()
                .expect("square composite wide hero card");
            assert!(
                new_second_btn
                    .child()
                    .and_then(|b| b.first_child())
                    .and_then(|w| w.first_child())
                    .is_some_and(|w| w.has_css_class("hesper-wide-composite-banner"))
            );
            assert!(shelf_click_step_px(1200.0) <= 440.0);
            assert!((shelf_click_step_px(800.0) - 360.0).abs() < 0.01);
            assert!(
                win.imp()
                    .new_top_songs_section
                    .property::<bool>("visible")
            );
            assert!(win.imp().new_top_songs_list.row_at_index(0).is_some());

            win.set_signed_in(false);
            win.set_radio_data(&RadioPageViewModel {
                signed_in: false,
                shelves: vec![DiscoveryShelfViewModel {
                    id: "r1".to_string(),
                    title: "Popular Stations".to_string(),
                    is_hero: false,
                    is_wide_hero: false,
                    items: vec![DiscoveryCardItem {
                        id: "ra.686227433".to_string(),
                        kind: DiscoveryCardKind::Station,
                        title: "Pure Hits".to_string(),
                        subtitle: "On-Demand Radio".to_string(),
                        artwork_url: None,
                        is_library: false,
                        has_portrait_artwork: false,
                        has_wide_artwork: false,
                    }],
                }],
                status_message: "1 shelf".to_string(),
            });
            assert!(win.imp().radio_guest_banner.property::<bool>("visible"));

            // Search 空态（最多五列的类别浏览网格 16:9 HeightForWidth，无 Trending Songs） -> 结果 -> 清空回退空态，以及 BrowseDrilldown 与 Hyprland 500px 窄宽验证
            win.imp().search_entry.set_text("");
            win.set_search_landing(&SearchLandingViewModel {
                categories: vec![BrowseCategoryViewModel {
                    id: "cat1".to_string(),
                    name: "Pop & Hits".to_string(),
                    artwork_url: None,
                    bg_color: Some("e46689".to_string()),
                    target: BrowseCategoryTargetUi::Grouping("100".to_string()),
                }],
                status_message: "Ready".to_string(),
            });
            let _ = top_song;
            let cat_btn = win
                .imp()
                .search_categories_grid
                .child_at_index(0)
                .and_then(|child| child.child())
                .and_downcast::<gtk::Button>()
                .expect("category card button");
            assert!(cat_btn.has_css_class("hesper-category-card"));
            for idx in 0..8 {
                assert!(!cat_btn.has_css_class(&format!("hesper-cat-bg-{idx}")));
            }
            let cat_frame = cat_btn
                .child()
                .and_downcast::<gtk::Overlay>()
                .and_then(|o| o.child())
                .and_downcast::<HesperArtworkFrame>()
                .expect("category artwork frame");
            assert_eq!(cat_frame.request_mode(), gtk::SizeRequestMode::HeightForWidth);
            assert_eq!(cat_frame.measure(gtk::Orientation::Vertical, 216).0, 122);
            assert_eq!(
                win.imp().search_results_stack.visible_child_name().as_deref(),
                Some("landing")
            );
            win.imp().search_entry.set_text("echo");
            win.set_search_results(&[SearchResultItem {
                id: "s-1".to_string(),
                kind: SearchResultKind::Song,
                title: "Echo".to_string(),
                subtitle: "Artist".to_string(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: Some(120_000),
                preview_only: false,
                track_row: None,
            }]);
            assert_eq!(
                win.imp().search_results_stack.visible_child_name().as_deref(),
                Some("list")
            );
            win.imp().search_entry.set_text("");
            assert_eq!(
                win.imp().search_results_stack.visible_child_name().as_deref(),
                Some("landing")
            );

            win.navigate_to(SidebarPage::Search);
            win.present_browse_drilldown(&BrowseDrilldownViewModel {
                title: "Pop & Hits".to_string(),
                subtitle: "Apple Music Editorial".to_string(),
                shelves: vec![],
                songs: vec![],
            });
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("browse_drilldown")
            );
            assert!(
                win.measure(gtk::Orientation::Horizontal, -1).0 <= 500,
                "browse_drilldown must fit <= 500px"
            );
            win.imp().content_back_button.emit_clicked();
            assert_eq!(
                win.imp().content_stack.visible_child_name().as_deref(),
                Some("search")
            );

            for page in [SidebarPage::Home, SidebarPage::New, SidebarPage::Radio] {
                win.navigate_to(page);
                assert!(win.measure(gtk::Orientation::Horizontal, -1).0 <= 500);
            }

            ran_clone.set(true);
            win.close();
            app.quit();
        });

        let code = app.run_with_args::<&str>(&[]);
        assert_eq!(code, glib::ExitCode::SUCCESS);
        assert!(ran.get());
    }

    #[test]
    fn ui_polish_header_alignment_card_spacing_hero_fold_and_explicit_badge() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperUiPolishTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let ctx = glib::MainContext::default();
            let drain = || {
                while ctx.pending() {
                    ctx.iteration(false);
                }
            };

            // 1. The brand has equal top and left insets within the sidebar.
            imp.new_stack.set_visible_child_name("content");
            win.navigate_to(SidebarPage::New);
            win.present();
            win.allocate(1120, 740, -1, None);
            drain();
            imp.split_view.set_collapsed(false);
            win.allocate(1120, 740, -1, None);
            let sb_hdr = imp.sidebar_header.compute_bounds(&win).unwrap();
            let ct_hdr = imp.content_header.compute_bounds(&win).unwrap();
            let brand = imp
                .sidebar_brand_box
                .compute_bounds(&*imp.split_view)
                .unwrap();
            assert!(
                (sb_hdr.height() - ct_hdr.height()).abs() <= 1.0,
                "sidebar header height ({}) must match content header height ({})",
                sb_hdr.height(),
                ct_hdr.height()
            );
            assert!(
                (brand.x() - 19.0).abs() <= 1.0 && (brand.y() - brand.x()).abs() <= 1.0,
                "sidebar brand must have matching ~19px insets (20px visual icon inset), got {brand:?}"
            );
            let sidebar = imp
                .split_view
                .sidebar()
                .unwrap()
                .compute_bounds(&win)
                .unwrap();
            let seek = imp.player_bar.seek_scale().compute_bounds(&win).unwrap();
            assert!(
                (sidebar.y() + sidebar.height() - seek.y() - seek.height() / 2.0).abs() <= 1.0,
                "the sidebar must meet the seek track: {sidebar:?}, {seek:?}"
            );

            // 2. Media card proximity spacing: cover->title (~8px) > title->subtitle (~2px).
            let card = win.build_cover_card_button(
                None,
                "Album Title",
                "Artist Subtitle",
                CardGeometry::GridSquare,
                || UiAction::OpenFavoriteSongs,
            );
            let (_, nat_w, _, _) = card.measure(gtk::Orientation::Horizontal, -1);
            let (_, nat_h, _, _) = card.measure(gtk::Orientation::Vertical, nat_w);
            card.allocate(nat_w, nat_h, -1, None);
            let card_box = card.child().unwrap();
            let art = card_box.first_child().unwrap();
            let text_box = card_box.last_child().unwrap();
            let title_lbl = text_box.first_child().unwrap();
            let sub_lbl = text_box.last_child().unwrap();
            let art_b = art.compute_bounds(&card).unwrap();
            let title_b = title_lbl.compute_bounds(&card).unwrap();
            let sub_b = sub_lbl.compute_bounds(&card).unwrap();
            let cover_to_title = title_b.y() - (art_b.y() + art_b.height());
            let title_to_sub = sub_b.y() - (title_b.y() + title_b.height());
            assert!(
                (cover_to_title - 8.0).abs() <= 1.0,
                "expected ~8px cover-to-title gap, got {cover_to_title}"
            );
            assert!(
                (title_to_sub - 2.0).abs() <= 1.0,
                "expected ~2px title-to-subtitle gap, got {title_to_sub}"
            );
            assert!(cover_to_title > title_to_sub);

            // 3. Artist Hero golden fold height & official Explicit SVG + multi-line Latest Release badge proximity.
            assert_eq!(artist_hero_target_height(664.0), 402);
            assert_eq!(artist_hero_target_height(760.0), 498);
            assert_eq!(artist_hero_target_height(960.0), 698);
            assert_eq!(artist_hero_target_height(1200.0), 702);

            let song = |idx: usize| TrackListItem {
                track_id: format!("ts.{idx}"),
                title: format!("Top Song {idx}"),
                artist: "Artist".into(),
                album: "Album".into(),
                duration_ms: 180_000,
                codec: "ALAC".into(),
                sample_rate_hz: 48_000,
                bit_depth: 24,
                is_playing: false,
                is_current: false,
                artwork_url: None,
                queue_index: idx,
                is_autoplay: false,
                row_metadata: TrackRowMetadata {
                    explicit: idx == 0,
                    ..Default::default()
                },
            };
            win.present_artist_detail(&ArtistDetailViewModel {
                id: "1001".into(),
                catalog_id: Some("1001".into()),
                name: "Test Artist".into(),
                genre: "Pop".into(),
                artwork_url: None,
                artwork_focal_y_permille: None,
                biography: Some("Bio".into()),
                latest_release: Some(ArtistLatestReleaseViewModel {
                    album: SearchResultItem {
                        id: "alb.latest".into(),
                        kind: SearchResultKind::Album,
                        title: "Midnight Echoes Deluxe Anniversary Edition".into(),
                        subtitle: "Test Artist".into(),
                        artwork_url: None,
                        audio_traits: Vec::new(),
                        duration_ms: None,
                        preview_only: false,
                        track_row: None,
                    },
                    release_date: Some("Dec 12, 2026".into()),
                    track_count: Some(12),
                    is_explicit: true,
                    in_library: false,
                }),
                top_songs: (0..9).map(song).collect(),
                library_albums: vec![SearchResultItem {
                    id: "l.alb1".into(),
                    kind: SearchResultKind::Album,
                    title: "Saved Album".into(),
                    subtitle: "Test Artist".into(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                }],
                catalog_albums: Vec::new(),
                singles: Vec::new(),
                appears_on: Vec::new(),
            });
            drain();
            assert_eq!(
                imp.artist_latest_explicit.icon_name().as_deref(),
                Some("hesper-explicit-symbolic")
            );
            assert!(imp.artist_latest_explicit.get_visible());
            assert!(imp.artist_more_btn.get_visible());
            assert_eq!(
                imp.artist_more_btn.icon_name().as_deref(),
                Some("view-more-symbolic")
            );
            assert_eq!(
                imp.collection_more_btn.icon_name().as_deref(),
                Some("view-more-symbolic")
            );
            assert_eq!(
                imp.library_artist_more.icon_name().as_deref(),
                Some("view-more-symbolic")
            );
            assert!(
                imp.artist_more_btn.is_ancestor(&*imp.content_header),
                "artist_more_btn should live in the top-right content_header bar"
            );

            // Artist Hero controls must keep strictly 3 symmetric buttons (bio, play, favorite).
            let hero_btn_box = imp.artist_play_btn.parent().unwrap();
            let mut hero_buttons = 0usize;
            let mut hero_child = hero_btn_box.first_child();
            while let Some(w) = hero_child {
                hero_buttons += 1;
                hero_child = w.next_sibling();
            }
            assert_eq!(
                hero_buttons, 3,
                "Artist hero center controls should have exactly 3 symmetric buttons (ⓘ, ▶, ☆)"
            );

            // Verify Latest Release E badge sits on the metadata row right next to track count,
            // below the wrapping 2-line title (never floating beside a short first title line).
            let grid = &*imp.artist_highlights;
            for width in [760, 960] {
                win.sync_artist_highlights_layout(width);
                let (_, gh, _, _) = grid.measure(gtk::Orientation::Vertical, width);
                grid.allocate(width, gh, -1, None);
                let title_b = imp.artist_latest_title.compute_bounds(grid).unwrap();
                let exp_b = imp.artist_latest_explicit.compute_bounds(grid).unwrap();
                let count_b = imp.artist_latest_track_count.compute_bounds(grid).unwrap();
                assert!(
                    exp_b.y() >= title_b.y() + title_b.height() - 1.0,
                    "at width {width}px, E badge must sit below the wrapping title on the metadata row (title={title_b:?}, exp={exp_b:?})"
                );
                assert!(
                    (exp_b.x() - title_b.x()).abs() <= 1.0,
                    "at width {width}px, E badge should left-align with title/metadata column (title_x={}, exp_x={})",
                    title_b.x(),
                    exp_b.x()
                );
                let gap = count_b.x() - (exp_b.x() + exp_b.width());
                assert!(
                    (gap - 6.0).abs() <= 1.5,
                    "at width {width}px, E badge gap before track count should be ~6px, got {gap}px (exp={exp_b:?}, count={count_b:?})"
                );
                let exp_cy = exp_b.y() + exp_b.height() / 2.0;
                let count_cy = count_b.y() + count_b.height() / 2.0;
                assert!(
                    (exp_cy - count_cy).abs() <= 1.5,
                    "at width {width}px, E badge and track count must share one horizontal baseline (exp_cy={exp_cy}, count_cy={count_cy})"
                );
            }

            // Song count localization: En -> ZhCn -> En live update.
            assert_eq!(imp.artist_latest_track_count.label(), "12 songs");
            win.set_language(am_core::AppLanguage::ZhCn);
            assert_eq!(imp.artist_latest_track_count.label(), "12 首歌曲");
            win.set_language(am_core::AppLanguage::En);
            assert_eq!(imp.artist_latest_track_count.label(), "12 songs");

            // Clicking top-right artist_more_btn opens the 4-item official Artist header menu.
            imp.artist_more_btn.emit_clicked();
            drain();
            let pop = win.entity_context_menu_popover().expect("artist popover");
            assert!(!pop.has_arrow());
            pop.popdown();

            // Navigating away hides artist_more_btn in the top-right header bar.
            win.navigate_to(SidebarPage::Search);
            assert!(!imp.artist_more_btn.get_visible());
            win.close();
        });
    }

    #[test]
    fn big_playlist_batches_lazily_keeps_single_eq_and_aligns_album_vs_playlist_rows() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperPlaylistPerfParityTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let ctx = glib::MainContext::default();
            let drain = || {
                while ctx.pending() {
                    ctx.iteration(false);
                }
            };

            let count_rows = |list: &gtk::ListBox| -> usize {
                let mut n = 0usize;
                let mut child = list.first_child();
                while let Some(widget) = child {
                    n += 1;
                    child = widget.next_sibling();
                }
                n
            };

            let make_track = |idx: usize| TrackListItem {
                track_id: format!("pl-track-{idx}"),
                title: format!("Track {idx}"),
                artist: "Artist".into(),
                album: "Album".into(),
                duration_ms: 215_000,
                codec: "ALAC".into(),
                sample_rate_hz: 48_000,
                bit_depth: 24,
                is_playing: false,
                is_current: false,
                artwork_url: None,
                queue_index: idx,
                is_autoplay: false,
                row_metadata: TrackRowMetadata {
                    track_number: Some((idx + 1) as u32),
                    ..Default::default()
                },
            };

            // 1. Cold big playlist (120 tracks): lazy TrackMenu + bounded initial mount (36 tracks + 1 header),
            //    zero background idle storm, and smooth scroll-driven incremental mounting.
            let big_playlist = CollectionViewModel {
                id: "p.big120".into(),
                title: "Big Playlist".into(),
                subtitle: "120 songs".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
                artwork_url: None,
                album: None,
                tracks: (0..120).map(make_track).collect(),
            };
            win.present_loaded_collection(&big_playlist, SidebarPage::Collection);
            assert!(
                !win.is_track_menu_initialized(),
                "TrackMenu popover must stay lazily uninitialized until first click/right-click"
            );
            assert_eq!(
                count_rows(&imp.collection_tracks_list),
                1 + COLLECTION_INITIAL_BATCH,
                "first frame should synchronously mount header + initial batch only"
            );
            drain();
            assert_eq!(
                count_rows(&imp.collection_tracks_list),
                1 + COLLECTION_INITIAL_BATCH,
                "draining idle loop must NOT eagerly mount all 120 tracks before scrolling"
            );
            // Scrolling near the bottom appends the next batch smoothly on demand (at most one batch per frame).
            imp.collection_scroll
                .vadjustment()
                .configure(1200.0, 0.0, 1800.0, 1.0, 100.0, 600.0);
            drain();
            assert_eq!(
                count_rows(&imp.collection_tracks_list),
                1 + COLLECTION_INITIAL_BATCH + COLLECTION_SCROLL_BATCH,
                "scrolling near bottom should mount the next incremental batch"
            );
            assert!(
                !win.is_track_menu_initialized(),
                "incremental row mounting must still keep TrackMenu uninitialized"
            );

            // Equalizer tick audit: mark 1 track playing -> only that row's indicator is active.
            win.set_track_row_indicator_state(Some((
                "pl-track-3",
                "media-playback-pause-symbolic",
                true,
            )));
            let mounted_tracks = (COLLECTION_INITIAL_BATCH + COLLECTION_SCROLL_BATCH) as i32;
            let mut active_indicators = 0usize;
            for row_idx in 1..=mounted_tracks {
                let row = imp.collection_tracks_list.row_at_index(row_idx).unwrap();
                let grid = track_row_grid(&row);
                let overlay = grid.child_at(1, 0).and_downcast::<gtk::Overlay>().unwrap();
                let eq = overlay
                    .last_child()
                    .and_downcast::<crate::HesperEqIndicator>()
                    .unwrap();
                if row_idx == 4 {
                    assert!(eq.get_visible() && eq.is_playing());
                    active_indicators += 1;
                } else {
                    assert!(!eq.get_visible() && !eq.is_playing() && !eq.is_animating());
                }
            }
            assert_eq!(active_indicators, 1);

            // Finish pending window resizes before imposing the same 900px viewport on both
            // pages. A compositor configure after allocate() can change the measured width.
            win.present();
            drain();
            imp.collection_scroll.allocate(900, 760, -1, None);
            let pl_list_bounds = imp
                .collection_tracks_list
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let pl_row = imp.collection_tracks_list.row_at_index(1).unwrap();
            let pl_row_bounds = pl_row.compute_bounds(&*imp.collection_scroll).unwrap();
            let pl_grid = track_row_grid(&pl_row);
            let pl_star_x = track_row_star(&pl_row)
                .compute_bounds(&*imp.collection_scroll)
                .unwrap()
                .x();
            let pl_dur_b = pl_grid
                .child_at(5, 0)
                .unwrap()
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let pl_menu_b = pl_grid
                .child_at(6, 0)
                .unwrap()
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            assert!(
                (48.0..=52.0).contains(&pl_row_bounds.height()),
                "playlist row height should sit in 48..=52px, got {}px",
                pl_row_bounds.height()
            );

            // 2. Switch to Album page -> verify row height, play icon alignment, anti-flicker hold, and column parity.
            let album = CollectionViewModel {
                id: "150001".into(),
                title: "Aligned Album".into(),
                subtitle: "Artist".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
                artwork_url: None,
                album: Some(AlbumDetailViewModel::default()),
                tracks: (0..5).map(make_track).collect(),
            };
            win.present_loaded_collection(&album, SidebarPage::Collection);
            drain();
            imp.collection_scroll.allocate(900, 760, -1, None);
            let alb_list_bounds = imp
                .collection_tracks_list
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let alb_header = imp.collection_tracks_list.row_at_index(0).unwrap();
            assert!(alb_header.has_css_class("hesper-track-table-header"));
            let alb_row = imp.collection_tracks_list.row_at_index(1).unwrap();
            let alb_row_bounds = alb_row.compute_bounds(&*imp.collection_scroll).unwrap();
            let alb_grid = track_row_grid(&alb_row);
            let alb_star_x = track_row_star(&alb_row)
                .compute_bounds(&*imp.collection_scroll)
                .unwrap()
                .x();
            let alb_dur_b = alb_grid
                .child_at(5, 0)
                .unwrap()
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let alb_menu_b = alb_grid
                .child_at(6, 0)
                .unwrap()
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();

            assert_eq!(alb_list_bounds.x(), pl_list_bounds.x());
            assert_eq!(alb_list_bounds.width(), pl_list_bounds.width());
            assert_eq!(alb_star_x, pl_star_x);
            assert_eq!(alb_menu_b.x(), pl_menu_b.x());
            assert_eq!(alb_menu_b.width(), pl_menu_b.width());
            assert_eq!(
                alb_dur_b.x() + alb_dur_b.width(),
                pl_dur_b.x() + pl_dur_b.width()
            );
            assert!(
                (44.0..=46.0).contains(&alb_row_bounds.height()),
                "album row height should sit in 44..=46px, got {}px",
                alb_row_bounds.height()
            );

            // Verify album number & play icon strict left-axis alignment + anti-flicker hold while menu is open.
            let overlay = alb_grid
                .child_at(1, 0)
                .and_downcast::<gtk::Overlay>()
                .unwrap();
            let number_lbl = overlay.child().and_downcast::<gtk::Label>().unwrap();
            let hover_play = number_lbl
                .next_sibling()
                .and_downcast::<gtk::Image>()
                .unwrap();
            assert_eq!(number_lbl.xalign(), 0.0);
            assert_eq!(number_lbl.halign(), gtk::Align::Start);
            assert_eq!(hover_play.pixel_size(), 12);
            assert_eq!(hover_play.halign(), gtk::Align::Start);
            assert_eq!(hover_play.valign(), gtk::Align::Center);

            // Open menu via `⋮` button -> menu initializes lazily, hover_play holds visible (no flicker!), then restores on close.
            let menu_btn = alb_grid
                .child_at(6, 0)
                .and_downcast::<gtk::Button>()
                .unwrap();
            assert_eq!(
                menu_btn.icon_name().as_deref(),
                Some("view-more-symbolic"),
                "track row more button should use the vertical view-more-symbolic icon"
            );
            menu_btn.emit_clicked();
            drain();
            assert!(win.is_track_menu_initialized());
            assert!(
                hover_play.get_visible(),
                "hover play icon must stay visible while context menu is open (zero flicker)"
            );
            assert!(alb_row.has_css_class("is-menu-open"));
            let num_b = number_lbl.compute_bounds(&overlay).unwrap();
            let play_b = hover_play.compute_bounds(&overlay).unwrap();
            assert!(
                (num_b.x() - play_b.x()).abs() <= 0.5,
                "play icon left edge must align strictly with track number"
            );
            assert!(
                ((num_b.y() + num_b.height() * 0.5) - (play_b.y() + play_b.height() * 0.5)).abs()
                    <= 0.5,
                "play icon vertical center must align strictly with track number"
            );
            let popover = win.track_menu_popover();
            popover.popdown();
            drain();
            assert!(!alb_row.has_css_class("is-menu-open"));
            if !alb_row.has_css_class("is-hovered") {
                assert!(!hover_play.get_visible());
            }

            // 3. Pin Album reorders Library Albums grid so pinned album moves first.
            let mk_album = |id: &str, title: &str| SearchResultItem {
                id: id.into(),
                kind: SearchResultKind::Album,
                title: title.into(),
                subtitle: "Artist".into(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            };
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Albums,
                signed_in: true,
                items: vec![mk_album("l.alb1", "First"), mk_album("l.alb2", "Second")],
                ..Default::default()
            });
            win.set_pinned_albums(&["l.alb2".into()]);
            assert_eq!(
                imp.library_tab_caches.borrow()[LibraryTab::Albums.index()].items[0].id,
                "l.alb2"
            );

            let mk_song = |id: &str, library_id: &str| SearchResultItem {
                id: id.into(),
                kind: SearchResultKind::Song,
                title: id.into(),
                subtitle: "Artist".into(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: Some(LibraryTrackRowMetadata {
                    album: String::new(),
                    row_metadata: TrackRowMetadata {
                        library_id: Some(library_id.into()),
                        ..Default::default()
                    },
                }),
            };
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Songs,
                signed_in: true,
                items: vec![mk_song("100", "i.first"), mk_song("200", "i.second")],
                ..Default::default()
            });
            win.set_pinned_songs(&["i.second".into()]);
            assert_eq!(
                imp.library_tab_caches.borrow()[LibraryTab::Songs.index()].items[0].id,
                "200"
            );
            // A paginated refresh retains the local order using the library mapping.
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Songs,
                signed_in: true,
                items: vec![
                    mk_song("100", "i.first"),
                    mk_song("200", "i.second"),
                    mk_song("300", "i.third"),
                ],
                ..Default::default()
            });
            assert_eq!(
                imp.library_tab_caches.borrow()[LibraryTab::Songs.index()].items[0].id,
                "200"
            );

            win.close();
        });
    }

    #[test]
    fn regression_audit_narrow_width_menus_i18n_and_visual_layout() {
        crate::run_gtk_test(|| {
            struct ResetLangOnDrop;
            impl Drop for ResetLangOnDrop {
                fn drop(&mut self) {
                    am_core::set_active_language(am_core::AppLanguage::En);
                }
            }
            let _lang_guard = ResetLangOnDrop;
            crate::load_base_stylesheet();
            am_core::set_active_language(am_core::AppLanguage::ZhCn);
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperRegressionAuditTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            win.set_language(am_core::AppLanguage::ZhCn);
            let imp = win.imp();
            let ctx = glib::MainContext::default();
            let drain = || {
                while ctx.pending() {
                    ctx.iteration(false);
                }
            };

            // 1. Measure AdwToastOverlay min width across every major page.
            let sample_song = |i: usize| SearchResultItem {
                id: format!("song.{i}"),
                kind: SearchResultKind::Song,
                title: format!("Very Long Song Title Example Number {i} With Extra Words"),
                subtitle: "Artist Name & Featured Collaborator".into(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: Some(215_000),
                preview_only: false,
                track_row: Some(LibraryTrackRowMetadata {
                    album: "Very Long Album Name Deluxe Edition".into(),
                    row_metadata: TrackRowMetadata {
                        explicit: true,
                        track_number: Some((i + 1) as u32),
                        ..Default::default()
                    },
                }),
            };
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Songs,
                signed_in: true,
                items: (0..4).map(sample_song).collect(),
                total: Some(120),
                ..Default::default()
            });
            assert_eq!(imp.library_heading_label.label(), "歌曲");
            assert_eq!(imp.library_summary_label.label(), "120 首歌曲");

            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Artists,
                signed_in: true,
                items: vec![SearchResultItem {
                    id: "r.1".into(),
                    kind: SearchResultKind::Artist,
                    title: "Artist One".into(),
                    subtitle: "Pop".into(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                }],
                total: Some(350),
                ..Default::default()
            });
            win.navigate_to(SidebarPage::LibraryArtists);
            assert_eq!(imp.library_heading_label.label(), "艺人");
            assert_eq!(imp.library_summary_label.label(), "350 位艺人");

            // Populate Artist Detail (with Latest Release + Top Songs) and Collection (Album + Playlist).
            let mk_track = |i: usize| TrackListItem {
                track_id: format!("t.{i}"),
                title: format!("Track {i} Very Long Title"),
                artist: "Baekhyun".into(),
                album: "Delight".into(),
                duration_ms: 198_000,
                codec: "ALAC".into(),
                sample_rate_hz: 48_000,
                bit_depth: 24,
                is_playing: false,
                is_current: false,
                artwork_url: None,
                queue_index: i,
                is_autoplay: false,
                row_metadata: TrackRowMetadata {
                    explicit: i == 0,
                    track_number: Some((i + 1) as u32),
                    album_id: Some("alb.1".into()),
                    ..Default::default()
                },
            };
            win.present_artist_detail(&ArtistDetailViewModel {
                id: "100".into(),
                catalog_id: Some("100".into()),
                name: "伯贤".into(),
                genre: "K-Pop".into(),
                latest_release: Some(ArtistLatestReleaseViewModel {
                    album: SearchResultItem {
                        id: "alb.latest".into(),
                        kind: SearchResultKind::Album,
                        title: "Hello, World - The 4th Mini Album".into(),
                        subtitle: "伯贤".into(),
                        artwork_url: None,
                        audio_traits: Vec::new(),
                        duration_ms: None,
                        preview_only: false,
                        track_row: None,
                    },
                    release_date: Some("2024".into()),
                    track_count: Some(6),
                    is_explicit: true,
                    in_library: false,
                }),
                top_songs: (0..9).map(mk_track).collect(),
                ..Default::default()
            });

            // Collapse split view as in 750-789px Hyprland narrow tile and measure every page.
            imp.split_view.set_collapsed(true);
            imp.player_bar_bin.allocate(780, 86, -1, None);
            let mut max_toast_min = 0;
            for (name, page) in [
                ("Search", SidebarPage::Search),
                ("Home", SidebarPage::Home),
                ("New", SidebarPage::New),
                ("Radio", SidebarPage::Radio),
                ("LibraryRecentlyAdded", SidebarPage::LibraryRecentlyAdded),
                ("LibraryArtists", SidebarPage::LibraryArtists),
                ("LibraryAlbums", SidebarPage::LibraryAlbums),
                ("LibrarySongs", SidebarPage::LibrarySongs),
                ("LibraryMadeForYou", SidebarPage::LibraryMadeForYou),
                ("PlaylistsAll", SidebarPage::PlaylistsAll),
                ("Artist", SidebarPage::Artist),
                ("Settings", SidebarPage::Settings),
            ] {
                win.navigate_to(page);
                let (min_w, _, _, _) = imp.toast_overlay.measure(gtk::Orientation::Horizontal, -1);
                max_toast_min = max_toast_min.max(min_w);
                assert!(
                    min_w <= 750,
                    "page {name} toast_overlay min width {min_w}px exceeds 750px narrow budget"
                );
            }
            // Also check Album Detail & Lyrics page.
            win.present_loaded_collection(
                &CollectionViewModel {
                    id: "alb.1".into(),
                    title: "Delight".into(),
                    subtitle: "伯贤".into(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                    artwork_url: None,
                    album: Some(AlbumDetailViewModel::default()),
                    tracks: (0..6).map(mk_track).collect(),
                },
                SidebarPage::Collection,
            );
            let (alb_min, _, _, _) = imp.toast_overlay.measure(gtk::Orientation::Horizontal, -1);
            max_toast_min = max_toast_min.max(alb_min);
            assert!(alb_min <= 750);

            // Check uncollapsed Artist Detail min width fits well under narrow thresholds.
            imp.split_view.set_collapsed(false);
            win.navigate_to(SidebarPage::Artist);
            let (art_uncol_min, _, _, _) =
                imp.toast_overlay.measure(gtk::Orientation::Horizontal, -1);
            assert!(art_uncol_min <= 750);

            // Check narrow player_bar (< 800px) hides quality badge & time, keeps volume + queue visible.
            imp.player_bar_bin.allocate(780, 86, -1, None);
            imp.player_bar.allocate(780, 86, -1, None);
            assert!(!imp.player_bar.quality_menu_button().get_visible());
            assert!(imp.player_bar.queue_drawer_button().get_visible());
            assert!(imp.player_bar.imp().volume_menu_button.get_visible());

            // Both volume surfaces inherit the same album colours as the quality menu.
            for popup in [
                imp.player_bar.imp().quality_popover.get(),
                imp.player_bar.imp().volume_menu_button.popover().unwrap(),
                imp.lyrics_page.volume_popover().clone(),
            ] {
                assert!(!popup.has_arrow());
                assert!(popup.has_css_class("hesper-context-menu"));
                assert!(popup.has_css_class("hesper-audio-popover"));
            }
            assert_eq!(
                imp.player_bar.imp().quality_headline_label.label(),
                "音频输出空闲"
            );
            assert!(!imp.player_bar.imp().quality_explanation_label.get_visible());
            assert_eq!(
                imp.settings_page
                    .imp()
                    .current_output_status_row
                    .subtitle()
                    .as_deref(),
                Some("音频输出空闲\n当前没有正在播放的 PipeWire 音频流。")
            );
            assert_eq!(imp.player_bar.compact_badge_text(), "音频");

            // Check Favorite Songs normalization to 喜爱的歌曲.
            win.present_loaded_collection(
                &CollectionViewModel {
                    id: "p.fav".into(),
                    title: "喜爱歌曲".into(),
                    subtitle: "Library Playlist".into(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                    artwork_url: None,
                    album: None,
                    tracks: (0..2).map(mk_track).collect(),
                },
                SidebarPage::PlaylistsFavorites,
            );
            assert_eq!(imp.collection_title_label.label(), "喜爱的歌曲");
            assert_eq!(
                imp.collection_subtitle_label.label(),
                "资料库播放列表 · 2 首歌曲 · 7 分钟"
            );

            // Check Songs table headers translated to Chinese & proportions at 1000px.
            win.navigate_to(SidebarPage::LibrarySongs);
            imp.library_songs_scroll.allocate(1000, 600, -1, None);
            drain();
            let hdr_row = imp.library_songs_list.row_at_index(0).unwrap();
            let hdr_grid = track_row_grid(&hdr_row);
            let song_hdr_lbl = hdr_grid
                .child_at(2, 0)
                .unwrap()
                .first_child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            let artist_hdr_lbl = hdr_grid
                .child_at(3, 0)
                .unwrap()
                .first_child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            let album_hdr_lbl = hdr_grid
                .child_at(4, 0)
                .unwrap()
                .first_child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            let time_hdr_lbl = hdr_grid
                .child_at(5, 0)
                .and_downcast::<gtk::Label>()
                .unwrap();
            assert_eq!(song_hdr_lbl.label(), "歌曲");
            assert_eq!(artist_hdr_lbl.label(), "艺人");
            assert_eq!(album_hdr_lbl.label(), "专辑");
            assert_eq!(time_hdr_lbl.label(), "时长");

            // Check Artist Detail scrolled header remains transparent & title hidden.
            win.navigate_to(SidebarPage::Artist);
            imp.artist_scroll
                .vadjustment()
                .configure(300.0, 0.0, 1200.0, 1.0, 100.0, 500.0);
            assert_eq!(imp.content_header_backdrop.opacity(), 0.0);
            assert_eq!(imp.header_title.opacity(), 0.0);
            // Verify wide Artist Highlights strictly holds 3 columns x 3 rows even with long real-world song titles.
            win.set_artist_detail(Some(&ArtistDetailViewModel {
                id: "artist.wide3x3".into(),
                catalog_id: Some("artist.wide3x3".into()),
                name: "Baekhyun".into(),
                genre: "K-Pop".into(),
                artwork_url: None,
                artwork_focal_y_permille: None,
                biography: None,
                latest_release: Some(ArtistLatestReleaseViewModel {
                    album: SearchResultItem {
                        id: "alb.latest".into(),
                        kind: SearchResultKind::Album,
                        title: "Essence of Reverie (The 5th Mini Album)".into(),
                        subtitle: "Baekhyun".into(),
                        artwork_url: None,
                        duration_ms: None,
                        audio_traits: vec![],
                        preview_only: false,
                        track_row: None,
                    },
                    release_date: Some("2025".into()),
                    track_count: Some(7),
                    is_explicit: false,
                    in_library: false,
                }),
                library_albums: vec![],
                top_songs: (0..9)
                    .map(|idx| TrackListItem {
                        track_id: format!("wide-top-{idx}"),
                        title: format!("Very Long Real-World Song Title Featuring Special Guest Remastered Edition #{idx}"),
                        artist: "Baekhyun".into(),
                        album: "Essence of Reverie - The 5th Mini Album".into(),
                        duration_ms: 210_000,
                        codec: "ALAC".into(),
                        sample_rate_hz: 48_000,
                        bit_depth: 24,
                        is_playing: false,
                        is_current: false,
                        artwork_url: None,
                        queue_index: idx,
                        is_autoplay: false,
                        row_metadata: TrackRowMetadata::default(),
                    })
                    .collect(),
                catalog_albums: vec![],
                singles: vec![],
                appears_on: vec![],
            }));
            win.sync_artist_highlights_layout(960);
            let (_, wide_h, _, _) = imp
                .artist_highlights
                .measure(gtk::Orientation::Vertical, 960);
            imp.artist_highlights.allocate(960, wide_h, -1, None);
            let s0_y = imp
                .artist_top_songs_list
                .child_at_index(0)
                .unwrap()
                .compute_bounds(&*imp.artist_top_songs_list)
                .unwrap()
                .y();
            let s2_y = imp
                .artist_top_songs_list
                .child_at_index(2)
                .unwrap()
                .compute_bounds(&*imp.artist_top_songs_list)
                .unwrap()
                .y();
            let s3_y = imp
                .artist_top_songs_list
                .child_at_index(3)
                .unwrap()
                .compute_bounds(&*imp.artist_top_songs_list)
                .unwrap()
                .y();
            assert_eq!(
                s0_y, s2_y,
                "wide Artist Top Songs must keep 3 columns per row even with long titles"
            );
            assert!(s3_y > s0_y, "4th song must wrap to row 2");
            assert!(
                imp.artist_top_songs_list
                    .child_at_index(8)
                    .unwrap()
                    .get_visible()
            );
            // Verify 3x3 last-row divider suppression tags only the bottom row of each column.
            for idx in 0..9 {
                let child = imp.artist_top_songs_list.child_at_index(idx).unwrap();
                assert_eq!(
                    child.has_css_class("hesper-artist-top-songs-last-row"),
                    idx >= 6,
                    "3x3 child {idx} last-row class mismatch"
                );
            }
            // Verify Artist Hero defaults to top-biased focal point (avoiding portrait head clipping).
            assert!(
                (imp.artist_artwork.vertical_focal_point() - ARTIST_HERO_DEFAULT_FOCAL_Y).abs()
                    < 1e-4,
                "artist hero must default to top-biased focal crop"
            );
            // Narrow 2-col hides the 9th song so bottom-right corner never looks orphaned.
            win.sync_artist_highlights_layout(550);
            assert!(
                !imp.artist_top_songs_list
                    .child_at_index(8)
                    .unwrap()
                    .get_visible()
            );
            win.sync_artist_highlights_layout(960);

            // Populate every sidebar row before measuring their common alignment axis.
            win.set_sidebar_playlists(&[
                SidebarPlaylistItem {
                    id: "p.u1".into(),
                    name: "User Playlist 1".into(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                },
                SidebarPlaylistItem {
                    id: "p.u2".into(),
                    name: "User Playlist 2".into(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                },
            ]);
            // Check sidebar brand [App Logo + Hesper] left-aligns with sidebar nav icons and tightens vertical gap.
            win.present();
            win.allocate(1120, 740, -1, None);
            drain();
            imp.split_view.set_collapsed(false);
            win.allocate(1120, 740, -1, None);
            let brand_bounds = imp
                .sidebar_brand_box
                .compute_bounds(&*imp.split_view)
                .unwrap();
            assert_eq!(imp.sidebar_brand_logo.pixel_size(), 20);
            let svg_inset = 20.0 * (8.0 / 128.0);
            let rendered_left = brand_bounds.x() + svg_inset;
            let rendered_top = brand_bounds.y() + svg_inset;
            assert!(
                (rendered_left - 20.0).abs() <= 0.5 && (rendered_top - rendered_left).abs() <= 0.5,
                "rendered brand icon edges must be equal ~20px, got left={rendered_left}, top={rendered_top}"
            );
            let brand_logo_bounds = imp
                .sidebar_brand_logo
                .compute_bounds(&*imp.split_view)
                .unwrap();
            let first_nav_icon = imp.nav_search_row.child().unwrap().first_child().unwrap();
            let first_nav_label = imp.nav_search_row.child().unwrap().last_child().unwrap();
            let icon_bounds = first_nav_icon.compute_bounds(&*imp.split_view).unwrap();
            let nav_label_bounds = first_nav_label.compute_bounds(&*imp.split_view).unwrap();
            let brand_title_bounds = imp
                .sidebar_title_label
                .compute_bounds(&*imp.split_view)
                .unwrap();
            let search_row_bounds = imp.nav_search_row.compute_bounds(&*imp.split_view).unwrap();
            let sidebar_w = imp
                .split_view
                .sidebar()
                .unwrap()
                .compute_bounds(&*imp.split_view)
                .unwrap()
                .width();
            assert_eq!(sidebar_w, SIDEBAR_WIDTH_PX as f32);
            assert!(
                (brand_logo_bounds.center().x() - icon_bounds.center().x()).abs() <= 0.5,
                "sidebar brand icon center x ({}) must match nav icon center x ({})",
                brand_logo_bounds.center().x(),
                icon_bounds.center().x()
            );
            assert!(
                (brand_title_bounds.x() - nav_label_bounds.x()).abs() <= 0.5,
                "Hesper title x ({}) must strictly align with Search label x ({})",
                brand_title_bounds.x(),
                nav_label_bounds.x()
            );
            // Verify selected pill has symmetric left/right margins and equal left/top/bottom icon inset.
            let pill_left_margin = search_row_bounds.x();
            let pill_right_margin = sidebar_w - (search_row_bounds.x() + search_row_bounds.width());
            assert!(
                (pill_left_margin - pill_right_margin).abs() <= 1.0,
                "sidebar pill margins must be symmetric (left={pill_left_margin}, right={pill_right_margin})"
            );
            let icon_pad_left = icon_bounds.x() - search_row_bounds.x();
            let icon_pad_top = icon_bounds.y() - search_row_bounds.y();
            let icon_pad_bottom = (search_row_bounds.y() + search_row_bounds.height())
                - (icon_bounds.y() + icon_bounds.height());
            assert!(
                (icon_pad_left - icon_pad_top).abs() <= 0.5
                    && (icon_pad_left - icon_pad_bottom).abs() <= 0.5,
                "sidebar pill icon inset must be equal on left/top/bottom, got left={icon_pad_left} top={icon_pad_top} bottom={icon_pad_bottom}"
            );
            let settings_icon = imp.nav_settings_row.child().unwrap().first_child().unwrap();
            let settings_label = imp.nav_settings_row.child().unwrap().last_child().unwrap();
            let settings_icon_b = settings_icon.compute_bounds(&*imp.split_view).unwrap();
            let settings_label_b = settings_label.compute_bounds(&*imp.split_view).unwrap();
            assert!(
                (settings_icon_b.center().x() - brand_logo_bounds.center().x()).abs() <= 0.5
                    && (settings_label_b.x() - brand_title_bounds.x()).abs() <= 0.5,
                "Settings row icon center/label x must strictly align with Hesper brand row"
            );
            let brand_to_search_gap =
                search_row_bounds.y() - (brand_bounds.y() + brand_bounds.height());
            assert!(
                (16.0..=22.0).contains(&brand_to_search_gap),
                "brand-to-Search vertical gap should match section rhythm (~16-20px), got {brand_to_search_gap}px"
            );
            // Verify Playlists section rows flow seamlessly without an extra gap before user playlists,
            // and user playlist icons/labels share the exact same vertical alignment axis.
            let user_row0 = imp.nav_playlists_user_list.row_at_index(0).unwrap();
            let user_icon_b = user_row0
                .child()
                .unwrap()
                .first_child()
                .unwrap()
                .compute_bounds(&*imp.split_view)
                .unwrap();
            let user_label_b = user_row0
                .child()
                .unwrap()
                .first_child()
                .unwrap()
                .next_sibling()
                .unwrap()
                .compute_bounds(&*imp.split_view)
                .unwrap();
            assert!(
                (user_icon_b.center().x() - brand_logo_bounds.center().x()).abs() <= 0.5
                    && (user_label_b.x() - brand_title_bounds.x()).abs() <= 0.5,
                "user playlist icon center/label x must align with Hesper brand row"
            );
            let all_pl_y = imp
                .nav_playlists_all_row
                .compute_bounds(&*imp.split_view)
                .unwrap()
                .y();
            let fav_pl_y = imp
                .nav_playlists_favorites_row
                .compute_bounds(&*imp.split_view)
                .unwrap()
                .y();
            let user_pl0_y = imp
                .nav_playlists_user_list
                .row_at_index(0)
                .unwrap()
                .compute_bounds(&*imp.split_view)
                .unwrap()
                .y();
            let static_pitch = fav_pl_y - all_pl_y;
            let bridge_pitch = user_pl0_y - fav_pl_y;
            assert!(
                (bridge_pitch - static_pitch).abs() <= 0.5,
                "gap between Favorite Songs and first user playlist ({bridge_pitch}px) must match static row pitch ({static_pitch}px)"
            );

            // Check bottom seek scale spans full width (no mid-bar start cutoff) and reserves unclipped vertical room.
            imp.split_view.set_collapsed(false);
            win.allocate(1120, 740, -1, None);
            assert_eq!(imp.player_bar.seek_scale().margin_start(), 0);
            let seek_bounds = imp
                .player_bar
                .seek_scale()
                .compute_bounds(&*imp.player_bar)
                .unwrap();
            assert!(
                seek_bounds.height() >= 12.0,
                "top seek scale must reserve vertical room (>= 12px) for 10px unclipped hover thumb, got {}px",
                seek_bounds.height()
            );
            imp.split_view.set_collapsed(true);
            assert_eq!(imp.player_bar.seek_scale().margin_start(), 0);
            imp.split_view.set_collapsed(false);

            // Check floating top-right refresh button appears only on refreshable pages & Settings layout polish.
            win.navigate_to(SidebarPage::Search);
            assert!(!imp.content_refresh_btn.get_visible());
            win.navigate_to(SidebarPage::Settings);
            assert!(!imp.content_refresh_btn.get_visible());
            assert_eq!(imp.settings_page.settings_heading_label().label(), "设置");
            assert!(!imp.settings_page.hires_conf_row().is_expanded());
            assert_eq!(imp.settings_page.settings_clamp_max_width(), Some(760));
            win.navigate_to(SidebarPage::LibrarySongs);
            assert!(imp.content_refresh_btn.get_visible());
            assert!(imp.content_refresh_btn.is_ancestor(&*imp.content_header));

            // Check Library Artists divider & right detail header align flush with left scroll top (no excess top band).
            win.navigate_to(SidebarPage::LibraryArtists);
            assert_eq!(imp.library_artists_divider.margin_top(), 0);
            assert_eq!(imp.library_artists_divider.margin_bottom(), 12);
            drain();
            let _ = imp.content_stack.measure(gtk::Orientation::Horizontal, -1);
            let _ = imp.content_stack.measure(gtk::Orientation::Vertical, 880);
            imp.content_stack.allocate(880, 650, -1, None);
            let heading_x = imp
                .library_heading_label
                .compute_bounds(&*imp.content_stack)
                .unwrap()
                .x();
            let artist_row = imp.library_artists_list.row_at_index(0).unwrap();
            let artist_row_x = artist_row.compute_bounds(&*imp.content_stack).unwrap().x();
            let avatar_x = artist_row
                .child()
                .unwrap()
                .first_child()
                .unwrap()
                .compute_bounds(&*imp.content_stack)
                .unwrap()
                .x();
            assert_eq!(heading_x, TRACK_TABLE_CONTENT_MARGIN as f32);
            assert!(
                (avatar_x - heading_x).abs() <= 0.5,
                "artist avatar x ({avatar_x}) must align with heading x ({heading_x})"
            );
            assert_eq!(avatar_x - artist_row_x, 6.0);
            let master_scroll_bounds = imp
                .library_artists_master_scroll
                .compute_bounds(&*imp.content_stack)
                .unwrap();
            let detail_header_bounds = imp
                .library_artist_play
                .parent()
                .and_then(|p| p.parent())
                .unwrap()
                .compute_bounds(&*imp.content_stack)
                .unwrap();
            assert!(
                (detail_header_bounds.y() - master_scroll_bounds.y()).abs() <= 0.5,
                "artist detail header top y ({}) must align flush with left scroll top y ({})",
                detail_header_bounds.y(),
                master_scroll_bounds.y()
            );

            // Check Library Artists detail `⋮` omits redundant Play/Shuffle.
            imp.library_artist_more.emit_clicked();
            drain();
            let artist_pop = win.entity_context_menu_popover().expect("artist popover");
            let stack = context_menu::popover_stack(&artist_pop);
            let actions = stack.visible_child().unwrap();
            let mut lib_artist_labels = Vec::new();
            let mut cur = actions.first_child();
            while let Some(w) = cur {
                if let Some(btn) = w.downcast_ref::<gtk::Button>()
                    && btn.get_visible()
                    && let Some(lbl) = context_menu::button_menu_label(btn)
                {
                    lib_artist_labels.push(lbl);
                }
                cur = w.next_sibling();
            }
            assert!(
                !lib_artist_labels.contains(&"播放".to_string())
                    && !lib_artist_labels.contains(&"随机播放".to_string()),
                "library artist detail header menu must omit redundant Play/Shuffle: {lib_artist_labels:?}"
            );
            artist_pop.popdown();

            // Check Album track row `⋮` omits redundant Go to Album and never leaves multiple rows stuck on ▶.
            win.present_loaded_collection(
                &CollectionViewModel {
                    id: "alb.hover".into(),
                    title: "Hover Test Album".into(),
                    subtitle: "伯贤".into(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                    artwork_url: None,
                    album: Some(AlbumDetailViewModel::default()),
                    tracks: (0..4).map(mk_track).collect(),
                },
                SidebarPage::Collection,
            );
            drain();
            let row0 = imp.collection_tracks_list.row_at_index(1).unwrap();
            let row1 = imp.collection_tracks_list.row_at_index(2).unwrap();
            let row_play_and_num = |row: &gtk::ListBoxRow| {
                let grid = track_row_grid(row);
                let overlay = grid.child_at(1, 0).and_downcast::<gtk::Overlay>().unwrap();
                let num = overlay.child().and_downcast::<gtk::Label>().unwrap();
                let play = num.next_sibling().and_downcast::<gtk::Image>().unwrap();
                let menu_btn = grid.child_at(6, 0).and_downcast::<gtk::Button>().unwrap();
                (num, play, menu_btn)
            };
            let (num0, play0, menu0) = row_play_and_num(&row0);
            let (num1, play1, menu1) = row_play_and_num(&row1);
            menu0.emit_clicked();
            drain();
            assert!(play0.get_visible());
            assert_eq!(num0.opacity(), 0.0);
            // Verify Album track menu hides Go to Album.
            let tpop = win.track_menu_popover();
            let tstack = context_menu::popover_stack(&tpop);
            let tactions = tstack.visible_child().unwrap();
            let mut track_labels = Vec::new();
            let mut cur = tactions.first_child();
            while let Some(w) = cur {
                if let Some(btn) = w.downcast_ref::<gtk::Button>()
                    && btn.get_visible()
                    && let Some(lbl) = context_menu::button_menu_label(btn)
                {
                    track_labels.push(lbl);
                }
                cur = w.next_sibling();
            }
            assert!(
                !track_labels.contains(&"显示专辑".to_string())
                    && !track_labels.contains(&"前往专辑".to_string()),
                "album track menu must omit redundant Show Album: {track_labels:?}"
            );
            assert_eq!(
                track_labels,
                vec![
                    "添加到资料库",
                    "添加到歌单",
                    "插播",
                    "最后播放",
                    "创建电台",
                    "个人收藏",
                    "减少推荐",
                    "前往艺人",
                    "查看制作人员",
                ],
                "album track menu must match Apple Music Web order, official zh-CN labels, include Go to Artist, omit redundant Go to Album, and omit share links for non-catalog track IDs"
            );
            assert!(win.has_css_class(crate::LANG_CLASS_ZH));
            assert!(!win.has_css_class(crate::LANG_CLASS_EN));
            // Opening row 1's menu immediately releases row 0 back to its track number.
            menu1.emit_clicked();
            drain();
            assert!(!play0.get_visible());
            assert_eq!(num0.opacity(), 1.0);
            assert!(play1.get_visible());
            assert_eq!(num1.opacity(), 0.0);
            tpop.popdown();
            drain();
            assert!(!row0.has_css_class("is-menu-open"));
            assert!(!row1.has_css_class("is-menu-open"));
            if !row0.has_css_class("is-hovered") {
                assert!(!play0.get_visible());
                assert_eq!(num0.opacity(), 1.0);
            }
            if !row1.has_css_class("is-hovered") {
                assert!(!play1.get_visible());
                assert_eq!(num1.opacity(), 1.0);
            }

            // Check M3 dynamic palette emits --hesper-secondary-container and 3-tier surfaces.
            let css = crate::generate_palette_css(&crate::default_palette_for_scheme(true));
            assert!(css.contains("--hesper-secondary-container:"));
            assert!(css.contains("--hesper-sidebar-bg:"));
            assert!(css.contains("--hesper-playerbar-bg:"));
            assert!(css.contains("--hesper-page-glow:"));

            // Check 4-view track table column header vertical alignment & strict left/right symmetry.
            let assert_header_aligns = |scroll: &gtk::ScrolledWindow,
                                        list: &gtk::ListBox,
                                        cols: &[i32],
                                        check_right_col: i32,
                                        menu_col: i32| {
                let header_row = list.row_at_index(0).expect("header row");
                let data_row = list.row_at_index(1).expect("first data row");
                assert!(header_row.has_css_class("hesper-track-table-header"));
                let h_grid = track_row_grid(&header_row);
                let d_grid = track_row_grid(&data_row);
                for &col in cols {
                    let hb = h_grid
                        .child_at(col, 0)
                        .expect("header col")
                        .compute_bounds(list)
                        .unwrap();
                    let db = d_grid
                        .child_at(col, 0)
                        .expect("data col")
                        .compute_bounds(list)
                        .unwrap();
                    assert!(
                        (hb.x() - db.x()).abs() <= 0.5,
                        "col {col} x mismatch: header={} vs data={}",
                        hb.x(),
                        db.x()
                    );
                }
                let h_dur = h_grid
                    .child_at(check_right_col, 0)
                    .unwrap()
                    .compute_bounds(list)
                    .unwrap();
                let d_dur = d_grid
                    .child_at(check_right_col, 0)
                    .unwrap()
                    .compute_bounds(list)
                    .unwrap();
                assert!(
                    ((h_dur.x() + h_dur.width()) - (d_dur.x() + d_dur.width())).abs() <= 0.5,
                    "duration right edge mismatch"
                );
                let viewport_w = scroll.width() as f32;
                let hover_b = d_grid.compute_bounds(scroll).unwrap();
                let hover_left = hover_b.x();
                let hover_right = viewport_w - (hover_b.x() + hover_b.width());
                assert!(
                    (hover_left - track_table::TRACK_TABLE_HOVER_MARGIN as f32).abs() <= 0.5
                        && (hover_right - TRACK_TABLE_LIST_MARGIN_END as f32).abs() <= 0.5,
                    "hover box margins must match unified constants ({}px / {}px), got left={hover_left} right={hover_right}",
                    track_table::TRACK_TABLE_HOVER_MARGIN,
                    TRACK_TABLE_LIST_MARGIN_END
                );
                let lead_b = d_grid
                    .child_at(1, 0)
                    .unwrap()
                    .compute_bounds(scroll)
                    .unwrap();
                let menu_b = d_grid
                    .child_at(menu_col, 0)
                    .unwrap()
                    .compute_bounds(scroll)
                    .unwrap();
                // 校验悬停框左沿到封面/序号的边距严格等于上/下内边距（6px 三边等距同心包裹）。
                let left_pad = lead_b.x() - hover_b.x();
                assert!(
                    (left_pad - track_table::ROW_INSET as f32).abs() <= 0.5,
                    "hover box left inset to cover/number must equal {}px, got {left_pad}px",
                    track_table::ROW_INSET
                );
                let visual_left = lead_b.x();
                assert_eq!((menu_b.width(), menu_b.height()), (28.0, 28.0));
                // 扣除圆形按钮右侧透明留白，按三点图标视觉右沿校验左右严格等距。
                let visual_dots_right = viewport_w
                    - (menu_b.x() + menu_b.width() - track_table::MENU_ICON_RIGHT_INSET as f32);
                assert!(
                    (visual_left - TRACK_TABLE_CONTENT_MARGIN as f32).abs() <= 0.5
                        && (visual_dots_right - TRACK_TABLE_CONTENT_MARGIN as f32).abs() <= 0.5
                        && (visual_left - visual_dots_right).abs() <= 1.0,
                    "visual edges (left cover/number vs right `⋮` dots) must be strictly equal at {}px, got left={visual_left} right={visual_dots_right}",
                    TRACK_TABLE_CONTENT_MARGIN
                );
            };
            imp.collection_scroll.allocate(900, 760, -1, None);
            drain();
            // Currently showing Album ("Hover Test Album"): verify Song(2), Time(5) & symmetry
            assert_header_aligns(
                &imp.collection_scroll,
                &imp.collection_tracks_list,
                &[2],
                5,
                6,
            );
            // Verify Album artist link button has 8px horizontal hover padding while text aligns with title.
            if let Some(first_artist_child) = imp.collection_artist_links.child_at_index(0) {
                let artist_row = first_artist_child.child().unwrap();
                let artist_btn = artist_row
                    .first_child()
                    .and_downcast::<gtk::Button>()
                    .unwrap();
                let artist_lbl = artist_btn.child().unwrap();
                let title_x = imp
                    .collection_title_label
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap()
                    .x();
                let btn_x = artist_btn
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap()
                    .x();
                let lbl_x = artist_lbl
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap()
                    .x();
                assert!(
                    (lbl_x - title_x).abs() <= 0.5,
                    "album artist label x ({lbl_x}) must align with album title x ({title_x})"
                );
                assert!(
                    (lbl_x - btn_x - 8.0).abs() <= 0.5,
                    "album artist button must have 8px left hover padding, got {}",
                    lbl_x - btn_x
                );
            }

            // Verify Artist Top Songs loading status left-aligns with heading & subtitle.
            win.show_artist_top_songs();
            let top_scroll = imp.artist_top_songs_scroll.borrow().clone().unwrap();
            top_scroll.allocate(900, 760, -1, None);
            drain();
            let top_sub = imp.artist_top_songs_artist_label.borrow().clone().unwrap();
            let top_status = imp.artist_top_songs_status.borrow().clone().unwrap();
            let top_sub_x = top_sub.compute_bounds(&top_scroll).unwrap().x();
            let top_status_x = top_status.compute_bounds(&top_scroll).unwrap().x();
            assert!(
                (top_status_x - top_sub_x).abs() <= 0.5,
                "top songs loading status x ({top_status_x}) must align with artist subtitle x ({top_sub_x})"
            );

            // Switch to Playlist -> verify Song(2), Artist(3), Album(4) & Time(5) alignment
            win.present_loaded_collection(
                &CollectionViewModel {
                    id: "pl.align".into(),
                    title: "Align Playlist".into(),
                    subtitle: "Curator".into(),
                    description: None,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                    is_favorite_songs: false,
                    artwork_url: None,
                    album: None,
                    tracks: (0..3).map(mk_track).collect(),
                },
                SidebarPage::Collection,
            );
            imp.collection_scroll.allocate(900, 760, -1, None);
            drain();
            assert_header_aligns(
                &imp.collection_scroll,
                &imp.collection_tracks_list,
                &[2, 3, 4],
                5,
                6,
            );

            // Verify Artist Top Songs table uses the exact same symmetric horizontal margins.
            win.show_artist_top_songs();
            let top_req = imp.artist_top_songs_request.get();
            let top_artist_id = imp.current_artist_id.borrow().clone().unwrap();
            assert!(win.set_artist_top_songs(
                &top_artist_id,
                top_req,
                Some(&(0..3).map(mk_track).collect::<Vec<_>>()),
            ));
            let top_table = imp.artist_top_songs_table.borrow().clone().unwrap();
            top_scroll.allocate(900, 760, -1, None);
            drain();
            assert_header_aligns(&top_scroll, &top_table, &[2, 3], 4, 5);

            // Verify Songs page uses identical unified symmetric margins, Time header aligns,
            // and top-level heading strictly aligns at (36, 36) with cover left edge (zero jump across pages).
            let songs_container = imp
                .library_songs_list
                .parent()
                .and_downcast::<gtk::Box>()
                .unwrap();
            assert_eq!(
                songs_container.margin_start(),
                TRACK_TABLE_LIST_MARGIN_START
            );
            assert_eq!(songs_container.margin_end(), TRACK_TABLE_LIST_MARGIN_END);
            // Verify top-level pages (without back button / drawer toggle) place heading at equal (36, 36) insets
            // aligned with Songs cover left edge, with zero jump when switching top-level pages.
            imp.nav_history.borrow_mut().clear();
            imp.split_view.set_collapsed(false);
            win.navigate_to(SidebarPage::LibrarySongs);
            win.sync_content_header();
            imp.content_stack.allocate(900, 760, -1, None);
            imp.library_songs_scroll.allocate(900, 760, -1, None);
            drain();
            assert!(!imp.content_stack.has_css_class("hesper-has-top-back"));
            assert_header_aligns(
                &imp.library_songs_scroll,
                &imp.library_songs_list,
                &[2, 3, 4],
                5,
                6,
            );
            // Verify GSK render nodes for Songs track row enforce exact concentric radii:
            // R_inner = 6px (cover thumb), P = 6px (top/bottom/left inset), R_outer = 12px.
            {
                let settings = gtk::Settings::for_display(&gtk::prelude::WidgetExt::display(&win));
                let prev_anim = settings.is_gtk_enable_animations();
                settings.set_gtk_enable_animations(false);
                let song_row = imp.library_songs_list.row_at_index(1).unwrap();
                song_row.add_css_class("is-hovered");
                imp.library_songs_scroll.allocate(900, 760, -1, None);
                drain();
                let song_grid = track_row_grid(&song_row);
                let song_grid_b = song_grid
                    .compute_bounds(&*imp.library_songs_scroll)
                    .unwrap();
                let song_lead_b = song_grid
                    .child_at(1, 0)
                    .unwrap()
                    .compute_bounds(&*imp.library_songs_scroll)
                    .unwrap();
                let pad_top = song_lead_b.y() - song_grid_b.y();
                let pad_bottom = (song_grid_b.y() + song_grid_b.height())
                    - (song_lead_b.y() + song_lead_b.height());
                let pad_left = song_lead_b.x() - song_grid_b.x();
                assert!(
                    (pad_top - 6.0).abs() <= 0.5
                        && (pad_bottom - 6.0).abs() <= 0.5
                        && (pad_left - 6.0).abs() <= 0.5,
                    "track row padding must be 6px on top/bottom/left, got top={pad_top} bottom={pad_bottom} left={pad_left}"
                );
                // Snapshot the current allocation directly. WidgetPaintable can still
                // hold an empty frame immediately after a tab switch.
                let snap = gtk::Snapshot::new();
                imp.library_songs_list.snapshot_child(&song_row, &snap);
                let mut clip_radii: Vec<(f32, f32, f32)> = Vec::new();
                fn collect_rounded_clips(
                    node: &gtk::gsk::RenderNode,
                    out: &mut Vec<(f32, f32, f32)>,
                ) {
                    if let Some(rc) = node.downcast_ref::<gtk::gsk::RoundedClipNode>() {
                        let rr = rc.clip();
                        let b = rr.bounds();
                        let r = rr.corner()[0].width();
                        out.push((b.width(), b.height(), r));
                        collect_rounded_clips(&rc.child(), out);
                    } else if let Some(cn) = node.downcast_ref::<gtk::gsk::ContainerNode>() {
                        for i in 0..cn.n_children() {
                            collect_rounded_clips(&cn.child(i), out);
                        }
                    } else if let Some(tn) = node.downcast_ref::<gtk::gsk::TransformNode>() {
                        collect_rounded_clips(&tn.child(), out);
                    } else if let Some(cl) = node.downcast_ref::<gtk::gsk::ClipNode>() {
                        collect_rounded_clips(&cl.child(), out);
                    } else if let Some(op) = node.downcast_ref::<gtk::gsk::OpacityNode>() {
                        collect_rounded_clips(&op.child(), out);
                    } else if let Some(dbg) = node.downcast_ref::<gtk::gsk::DebugNode>() {
                        collect_rounded_clips(&dbg.child(), out);
                    }
                }
                if let Some(root) = snap.to_node() {
                    collect_rounded_clips(&root, &mut clip_radii);
                }
                let outer_ok = clip_radii.iter().any(|(w, h, r)| {
                    *w > 200.0 && (*h - 48.0).abs() <= 2.0 && (*r - 12.0).abs() <= 0.2
                });
                let inner_ok = clip_radii.iter().any(|(w, h, r)| {
                    (*w - 36.0).abs() <= 1.0 && (*h - 36.0).abs() <= 1.0 && (*r - 6.0).abs() <= 0.2
                });
                song_row.remove_css_class("is-hovered");
                settings.set_gtk_enable_animations(prev_anim);
                assert!(
                    outer_ok && inner_ok,
                    "track row GSK render nodes must have exact R_outer=12px and R_inner=6px, got {clip_radii:?}"
                );
            }
            // Draining the main context above can apply a compositor resize.
            imp.split_view.set_collapsed(false);
            win.sync_content_header();
            imp.content_stack.allocate(900, 760, -1, None);
            let songs_heading_b = imp
                .library_heading_label
                .compute_bounds(&*imp.content_stack)
                .unwrap();
            assert!(
                (songs_heading_b.x() - TRACK_TABLE_CONTENT_MARGIN as f32).abs() <= 0.5
                    && (songs_heading_b.y() - TRACK_TABLE_CONTENT_MARGIN as f32).abs() <= 1.0,
                "top-level Songs heading must sit at equal (36, 36) insets, got {songs_heading_b:?}"
            );
            let songs_cover_x = track_row_grid(&imp.library_songs_list.row_at_index(1).unwrap())
                .child_at(1, 0)
                .unwrap()
                .compute_bounds(&*imp.content_stack)
                .unwrap()
                .x();
            assert!(
                (songs_heading_b.x() - songs_cover_x).abs() <= 0.5,
                "Songs heading x ({}) must strictly align with track cover x ({songs_cover_x})",
                songs_heading_b.x()
            );
            // Verify ALL top-level page headers (Home / New / Radio / Library) share spacing=12,
            // align title & summary on text baseline, and use a unified 20px title-to-content gap.
            for summary in [
                &*imp.home_status_label,
                &*imp.new_status_label,
                &*imp.radio_status_label,
                &*imp.library_summary_label,
            ] {
                let header_box = summary
                    .parent()
                    .and_downcast::<gtk::Box>()
                    .expect("header horizontal box");
                assert_eq!(header_box.spacing(), 12);
                let title = summary
                    .prev_sibling()
                    .and_downcast::<gtk::Label>()
                    .expect("page title label before summary");
                assert_eq!(
                    title.valign(),
                    gtk::Align::BaselineFill,
                    "top-level page title `{}` must use BaselineFill",
                    title.label()
                );
                assert_eq!(
                    summary.valign(),
                    gtk::Align::BaselineFill,
                    "top-level page summary `{}` must use BaselineFill",
                    summary.label()
                );
            }
            assert_eq!(imp.library_stack.margin_top(), 20);
            // Verify full-row Albums grid (12 items) and partial-row Made For You grid (5 items)
            // place columns 0..5 at identical X coordinates and card widths (zero jump across pages).
            {
                let mk_card = |idx: usize, kind: SearchResultKind, title: &str| SearchResultItem {
                    id: format!("grid-{idx}"),
                    kind,
                    title: title.to_string(),
                    subtitle: "Subtitle".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                };
                win.set_library(&LibraryViewModel {
                    tab: LibraryTab::Albums,
                    signed_in: true,
                    items: (0..12)
                        .map(|i| {
                            mk_card(
                                i,
                                SearchResultKind::Album,
                                "超长专辑标题 Deluxe Super Expanded Edition (Remastered)",
                            )
                        })
                        .collect(),
                    total: Some(12),
                    ..Default::default()
                });
                win.set_library(&LibraryViewModel {
                    tab: LibraryTab::MadeForYou,
                    signed_in: true,
                    items: (0..5)
                        .map(|i| mk_card(i, SearchResultKind::Playlist, "精选"))
                        .collect(),
                    total: Some(5),
                    ..Default::default()
                });
                let alb_grid = &*imp.library_albums_grid;
                let mfy_grid = &*imp.library_made_for_you_grid;
                assert_eq!(alb_grid.column_spacing(), 12);
                assert_eq!(mfy_grid.column_spacing(), 12);
                let grid_w = 1167;
                let (_, ah, _, _) = alb_grid.measure(gtk::Orientation::Vertical, grid_w);
                alb_grid.allocate(grid_w, ah, -1, None);
                let (_, mh, _, _) = mfy_grid.measure(gtk::Orientation::Vertical, grid_w);
                mfy_grid.allocate(grid_w, mh, -1, None);
                for col in 0..5u32 {
                    let a_card = alb_grid
                        .observe_children()
                        .item(col)
                        .and_downcast::<gtk::Widget>()
                        .unwrap()
                        .compute_bounds(alb_grid)
                        .unwrap();
                    let m_card = mfy_grid
                        .observe_children()
                        .item(col)
                        .and_downcast::<gtk::Widget>()
                        .unwrap()
                        .compute_bounds(mfy_grid)
                        .unwrap();
                    assert!(
                        (a_card.x() - m_card.x()).abs() <= 0.1
                            && (a_card.width() - m_card.width()).abs() <= 0.1,
                        "col {col} mismatch between full-row Albums ({a_card:?}) and 5-item Made For You ({m_card:?})"
                    );
                }
            }
            // Switch to New page and verify its top-level heading sits at the exact same (36, 36) origin.
            win.set_new_data(&NewPageViewModel {
                top_songs: vec![mk_track(0)],
                ..Default::default()
            });
            win.navigate_to(SidebarPage::New);
            imp.content_stack.allocate(900, 760, -1, None);
            let new_heading_b = imp
                .new_status_label
                .prev_sibling()
                .unwrap()
                .compute_bounds(&*imp.content_stack)
                .unwrap();
            assert!(
                (new_heading_b.x() - songs_heading_b.x()).abs() <= 0.5
                    && (new_heading_b.y() - songs_heading_b.y()).abs() <= 1.0,
                "New heading ({new_heading_b:?}) must match Songs heading ({songs_heading_b:?}) with zero jump"
            );

            // Boxed lists use the same outer gutter, keeping their row padding inside.
            let assert_list_gutters = |list: &gtk::ListBox| {
                for width in [500, 1024] {
                    imp.content_stack.allocate(width, 760, -1, None);
                    let rect = list.compute_bounds(&*imp.content_stack).unwrap();
                    assert_eq!(rect.x(), TRACK_TABLE_CONTENT_MARGIN as f32);
                    assert_eq!(width as f32 - rect.x() - rect.width(), rect.x());
                }
            };
            assert_list_gutters(&imp.new_top_songs_list);
            win.present_browse_drilldown(&BrowseDrilldownViewModel {
                title: "Charts".into(),
                songs: vec![mk_track(0)],
                ..Default::default()
            });
            assert_list_gutters(&imp.browse_drilldown_songs_list);

            // Verify bottom quality popover temporary switcher works without mutating Settings global priority.
            while win.action_receiver().try_recv().is_ok() {}
            win.set_audio_quality_priority(am_core::AudioQualityPriority::HiResLossless);
            win.set_track_quality_state(Some(&crate::TrackQualityState {
                track_id: "track-q".to_string(),
                stream_description: "ALAC 24-bit / 192 kHz".to_string(),
                switching: false,
                options: vec![
                    crate::TrackQualityOption {
                        tier: am_core::AudioQualityPriority::DolbyAtmos,
                        available: true,
                        active: false,
                        detail: Some("E-AC-3 JOC".to_string()),
                    },
                    crate::TrackQualityOption {
                        tier: am_core::AudioQualityPriority::HiResLossless,
                        available: true,
                        active: true,
                        detail: Some("24-bit / 192 kHz".to_string()),
                    },
                    crate::TrackQualityOption {
                        tier: am_core::AudioQualityPriority::Lossless48k,
                        available: true,
                        active: false,
                        detail: Some("24-bit / 48 kHz".to_string()),
                    },
                    crate::TrackQualityOption {
                        tier: am_core::AudioQualityPriority::HighQualityAac,
                        available: false,
                        active: false,
                        detail: None,
                    },
                ],
            }));
            assert!(imp.player_bar.quality_switcher_section().get_visible());
            let first_opt = imp
                .player_bar
                .quality_options_box()
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            let fourth_opt = imp
                .player_bar
                .quality_options_box()
                .last_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            assert!(first_opt.is_sensitive());
            assert!(!fourth_opt.is_sensitive());
            first_opt.emit_clicked();
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::SwitchCurrentTrackQuality(
                    am_core::AudioQualityPriority::DolbyAtmos
                ))
            );
            // Global Settings quality priority must remain untouched (Hi-Res Lossless = index 1)
            assert_eq!(
                imp.settings_page.imp().audio_quality_row.selected(),
                am_core::AudioQualityPriority::HiResLossless.to_index()
            );

            // Verify Settings Atmos output mode & symmetric always-visible Reset buttons.
            win.set_atmos_renderer_hint(true);
            win.set_atmos_output_config(am_core::AtmosOutputMode::Binaural, None, None);
            let s_imp = imp.settings_page.imp();
            assert!(s_imp.custom_hrtf_row.get_visible());
            assert!(!s_imp.custom_speaker_layout_row.get_visible());
            assert!(s_imp.reset_hrtf_btn.get_visible());
            assert!(!s_imp.reset_hrtf_btn.is_sensitive());

            win.set_atmos_output_config(
                am_core::AtmosOutputMode::Binaural,
                Some("my_ku100.sofa"),
                None,
            );
            assert!(s_imp.reset_hrtf_btn.is_sensitive());
            assert!(
                s_imp
                    .custom_hrtf_row
                    .subtitle()
                    .unwrap_or_default()
                    .contains("my_ku100.sofa")
            );

            win.set_atmos_output_config(
                am_core::AtmosOutputMode::Speakers7_1_4,
                Some("my_ku100.sofa"),
                None,
            );
            assert!(!s_imp.custom_hrtf_row.get_visible());
            assert!(s_imp.custom_speaker_layout_row.get_visible());
            assert!(s_imp.reset_speaker_layout_btn.get_visible());
            assert!(!s_imp.reset_speaker_layout_btn.is_sensitive());

            win.set_atmos_output_config(
                am_core::AtmosOutputMode::Speakers7_1_4,
                None,
                Some("living_room.yaml"),
            );
            assert!(s_imp.reset_speaker_layout_btn.is_sensitive());
            assert!(
                s_imp
                    .custom_speaker_layout_row
                    .subtitle()
                    .unwrap_or_default()
                    .contains("living_room.yaml")
            );

            assert!(max_toast_min <= 520, "max_toast_min={max_toast_min}");
            am_core::set_active_language(am_core::AppLanguage::En);
            win.close();
        });
    }

    #[test]
    fn hero_alpha_mask_context_menu_density_and_lyrics_library_toggle() {
        crate::run_gtk_test(|| {
            struct ResetLangOnDrop;
            impl Drop for ResetLangOnDrop {
                fn drop(&mut self) {
                    am_core::set_active_language(am_core::AppLanguage::En);
                }
            }
            let _lang_guard = ResetLangOnDrop;
            crate::load_base_stylesheet();
            am_core::set_active_language(am_core::AppLanguage::En);
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperHeroMenuLyricsTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let ctx = glib::MainContext::default();
            let drain = || {
                while ctx.pending() {
                    ctx.iteration(false);
                }
            };
            win.set_default_size(1200, 760);
            win.present();
            drain();

            // 1. Artist Hero alpha-masked single-pass fade renders the real colored artwork on top
            // and eliminates 1px Porter-Duff gray frame at 1.5x odd dimensions.
            if let Some(renderer) = win.renderer() {
                // Vivid red RGBA [220, 40, 60, 255] -> clearly distinguishable from white mask [255, 255, 255]!
                let mut red_pixels = Vec::with_capacity(64 * 64 * 4);
                for _ in 0..(64 * 64) {
                    red_pixels.extend_from_slice(&[220, 40, 60, 255]);
                }
                let tex_bytes = glib::Bytes::from_owned(red_pixels);
                let tex = gdk::MemoryTexture::new(
                    64,
                    64,
                    gdk::MemoryFormat::R8g8b8a8,
                    &tex_bytes,
                    64 * 4,
                );
                let test_frame = crate::HesperArtworkFrame::new();
                test_frame.add_css_class("hesper-artist-artwork");
                test_frame.set_responsive_dimensions(32, 32, 300, 300, None);
                test_frame.set_vertical_focal_point(0.21);
                let scrim = gdk::RGBA::new(0.10, 0.08, 0.16, 1.0);
                test_frame.set_bottom_scrim_color(Some(scrim));
                test_frame.set_texture(Some(tex.upcast_ref()));
                test_frame.set_hexpand(true);
                test_frame.set_halign(gtk::Align::Fill);
                test_frame.set_valign(gtk::Align::Fill);
                test_frame.set_vexpand(true);
                let host = gtk::Window::new();
                host.add_css_class("hesper-window");
                host.add_css_class("hesper-dark");
                host.set_child(Some(&test_frame));
                host.set_default_size(517, 497);
                host.present();
                // Snapshot the exact allocation directly. A WidgetPaintable can
                // still hold an empty or differently sized compositor frame.
                test_frame.allocate(517, 497, -1, None);
                assert_eq!((test_frame.width(), test_frame.height()), (517, 497));
                let snap_odd = gtk::Snapshot::new();
                snap_odd.scale(1.5, 1.5);
                snap_odd.append_color(&scrim, &gtk::graphene::Rect::new(0.0, 0.0, 560.0, 540.0));
                snap_odd.translate(&gtk::graphene::Point::new(20.0, 0.0));
                host.snapshot_child(&test_frame, &snap_odd);
                if let Some(odd_root) = snap_odd.to_node() {
                    let rendered = renderer.render_texture(
                        &odd_root,
                        Some(&gtk::graphene::Rect::new(0.0, 0.0, 840.0, 810.0)),
                    );
                    let rw = rendered.width() as usize;
                    let rh = rendered.height() as usize;
                    let mut buf = vec![0u8; rw * rh * 4];
                    rendered.download(&mut buf, rw * 4);
                    let px = |x: usize, y: usize| -> [u8; 4] {
                        let i = (y * rw + x) * 4;
                        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
                    };
                    let bg = px(5, 745);
                    let top_hero = px(300, 120);
                    let mid_fade = px(300, 520);
                    // MemoryTexture downloaded as B8G8R8A8_PREMULTIPLIED: vivid red has R(idx 2) >> G(idx 1) and R >> B(idx 0).
                    assert!(
                        top_hero[2] >= 180 && top_hero[1] <= 80 && top_hero[0] <= 90,
                        "upper Hero must render the vivid red artwork pixels (not white mask!), got BGRA {top_hero:?}"
                    );
                    assert!(
                        mid_fade[2] > bg[2] && mid_fade[2] < top_hero[2],
                        "lower-middle Hero must smoothly fade red artwork into page background, got mid={mid_fade:?} top={top_hero:?} bg={bg:?}"
                    );
                    for y in 744..=747 {
                        for x in [29, 30, 31, 300, 804, 805, 806] {
                            assert_eq!(
                                px(x, y),
                                bg,
                                "odd 517x497 Hero @1.5x must have zero 1px gray conflation line at ({x},{y})"
                            );
                        }
                    }
                }
                host.close();
            }

            // 2. Context menu omits separators, narrows to ~184-192px, and balances 4-side padding.
            win.set_language(am_core::AppLanguage::ZhCn);
            win.set_pinned_playlists(&["p.compact".into()]);
            win.open_entity_context_menu_at(
                gdk::Rectangle::new(40, 40, 1, 1),
                EntityContextTarget::Playlist {
                    id: "p.compact".into(),
                    title: "Compact Playlist".into(),
                    is_library_playlist: true,
                    is_favorite_songs: false,
                    show_open_playlist: true,
                },
            );
            drain();
            let pop = win.entity_context_menu_popover().unwrap();
            let pop_contents = pop.first_child().unwrap();
            let (_, cw_nat, _, _) = pop_contents.measure(gtk::Orientation::Horizontal, -1);
            let (_, ch_nat, _, _) = pop_contents.measure(gtk::Orientation::Vertical, cw_nat);
            assert!(
                (184..=192).contains(&cw_nat),
                "zh-CN context menu popover width should sit cleanly in 184-192px without truncation, got {cw_nat}px"
            );
            assert!(
                ch_nat <= 340,
                "context menu popover height should stay compact <= 340px, got {ch_nat}px"
            );
            let stack = context_menu::popover_stack(&pop);
            let actions = stack.visible_child().unwrap();
            let mut item_count = 0usize;
            let mut sep_count = 0usize;
            let mut c = actions.first_child();
            while let Some(child) = c {
                if child.is::<gtk::Separator>() {
                    sep_count += 1;
                } else {
                    let (_, nw, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
                    let (_, nh, _, _) = child.measure(gtk::Orientation::Vertical, nw);
                    assert!(
                        nh <= 30,
                        "each zh-CN context menu row must stay compact <= 30px, got {nh}px"
                    );
                    item_count += 1;
                }
                c = child.next_sibling();
            }
            assert_eq!(item_count, 6);
            assert_eq!(sep_count, 0);
            pop.popdown();
            win.set_language(am_core::AppLanguage::En);

            // 3. Fullscreen lyrics `⋮` menu dynamically toggles Add to Library <-> Remove from Library.
            let rx = win.action_receiver();
            while rx.try_recv().is_ok() {}
            win.set_track_menu_capabilities(TrackMenuCapabilities::all());
            win.set_active_track_id(Some("999001"));
            assert_eq!(imp.lyrics_page.track_library_id(), None);
            let lib_btn = imp
                .lyrics_page
                .track_menu_item_button(crate::TrackMenuAction::AddToLibrary);
            lib_btn.emit_clicked();
            assert_eq!(
                rx.try_recv(),
                Ok(UiAction::AddTrackToLibrary {
                    track_id: "999001".into()
                })
            );

            win.set_track_row_library_id("999001", Some("i.lib999"));
            assert_eq!(
                imp.lyrics_page.track_library_id().as_deref(),
                Some("i.lib999")
            );
            lib_btn.emit_clicked();
            assert_eq!(
                rx.try_recv(),
                Ok(UiAction::RemoveTrackFromLibrary {
                    track_id: "999001".into(),
                    library_id: "i.lib999".into(),
                })
            );

            // Switching to a library track `i.` defaults to Remove from Library immediately.
            win.set_active_track_id(Some("i.direct123"));
            assert_eq!(
                imp.lyrics_page.track_library_id().as_deref(),
                Some("i.direct123")
            );
            win.set_language(am_core::AppLanguage::ZhCn);
            assert_eq!(
                imp.lyrics_page.imp().menu_add_to_library_label.label(),
                "从资料库中删除"
            );
            win.set_track_row_library_id("i.direct123", None);
            assert_eq!(
                imp.lyrics_page.imp().menu_add_to_library_label.label(),
                "添加到资料库"
            );

            win.close();
        });
    }

    #[test]
    fn content_header_buttons_keep_8px_spacing_across_states() {
        fn collect_visible_buttons(
            root: &gtk::Widget,
            rel_to: &gtk::Widget,
            out: &mut Vec<gtk::graphene::Rect>,
        ) {
            if !root.is_visible() {
                return;
            }
            if root.is::<gtk::Button>() {
                if let Some(b) = root.compute_bounds(rel_to)
                    && b.width() > 0.0
                    && b.height() > 0.0
                {
                    out.push(b);
                }
                return;
            }
            let mut child = root.first_child();
            while let Some(c) = child {
                collect_visible_buttons(&c, rel_to, out);
                child = c.next_sibling();
            }
        }

        fn assert_side_gaps(
            header: &adw::HeaderBar,
            side_bounds: &mut [gtk::graphene::Rect],
            label: &str,
        ) {
            side_bounds.sort_by(|a, b| a.x().total_cmp(&b.x()));
            for pair in side_bounds.windows(2) {
                let gap = pair[1].x() - (pair[0].x() + pair[0].width());
                assert!(
                    (gap - 8.0).abs() <= 0.5,
                    "{label}: expected 8px horizontal gap between adjacent header buttons, got {gap}px ({pair:?}) in {header:?}"
                );
            }
        }

        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperHeaderSpacingTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let ctx = glib::MainContext::default();
            let drain = || {
                while ctx.pending() {
                    ctx.iteration(false);
                }
            };
            win.set_default_size(1100, 720);
            win.present();
            let header = &*imp.content_header;
            let assert_start_button = |button: &gtk::Button, left: f32| {
                let bounds = button.compute_bounds(&*imp.content_header_overlay).unwrap();
                assert!(
                    (bounds.x() - left).abs() <= 0.5
                        && (bounds.y() - 8.0).abs() <= 0.5
                        && (bounds.width() - 32.0).abs() <= 0.5
                        && (bounds.height() - 32.0).abs() <= 0.5,
                    "expected 32×32 header button at ({left}, 8) within content, got {bounds:?}"
                );
            };
            header.set_decoration_layout(Some(":close"));
            for _ in 0..100 {
                drain();
                let mut btns = Vec::new();
                collect_visible_buttons(header.upcast_ref(), header.upcast_ref(), &mut btns);
                if !btns.is_empty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }

            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Songs,
                signed_in: true,
                items: Vec::new(),
                total: None,
                has_more: false,
                page_failed: false,
                status_message: String::new(),
            });
            let layout_win = |min_start_btns: usize, min_end_btns: usize| {
                for _ in 0..100 {
                    drain();
                    let header_w = header.width() as f32;
                    let mut btns = Vec::new();
                    collect_visible_buttons(header.upcast_ref(), header.upcast_ref(), &mut btns);
                    let start_count = btns.iter().filter(|b| b.x() < header_w * 0.5).count();
                    let end_count = btns.iter().filter(|b| b.x() >= header_w * 0.5).count();
                    if header_w > 0.0 && start_count >= min_start_btns && end_count >= min_end_btns
                    {
                        return btns;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let mut btns = Vec::new();
                collect_visible_buttons(header.upcast_ref(), header.upcast_ref(), &mut btns);
                btns
            };

            for deco in [":close", ":minimize,maximize,close"] {
                let expected_wc = if deco == ":close" { 1 } else { 3 };
                header.set_decoration_layout(Some(deco));

                // 1. Search: only window controls (`[×]` or `[−][□][×]`)
                imp.split_view.set_collapsed(false);
                win.navigate_to(SidebarPage::Search);
                let btns = layout_win(0, expected_wc);
                let header_w = header.width() as f32;
                let mut end_btns: Vec<_> = btns
                    .iter()
                    .copied()
                    .filter(|b| b.x() >= header_w * 0.5)
                    .collect();
                assert_eq!(end_btns.len(), expected_wc, "search ({deco}): {end_btns:?}");
                assert_side_gaps(header, &mut end_btns, &format!("search ({deco})"));

                // 2. LibrarySongs: `[↻]` + window controls
                win.navigate_to(SidebarPage::LibrarySongs);
                assert!(
                    imp.content_refresh_btn.get_visible(),
                    "content_refresh_btn must be visible on LibrarySongs"
                );
                let btns = layout_win(0, 1 + expected_wc);
                let header_w = header.width() as f32;
                let mut end_btns: Vec<_> = btns
                    .iter()
                    .copied()
                    .filter(|b| b.x() >= header_w * 0.5)
                    .collect();
                assert_eq!(
                    end_btns.len(),
                    1 + expected_wc,
                    "library ({deco}): {end_btns:?}"
                );
                assert_side_gaps(header, &mut end_btns, &format!("library ({deco})"));

                // 3. Artist detail: `[⋮]` + window controls
                win.present_artist_detail(&ArtistDetailViewModel {
                    id: "ar.1".into(),
                    catalog_id: None,
                    name: "Artist".into(),
                    genre: "Pop".into(),
                    artwork_url: None,
                    artwork_focal_y_permille: None,
                    biography: None,
                    latest_release: None,
                    library_albums: Vec::new(),
                    top_songs: Vec::new(),
                    catalog_albums: Vec::new(),
                    singles: Vec::new(),
                    appears_on: Vec::new(),
                });
                assert!(imp.artist_more_btn.get_visible());
                let btns = layout_win(1, 1 + expected_wc);
                assert_start_button(&imp.content_back_button, 8.0);
                let header_w = header.width() as f32;
                let mut end_btns: Vec<_> = btns
                    .iter()
                    .copied()
                    .filter(|b| b.x() >= header_w * 0.5)
                    .collect();
                assert_eq!(
                    end_btns.len(),
                    1 + expected_wc,
                    "artist ({deco}): {end_btns:?}"
                );
                assert_side_gaps(header, &mut end_btns, &format!("artist ({deco})"));

                // 4. Narrow collapsed state with `[☰]` and `[<]` on start side
                imp.split_view.set_collapsed(true);
                let btns = layout_win(2, 1 + expected_wc);
                assert!(imp.content_menu_button.get_visible());
                assert!(imp.content_back_button.get_visible());
                assert_start_button(&imp.content_menu_button, 8.0);
                assert_start_button(&imp.content_back_button, 48.0);
                let header_w = header.width() as f32;
                let mut start_btns: Vec<_> = btns
                    .iter()
                    .copied()
                    .filter(|b| b.x() < header_w * 0.5)
                    .collect();
                let mut end_btns: Vec<_> = btns
                    .iter()
                    .copied()
                    .filter(|b| b.x() >= header_w * 0.5)
                    .collect();
                assert_eq!(start_btns.len(), 2, "narrow start ({deco}): {start_btns:?}");
                assert_eq!(
                    end_btns.len(),
                    1 + expected_wc,
                    "narrow end ({deco}): {end_btns:?}"
                );
                assert_side_gaps(header, &mut start_btns, &format!("narrow start ({deco})"));
                assert_side_gaps(header, &mut end_btns, &format!("narrow end ({deco})"));
                imp.split_view.set_collapsed(false);
            }

            win.close();
        });
    }

    #[test]
    fn drawer_rows_match_layout_alignment_divider_and_double_click_playback() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperDrawerPolishTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let ctx = glib::MainContext::default();
            let drain = || {
                while ctx.pending() {
                    ctx.iteration(false);
                }
            };
            let rx = win.action_receiver();
            while rx.try_recv().is_ok() {}

            assert!(!imp.drawer_up_next_list.activates_on_single_click());
            assert!(!imp.drawer_history_list.activates_on_single_click());

            let make_track =
                |id: &str, title: &str, queue_index: usize, is_current: bool, is_autoplay: bool| {
                    TrackListItem {
                        track_id: id.to_string(),
                        title: title.to_string(),
                        artist: "Artist Name".to_string(),
                        album: "Album Name".to_string(),
                        duration_ms: 204_000,
                        codec: "ALAC".to_string(),
                        sample_rate_hz: 44_100,
                        bit_depth: 16,
                        is_playing: is_current,
                        is_current,
                        artwork_url: None,
                        queue_index,
                        is_autoplay,
                        row_metadata: TrackRowMetadata::default(),
                    }
                };

            let q_cur = TrackListItem {
                title: "中文标题测试 (Live)".to_string(),
                artist: "测试艺人名称".to_string(),
                row_metadata: TrackRowMetadata {
                    explicit: true,
                    ..Default::default()
                },
                ..make_track("q0", "Current Song", 0, true, false)
            };
            let q_ap = make_track("q1", "Autoplay Song", 1, false, true);
            let h_item = TrackListItem {
                title: "历史中文曲目测试".to_string(),
                artist: "历史艺人".to_string(),
                row_metadata: TrackRowMetadata {
                    explicit: true,
                    ..Default::default()
                },
                ..make_track("h0", "History Song", 0, false, false)
            };

            win.set_queue(&[q_cur.clone(), q_ap.clone()], Some("来自 Favorites"));
            win.set_history(std::slice::from_ref(&h_item));
            win.set_queue_drawer_open(true);
            win.present();
            let drawer_box = imp.queue_drawer_split.sidebar().expect("drawer sidebar");
            let drawer_meta_box = imp.drawer_source_label.parent().expect("drawer meta box");
            let modes_box = imp.drawer_shuffle_btn.parent().expect("drawer modes box");
            assert!(imp.drawer_close_btn.has_css_class("hesper-drawer-close"));
            for _ in 0..40 {
                drain();
                if drawer_box.is_mapped() || drawer_box.width() > 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let layout_drawer = || {
                drain();
                let _ = drawer_box.measure(gtk::Orientation::Horizontal, -1);
                let _ = drawer_box.measure(gtk::Orientation::Vertical, 360);
                drawer_box.allocate(360, 600, -1, None);
            };
            layout_drawer();

            let row_parts = |row: &gtk::ListBoxRow| {
                let outer = row.child().and_downcast::<gtk::Box>().expect("outer box");
                let thumb = outer
                    .first_child()
                    .and_downcast::<HesperArtworkFrame>()
                    .expect("direct artwork frame without star lead");
                let meta_box = thumb
                    .next_sibling()
                    .and_downcast::<gtk::Box>()
                    .expect("meta box");
                let trail_stack = meta_box
                    .next_sibling()
                    .and_downcast::<gtk::Stack>()
                    .expect("trail stack");
                let dur_label = trail_stack
                    .child_by_name("duration")
                    .and_downcast::<gtk::Label>()
                    .expect("duration label");
                (outer, thumb, meta_box, trail_stack, dur_label)
            };

            // 1. Up Next layout metrics (no star lead, concentric 6px inset on left/top/bottom, consistent title font)
            let q_row0 = imp.drawer_up_next_list.row_at_index(0).unwrap();
            let q_div_after = imp.drawer_up_next_list.row_at_index(1).unwrap();
            let q_row2 = imp.drawer_up_next_list.row_at_index(2).unwrap();
            let (q_outer, q_thumb, q_meta, q_stack, q_dur) = row_parts(&q_row0);
            let (q_outer2, q_thumb2, _, _, q_dur2) = row_parts(&q_row2);
            let q_title_lbl = q_meta
                .first_child()
                .unwrap()
                .first_child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            let q_title_lbl2 = q_row2
                .child()
                .unwrap()
                .first_child()
                .unwrap()
                .next_sibling()
                .unwrap()
                .first_child()
                .unwrap()
                .first_child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            assert!(q_title_lbl.has_css_class("heading"));
            assert!(q_title_lbl2.has_css_class("heading"));
            assert!(!q_title_lbl.has_css_class("caption-heading"));

            let drawer_ref = &drawer_box;
            let clear_b = imp.drawer_clear_btn.compute_bounds(drawer_ref).unwrap();
            let close_b = imp.drawer_close_btn.compute_bounds(drawer_ref).unwrap();
            assert_eq!(close_b.width(), clear_b.width());
            assert_eq!(close_b.height(), clear_b.height());
            let modes_b = modes_box.compute_bounds(drawer_ref).unwrap();
            let q_outer_b = q_outer.compute_bounds(drawer_ref).unwrap();
            let q_thumb_b = q_thumb.compute_bounds(drawer_ref).unwrap();
            let q_meta_b = q_meta.compute_bounds(drawer_ref).unwrap();
            let q_dur_b = q_dur.compute_bounds(drawer_ref).unwrap();
            let q_outer2_b = q_outer2.compute_bounds(drawer_ref).unwrap();
            let q_thumb2_b = q_thumb2.compute_bounds(drawer_ref).unwrap();
            let q_dur2_b = q_dur2.compute_bounds(drawer_ref).unwrap();
            assert!(
                q_meta_b.height() <= 40.5,
                "CJK + explicit drawer meta_box height ({}) must stay <= 40px so it never stretches the 40x40 cover row",
                q_meta_b.height()
            );
            for (label, outer_b, thumb_b) in [
                ("queue current CJK", q_outer_b, q_thumb_b),
                ("queue autoplay", q_outer2_b, q_thumb2_b),
            ] {
                let left_inset = thumb_b.x() - outer_b.x();
                let top_inset = thumb_b.y() - outer_b.y();
                let bot_inset = (outer_b.y() + outer_b.height()) - (thumb_b.y() + thumb_b.height());
                assert!(
                    (left_inset - 6.0).abs() <= 0.5
                        && (top_inset - 6.0).abs() <= 0.5
                        && (bot_inset - 6.0).abs() <= 0.5,
                    "{label}: expected concentric 6px insets (left={left_inset}, top={top_inset}, bottom={bot_inset})"
                );
            }
            assert!(
                ((q_dur_b.x() + q_dur_b.width()) - (q_dur2_b.x() + q_dur2_b.width())).abs() <= 0.5
            );

            // Unified vertical rhythm, mode pill spacing/height, & strict left alignment
            let header_box = modes_box.prev_sibling().expect("drawer header box");
            let header_b = header_box.compute_bounds(drawer_ref).unwrap();
            let segments_box = header_box.first_child().unwrap();
            let segments_b = segments_box.compute_bounds(drawer_ref).unwrap();
            let up_next_tab_b = imp.drawer_tab_up_next.compute_bounds(drawer_ref).unwrap();
            let history_tab_b = imp.drawer_tab_history.compute_bounds(drawer_ref).unwrap();
            let shuffle_b = imp.drawer_shuffle_btn.compute_bounds(drawer_ref).unwrap();
            let repeat_b = imp.drawer_repeat_btn.compute_bounds(drawer_ref).unwrap();
            let autoplay_b = imp.drawer_autoplay_btn.compute_bounds(drawer_ref).unwrap();
            let meta_b = drawer_meta_box.compute_bounds(drawer_ref).unwrap();
            let div_child_box = q_div_after
                .child()
                .and_downcast::<gtk::Box>()
                .expect("autoplay divider inner box");
            let div_child_b = div_child_box.compute_bounds(drawer_ref).unwrap();
            let div_icon = div_child_box.first_child().expect("autoplay icon");
            let label_slot = div_icon.next_sibling().expect("autoplay label slot");
            let div_label = label_slot
                .first_child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            let div_line = label_slot.next_sibling().expect("autoplay separator");
            div_label.set_label("正在自动播放类似音乐");
            layout_drawer();
            let div_icon_cy = div_icon.compute_bounds(drawer_ref).unwrap().center().y();
            let (ink, _) = div_label.layout().extents();
            let div_label_cy = div_label.compute_bounds(drawer_ref).unwrap().y()
                + div_label.layout_offsets().1 as f32
                + (ink.y() as f32 + ink.height() as f32 * 0.5) / gtk::pango::SCALE as f32;
            let div_line_cy = div_line.compute_bounds(drawer_ref).unwrap().center().y();
            assert!(
                (div_icon_cy - div_label_cy).abs() <= 0.5
                    && (div_line_cy - div_label_cy).abs() <= 0.5,
                "autoplay divider icon ({div_icon_cy}), label ({div_label_cy}), and line ({div_line_cy}) must share the same vertical center"
            );
            assert!(
                (modes_b.x() - header_b.x()).abs() <= 0.5
                    && ((modes_b.x() + modes_b.width()) - (header_b.x() + header_b.width())).abs()
                        <= 0.5,
                "mode pills row ({modes_b:?}) must align with drawer header row ({header_b:?})"
            );
            assert!(
                (segments_b.height() - 36.0).abs() <= 0.5
                    && (up_next_tab_b.height() - 36.0).abs() <= 0.5
                    && (history_tab_b.height() - 36.0).abs() <= 0.5
                    && (shuffle_b.height() - 36.0).abs() <= 0.5,
                "segments box ({}), segment buttons ({}, {}), and mode pills ({}) must all be 36px tall",
                segments_b.height(),
                up_next_tab_b.height(),
                history_tab_b.height(),
                shuffle_b.height()
            );
            assert!(
                (up_next_tab_b.x() - segments_b.x()).abs() <= 0.5
                    && (up_next_tab_b.y() - segments_b.y()).abs() <= 0.5
                    && ((history_tab_b.x() + history_tab_b.width())
                        - (segments_b.x() + segments_b.width()))
                    .abs()
                        <= 0.5
                    && (history_tab_b.x() - (up_next_tab_b.x() + up_next_tab_b.width())).abs()
                        <= 0.5,
                "segment buttons must fill .hesper-drawer-segments flush with zero outer padding or inter-button gap (segments={segments_b:?}, up_next={up_next_tab_b:?}, history={history_tab_b:?})"
            );
            let mode_gap_1 = repeat_b.x() - (shuffle_b.x() + shuffle_b.width());
            let mode_gap_2 = autoplay_b.x() - (repeat_b.x() + repeat_b.width());
            let modes_v_gap = modes_b.y() - (header_b.y() + header_b.height());
            assert!(
                (modes_v_gap - 12.0).abs() <= 0.5
                    && (mode_gap_1 - 12.0).abs() <= 0.5
                    && (mode_gap_2 - 12.0).abs() <= 0.5,
                "expected 12px horizontal & vertical rhythm around mode pills (v={modes_v_gap}, h1={mode_gap_1}, h2={mode_gap_2})"
            );
            assert!(
                ((meta_b.y() - (modes_b.y() + modes_b.height())) - 12.0).abs() <= 0.5,
                "expected 12px gap from mode pills to drawer_meta_box, got {}px",
                meta_b.y() - (modes_b.y() + modes_b.height())
            );
            assert!(
                ((q_outer_b.y() - (meta_b.y() + meta_b.height())) - 8.0).abs() <= 0.5,
                "expected 8px gap from drawer_meta_box to first track card, got {}px",
                q_outer_b.y() - (meta_b.y() + meta_b.height())
            );
            assert!(
                (div_child_b.x() - meta_b.x()).abs() <= 0.5,
                "divider x ({}) must align with drawer subtitle x ({})",
                div_child_b.x(),
                meta_b.x()
            );
            assert!(
                (div_child_b.x() - q_outer_b.x()).abs() <= 0.5,
                "divider x ({}) must align with row card outer x ({})",
                div_child_b.x(),
                q_outer_b.x()
            );
            let gap_after_manual = div_child_b.y() - (q_outer_b.y() + q_outer_b.height());
            assert!(
                (gap_after_manual - 8.0).abs() <= 0.5,
                "expected unified 8px box-model spacing above divider after manual row, got {gap_after_manual}px"
            );
            let gap_div_to_autoplay = q_outer2_b.y() - (div_child_b.y() + div_child_b.height());
            assert!(
                (gap_div_to_autoplay - 8.0).abs() <= 0.5,
                "expected 8px spacing below divider before first autoplay card, got {gap_div_to_autoplay}px"
            );

            // 2. History tab layout metrics must match Up Next pixel-for-pixel
            imp.drawer_tab_history.set_active(true);
            layout_drawer();

            let h_row0 = imp.drawer_history_list.row_at_index(0).unwrap();
            let (h_outer, h_thumb, h_meta, h_stack, h_dur) = row_parts(&h_row0);
            let h_outer_b = h_outer.compute_bounds(drawer_ref).unwrap();
            let h_thumb_b = h_thumb.compute_bounds(drawer_ref).unwrap();
            let h_meta_b = h_meta.compute_bounds(drawer_ref).unwrap();
            let h_dur_b = h_dur.compute_bounds(drawer_ref).unwrap();
            let h_left = h_thumb_b.x() - h_outer_b.x();
            let h_top = h_thumb_b.y() - h_outer_b.y();
            let h_bot = (h_outer_b.y() + h_outer_b.height()) - (h_thumb_b.y() + h_thumb_b.height());
            assert!(
                (h_left - 6.0).abs() <= 0.5
                    && (h_top - 6.0).abs() <= 0.5
                    && (h_bot - 6.0).abs() <= 0.5,
                "history CJK thumb must keep 6px concentric insets (left={h_left}, top={h_top}, bottom={h_bot})"
            );

            assert!(
                (h_outer_b.x() - q_outer_b.x()).abs() <= 0.5
                    && ((h_outer_b.x() + h_outer_b.width()) - (q_outer_b.x() + q_outer_b.width()))
                        .abs()
                        <= 0.5,
                "history outer edges ({h_outer_b:?}) must match queue outer edges ({q_outer_b:?})"
            );
            assert!(
                (h_thumb_b.x() - q_thumb_b.x()).abs() <= 0.5,
                "history thumb x ({}) must match queue thumb x ({})",
                h_thumb_b.x(),
                q_thumb_b.x()
            );
            assert!(
                (h_meta_b.x() - q_meta_b.x()).abs() <= 0.5
                    && ((h_meta_b.x() + h_meta_b.width()) - (q_meta_b.x() + q_meta_b.width()))
                        .abs()
                        <= 0.5,
                "history text bounds ({h_meta_b:?}) must match queue text bounds ({q_meta_b:?})"
            );
            assert!(
                ((h_dur_b.x() + h_dur_b.width()) - (q_dur_b.x() + q_dur_b.width())).abs() <= 0.5,
                "history duration right edge ({}) must match queue duration right edge ({})",
                h_dur_b.x() + h_dur_b.width(),
                q_dur_b.x() + q_dur_b.width()
            );

            let h_meta_box_b = imp
                .drawer_history_meta_box
                .compute_bounds(drawer_ref)
                .unwrap();
            assert!(
                ((h_outer_b.y() - (h_meta_box_b.y() + h_meta_box_b.height())) - 8.0).abs() <= 0.5,
                "expected 8px gap from history subtitle to first history card, got {}px",
                h_outer_b.y() - (h_meta_box_b.y() + h_meta_box_b.height())
            );
            assert!(
                imp.drawer_history_meta_box
                    .ancestor(gtk::ScrolledWindow::static_type())
                    .is_some(),
                "history count header must scroll inside drawer_history_scroll just like Up Next source header"
            );

            // 3. Autoplay-only Up Next hides stale source row (drawer_meta_box) and keeps unified 12px top gap + 8px below divider
            imp.drawer_tab_up_next.set_active(true);
            win.set_queue(&[q_ap], Some("来自 Radio"));
            layout_drawer();

            assert!(
                !imp.drawer_meta_box.is_visible(),
                "autoplay-only Up Next must hide stale source row"
            );
            let first_div = imp.drawer_up_next_list.row_at_index(0).unwrap();
            let first_ap_row = imp.drawer_up_next_list.row_at_index(1).unwrap();
            let (first_ap_outer, _, _, _, _) = row_parts(&first_ap_row);
            assert!(first_div.has_css_class("hesper-drawer-divider"));
            let modes_b2 = modes_box.compute_bounds(drawer_ref).unwrap();
            let first_div_row_b = first_div.compute_bounds(drawer_ref).unwrap();
            let first_div_child_b = first_div
                .child()
                .unwrap()
                .compute_bounds(drawer_ref)
                .unwrap();
            let first_ap_outer_b = first_ap_outer.compute_bounds(drawer_ref).unwrap();
            assert!((first_div_child_b.x() - modes_b2.x()).abs() <= 0.5);
            assert!(
                (first_div_child_b.y() - first_div_row_b.y()).abs() <= 0.5,
                "first-child divider must have 0px top padding, got {}px",
                first_div_child_b.y() - first_div_row_b.y()
            );
            let gap_modes_to_first_div = first_div_child_b.y() - (modes_b2.y() + modes_b2.height());
            assert!(
                (gap_modes_to_first_div - 12.0).abs() <= 0.5,
                "expected unified 12px gap from mode pills to leading autoplay divider when source row is hidden, got {gap_modes_to_first_div}px"
            );
            let gap_first_div_to_ap =
                first_ap_outer_b.y() - (first_div_child_b.y() + first_div_child_b.height());
            assert!(
                (gap_first_div_to_ap - 8.0).abs() <= 0.5,
                "expected 8px gap from leading autoplay divider to first autoplay card, got {gap_first_div_to_ap}px"
            );

            // 4. Interaction: single-click is ignored; double-click + keyboard activate play; trailing buttons do not double-click-play
            let find_left_click_gesture = |row: &gtk::ListBoxRow| -> gtk::GestureClick {
                let controllers = row.observe_controllers();
                for i in 0..controllers.n_items() {
                    if let Some(obj) = controllers.item(i)
                        && let Ok(g) = obj.downcast::<gtk::GestureClick>()
                        && g.button() == 1
                    {
                        return g;
                    }
                }
                panic!("missing left-click GestureClick on drawer row");
            };

            while rx.try_recv().is_ok() {}
            let up_next_row = imp.drawer_up_next_list.row_at_index(1).unwrap();
            let (_, _, _, up_trail, _) = row_parts(&up_next_row);
            let up_gesture = find_left_click_gesture(&up_next_row);
            // Single click -> no action
            up_gesture.emit_by_name::<()>("pressed", &[&1i32, &20.0f64, &20.0f64]);
            assert!(rx.try_recv().is_err());
            // Double-click inside trailing button area -> no playback action
            let trail_b = up_trail.compute_bounds(&up_next_row).unwrap();
            up_gesture.emit_by_name::<()>(
                "pressed",
                &[
                    &2i32,
                    &f64::from(trail_b.x() + trail_b.width() * 0.5),
                    &f64::from(trail_b.y() + trail_b.height() * 0.5),
                ],
            );
            assert!(rx.try_recv().is_err());
            // Double-click on row body -> PlayQueueIndex(1)
            up_gesture.emit_by_name::<()>("pressed", &[&2i32, &20.0f64, &20.0f64]);
            assert_eq!(rx.try_recv(), Ok(UiAction::PlayQueueIndex(1)));
            // Keyboard activation -> PlayQueueIndex(1)
            up_next_row.activate();
            assert_eq!(rx.try_recv(), Ok(UiAction::PlayQueueIndex(1)));
            // Trailing remove button -> RemoveQueueIndex(1) only
            up_trail
                .child_by_name("actions")
                .and_downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            assert_eq!(rx.try_recv(), Ok(UiAction::RemoveQueueIndex(1)));
            assert!(rx.try_recv().is_err());

            // History row interactions
            imp.drawer_tab_history.set_active(true);
            layout_drawer();

            let hist_row = imp.drawer_history_list.row_at_index(0).unwrap();
            let (_, _, _, hist_trail, _) = row_parts(&hist_row);
            let hist_gesture = find_left_click_gesture(&hist_row);
            hist_gesture.emit_by_name::<()>("pressed", &[&1i32, &20.0f64, &20.0f64]);
            assert!(rx.try_recv().is_err());
            let h_trail_b = hist_trail.compute_bounds(&hist_row).unwrap();
            hist_gesture.emit_by_name::<()>(
                "pressed",
                &[
                    &2i32,
                    &f64::from(h_trail_b.x() + h_trail_b.width() * 0.5),
                    &f64::from(h_trail_b.y() + h_trail_b.height() * 0.5),
                ],
            );
            assert!(rx.try_recv().is_err());
            hist_gesture.emit_by_name::<()>("pressed", &[&2i32, &20.0f64, &20.0f64]);
            assert_eq!(
                rx.try_recv(),
                Ok(UiAction::ReplayHistoryTrack {
                    track_id: "h0".into()
                })
            );
            hist_row.activate();
            assert_eq!(
                rx.try_recv(),
                Ok(UiAction::ReplayHistoryTrack {
                    track_id: "h0".into()
                })
            );
            let h_actions = hist_trail
                .child_by_name("actions")
                .and_downcast::<gtk::Box>()
                .unwrap();
            let enqueue_btn = h_actions
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            let remove_btn = enqueue_btn
                .next_sibling()
                .and_downcast::<gtk::Button>()
                .unwrap();
            enqueue_btn.emit_clicked();
            assert_eq!(
                rx.try_recv(),
                Ok(UiAction::EnqueueTrack {
                    track_id: "h0".into()
                })
            );
            remove_btn.emit_clicked();
            assert_eq!(rx.try_recv(), Ok(UiAction::RemoveHistoryIndex(0)));
            assert!(rx.try_recv().is_err());
            let _ = (q_stack, h_stack);

            win.close();
        });
    }

    #[test]
    fn drawer_reorderable_alignment_clear_state_and_menu_hold() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            am_core::set_active_language(am_core::AppLanguage::En);
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperDrawerReorderAlignTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            win.set_queue_drawer_open(true);
            win.set_playback_controls(am_core::PlaybackControlState {
                shuffle: false,
                repeat: am_core::RepeatMode::Off,
                autoplay: true,
            });

            // Empty Up Next & History disable Clear button with tab-specific tooltips
            win.set_queue(&[], None);
            win.set_history(&[]);
            assert!(!imp.drawer_clear_btn.is_sensitive());
            assert_eq!(
                imp.drawer_clear_btn.tooltip_text().as_deref(),
                Some("Clear Up Next")
            );
            imp.drawer_tab_history.set_active(true);
            assert!(!imp.drawer_clear_btn.is_sensitive());
            assert_eq!(
                imp.drawer_clear_btn.tooltip_text().as_deref(),
                Some("Clear History")
            );
            imp.drawer_tab_up_next.set_active(true);

            let make_track =
                |id: &str, idx: usize, is_current: bool, is_autoplay: bool| TrackListItem {
                    track_id: id.into(),
                    title: format!("Track {id}"),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    artwork_url: None,
                    duration_ms: 185_000,
                    codec: "ALAC".into(),
                    sample_rate_hz: 44_100,
                    bit_depth: 16,
                    is_playing: is_current,
                    queue_index: idx,
                    is_current,
                    is_autoplay,
                    row_metadata: Default::default(),
                };
            let pixels = glib::Bytes::from_owned(vec![245u8; 16 * 16 * 4]);
            let cached: gdk::Texture =
                gdk::MemoryTexture::new(16, 16, gdk::MemoryFormat::R8g8b8a8, &pixels, 64).upcast();
            let cover_url = "https://example.invalid/queue-cover";
            win.set_artwork_thumbnail(cover_url, 160, &cached);
            let mut manual = make_track("manual", 1, false, false);
            manual.artwork_url = Some(cover_url.into());
            win.set_queue(
                &[
                    make_track("cur", 0, true, false),
                    manual.clone(),
                    make_track("auto", 2, false, true),
                ],
                Some("From Album"),
            );
            assert!(imp.drawer_clear_btn.is_sensitive());

            // Keep the drawer mapped between snapshots even when other GTK tests
            // share a tiling compositor and would collapse the window mid-drag.
            win.set_resizable(false);
            win.present();
            let drawer_box = imp.queue_drawer_split.sidebar().expect("drawer sidebar");
            let layout_drawer = || {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
                let _ = drawer_box.measure(gtk::Orientation::Horizontal, -1);
                let _ = drawer_box.measure(gtk::Orientation::Vertical, 360);
                drawer_box.allocate(360, 600, -1, None);
            };
            layout_drawer();

            // Row 0 = current, Row 1 = reorderable manual, Row 2 = autoplay divider, Row 3 = autoplay
            let r_cur = imp.drawer_up_next_list.row_at_index(0).unwrap();
            let r_man = imp.drawer_up_next_list.row_at_index(1).unwrap();
            let r_div = imp.drawer_up_next_list.row_at_index(2).unwrap();
            let r_ap = imp.drawer_up_next_list.row_at_index(3).unwrap();
            assert!(r_div.has_css_class("hesper-drawer-divider"));

            let thumb_and_meta_x = |row: &gtk::ListBoxRow| -> (f32, f32) {
                let outer = row.child().and_downcast::<gtk::Box>().unwrap();
                let thumb = outer
                    .first_child()
                    .and_downcast::<HesperArtworkFrame>()
                    .expect("direct artwork frame without left drag-handle shift");
                let meta = thumb.next_sibling().and_downcast::<gtk::Box>().unwrap();
                (
                    thumb.compute_bounds(&drawer_box).unwrap().x(),
                    meta.compute_bounds(&drawer_box).unwrap().x(),
                )
            };
            let (cur_tx, cur_mx) = thumb_and_meta_x(&r_cur);
            let (man_tx, man_mx) = thumb_and_meta_x(&r_man);
            let (ap_tx, ap_mx) = thumb_and_meta_x(&r_ap);
            assert!(
                (man_tx - cur_tx).abs() <= 0.5 && (ap_tx - cur_tx).abs() <= 0.5,
                "thumb X must align across current ({cur_tx}), manual ({man_tx}), and autoplay ({ap_tx})"
            );
            assert!(
                (man_mx - cur_mx).abs() <= 0.5 && (ap_mx - cur_mx).abs() <= 0.5,
                "meta X must align across current ({cur_mx}), manual ({man_mx}), and autoplay ({ap_mx})"
            );

            // Both manual and autoplay upcoming rows drag directly from row body (no 6-dot grip icon) and show only remove button on hover
            let man_outer = r_man.child().and_downcast::<gtk::Box>().unwrap();
            let ap_outer = r_ap.child().and_downcast::<gtk::Box>().unwrap();
            assert_eq!(man_outer.observe_controllers().n_items(), 1);
            assert_eq!(ap_outer.observe_controllers().n_items(), 1);
            let man_stack = man_outer.last_child().and_downcast::<gtk::Stack>().unwrap();
            let man_dur = man_stack
                .child_by_name("duration")
                .and_downcast::<gtk::Label>()
                .unwrap();
            let man_remove = man_stack
                .child_by_name("actions")
                .and_downcast::<gtk::Button>()
                .expect("reorderable row hover shows only remove button");
            assert_eq!(
                man_remove.icon_name().as_deref(),
                Some("list-remove-symbolic")
            );
            let stack_b_before = man_stack.compute_bounds(&drawer_box).unwrap();
            let dur_b = man_dur.compute_bounds(&drawer_box).unwrap();
            man_stack.set_visible_child_name("actions");
            layout_drawer();
            let stack_b_after = man_stack.compute_bounds(&drawer_box).unwrap();
            let remove_b = man_remove.compute_bounds(&drawer_box).unwrap();
            assert_eq!((remove_b.width(), remove_b.height()), (28.0, 28.0));
            assert!(
                (stack_b_before.width() - stack_b_after.width()).abs() <= 0.5
                    && (stack_b_before.x() - stack_b_after.x()).abs() <= 0.5,
                "fixed-width right slot must not shift on hover: before={stack_b_before:?} after={stack_b_after:?}"
            );
            assert!(
                ((remove_b.x() + remove_b.width()) - (dur_b.x() + dur_b.width())).abs() <= 0.5,
                "remove button right edge ({}) must align with duration right edge ({})",
                remove_b.x() + remove_b.width(),
                dur_b.x() + dur_b.width()
            );
            assert!(
                (remove_b.center().y() - dur_b.center().y()).abs() <= 0.5,
                "remove button vertical center ({}) must align with duration vertical center ({})",
                remove_b.center().y(),
                dur_b.center().y()
            );
            let render_preview = || {
                let (preview, offset) = build_queue_drag_preview(man_outer.upcast_ref()).unwrap();
                assert!(offset.x() > 0.0 && offset.y() > 0.0);
                assert!(preview.intrinsic_width() > man_outer.width());
                let snapshot = gtk::Snapshot::new();
                preview.snapshot(
                    &snapshot,
                    preview.intrinsic_width().into(),
                    preview.intrinsic_height().into(),
                );
                snapshot.to_node().unwrap().serialize()
            };
            let thumb = man_outer
                .first_child()
                .and_downcast::<HesperArtworkFrame>()
                .unwrap();
            assert_eq!(
                thumb.picture().unwrap().paintable().as_ref(),
                Some(cached.upcast_ref())
            );
            let hover_preview = render_preview();
            assert_eq!(man_stack.visible_child_name().as_deref(), Some("actions"));
            man_stack.set_visible_child_name("duration");
            layout_drawer();
            assert_eq!(
                hover_preview,
                render_preview(),
                "hover controls leaked into drag preview"
            );

            // ScrolledWindow spans full drawer width while list rows keep symmetric 12px left/right margins
            let scroll_parent = imp
                .drawer_up_next_list
                .ancestor(gtk::ScrolledWindow::static_type())
                .expect("drawer_up_next_list inside ScrolledWindow");
            let scroll_b = scroll_parent.compute_bounds(&drawer_box).unwrap();
            let man_outer_b = man_outer.compute_bounds(&drawer_box).unwrap();
            let left_margin = man_outer_b.x() - scroll_b.x();
            let right_margin =
                (scroll_b.x() + scroll_b.width()) - (man_outer_b.x() + man_outer_b.width());
            assert!(
                (left_margin - 12.0).abs() <= 0.5 && (right_margin - 12.0).abs() <= 0.5,
                "expected symmetric 12px drawer list margins inside full-width ScrolledWindow (left={left_margin}, right={right_margin})"
            );

            let group = imp.active_queue_drag_group.borrow().clone().unwrap();
            let original = r_ap
                .compute_bounds(&*imp.drawer_up_next_list)
                .unwrap()
                .center()
                .y();
            group.begin_drag(&r_ap);
            group.update_drop_from_y(0.0).unwrap();
            layout_drawer();
            assert_eq!(
                (r_cur.index(), r_ap.index(), r_man.index(), r_div.index()),
                (0, 1, 2, 3)
            );
            assert!(r_ap.has_css_class("is-dragging"));
            assert_eq!(
                r_ap.child()
                    .unwrap()
                    .compute_bounds(&drawer_box)
                    .unwrap()
                    .y(),
                man_outer_b.y()
            );
            group.update_drop_from_y(f64::from(original)).unwrap();
            assert_eq!(r_ap.index(), 3);
            group.update_drop_from_y(0.0).unwrap();
            let controllers = imp.drawer_up_next_list.observe_controllers();
            let target = (0..controllers.n_items())
                .filter_map(|i| controllers.item(i).and_downcast::<gtk::DropTarget>())
                .next()
                .unwrap();
            target.emit_by_name::<()>("leave", &[]);
            assert_eq!(r_ap.index(), 1);
            assert!(r_ap.has_css_class("is-dragging"));
            group.finish_drag();
            assert_eq!(r_ap.index(), 3);
            assert!(!r_ap.has_css_class("is-dragging"));
            assert!(group.update_drop_from_y(0.0).is_none());

            group.begin_drag(&r_man);
            group.update_drop_from_y(1000.0).unwrap();
            assert_eq!(r_man.index(), 1, "manual songs cannot cross the divider");
            group.finish_drag();

            // Divider includes localized label and trailing hairline separator
            let div_box = r_div.child().and_downcast::<gtk::Box>().unwrap();
            let div_lbl = div_box
                .first_child()
                .and_then(|w| w.next_sibling())
                .and_then(|w| w.first_child())
                .and_downcast::<gtk::Label>()
                .unwrap();
            assert_eq!(div_lbl.label().as_str(), "Continue Playing Similar Music");
            assert!(div_box.last_child().unwrap().is::<gtk::Separator>());

            let rx = win.action_receiver();
            while rx.try_recv().is_ok() {}
            let list = &*imp.drawer_up_next_list;
            let drop_row = |row: &gtk::ListBoxRow, y| {
                layout_drawer();
                let kind = group.rows.borrow()[row.index() as usize].kind.get();
                let mut payload = QueueDragPayload::new(&group, kind).unwrap();
                group.begin_drag(row);
                group.update_drop_from_y(y).unwrap();
                layout_drawer();
                let before = row.compute_bounds(list).unwrap();
                assert!(win.drop_queue_row(&group, &mut payload, y));
                assert!(row.has_css_class("is-dragging"));
                group.finish_drag();
                assert!(!row.has_css_class("is-dragging"));
                layout_drawer();
                assert_eq!(row.compute_bounds(list).unwrap(), before);
                rx.try_recv().unwrap()
            };
            // Promoting the sole recommendation removes just its divider.
            assert_eq!(
                drop_row(&r_ap, 0.0),
                UiAction::MoveQueueIndex {
                    from: 2,
                    to: 1,
                    promote_to_manual: true,
                    expected: vec![(0, "cur".into()), (1, "manual".into()), (2, "auto".into())],
                }
            );
            assert!(r_div.parent().is_none());
            manual.queue_index = 2;
            win.set_queue(
                &[
                    make_track("cur", 0, true, false),
                    make_track("auto", 1, false, false),
                    manual.clone(),
                ],
                Some("From Album"),
            );
            assert_eq!(list.row_at_index(0).as_ref(), Some(&r_cur));
            assert_eq!(list.row_at_index(1).as_ref(), Some(&r_ap));
            assert_eq!(list.row_at_index(2).as_ref(), Some(&r_man));
            r_man.activate();
            man_remove.emit_clicked();
            assert_eq!(rx.try_recv(), Ok(UiAction::PlayQueueIndex(2)));
            assert_eq!(rx.try_recv(), Ok(UiAction::RemoveQueueIndex(2)));
            // Reuse the same native source and texture on a second drag.
            assert_eq!(
                drop_row(&r_ap, 1000.0),
                UiAction::MoveQueueIndex {
                    from: 1,
                    to: 2,
                    promote_to_manual: false,
                    expected: vec![(0, "cur".into()), (1, "auto".into()), (2, "manual".into())],
                }
            );
            manual.queue_index = 1;
            win.set_queue(
                &[
                    make_track("cur", 0, true, false),
                    manual,
                    make_track("auto", 2, false, false),
                ],
                Some("From Album"),
            );
            assert_eq!(list.row_at_index(1).as_ref(), Some(&r_man));
            assert_eq!(list.row_at_index(2).as_ref(), Some(&r_ap));
            assert_eq!(
                thumb.picture().unwrap().paintable().as_ref(),
                Some(cached.upcast_ref())
            );
            man_remove.emit_clicked();
            assert_eq!(rx.try_recv(), Ok(UiAction::RemoveQueueIndex(1)));

            // A long queue starting mid-album must not unparent even one
            // track on release or on the following backend acknowledgment.
            let mut tracks: Vec<_> = (40..240)
                .map(|i| make_track(&i.to_string(), i, i == 40, false))
                .collect();
            win.set_queue(&tracks, None);
            layout_drawer();
            let group = imp.active_queue_drag_group.borrow().clone().unwrap();
            let rows: Vec<_> = (0..200).map(|i| list.row_at_index(i).unwrap()).collect();
            let changes = Rc::new(Cell::new(0));
            for row in &rows {
                let changes = Rc::clone(&changes);
                row.connect_parent_notify(move |_| changes.set(changes.get() + 1));
            }
            let scroll = &imp.drawer_up_next_scroll;
            let adj = scroll.vadjustment();
            let scroller = imp.queue_drag_scroller.get().unwrap();
            let controllers = win.observe_controllers();
            let motion = (0..controllers.n_items())
                .filter_map(|i| {
                    controllers
                        .item(i)
                        .and_downcast::<gtk::DropControllerMotion>()
                })
                .find(|m| m.propagation_phase() == gtk::PropagationPhase::Capture)
                .unwrap();
            let point_at = |y: f32| {
                let point = scroll
                    .compute_point(&win, &gtk::graphene::Point::new(120.0, y))
                    .unwrap();
                motion
                    .emit_by_name::<()>("motion", &[&f64::from(point.x()), &f64::from(point.y())]);
            };
            let bottom = scroll.height() as f32;
            point_at(bottom - 3.0);
            assert!(scroller.tick.borrow().is_none(), "ignore unrelated drags");
            group.begin_drag(&rows[1]);
            point_at(bottom - 3.0);
            let start = rows[1].index();
            assert!(start > 1 && scroller.tick.borrow().is_some());
            target.emit_by_name::<()>("leave", &[]);
            point_at(bottom + 24.0);
            motion.emit_by_name::<()>("leave", &[]);
            assert!(rows[1].has_css_class("is-dragging"));
            assert!(scroller.tick.borrow().is_some());
            for _ in 0..10 {
                assert!(scroller.advance(scroll, &group, 0.03));
            }
            let moved = rows[1].index();
            assert!(moved > start && adj.value() > 200.0);
            point_at(bottom / 2.0);
            assert!(scroller.tick.borrow().is_none());
            point_at(-12.0);
            assert!(scroller.tick.borrow().is_some());
            let returning = rows[1].index();
            assert!(returning < moved);
            for _ in 0..12 {
                scroller.advance(scroll, &group, 0.03);
            }
            assert_eq!(adj.value(), adj.lower());
            assert_eq!(rows[1].index(), 1);
            group.finish_drag();
            assert!(scroller.tick.borrow().is_none());
            assert!(!rows[1].has_css_class("is-dragging"));
            layout_drawer();
            let kind = group.rows.borrow()[199].kind.get();
            let mut payload = QueueDragPayload::new(&group, kind).unwrap();
            group.begin_drag(&rows[199]);
            group.update_drop_from_y(0.0).unwrap();
            assert_eq!(rows[199].index(), 1);
            // The final drop event can carry a stale coordinate from before
            // the scroller's last frame. Commit the visible preview instead.
            assert!(win.drop_queue_row(&group, &mut payload, 200.0));
            group.finish_drag();
            assert!(matches!(
                rx.try_recv(),
                Ok(UiAction::MoveQueueIndex {
                    from: 239,
                    to: 41,
                    ..
                })
            ));
            tracks[1..].rotate_right(1);
            for (i, track) in tracks.iter_mut().enumerate() {
                track.queue_index = 40 + i;
            }
            tracks[0].is_playing = false;
            win.set_queue(&tracks, None);
            assert_eq!(changes.get(), 0);
            assert_eq!(list.row_at_index(1).as_ref(), Some(&rows[199]));
            assert_eq!(list.row_at_index(199).as_ref(), Some(&rows[198]));

            win.close();
        });
    }

    #[test]
    fn horizontal_cover_pager_reaches_last_card_and_pages_back() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let rail = CoverRail::new();
            for _ in 0..20 {
                rail.append(&gtk::Button::with_label("Card"));
            }
            let scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::External)
                .vscrollbar_policy(gtk::PolicyType::Never)
                .child(&rail)
                .build();
            rail.bind_scrolled_window(&scroll);
            let overlay = build_horizontal_edge_pager_overlay(&scroll, false);
            let prev = scroll.next_sibling().and_downcast::<gtk::Button>().unwrap();
            let next = overlay.last_child().and_downcast::<gtk::Button>().unwrap();
            let host = gtk::Window::builder()
                .resizable(false)
                .default_width(740)
                .default_height(160)
                .child(&overlay)
                .build();
            host.present();

            let adj = scroll.hadjustment();
            let ctx = glib::MainContext::default();
            let wait_for = |ready: &dyn Fn() -> bool| {
                let until = std::time::Instant::now() + Duration::from_secs(2);
                while !ready() {
                    assert!(
                        std::time::Instant::now() < until,
                        "pager did not settle, value={} upper={} page={}",
                        adj.value(),
                        adj.upper(),
                        adj.page_size()
                    );
                    ctx.iteration(false);
                    std::thread::sleep(Duration::from_millis(3));
                }
            };
            wait_for(&|| {
                scroll.is_mapped()
                    && adj.page_size() > 0.0
                    && adj.upper() > adj.page_size()
                    && rail
                        .last_child()
                        .unwrap()
                        .compute_bounds(&rail)
                        .is_some_and(|r| f64::from(r.x() + r.width()) == adj.upper())
            });

            // Drive the real capture controllers, including edge hit-testing.
            let motion = overlay
                .observe_controllers()
                .iter::<glib::Object>()
                .flatten()
                .find_map(|c| c.downcast::<gtk::EventControllerMotion>().ok())
                .unwrap();
            let click = |btn: &gtk::Button| {
                let center = btn.compute_bounds(&overlay).unwrap().center();
                let (x, y) = (f64::from(center.x()), f64::from(center.y()));
                motion.emit_by_name::<()>("motion", &[&x, &y]);
                assert!(btn.can_target());
                let hit = overlay.pick(x, y, gtk::PickFlags::DEFAULT).unwrap();
                assert!(hit == *btn || hit.is_ancestor(btn));
                let gesture = btn
                    .observe_controllers()
                    .iter::<glib::Object>()
                    .flatten()
                    .filter_map(|c| c.downcast::<gtk::GestureClick>().ok())
                    .find(|c| c.propagation_phase() == gtk::PropagationPhase::Capture)
                    .unwrap();
                gesture.emit_by_name::<()>("pressed", &[&1, &2.0f64, &2.0f64]);
                gesture.emit_by_name::<()>("released", &[&1, &2.0f64, &2.0f64]);
            };
            let end = adj.upper() - adj.page_size();
            adj.set_value(end - 80.0);
            click(&next);
            wait_for(&|| adj.value() == end);
            assert!(!next.can_target());
            click(&prev);
            let target = end - shelf_click_step_px(adj.page_size());
            wait_for(&|| (adj.value() - target).abs() < 0.001);
            adj.set_value(0.0);
            assert!(!prev.can_target());
            host.close();
        });
    }

    #[test]
    fn square_cards_match_size_and_pitch_across_home_new_radio_and_albums() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperCardParityTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let ctx = glib::MainContext::default();
            let drain = || {
                while ctx.pending() {
                    ctx.iteration(false);
                }
            };

            let make_discovery = |prefix: &str| -> Vec<DiscoveryCardItem> {
                (0..20)
                    .map(|idx| DiscoveryCardItem {
                        id: format!("{prefix}.{idx}"),
                        kind: DiscoveryCardKind::Album,
                        title: format!("Square Card {idx}"),
                        subtitle: "Artist".to_string(),
                        artwork_url: None,
                        is_library: false,
                        has_portrait_artwork: false,
                        has_wide_artwork: false,
                    })
                    .collect()
            };
            let make_shelf = |prefix: &str| DiscoveryShelfViewModel {
                id: format!("shelf-{prefix}"),
                title: format!("Shelf {prefix}"),
                is_hero: false,
                is_wide_hero: false,
                items: make_discovery(prefix),
            };

            win.set_signed_in(true);
            win.set_home_data(&HomePageViewModel {
                signed_in: true,
                shelves: vec![make_shelf("home")],
                status_message: "1 section".into(),
            });
            win.set_new_data(&NewPageViewModel {
                genres: Vec::new(),
                selected_genre_id: None,
                shelves: vec![make_shelf("new")],
                top_songs: Vec::new(),
                top_albums: make_discovery("top-alb"),
                top_playlists: Vec::new(),
                status_message: "1 section".into(),
            });
            win.set_radio_data(&RadioPageViewModel {
                signed_in: true,
                shelves: vec![make_shelf("radio")],
                status_message: "1 section".into(),
            });
            let albums = LibraryViewModel {
                tab: LibraryTab::Albums,
                signed_in: true,
                items: (0..20)
                    .map(|idx| SearchResultItem {
                        id: format!("l.alb.{idx}"),
                        kind: SearchResultKind::Album,
                        title: format!("Saved Album {idx}"),
                        subtitle: "Artist".to_string(),
                        artwork_url: None,
                        audio_traits: Vec::new(),
                        duration_ms: None,
                        preview_only: false,
                        track_row: None,
                    })
                    .collect(),
                total: Some(20),
                has_more: false,
                page_failed: false,
                status_message: "20 albums".into(),
            };
            win.set_library(&albums);
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::RecentlyAdded,
                ..albums.clone()
            });
            win.set_search_landing(&SearchLandingViewModel {
                categories: (0..20)
                    .map(|index| BrowseCategoryViewModel {
                        id: index.to_string(),
                        name: format!("Category {index}"),
                        artwork_url: None,
                        bg_color: None,
                        target: BrowseCategoryTargetUi::Grouping(index.to_string()),
                    })
                    .collect(),
                status_message: String::new(),
            });
            let measure_first_two = |container: &gtk::Widget, ref_widget: &gtk::Widget| {
                let first = container.first_child().expect("first square card");
                let second = first.next_sibling().expect("second square card");
                let art0 = first
                    .first_child()
                    .and_then(|box_w| box_w.first_child())
                    .expect("card artwork");
                let b0 = first.compute_bounds(ref_widget).unwrap();
                let b1 = second.compute_bounds(ref_widget).unwrap();
                let a0 = art0.compute_bounds(ref_widget).unwrap();
                let width = ref_widget.width() as f32;
                let right_edge = std::iter::successors(Some(first), WidgetExt::next_sibling)
                    .map(|card| card.first_child().unwrap().first_child().unwrap())
                    .map(|cover| cover.compute_bounds(ref_widget).unwrap())
                    .map(|bounds| bounds.x() + bounds.width())
                    .filter(|edge| *edge <= width)
                    .fold(0.0, f32::max);
                assert_eq!(a0.x(), TRACK_TABLE_CONTENT_MARGIN as f32);
                assert_eq!(width - right_edge, a0.x());
                assert!(b1.x() - b0.x() - a0.width() >= 22.0);
                (a0.width(), a0.height(), b0.width(), b1.x() - b0.x())
            };

            let allocate_content = |width: i32| {
                let _ = imp.content_stack.measure(gtk::Orientation::Horizontal, -1);
                let _ = imp.content_stack.measure(gtk::Orientation::Vertical, width);
                imp.content_stack.allocate(width, 800, -1, None);
                drain();
                let _ = imp.content_stack.measure(gtk::Orientation::Horizontal, -1);
                let _ = imp.content_stack.measure(gtk::Orientation::Vertical, width);
                imp.content_stack.allocate(width, 800, -1, None);
            };

            // Include both sides of the fifth column threshold and ultra-wide displays.
            const TILED: i32 = 1500 - SIDEBAR_WIDTH_PX;
            const DOCKED: i32 = 1707 - SIDEBAR_WIDTH_PX;
            for content_w in [
                500, 565, 612, 613, 760, 820, 844, 864, 1024, 1177, 1178, 1184, TILED, 1344,
                DOCKED, 1664, 1707, 2304, 3584,
            ] {
                win.navigate_to(SidebarPage::LibraryAlbums);
                allocate_content(content_w);
                let albums_metrics = measure_first_two(
                    imp.library_albums_grid.upcast_ref(),
                    imp.library_albums_scroll.upcast_ref(),
                );
                if matches!(content_w, 1033 | 1034) {
                    let grid = &*imp.library_albums_grid;
                    let fifth = std::iter::successors(grid.first_child(), WidgetExt::next_sibling)
                        .nth(4)
                        .unwrap();
                    let first = grid.first_child().unwrap().compute_bounds(grid).unwrap();
                    assert_eq!(
                        fifth.compute_bounds(grid).unwrap().y() == first.y(),
                        content_w == 1034
                    );
                }
                win.navigate_to(SidebarPage::LibraryRecentlyAdded);
                allocate_content(content_w);
                let recent = measure_first_two(
                    imp.library_recently_added_grid.upcast_ref(),
                    imp.library_recently_added_scroll.upcast_ref(),
                );
                assert_eq!(recent, albums_metrics);
                win.navigate_to(SidebarPage::Search);
                allocate_content(content_w);
                let grid = &*imp.search_categories_grid;
                assert!(grid.is_homogeneous());
                assert_eq!(grid.max_children_per_line(), 5);
                let first = grid.first_child().unwrap().compute_bounds(grid).unwrap();
                let row: Vec<_> =
                    std::iter::successors(grid.first_child(), WidgetExt::next_sibling)
                        .take_while(|cell| cell.compute_bounds(grid).unwrap().y() == first.y())
                        .map(|cell| {
                            let button = cell
                                .downcast::<gtk::FlowBoxChild>()
                                .unwrap()
                                .child()
                                .unwrap();
                            let overlay = button.first_child().unwrap();
                            overlay.compute_bounds(&*imp.content_stack).unwrap()
                        })
                        .collect();
                assert_eq!(row[0].x(), TRACK_TABLE_CONTENT_MARGIN as f32);
                let last = row.last().unwrap();
                assert_eq!(last.x() + last.width(), content_w as f32 - row[0].x());
                // Homogeneous FlowBox measures the row from the smaller cells,
                // then distributes any leftover pixels to its leading columns.
                assert_eq!(last.height(), (last.width() * 9.0 / 16.0).round());
                assert!(row.iter().all(|art| art.height() == last.height()
                    && (art.width() - last.width()).abs() <= 1.0));
                for pair in row.windows(2) {
                    assert_eq!(pair[1].x() - pair[0].bottom_right().x(), 28.0);
                }
                if content_w >= TILED {
                    assert_eq!(row.len(), 5, "content={content_w}");
                }
                assert!(
                    (albums_metrics.0 - albums_metrics.1).abs() <= 0.5,
                    "albums artwork must remain square at {content_w}px: {albums_metrics:?}"
                );

                for (name, page, shelf_box, scroll_ref) in [
                    (
                        "home",
                        SidebarPage::Home,
                        imp.home_shelves_box.upcast_ref::<gtk::Widget>(),
                        imp.home_scroll.upcast_ref::<gtk::Widget>(),
                    ),
                    (
                        "new",
                        SidebarPage::New,
                        imp.new_shelves_box.upcast_ref::<gtk::Widget>(),
                        imp.new_scroll.upcast_ref::<gtk::Widget>(),
                    ),
                    (
                        "radio",
                        SidebarPage::Radio,
                        imp.radio_shelves_box.upcast_ref::<gtk::Widget>(),
                        imp.radio_scroll.upcast_ref::<gtk::Widget>(),
                    ),
                ] {
                    win.navigate_to(page);
                    allocate_content(content_w);
                    let section = shelf_box.first_child().expect("shelf section");
                    let overlay = section
                        .last_child()
                        .and_downcast::<gtk::Overlay>()
                        .expect("shelf overlay");
                    let scroll = overlay
                        .child()
                        .and_downcast::<gtk::ScrolledWindow>()
                        .expect("shelf scroll");
                    let rail = scroll
                        .child()
                        .and_then(|vp| vp.first_child())
                        .expect("cover rail");
                    let adj = scroll.hadjustment();
                    let last = rail.last_child().unwrap().compute_bounds(&rail).unwrap();
                    assert!(adj.upper() > adj.page_size(), "{name} at {content_w}px");
                    assert_eq!(adj.upper(), f64::from(last.x() + last.width()));
                    let rail_metrics = measure_first_two(&rail, scroll_ref);
                    assert!(
                        (rail_metrics.0 - albums_metrics.0).abs() <= 1.0
                            && (rail_metrics.1 - albums_metrics.1).abs() <= 1.0
                            && (rail_metrics.2 - albums_metrics.2).abs() <= 1.0
                            && (rail_metrics.3 - albums_metrics.3).abs() <= 1.0,
                        "{name} square cards ({rail_metrics:?}) must match library albums ({albums_metrics:?}) at {content_w}px"
                    );
                }

                // Also verify New -> Top Albums rail matches Library Albums.
                win.navigate_to(SidebarPage::New);
                allocate_content(content_w);
                let top_albums_metrics = measure_first_two(
                    imp.new_top_albums_box.upcast_ref(),
                    imp.new_scroll.upcast_ref(),
                );
                assert!(
                    (top_albums_metrics.0 - albums_metrics.0).abs() <= 1.0
                        && (top_albums_metrics.3 - albums_metrics.3).abs() <= 1.0,
                    "new top albums rail ({top_albums_metrics:?}) must match library albums ({albums_metrics:?}) at {content_w}px"
                );

                win.present_artist_detail(&ArtistDetailViewModel {
                    id: "r.alpha".into(),
                    name: "Artist".into(),
                    library_albums: albums.items.clone(),
                    catalog_albums: albums.items.clone(),
                    singles: albums.items.clone(),
                    appears_on: albums.items.clone(),
                    ..Default::default()
                });
                allocate_content(content_w);
                for grid in [
                    &imp.artist_library_albums_grid,
                    &imp.artist_catalog_albums_grid,
                    &imp.artist_singles_grid,
                    &imp.artist_appears_on_grid,
                ] {
                    let artist_albums =
                        measure_first_two(grid.upcast_ref(), imp.content_stack.upcast_ref());
                    assert_eq!(artist_albums, albums_metrics);
                }
            }

            win.close();
        });
    }

    #[test]
    fn category_card_rim_stays_above_the_scrim_at_fractional_scale() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperCategoryRimTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let card = win.build_category_card_button(&BrowseCategoryViewModel {
                id: "pop".into(),
                name: "Pop".into(),
                artwork_url: None,
                bg_color: None,
                target: BrowseCategoryTargetUi::Grouping("100".into()),
            });
            let overlay = card.child().and_downcast::<gtk::Overlay>().unwrap();
            let frame = overlay
                .child()
                .and_downcast::<HesperArtworkFrame>()
                .unwrap();
            // The gradient cannot darken pure black, so only the rim can light the edges.
            let black = gdk::MemoryTexture::new(
                1,
                1,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_static(&[0, 0, 0, 255]),
                4,
            );
            frame.set_texture(Some(black.upcast_ref()));
            let host = gtk::Window::builder().child(&card).build();
            host.add_css_class("hesper-dark");
            host.present();
            card.allocate(272, 160, -1, None);
            assert_eq!((overlay.width(), overlay.height()), (256, 144));
            let snap = gtk::Snapshot::new();
            snap.scale(1.5, 1.5);
            card.snapshot_child(&overlay, &snap);
            let renderer = host.renderer().unwrap();
            let texture = renderer.render_texture(
                snap.to_node().unwrap(),
                Some(&gtk::graphene::Rect::new(0.0, 0.0, 384.0, 216.0)),
            );
            let mut buf = vec![0; 384 * 216 * 4];
            texture.download(&mut buf, 384 * 4);
            let pixel = |x: usize, y: usize| buf[(y * 384 + x) * 4];
            // 8% white over black yields 20/255. Allow for antialiasing on
            // the 18px device-radius arcs. The third pixel must be black.
            let edges = [
                pixel(192, 0),
                pixel(192, 215),
                pixel(0, 108),
                pixel(383, 108),
            ];
            let corners = [pixel(5, 5), pixel(378, 5), pixel(5, 210), pixel(378, 210)];
            let inside = [
                pixel(192, 2),
                pixel(192, 213),
                pixel(2, 108),
                pixel(381, 108),
            ];
            assert!(edges.iter().all(|c| (18..=22).contains(c)), "{edges:?}");
            assert!(corners.iter().all(|c| (14..=22).contains(c)), "{corners:?}");
            assert_eq!(inside, [0; 4]);

            // Hover must leave the 8px gutter outside the artwork transparent.
            card.set_state_flags(gtk::StateFlags::PRELIGHT, false);
            let hover = gtk::Snapshot::new();
            host.snapshot_child(&card, &hover);
            let hovered = renderer.render_texture(
                hover.to_node().unwrap(),
                Some(&gtk::graphene::Rect::new(0.0, 0.0, 272.0, 160.0)),
            );
            hovered.download(&mut buf, 272 * 4);
            assert_eq!(buf[(80 * 272 + 4) * 4 + 3], 0);
            host.close();
            win.close();
        });
    }

    #[test]
    fn search_page_aligns_bar_below_close_row_and_uses_cover_grid_cards() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperSearchParityTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let drain = || {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
            };

            assert!(!imp.search_submit_button.get_visible());
            assert_eq!(imp.search_entry.search_delay(), 320);

            win.navigate_to(SidebarPage::Search);
            win.set_search_landing(&SearchLandingViewModel {
                categories: vec![BrowseCategoryViewModel {
                    id: "cat1".into(),
                    name: "Pop".into(),
                    artwork_url: None,
                    bg_color: Some("e46689".into()),
                    target: BrowseCategoryTargetUi::Grouping("100".into()),
                }],
                status_message: String::new(),
            });
            imp.content_stack.allocate(1120, 760, -1, None);
            drain();

            let entry_b = imp
                .search_entry
                .compute_bounds(&*imp.content_stack)
                .unwrap();
            let heading_b = imp
                .search_categories_heading
                .compute_bounds(&*imp.content_stack)
                .unwrap();
            assert!(
                (entry_b.x() - heading_b.x()).abs() <= 0.5,
                "search entry x ({}) must align strictly with Browse Categories heading x ({})",
                entry_b.x(),
                heading_b.x()
            );
            assert!(
                entry_b.y() >= 48.0,
                "search bar y ({}) must sit cleanly below top window close button row",
                entry_b.y()
            );

            // Scope toggle must live inside the same horizontal search bar container (never an overlay),
            // keeping ultra-long typed queries strictly to the left of the segmented switch at both desktop and narrow tile widths.
            let search_bar = imp.search_entry.parent().expect("search_bar_box");
            assert!(search_bar.is::<gtk::Box>());
            let scope_box = imp.search_library.parent().expect("search_scope_switch");
            assert_eq!(scope_box.parent().as_ref(), Some(&search_bar));
            let long_query = "Extremely Long Apple Music Search Query That Must Never Overlap Or Hide Behind The Trailing Segmented Scope Switch 1234567890";
            imp.search_entry.set_text(long_query);
            for check_w in [1120, 500] {
                imp.content_stack.allocate(check_w, 760, -1, None);
                drain();
                let bar_bounds = search_bar.compute_bounds(&search_bar).unwrap();
                let entry_bounds = imp.search_entry.compute_bounds(&search_bar).unwrap();
                let scope_bounds = scope_box.compute_bounds(&search_bar).unwrap();
                assert!(
                    entry_bounds.width() >= 120.0,
                    "search_entry must retain usable width at {check_w}px, got {}",
                    entry_bounds.width()
                );
                assert!(
                    entry_bounds.x() + entry_bounds.width() <= scope_bounds.x() + 0.01,
                    "search_entry right edge ({}) must stay strictly left of scope switch ({}) at {check_w}px",
                    entry_bounds.x() + entry_bounds.width(),
                    scope_bounds.x()
                );
                let top_inset = scope_bounds.y() - bar_bounds.y();
                let bottom_inset = (bar_bounds.y() + bar_bounds.height())
                    - (scope_bounds.y() + scope_bounds.height());
                let right_inset = (bar_bounds.x() + bar_bounds.width())
                    - (scope_bounds.x() + scope_bounds.width());
                assert!(
                    (top_inset - bottom_inset).abs() <= 0.5
                        && (top_inset - right_inset).abs() <= 0.5,
                    "search scope switch insets at {check_w}px must be equal: top={top_inset} right={right_inset} bottom={bottom_inset}"
                );
                assert!(
                    (scope_bounds.center().y() - bar_bounds.center().y()).abs() <= 0.5,
                    "search scope switch must be vertically centered in search bar at {check_w}px"
                );
                assert!(
                    !scope_box.has_css_class("linked"),
                    "search_scope_switch must not carry linked class (avoids nested borders)"
                );
            }
            imp.content_stack.allocate(1120, 760, -1, None);
            drain();

            // Search results split Albums/Playlists/Artists into CoverGrid matching Library Albums card size.
            imp.search_entry.set_text("Result");
            win.set_search_results(&[
                SearchResultItem {
                    id: "101".into(),
                    kind: SearchResultKind::Song,
                    title: "Result Song".into(),
                    subtitle: "Artist".into(),
                    artwork_url: None,
                    audio_traits: vec![],
                    duration_ms: Some(180_000),
                    preview_only: false,
                    track_row: None,
                },
                SearchResultItem {
                    id: "201".into(),
                    kind: SearchResultKind::Album,
                    title: "Result Album".into(),
                    subtitle: "Artist".into(),
                    artwork_url: None,
                    audio_traits: vec![],
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                },
            ]);
            imp.content_stack.allocate(1120, 760, -1, None);
            drain();

            let list = find_search_widget::<gtk::ListBox>(&*imp.search_results_cards_box).unwrap();
            let songs = list.compute_bounds(&*imp.content_stack).unwrap();
            assert_eq!(songs.x(), TRACK_TABLE_CONTENT_MARGIN as f32);
            assert_eq!(1120.0 - songs.x() - songs.width(), songs.x());
            assert!(!list.has_css_class("boxed-list"));
            let row = list.row_at_index(0).unwrap();
            let header = row.first_child().unwrap();
            let bounds = header.compute_bounds(&row).unwrap();
            assert_eq!(bounds.x(), 0.0);
            assert_eq!(bounds.width(), songs.width());
            let lead = header.first_child().unwrap().first_child().unwrap();
            let lead_bounds = lead.compute_bounds(&row).unwrap();
            assert_eq!(lead_bounds.x() - bounds.x(), 6.0);
            assert_eq!(lead_bounds.y() - bounds.y(), 6.0);
            assert_eq!(bounds.height() - lead_bounds.height(), 12.0);
            let mut child = imp.search_entry.first_child();
            while let Some(part) = child {
                child = part.next_sibling();
                if part.should_layout() {
                    let part = part.compute_bounds(&*imp.search_entry).unwrap();
                    assert_eq!(part.center().y(), entry_b.height() / 2.0);
                }
            }
            let search_grid = find_search_widget::<CoverRail>(&*imp.search_results_cards_box)
                .expect("album rail");
            let search_card = search_grid
                .first_child()
                .and_downcast::<gtk::Button>()
                .expect("Search result album card");
            let search_card_b = search_card.compute_bounds(&*imp.content_stack).unwrap();

            // Compare against Library Albums CoverGrid at the exact same 1120px content width.
            win.set_signed_in(true);
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Albums,
                signed_in: true,
                items: vec![SearchResultItem {
                    id: "l.alb1".into(),
                    kind: SearchResultKind::Album,
                    title: "Lib Album".into(),
                    subtitle: "Artist".into(),
                    artwork_url: None,
                    audio_traits: vec![],
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                }],
                total: Some(1),
                has_more: false,
                page_failed: false,
                status_message: String::new(),
            });
            win.navigate_to(SidebarPage::LibraryAlbums);
            imp.content_stack.allocate(1120, 760, -1, None);
            drain();

            let lib_card = imp
                .library_albums_grid
                .first_child()
                .and_downcast::<gtk::Button>()
                .expect("Library album card");
            let lib_card_b = lib_card.compute_bounds(&*imp.content_stack).unwrap();
            assert!(
                (search_card_b.width() - lib_card_b.width()).abs() <= 1.0,
                "Search result card width ({}) must match Library Albums card width ({})",
                search_card_b.width(),
                lib_card_b.width()
            );

            win.close();
        });
    }

    #[test]
    fn new_wide_hero_scrolls_with_square_artwork_height_and_gaps() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperWideHeroAlignTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let drain = || {
                while glib::MainContext::default().pending() {
                    glib::MainContext::default().iteration(false);
                }
            };

            let make_wide = |idx: usize, has_wide: bool| DiscoveryCardItem {
                id: format!("w-{idx}"),
                kind: DiscoveryCardKind::Album,
                title: format!("Featured Release {idx} With A Long Title To Exercise Ellipsis"),
                subtitle: "Editorial Spotlight".into(),
                artwork_url: None,
                is_library: false,
                has_portrait_artwork: false,
                has_wide_artwork: has_wide,
            };
            let make_sq = |idx: usize| DiscoveryCardItem {
                id: format!("a-{idx}"),
                kind: DiscoveryCardKind::Album,
                title: format!("Top Album {idx}"),
                subtitle: "Artist".into(),
                artwork_url: None,
                is_library: false,
                has_portrait_artwork: false,
                has_wide_artwork: false,
            };
            win.set_new_data(&NewPageViewModel {
                selected_genre_id: None,
                genres: Vec::new(),
                shelves: vec![DiscoveryShelfViewModel {
                    id: "ed-1".into(),
                    title: "Featured".into(),
                    is_hero: true,
                    is_wide_hero: true,
                    items: (0..6).map(|i| make_wide(i, i % 2 == 0)).collect(),
                }],
                top_songs: Vec::new(),
                top_albums: (0..12).map(make_sq).collect(),
                top_playlists: Vec::new(),
                status_message: "ok".into(),
            });
            win.navigate_to(SidebarPage::New);
            win.present();

            let wide_rail = imp
                .new_shelves_box
                .first_child()
                .and_downcast::<gtk::Box>()
                .and_then(|s| s.last_child())
                .and_downcast::<gtk::Overlay>()
                .and_then(|ov| ov.child())
                .and_downcast::<gtk::ScrolledWindow>()
                .and_then(|sc| sc.child().and_downcast::<gtk::Viewport>())
                .and_then(|vp| vp.child())
                .and_downcast::<CoverRail>()
                .expect("wide hero CoverRail");
            let sq_rail = &*imp.new_top_albums_box;
            let content = &*imp.content_stack;

            const TILED: i32 = 1500 - SIDEBAR_WIDTH_PX;
            const DOCKED: i32 = 1707 - SIDEBAR_WIDTH_PX;
            for content_w in [500, 760, 864, 1024, TILED, 1344, DOCKED, 1664] {
                drain();
                imp.new_scroll.hadjustment().set_value(0.0);
                content.allocate(content_w, 800, -1, None);
                content.allocate(content_w, 800, -1, None);

                let artwork = |rail: &CoverRail| {
                    std::iter::successors(rail.first_child(), WidgetExt::next_sibling)
                        .map(|card| {
                            assert!(card.has_css_class("hesper-cover-card"));
                            card.first_child().unwrap().first_child().unwrap()
                        })
                        .collect::<Vec<_>>()
                };
                let wide = artwork(&wide_rail);
                let square = artwork(sq_rail);
                let bounds = |w: &gtk::Widget| w.compute_bounds(content).unwrap();
                let gap = |pair: &[gtk::Widget]| {
                    bounds(&pair[1]).x() - bounds(&pair[0]).bottom_right().x()
                };
                let side = square[0].height();
                assert_eq!(bounds(&wide[0]).x(), TRACK_TABLE_CONTENT_MARGIN as f32);
                assert_eq!(bounds(&wide[0]).x(), bounds(&square[0]).x());
                for art in &wide {
                    assert_eq!(art.height(), side, "content={content_w}");
                    assert_eq!(art.width(), (side * 68 + 19) / 39);
                }
                for (a, b) in wide.windows(2).zip(square.windows(2)) {
                    assert_eq!(gap(a), gap(b), "content={content_w}");
                }
                let banner = wide[1].first_child().unwrap();
                let thumb = banner.first_child().unwrap().first_child().unwrap();
                assert_eq!(thumb.width(), thumb.height());
                assert!(thumb.height() <= banner.height());

                let viewport = wide_rail.parent().and_downcast::<gtk::Viewport>().unwrap();
                let adj = viewport.hadjustment().unwrap();
                assert!(adj.upper() > adj.page_size());
                if content_w == DOCKED {
                    let right = bounds(viewport.upcast_ref()).bottom_right().x();
                    assert!(wide.iter().any(|art| {
                        let b = bounds(art);
                        b.x() < right && b.bottom_right().x() > right
                    }));
                    assert_eq!(
                        f64::from(bounds(wide.last().unwrap()).bottom_right().x() + 8.0 - right),
                        adj.upper() - adj.page_size()
                    );
                }
            }
            win.close();
        });
    }

    #[test]
    fn settings_follow_resolved_stream_decoder_device_and_output_changes() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperOutputDetailsTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let rows = win.imp().settings_page.imp();
            let mut snapshot = PlaybackSnapshot {
                state: PlaybackState::Playing,
                current_track: Some(am_core::TrackMetadata {
                    track_id: "song".into(),
                    title: "Title".into(),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    codec: "alac".into(),
                    sample_rate_hz: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    duration_ms: 180_000,
                }),
                badge: BitPerfectBadge::BitPerfect {
                    rate_hz: 96_000,
                    bit_depth: 24,
                },
                route_mode: OutputRouteMode::PcmBitPerfect,
                active_sink_name: "USB DAC & Headphones".into(),
                ..Default::default()
            };
            win.bind_playback_snapshot(&snapshot);
            let stream = || rows.current_stream_row.subtitle().unwrap();
            let status = || rows.current_output_status_row.subtitle().unwrap();
            assert_eq!(stream(), "ALAC 24-bit / 96 kHz");
            assert_eq!(
                rows.current_output_device_row.subtitle().unwrap(),
                crate::format_offset_sink_subtitle(
                    "USB DAC & Headphones",
                    OutputRouteMode::PcmBitPerfect
                )
            );
            let details = crate::describe_badge(&snapshot.badge);
            assert!(status().contains(&details.headline));
            assert!(status().contains(&details.explanation));

            win.set_track_quality_state(Some(&crate::TrackQualityState {
                track_id: "song".into(),
                stream_description: "Hi-Res ALAC 24-bit / 96 kHz".into(),
                ..Default::default()
            }));
            assert_eq!(stream(), "Hi-Res ALAC 24-bit / 96 kHz");
            let track = snapshot.current_track.as_mut().unwrap();
            track.track_id = "local".into();
            track.codec = "flac".into();
            snapshot.active_sink_name.clear();
            snapshot.route_mode = OutputRouteMode::PcmStandard;
            win.bind_playback_snapshot(&snapshot);
            assert_eq!(stream(), "FLAC 24-bit / 96 kHz");
            assert_eq!(
                rows.current_output_device_row.subtitle().unwrap(),
                crate::format_offset_sink_subtitle("", OutputRouteMode::PcmStandard)
            );

            let error = am_core::PlaybackError::AudioFailure("DAC <unavailable> & offline".into());
            snapshot.state = PlaybackState::Error(error.clone());
            win.bind_playback_snapshot(&snapshot);
            let details = crate::describe_playback_error(&error);
            assert!(status().contains(&details.headline));
            assert!(status().contains(&details.explanation));
            win.bind_playback_snapshot(&PlaybackSnapshot::default());
            assert_eq!(stream(), "—");
            assert!(status().contains(am_core::tr("Audio Output Idle")));
            win.close();
        });
    }

    #[test]
    fn window_syncs_atmos_quality_state_to_player_bar_and_lyrics_page() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperWindowAtmosSyncTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let snap = PlaybackSnapshot {
                state: PlaybackState::Playing,
                current_track: Some(am_core::TrackMetadata {
                    track_id: "win-atmos".into(),
                    title: "Atmos Track".into(),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    codec: "UNKNOWN".into(),
                    sample_rate_hz: 0,
                    bit_depth: 0,
                    channels: 0,
                    duration_ms: 210_000,
                }),
                badge: BitPerfectBadge::Inactive,
                ..Default::default()
            };
            win.bind_playback_snapshot(&snap);
            win.set_track_quality_state(Some(&crate::TrackQualityState {
                track_id: "win-atmos".into(),
                options: vec![crate::TrackQualityOption {
                    tier: am_core::AudioQualityPriority::DolbyAtmos,
                    available: true,
                    active: true,
                    detail: Some("Dolby Atmos".into()),
                }],
                ..Default::default()
            }));
            assert_eq!(imp.player_bar.compact_badge_text(), "Atmos");
            assert_eq!(imp.lyrics_page.quality_badge_text(), "Atmos");
            win.close();
        });
    }
}
