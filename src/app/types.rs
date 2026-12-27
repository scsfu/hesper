use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "online")]
use am_api::amp::{
    AmpError, CatalogSearchResults, CatalogSong, HomePageData, NewPageData, RadioPageData,
    SearchLandingData,
};
use am_audio::{LocalPlaybackEngine, TrackEndReason};
use am_core::{
    AudioClockReader, OutputRouteMode, PlaybackControlState, PlaybackError, PlaybackSnapshot,
    QueueEntryOrigin, QueueTrackId, RepeatMode, SessionTrack, TrackMetadata,
};
use am_lyrics::ParsedLyrics;
use am_ui::window::TrackCreditsUpdate;
use am_ui::{
    ArtistDetailViewModel, AuthStatus, BrowseCategoryTargetUi, BrowseDrilldownViewModel,
    CollectionViewModel, DiscoveryCardItem, EntityRatingKind, HesperWindow, HomePageViewModel,
    LibraryTab, LibraryViewModel, NewPageViewModel, OffsetState, PalettePair, RadioPageViewModel,
    SearchLandingViewModel, SearchPage, SearchRequest, SearchResultItem, SearchResultKind,
    SidebarPage, SidebarPlaylistItem, TrackCredits, TrackListItem, TrackQualityState,
    WrapperHealth,
};

use crate::mpris::{MprisUiControl, MprisUpdate, run_mpris_service};

use super::artwork::DetailArtwork;
use super::cache::DetailExtras;
#[cfg(feature = "online")]
use super::cache::{DetailKey, ReadyDetail};
use super::run_backend_coordinator;

/// 桌面曲目元数据抽象（统一线上 `CatalogSong` 与编译无 `online` feature 时的占位结构）。
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct QueueTrack {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) artist: String,
    pub(super) album: String,
    #[cfg(feature = "online")]
    pub(super) album_id: Option<String>,
    pub(super) duration_ms: u64,
    pub(super) artwork_url: Option<String>,
    audio_traits: Vec<String>,
    pub(super) restored_from_disk: bool,
    #[cfg(feature = "online")]
    pub(super) preview_url: Option<String>,
}

impl QueueTrackId for QueueTrack {
    fn track_id(&self) -> &str {
        &self.id
    }
}

impl QueueTrack {
    #[cfg(feature = "online")]
    pub(super) fn live(id: String, title: String, artwork_url: Option<String>) -> Self {
        Self {
            id,
            title,
            artist: String::new(),
            album: String::new(),
            album_id: None,
            duration_ms: 0,
            artwork_url,
            audio_traits: Vec::new(),
            restored_from_disk: false,
            preview_url: None,
        }
    }

    #[cfg(feature = "online")]
    pub(super) fn from_catalog_song(song: &CatalogSong) -> Self {
        Self {
            id: song.id.clone(),
            title: song.name.clone(),
            artist: song.artist_name.clone(),
            album: song.album_name.clone(),
            album_id: song.album_id.clone(),
            duration_ms: song.duration_ms,
            artwork_url: song.artwork_url.clone(),
            audio_traits: song.audio_traits.clone(),
            restored_from_disk: false,
            preview_url: song.previews.first().map(|p| p.url.clone()),
        }
    }

    pub(super) fn from_session(track: SessionTrack) -> Self {
        Self {
            id: track.id,
            title: track.title,
            artist: track.artist,
            album: track.album,
            #[cfg(feature = "online")]
            album_id: None,
            duration_ms: track.duration_ms,
            artwork_url: track.artwork_url,
            audio_traits: track.audio_traits,
            restored_from_disk: true,
            #[cfg(feature = "online")]
            preview_url: None,
        }
    }

    pub(super) fn to_session(&self, origin: QueueEntryOrigin) -> SessionTrack {
        SessionTrack {
            id: self.id.clone(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            duration_ms: self.duration_ms,
            artwork_url: self
                .artwork_url
                .as_deref()
                .filter(|url| url.starts_with("https://") && !url.contains('@'))
                .map(|url| url.split(['?', '#']).next().unwrap_or(url).to_owned()),
            audio_traits: self.audio_traits.clone(),
            origin,
        }
    }

    pub(super) fn to_metadata(&self) -> TrackMetadata {
        TrackMetadata {
            track_id: self.id.clone(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            codec: self.codec_display(),
            sample_rate_hz: self.estimated_rate_hz(),
            bit_depth: self.estimated_bit_depth(),
            channels: 0,
            duration_ms: self.duration_ms,
        }
    }

    pub(super) fn codec_display(&self) -> String {
        if am_core::is_live_track_id(&self.id) {
            return "LIVE".into();
        }
        if self
            .audio_traits
            .iter()
            .any(|t| t == "hi-res-lossless" || t == "lossless")
        {
            "ALAC".to_string()
        } else if self.audio_traits.iter().any(|t| t == "spatial") {
            "AAC/Spatial".to_string()
        } else {
            "AAC".to_string()
        }
    }

    pub(super) fn estimated_rate_hz(&self) -> u32 {
        if self.audio_traits.iter().any(|t| t == "hi-res-lossless") {
            96_000
        } else if self.audio_traits.iter().any(|t| t == "lossless") {
            44_100
        } else {
            0
        }
    }

    pub(super) fn estimated_bit_depth(&self) -> u8 {
        if self.audio_traits.iter().any(|t| t == "hi-res-lossless") {
            24
        } else {
            16
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SleepTimerMode {
    Off,
    Minutes(u64),
    EndOfTrack,
}

/// GLib UI 主线程发往 Tokio 后台协调器的业务消息。
#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) enum BackendAction {
    SearchSubmitted(SearchRequest),
    OpenSearchResult(SearchResultItem),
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
    #[cfg(feature = "online")]
    LibraryArtistIdentityReady {
        id: String,
        request: u64,
        catalog_id: Option<String>,
        favorite: bool,
    },
    PlayLibraryArtist {
        name: String,
        albums: Vec<String>,
        shuffle: bool,
    },
    #[cfg(feature = "online")]
    LibraryArtistPlaybackReady {
        request: u64,
        session: u64,
        name: String,
        shuffle: bool,
        tracks: Vec<CatalogSong>,
        start_index: Option<usize>,
        saved_albums: bool,
    },
    LoadDetail {
        target: DetailTarget,
        request: Option<u64>,
    },
    SetAlbumMembership {
        album_id: String,
        in_library: bool,
    },
    ToggleArtistFavorite {
        artist_id: String,
        favorite: bool,
        account_epoch: u64,
    },
    RefreshSidebarPlaylists,
    LoadArtistTopSongs {
        artist_id: String,
        artist_name: String,
        catalog_id: String,
        request: u64,
    },
    #[cfg(feature = "online")]
    ArtistTopSongsReady {
        artist_id: String,
        request: u64,
        result: Result<am_api::amp::ArtistSongPage, AmpError>,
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
    PlayTrack {
        track_id: String,
    },
    EnqueueTrack {
        track_id: String,
        next: bool,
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
        auth_generation: u64,
    },
    CreatePlaylistAndAdd {
        name: String,
        description: String,
        source_collection_id: String,
        is_playlist: bool,
        auth_generation: u64,
    },
    CreatePlaylistWithTracks {
        name: String,
        description: String,
        track_ids: Vec<String>,
        auth_generation: u64,
    },
    RemoveTrackFromPlaylist {
        playlist_id: String,
        track_id: String,
        position: usize,
        auth_generation: u64,
    },
    #[cfg(feature = "online")]
    CollectionContextActionReady {
        collection: Arc<am_api::amp::CatalogCollection>,
        op: CollectionContextOp,
        auth_generation: u64,
    },
    AddPlaylistToLibrary {
        playlist_id: String,
        auth_generation: u64,
    },
    RemovePlaylistFromLibrary {
        playlist_id: String,
        auth_generation: u64,
    },
    SavePlaylistEdits {
        playlist_id: String,
        name: String,
        description: String,
        auth_generation: u64,
    },
    PlaylistEditCommitted {
        playlist_id: String,
        name: String,
        description: String,
        auth_generation: u64,
    },
    DeletePlaylist {
        playlist_id: String,
        auth_generation: u64,
    },
    PlaylistDeleteCommitted {
        playlist_id: String,
        deleted: bool,
        auth_generation: u64,
    },
    PlaylistAddedToLibrary {
        auth_generation: u64,
    },
    PlaylistLibraryMutationFailed {
        message: String,
        auth_generation: u64,
    },
    PlaylistTracksMutationCommitted {
        playlist_id: String,
        auth_generation: u64,
    },
    PlaylistRemovalFailed {
        playlist_id: String,
        auth_generation: u64,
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
        account_epoch: u64,
        auth_generation: u64,
    },
    LoadArtistFavorite {
        artist_id: String,
        catalog_id: Option<String>,
        account_epoch: u64,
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
    #[cfg(feature = "online")]
    LoadMotion(super::artwork::MotionJob),
    RequestArtworkThumbnail {
        url: String,
        target_px: u32,
    },
    SetTrackFavorite {
        track_id: String,
        favorite: bool,
        rating_op_seq: u64,
        prev_favorite: bool,
        prev_disliked: bool,
    },
    SetTrackDisliked {
        track_id: String,
        disliked: bool,
        rating_op_seq: u64,
        prev_favorite: bool,
        prev_disliked: bool,
    },
    SetTrackFavoriteFromList {
        track_id: String,
        favorite: bool,
        revision: u64,
        session: Option<(u64, u64, bool)>,
    },
    SyncTrackRows {
        ids: Vec<String>,
        sync_favorites: bool,
        revision: u64,
        account_epoch: u64,
    },
    AddTrackToLibrary {
        track_id: String,
    },
    RemoveTrackFromLibrary {
        track_id: String,
        library_id: String,
    },
    RequestAddTrackToPlaylist {
        track_id: String,
    },
    ConfirmAddTrackToPlaylist {
        track_id: String,
        playlist_id: String,
        playlist_name: String,
        auth_generation: u64,
    },
    CopyTrackLink {
        track_id: String,
    },
    CreateTrackStation {
        track_id: String,
    },
    SetSleepTimer(SleepTimerMode),
    ResumeOrStartQueue,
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
    ImportCustomHrtf(PathBuf),
    ResetCustomHrtf,
    ImportCustomSpeakerLayout(PathBuf),
    ResetCustomSpeakerLayout,
    SetHdmiPassthroughEnabled(bool),
    SetLanguage(am_core::AppLanguage),
    RefreshCacheStats,
    ClearDiskCache,
    RotateDeviceId,
    Shutdown(Option<&'static str>),
}

#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) enum DetailTarget {
    Item {
        item: Box<SearchResultItem>,
        library: bool,
        page: SidebarPage,
    },
    TrackRelated {
        track_id: String,
        kind: SearchResultKind,
        title: String,
        artist: String,
    },
    Favorites,
}

pub(super) fn detail_item(
    id: String,
    kind: SearchResultKind,
    title: String,
    subtitle: String,
) -> SearchResultItem {
    SearchResultItem {
        id,
        kind,
        title,
        subtitle,
        artwork_url: None,
        audio_traits: Vec::new(),
        duration_ms: None,
        preview_only: false,
        track_row: None,
    }
}

#[cfg(feature = "online")]
pub(super) fn apple_music_embed_iframe(public_url: &str, is_song: bool) -> String {
    let src = public_url.replacen(
        "https://music.apple.com/",
        "https://embed.music.apple.com/",
        1,
    );
    let height = if is_song { "150" } else { "450" };
    format!(
        "<iframe allow=\"autoplay *; encrypted-media *;\" frameborder=\"0\" height=\"{height}\" style=\"width:100%;max-width:660px;overflow:hidden;background:transparent;\" sandbox=\"allow-forms allow-popups allow-same-origin allow-scripts allow-storage-access-by-user-activation allow-top-navigation-by-user-activation\" src=\"{src}\"></iframe>"
    )
}

#[cfg(all(test, feature = "online"))]
mod apple_music_embed_tests {
    use super::apple_music_embed_iframe;

    #[test]
    fn matches_current_apple_music_iframe_attributes_and_dimensions() {
        let track =
            apple_music_embed_iframe("https://music.apple.com/us/song/example/123456", true);
        assert!(track.contains("height=\"150\""));
        assert!(track.contains("src=\"https://embed.music.apple.com/us/song/example/123456\""));
        assert!(track.contains("allow=\"autoplay *; encrypted-media *;\""));
        assert!(track.contains("allow-storage-access-by-user-activation"));
        assert!(track.ends_with("</iframe>"));

        let playlist = apple_music_embed_iframe(
            "https://music.apple.com/us/playlist/example/pl.abc123",
            false,
        );
        assert!(playlist.contains("height=\"450\""));
        assert!(playlist.contains("background:transparent;"));
    }
}

pub(super) fn open_detail(
    win: &HesperWindow,
    backend: &async_channel::Sender<BackendAction>,
    state: &std::cell::RefCell<UiBridgeState>,
    target: DetailTarget,
    preview: Option<&SearchResultItem>,
) {
    let (item, page) = match &target {
        DetailTarget::Item { item, page, .. } => (item.as_ref(), page.clone()),
        DetailTarget::Favorites => (
            preview.expect("favorite songs preview"),
            SidebarPage::PlaylistsFavorites,
        ),
        DetailTarget::TrackRelated { .. } => (
            preview.expect("related detail preview"),
            SidebarPage::Collection,
        ),
    };
    let page = if item.kind == SearchResultKind::Artist {
        SidebarPage::Artist
    } else {
        page
    };
    let request = win.begin_detail_navigation(&page);
    win.present_detail_loading(item, page.clone());
    win.remember_detail_navigation(request);
    let mut state = state.borrow_mut();
    state
        .detail_history
        .retain(|id, _| win.has_detail_history(*id));
    state
        .detail_history
        .insert(request, (target.clone(), item.clone(), page));
    let _ = backend.try_send(BackendAction::LoadDetail {
        target,
        request: Some(request),
    });
}

/// 资料库专辑的目录元数据可能在曲目首屏之后才到达。
pub(super) struct AlbumUpdate {
    pub(super) in_library: bool,
    pub(super) artwork_url: Option<String>,
    pub(super) motion_artwork_url: Option<String>,
}

#[cfg(feature = "online")]
impl AlbumUpdate {
    pub(super) fn from_collection(collection: &am_api::amp::CatalogCollection) -> Option<Self> {
        let album = collection.album.as_ref()?;
        Some(Self {
            in_library: album.in_library,
            artwork_url: collection.artwork_url.clone(),
            motion_artwork_url: album.motion_artwork_url.clone(),
        })
    }
}

/// Tokio 后台发往 GLib UI 主线程的状态更新消息。
#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) enum UiUpdate {
    PlaybackSnapshot(PlaybackSnapshot),
    TrackSelected {
        session_id: u64,
        track_id: String,
        duration_ms: u64,
        seek_ms: u64,
        reuse_visuals: bool,
    },
    SearchResults {
        request_id: [u8; 16],
        result: Result<Box<SearchPage>, String>,
    },
    LibraryLoaded(LibraryViewModel),
    LibraryArtistLoaded {
        request: u64,
        identity: Option<(Option<String>, bool)>,
        albums: Option<Result<Vec<SearchResultItem>, String>>,
    },
    #[cfg(feature = "online")]
    ResetLibraryArtists,
    SidebarPlaylistsLoaded(Vec<SidebarPlaylistItem>),
    CollectionLoaded {
        request: u64,
        vm: CollectionViewModel,
        target_page: SidebarPage,
        extras: Arc<DetailExtras>,
    },
    CollectionTracksAppended {
        request: u64,
        collection_id: String,
        start_index: usize,
        tracks: Vec<TrackListItem>,
        extras: Arc<DetailExtras>,
        album: Option<AlbumUpdate>,
    },
    PlaylistEditCompleted {
        playlist_id: String,
        name: String,
        description: String,
    },
    PlaylistDeleteCompleted {
        playlist_id: String,
    },
    FavoriteSongsEmpty(u64),
    ArtistDetailLoaded {
        request: u64,
        detail: ArtistDetailViewModel,
        extras: Arc<DetailExtras>,
    },
    ArtistTopSongsLoaded {
        artist_id: String,
        request: u64,
        start: usize,
        has_more: bool,
        result: Result<Vec<TrackListItem>, Option<String>>,
    },
    DetailFailed {
        request: u64,
        message: String,
    },
    HomeLoaded(HomePageViewModel),
    NewLoaded(NewPageViewModel),
    RadioLoaded(RadioPageViewModel),
    SearchLandingLoaded(SearchLandingViewModel),
    BrowseDrilldownLoaded(BrowseDrilldownViewModel),
    SignedInChanged {
        signed_in: bool,
        auth_generation: u64,
    },
    SyncDefaultStartupPage {
        signed_in: bool,
    },
    QueueUpdated {
        tracks: Vec<TrackListItem>,
        source_header: Option<String>,
    },
    HistoryUpdated(Vec<TrackListItem>),
    PlaybackControls(PlaybackControlState),
    LyricsLoaded {
        session_id: u64,
        track_id: String,
        lyrics: Option<Arc<ParsedLyrics>>,
    },
    ArtworkLoaded {
        session_id: u64,
        track_id: String,
        bytes: Vec<u8>,
        palette_pair: PalettePair,
        mesh: Option<am_lyrics::CoverMesh>,
    },
    ArtworkCleared {
        session_id: u64,
        track_id: String,
    },
    ThumbnailDecoded(DetailArtwork),
    ThumbnailFailed {
        url: String,
        target_px: u32,
    },
    AuthStatus(AuthStatus),
    WrapperHealth(WrapperHealth),
    DeviceOffset(OffsetState),
    DeviceId(String),
    InitialSettings {
        strict: bool,
        volume: f32,
        idle_inhibit: bool,
        startup_page_key: String,
        signed_in: bool,
        controls: PlaybackControlState,
        lyrics_blend_plus_lighter: bool,
        fluid: am_core::FluidSettings,
        motion_artwork: bool,
        long_title_scroll: bool,
        lyrics_show_translations: bool,
        audio_quality_priority: am_core::AudioQualityPriority,
        atmos_output_mode: am_core::AtmosOutputMode,
        custom_hrtf_name: Option<String>,
        custom_speaker_layout_name: Option<String>,
        hdmi_passthrough_enabled: bool,
        hdmi_passthrough_supported: bool,
        orender_ready: bool,
        language: am_core::AppLanguage,
        pinned_playlist_ids: Vec<String>,
        pinned_artist_ids: Vec<String>,
        pinned_album_ids: Vec<String>,
        pinned_song_ids: Vec<String>,
    },
    IdleInhibitEnabled(bool),
    AtmosPreferences {
        audio_quality_priority: am_core::AudioQualityPriority,
        hdmi_passthrough_enabled: bool,
    },
    AtmosOutputConfig {
        mode: am_core::AtmosOutputMode,
        custom_hrtf_name: Option<String>,
        custom_speaker_layout_name: Option<String>,
    },
    TrackQualityState(Option<TrackQualityState>),
    HdmiPassthroughSupported(bool),
    PinnedPlaylists(Vec<String>),
    PinnedArtists(Vec<String>),
    PinnedAlbums(Vec<String>),
    PinnedSongs(Vec<String>),
    CollectionFavoriteChanged {
        id: String,
        favorite: bool,
    },
    Language(am_core::AppLanguage),
    LyricsBlendPlusLighter(bool),
    LongTitleScroll(bool),
    LyricsShowTranslations(bool),
    CacheCleared,
    CacheSummary {
        summary: String,
        can_clear: bool,
    },
    TrackRatingLoaded {
        session_id: u64,
        track_id: String,
        rating_op_seq: Option<u64>,
        favorite: bool,
        disliked: bool,
    },
    TrackRowsSynced {
        favorites: Vec<(String, bool)>,
        library_ids: Vec<(String, Option<String>)>,
        revision: u64,
        account_epoch: u64,
    },
    ListFavoriteChanged {
        track_id: String,
        favorite: bool,
        revision: u64,
        session: Option<(u64, u64, bool)>,
    },
    /// The catalog write succeeded; a library identifier may arrive later.
    CatalogItemAdded {
        kind: SearchResultKind,
        id: String,
        auth_generation: u64,
    },
    TrackLibraryChanged {
        track_id: String,
        library_id: Option<String>,
    },
    AlbumMembershipChanged {
        album_id: String,
        in_library: bool,
    },
    ArtistFavoriteChanged {
        artist_id: String,
        favorite: bool,
        account_epoch: u64,
    },
    ArtistFavoriteLoaded {
        artist_id: String,
        catalog_id: Option<String>,
        favorite: Option<bool>,
        account_epoch: u64,
    },
    CopyTextToClipboard {
        text: String,
        toast: String,
    },
    ShowTrackCredits {
        basic: TrackCredits,
        pending: Option<async_channel::Receiver<TrackCreditsUpdate>>,
    },
    ShowPlaylistPicker {
        track_id: String,
        track_title: String,
        playlists: Vec<(String, String)>,
        auth_generation: u64,
    },
    SleepTimerStatus {
        label: Option<String>,
    },
    RaiseWindow,
    QuitApp,
    Toast(String),
    Status(String),
}

pub(super) enum PlaybackWorkerOutcome {
    Started(QueueTrack),
    Finished {
        session_id: u64,
        result: Result<TrackEndReason, PlaybackError>,
    },
}

#[derive(Default)]
pub(super) struct UiBridgeState {
    pub(super) active_session_id: u64,
    visuals_session_id: u64,
    pub(super) active_track_id: Option<String>,
    pub(super) active_duration_ms: u64,
    pub(super) active_track_favorite: bool,
    pub(super) active_track_disliked: bool,
    pub(super) rating_op_seq: u64,
    row_revision: u64,
    pub(super) account_epoch: u64,
    pub(super) auth_generation: u64,
    pub(super) row_favorite_revisions: HashMap<String, u64>,
    pub(super) row_library_revisions: HashMap<String, u64>,
    pub(super) artist_favorite_changes: HashMap<String, bool>,
    pub(super) detail_history: HashMap<u64, (DetailTarget, SearchResultItem, SidebarPage)>,
    pub(super) last_error_key: Option<String>,
    pub(super) current_lyrics_generation: u64,
    pub(super) sleep_timer_label: Option<String>,
}

impl UiBridgeState {
    pub(super) fn select_track(&mut self, session_id: u64, track_id: &str, reuse_visuals: bool) {
        // Artwork and TTML can still be in flight when a decoder session changes.
        if !reuse_visuals || self.active_track_id.as_deref() != Some(track_id) {
            self.visuals_session_id = session_id;
        }
        self.active_session_id = session_id;
        self.active_track_id = Some(track_id.to_owned());
    }

    pub(super) fn accepts_visuals(&self, session_id: u64, track_id: &str) -> bool {
        self.visuals_session_id == session_id && self.active_track_id.as_deref() == Some(track_id)
    }

    pub(super) fn next_row_revision(&mut self) -> u64 {
        self.row_revision = self.row_revision.wrapping_add(1);
        self.row_revision
    }

    pub(super) fn mark_row_rating(&mut self, id: &str) -> u64 {
        let revision = self.next_row_revision();
        self.row_favorite_revisions.insert(id.to_owned(), revision);
        revision
    }

    pub(super) fn request_track_row_sync(
        &self,
        tx: &async_channel::Sender<BackendAction>,
        ids: impl Iterator<Item = String>,
        sync_favorites: bool,
    ) {
        let ids: Vec<_> = ids.collect();
        if !ids.is_empty() {
            let _ = tx.try_send(BackendAction::SyncTrackRows {
                ids,
                sync_favorites,
                revision: self.row_revision,
                account_epoch: self.account_epoch,
            });
        }
    }
}

/// 主实例专用后端运行时，仅在 `GApplication::startup` 确认获得单实例所有权后启动。
pub(super) struct PrimaryBackend {
    runtime: tokio::runtime::Runtime,
    backend_task: tokio::task::JoinHandle<()>,
    pub(super) controller: am_core::PlaybackController,
    pub(super) clock_reader: Arc<dyn AudioClockReader>,
    pub(super) backend_tx: async_channel::Sender<BackendAction>,
    pub(super) ui_rx: Option<async_channel::Receiver<UiUpdate>>,
}

impl PrimaryBackend {
    pub(super) fn start() -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("hesper-tokio")
            .build()?;

        let mut engine_raw = LocalPlaybackEngine::new(false, 1.0)
            .map_err(|e| anyhow::anyhow!("初始化 PipeWire 播放引擎失败: {e}"))?;
        let cmd_rx = engine_raw
            .take_command_receiver()
            .ok_or_else(|| anyhow::anyhow!("PlaybackController 接收端已被占用"))?;
        let controller = engine_raw.controller();
        let clock_reader = engine_raw.clock_reader();
        let engine = Arc::new(engine_raw);

        let (backend_tx, backend_rx) = async_channel::unbounded::<BackendAction>();
        let (ui_tx, ui_rx) = async_channel::unbounded::<UiUpdate>();
        let (mpris_upd_tx, mpris_upd_rx) = async_channel::unbounded::<MprisUpdate>();
        let (mpris_ctrl_tx, mpris_ctrl_rx) = async_channel::unbounded::<MprisUiControl>();

        // 启动 Tokio 后端协调器、MPRIS2 服务与快照监听器（零主线程阻塞）
        let rt_handle = runtime.handle().clone();
        let engine_coord = Arc::clone(&engine);
        let ui_tx_coord = ui_tx.clone();
        let backend_tx_coord = backend_tx.clone();
        let mpris_upd_coord = mpris_upd_tx.clone();
        let backend_task = rt_handle.spawn(async move {
            run_backend_coordinator(
                engine_coord,
                cmd_rx,
                backend_rx,
                backend_tx_coord,
                ui_tx_coord,
                mpris_upd_coord,
            )
            .await;
        });

        rt_handle.spawn(run_mpris_service(
            controller.clone(),
            Arc::clone(&clock_reader),
            mpris_ctrl_tx,
            mpris_upd_rx,
        ));

        let backend_tx_mpris = backend_tx.clone();
        let ui_tx_mpris = ui_tx.clone();
        rt_handle.spawn(async move {
            while let Ok(ctrl) = mpris_ctrl_rx.recv().await {
                match ctrl {
                    MprisUiControl::RaiseWindow => {
                        let _ = ui_tx_mpris.send(UiUpdate::RaiseWindow).await;
                    }
                    MprisUiControl::QuitApp => {
                        let _ = ui_tx_mpris.send(UiUpdate::QuitApp).await;
                    }
                    MprisUiControl::ResumeOrStartQueue => {
                        let _ = backend_tx_mpris
                            .send(BackendAction::ResumeOrStartQueue)
                            .await;
                    }
                    MprisUiControl::SetRepeatMode(repeat) => {
                        let _ = backend_tx_mpris
                            .send(BackendAction::SetRepeatMode(repeat))
                            .await;
                    }
                    MprisUiControl::SetShuffle(shuffle) => {
                        let _ = backend_tx_mpris
                            .send(BackendAction::SetShuffle(shuffle))
                            .await;
                    }
                }
            }
        });

        let mut snap_rx = controller.subscribe_snapshots();
        let ui_tx_snap = ui_tx.clone();
        let mpris_upd_snap = mpris_upd_tx.clone();
        rt_handle.spawn(async move {
            loop {
                let current = snap_rx.borrow_and_update().clone();
                let _ = mpris_upd_snap
                    .send(MprisUpdate::Snapshot(current.clone()))
                    .await;
                if ui_tx_snap
                    .send(UiUpdate::PlaybackSnapshot(current))
                    .await
                    .is_err()
                {
                    break;
                }
                if snap_rx.changed().await.is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            runtime,
            backend_task,
            controller,
            clock_reader,
            backend_tx,
            ui_rx: Some(ui_rx),
        })
    }

    pub(super) fn shutdown(self) {
        let _ = self.backend_tx.try_send(BackendAction::Shutdown(None));
        self.runtime.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.backend_task).await;
        });
        self.runtime.shutdown_timeout(Duration::from_secs(2));
    }
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct LibraryFetchResultData {
    pub(super) items: Vec<SearchResultItem>,
    pub(super) songs: Vec<(String, QueueTrack)>,
    pub(super) collection_kinds: Vec<(String, SearchResultKind)>,
    pub(super) artist_catalog_ids: Vec<(String, Option<String>)>,
    pub(super) next_offset: u32,
    pub(super) total: Option<u64>,
    pub(super) has_more: bool,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct LibraryFetchOutcome {
    pub(super) tab: LibraryTab,
    pub(super) reset: bool,
    pub(super) request_seq: u64,
    #[cfg(feature = "online")]
    pub(super) result: Result<LibraryFetchResultData, am_api::amp::AmpError>,
    #[cfg(not(feature = "online"))]
    pub(super) result: Result<LibraryFetchResultData, String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct SidebarPlaylistsOutcome {
    pub(super) request_seq: u64,
    #[cfg(feature = "online")]
    pub(super) result: Result<Vec<SidebarPlaylistItem>, am_api::amp::AmpError>,
    #[cfg(not(feature = "online"))]
    pub(super) result: Result<Vec<SidebarPlaylistItem>, String>,
}

pub(super) struct DetailFetchOutcome {
    #[cfg(feature = "online")]
    pub(super) key: DetailKey,
    #[cfg(feature = "online")]
    pub(super) sequence: u64,
    #[cfg(feature = "online")]
    pub(super) result: Result<ReadyDetail, AmpError>,
    #[cfg(feature = "online")]
    pub(super) complete: bool,
    #[cfg(feature = "online")]
    pub(super) progress: Option<DetailProgress>,
}

#[cfg(feature = "online")]
pub(super) struct DetailProgress {
    pub(super) start_index: usize,
    pub(super) initial: bool,
}

#[cfg(feature = "online")]
#[derive(Default)]
pub(super) struct DetailProgressState {
    pub(super) first_event_sent: bool,
    pub(super) collection_rows_sent: usize,
}

#[cfg(feature = "online")]
pub(super) enum CollectionContextOp {
    Play,
    Shuffle,
    PlayTrack(usize),
    EnqueueLast,
    EnqueueNext,
    AddToPlaylist {
        playlist_id: String,
        playlist_name: String,
    },
    CreatePlaylist {
        name: String,
        description: String,
    },
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) enum LibraryMutationEvent {
    AddedTrackToLibrary,
    RemovedTrackFromLibrary { library_id: String },
    AlbumMembershipChanged { album_id: String, in_library: bool },
    ChangedTrackFavorite,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct AutoplayFetchOutcome {
    pub(super) seed_track_id: String,
    #[cfg(feature = "online")]
    pub(super) result: Result<Vec<CatalogSong>, am_api::amp::AmpError>,
    #[cfg(not(feature = "online"))]
    pub(super) result: Result<Vec<()>, String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct HomeFetchOutcome {
    pub(super) request_seq: u64,
    #[cfg(feature = "online")]
    pub(super) result: Result<HomePageData, AmpError>,
    #[cfg(not(feature = "online"))]
    pub(super) result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct NewFetchOutcome {
    pub(super) request_seq: u64,
    pub(super) signed_in: bool,
    pub(super) genre_id: Option<String>,
    #[cfg(feature = "online")]
    pub(super) result: Result<NewPageData, AmpError>,
    #[cfg(not(feature = "online"))]
    pub(super) result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct RadioFetchOutcome {
    pub(super) request_seq: u64,
    pub(super) signed_in: bool,
    #[cfg(feature = "online")]
    pub(super) result: Result<RadioPageData, AmpError>,
    #[cfg(not(feature = "online"))]
    pub(super) result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct SearchOutcome {
    #[cfg(feature = "online")]
    pub(super) request_id: [u8; 16],
    #[cfg(feature = "online")]
    pub(super) result: Result<CatalogSearchResults, AmpError>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct SearchLandingOutcome {
    pub(super) request_seq: u64,
    #[cfg(feature = "online")]
    pub(super) result: Result<SearchLandingData, AmpError>,
    #[cfg(not(feature = "online"))]
    pub(super) result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct BrowseDrilldownOutcome {
    pub(super) request_seq: u64,
    pub(super) title: String,
    #[cfg(feature = "online")]
    pub(super) result: Result<(RadioPageData, Vec<CatalogSong>, String), AmpError>,
    #[cfg(not(feature = "online"))]
    pub(super) result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct StationContinuationOutcome {
    pub(super) station_id: String,
    #[cfg(feature = "online")]
    pub(super) result: Result<Vec<CatalogSong>, AmpError>,
    #[cfg(not(feature = "online"))]
    pub(super) result: Result<(), String>,
}

#[cfg(feature = "online")]
pub(super) struct DiscoverySenders {
    pub(super) home: tokio::sync::mpsc::Sender<HomeFetchOutcome>,
    pub(super) new: tokio::sync::mpsc::Sender<NewFetchOutcome>,
    pub(super) radio: tokio::sync::mpsc::Sender<RadioFetchOutcome>,
    pub(super) search_landing: tokio::sync::mpsc::Sender<SearchLandingOutcome>,
}
