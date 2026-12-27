use std::fmt;
use std::path::PathBuf;

use super::{OutputRouteMode, RepeatMode, SearchRequest};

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
    pub motion_artwork_url: Option<String>,
    pub logo_url: Option<String>,
    pub avatar_only: bool,
    pub id: String,
    pub catalog_id: Option<String>,
    pub name: String,
    pub genre: String,
    pub artwork_url: Option<String>,
    pub artwork_focal_y_permille: Option<u16>,
    pub motion_focal_y_permille: Option<u16>,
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
    pub(super) fn open(&self, title: &str) -> UiAction {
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
    pub(super) fn label<'a>(&'a self, fallback: &'a str) -> &'a str {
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
    pub motion_artwork_url: Option<String>,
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

/// 发现页卡片资源类型（对齐 Apple Music 纯音频目录、直播与点播电台）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryCardKind {
    Song,
    Album,
    Playlist,
    Artist,
    Station,
    Browse(BrowseCategoryTargetUi),
    RadioEpisode(Option<String>),
    AppleMusic(String),
}

/// 发现页货架（Home / New / Radio / Drilldown）卡片视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryCardItem {
    pub badge: Option<String>,
    pub station_url: Option<String>,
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

/// 搜索类别、广播房间及节目的下钻目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseCategoryTargetUi {
    Room(String),
    RadioShow(String),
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

/// 广播（Radio — 直播与点播）视图模型。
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

/// 搜索类别与广播下钻详情页视图模型。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrowseDrilldownViewModel {
    pub title: String,
    pub subtitle: String,
    pub hero_artwork_url: Option<String>,
    pub hero_artwork_size: Option<(u32, u32)>,
    pub description: Option<String>,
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
        url: Option<String>,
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
    OpenRadioEpisode {
        title: String,
        url: Option<String>,
    },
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
    SetMotionArtwork(bool),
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
            Self::CopyStationLink { station_id, .. } => f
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
            Self::OpenRadioEpisode { .. } => f.write_str("OpenRadioEpisode"),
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
            Self::SetMotionArtwork(v) => f.debug_tuple("SetMotionArtwork").field(v).finish(),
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
    pub(super) items: Vec<SearchResultItem>,
    pub(super) summary: String,
}
