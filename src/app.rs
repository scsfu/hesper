//! Hesper GTK4 + libadwaita 桌面总装入口：Tokio ↔ GLib `async-channel` ↔ PipeWire RT 三域闭环。

use std::collections::HashMap;
#[cfg(feature = "online")]
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(feature = "online")]
use std::io::Cursor;

#[cfg(feature = "online")]
use am_api::amp::{
    AmpClient, AmpError, ArtistDetail, BrowseCategory, BrowseCategoryTarget, CatalogCollectionKind,
    CatalogCollectionSummary, CatalogSearchResults, CatalogSong, DiscoveryItem, DiscoveryItemKind,
    DiscoveryShelf, HomePageData, HttpClient, NewPageData, RadioPageData, RatingResourceKind,
    SearchLandingData, SearchSection as ApiSection, SongRating, default_http_client,
};
#[cfg(feature = "online")]
use am_api::auth::{
    AuthSessionManager, AuthSessionState, DeveloperTokenProvider, KeyringStore,
    parse_media_user_token_from_netscape_cookies, validate_media_user_token,
};
#[cfg(feature = "online")]
use am_api::stream::{
    OnlineFragmentReader, OnlineQualityTier, PrefetchCoordinator, ResolvedOnlineTrackPlan,
    locate_segment_for_ms, resolve_online_track_plan_with_priority,
};
#[cfg(feature = "online")]
use am_api::wrapper::{LoginOutcome, TwoFactorChallengeHandle, WrapperClient, WrapperPriority};

use adw::prelude::{AdwDialogExt, AlertDialogExt};
use am_audio::{
    AudioDecoder, DecoderTrackSource, FfmpegDecoder, InteractiveTrackControl, LocalPlaybackEngine,
    TrackEndReason,
};
use am_core::{
    AudioClockReader, HesperConfig, OutputRouteMode, PlaybackCommand, PlaybackControlState,
    PlaybackError, PlaybackEvent, PlaybackQueueEngine, PlaybackSession, PlaybackSnapshot,
    PlaybackState, QueueAdvance, QueueEntryOrigin, QueueSource, QueueTrackId, RemoveQueueOutcome,
    RepeatMode, SessionTrack, TrackMetadata, XdgCacheStore, format_human_size,
};
use am_lyrics::ParsedLyrics;
use am_ui::window::TrackCreditsUpdate;
#[cfg(feature = "online")]
use am_ui::{
    AlbumDetailViewModel, ArtistLatestReleaseViewModel, ArtistLink, AuthTokenState,
    BrowseCategoryViewModel, DiscoveryShelfViewModel, GenreChipViewModel, LibraryTrackRowMetadata,
    SearchMedia, SearchSection, TrackRowMetadata, WrapperHealthState,
    decode_thumbnail_rgba_with_palette, palette::extract_playback_artwork,
};
use am_ui::{
    ArtistDetailViewModel, AuthStatus, BrowseCategoryTargetUi, BrowseDrilldownViewModel,
    CollectionViewModel, DiscoveryCardItem, DiscoveryCardKind, EntityRatingKind, HesperWindow,
    HomePageViewModel, LibraryTab, LibraryViewModel, NewPageViewModel, OffsetState, PalettePair,
    RadioPageViewModel, SearchLandingViewModel, SearchPage, SearchRequest, SearchResultItem,
    SearchResultKind, SidebarPage, SidebarPlaylistItem, TrackCredits, TrackListItem,
    TrackMenuCapabilities, TrackQualityState, UiAction, WrapperHealth, present_hires_guide_dialog,
    validate_wrapper_loopback_url,
};
use gtk4 as gtk;
use gtk4::{gdk, glib, prelude::*};
use libadwaita as adw;
#[cfg(feature = "online")]
use tracing::info;
use tracing::warn;

use crate::idle_inhibit::WaylandIdleInhibitor;
use crate::mpris::{MprisUiControl, MprisUpdate, run_mpris_service};

/// 桌面曲目元数据抽象（统一线上 `CatalogSong` 与编译无 `online` feature 时的占位结构）。
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct QueueTrack {
    id: String,
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
    artwork_url: Option<String>,
    audio_traits: Vec<String>,
    restored_from_disk: bool,
    #[cfg(feature = "online")]
    preview_url: Option<String>,
}

impl QueueTrackId for QueueTrack {
    fn track_id(&self) -> &str {
        &self.id
    }
}

impl QueueTrack {
    #[cfg(feature = "online")]
    fn from_catalog_song(song: &CatalogSong) -> Self {
        Self {
            id: song.id.clone(),
            title: song.name.clone(),
            artist: song.artist_name.clone(),
            album: song.album_name.clone(),
            duration_ms: song.duration_ms,
            artwork_url: song.artwork_url.clone(),
            audio_traits: song.audio_traits.clone(),
            restored_from_disk: false,
            preview_url: song.previews.first().map(|p| p.url.clone()),
        }
    }

    fn from_session(track: SessionTrack) -> Self {
        Self {
            id: track.id,
            title: track.title,
            artist: track.artist,
            album: track.album,
            duration_ms: track.duration_ms,
            artwork_url: track.artwork_url,
            audio_traits: track.audio_traits,
            restored_from_disk: true,
            #[cfg(feature = "online")]
            preview_url: None,
        }
    }

    fn to_session(&self, origin: QueueEntryOrigin) -> SessionTrack {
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

    fn to_metadata(&self) -> TrackMetadata {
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

    fn codec_display(&self) -> String {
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

    fn estimated_rate_hz(&self) -> u32 {
        if self.audio_traits.iter().any(|t| t == "hi-res-lossless") {
            96_000
        } else if self.audio_traits.iter().any(|t| t == "lossless") {
            44_100
        } else {
            0
        }
    }

    fn estimated_bit_depth(&self) -> u8 {
        if self.audio_traits.iter().any(|t| t == "hi-res-lossless") {
            24
        } else {
            16
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SleepTimerMode {
    Off,
    Minutes(u64),
    EndOfTrack,
}

/// GLib UI 主线程发往 Tokio 后台协调器的业务消息。
#[cfg_attr(not(feature = "online"), allow(dead_code))]
enum BackendAction {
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
        result: Result<Vec<CatalogSong>, AmpError>,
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
    SetLongTitleScroll(bool),
    SetLyricsShowTranslations(bool),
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
enum DetailTarget {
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

fn detail_item(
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
fn apple_music_embed_iframe(public_url: &str, is_song: bool) -> String {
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

fn open_detail(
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

/// Tokio 后台发往 GLib UI 主线程的状态更新消息。
#[cfg_attr(not(feature = "online"), allow(dead_code))]
enum UiUpdate {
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
        album_library_state: Option<(String, bool)>,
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

enum PlaybackWorkerOutcome {
    Started(QueueTrack),
    Finished {
        session_id: u64,
        result: Result<TrackEndReason, PlaybackError>,
    },
}

#[derive(Default)]
struct UiBridgeState {
    active_session_id: u64,
    visuals_session_id: u64,
    active_track_id: Option<String>,
    active_duration_ms: u64,
    active_track_favorite: bool,
    active_track_disliked: bool,
    rating_op_seq: u64,
    row_revision: u64,
    account_epoch: u64,
    auth_generation: u64,
    row_favorite_revisions: HashMap<String, u64>,
    row_library_revisions: HashMap<String, u64>,
    artist_favorite_changes: HashMap<String, bool>,
    detail_history: HashMap<u64, (DetailTarget, SearchResultItem, SidebarPage)>,
    last_error_key: Option<String>,
    current_lyrics_generation: u64,
    sleep_timer_label: Option<String>,
}

impl UiBridgeState {
    fn select_track(&mut self, session_id: u64, track_id: &str, reuse_visuals: bool) {
        // Artwork and TTML can still be in flight when a decoder session changes.
        if !reuse_visuals || self.active_track_id.as_deref() != Some(track_id) {
            self.visuals_session_id = session_id;
        }
        self.active_session_id = session_id;
        self.active_track_id = Some(track_id.to_owned());
    }

    fn accepts_visuals(&self, session_id: u64, track_id: &str) -> bool {
        self.visuals_session_id == session_id && self.active_track_id.as_deref() == Some(track_id)
    }

    fn next_row_revision(&mut self) -> u64 {
        self.row_revision = self.row_revision.wrapping_add(1);
        self.row_revision
    }

    fn mark_row_rating(&mut self, id: &str) -> u64 {
        let revision = self.next_row_revision();
        self.row_favorite_revisions.insert(id.to_owned(), revision);
        revision
    }

    fn request_track_row_sync(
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
struct PrimaryBackend {
    runtime: tokio::runtime::Runtime,
    backend_task: tokio::task::JoinHandle<()>,
    controller: am_core::PlaybackController,
    clock_reader: Arc<dyn AudioClockReader>,
    backend_tx: async_channel::Sender<BackendAction>,
    ui_rx: Option<async_channel::Receiver<UiUpdate>>,
}

impl PrimaryBackend {
    fn start() -> anyhow::Result<Self> {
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

    fn shutdown(self) {
        let _ = self.backend_tx.try_send(BackendAction::Shutdown(None));
        self.runtime.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.backend_task).await;
        });
        self.runtime.shutdown_timeout(Duration::from_secs(2));
    }
}

/// 启动 Hesper GTK4 + libadwaita 桌面客户端（三域闭环总装入口）。
pub fn run_gui() -> anyhow::Result<()> {
    let app = adw::Application::builder()
        .application_id(am_ui::APP_ID)
        .build();

    let backend_slot: std::rc::Rc<std::cell::RefCell<Option<PrimaryBackend>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let startup_error: std::rc::Rc<std::cell::RefCell<Option<anyhow::Error>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let wired_once = std::cell::Cell::new(false);

    // 仅主实例会触发 `startup`；二次拉起的从属进程会在 D-Bus 转发 `activate` 后直接退出，
    // 避免重复初始化 Tokio、PipeWire 音频流或 MPRIS2 服务。
    let backend_startup = std::rc::Rc::clone(&backend_slot);
    let startup_error_slot = std::rc::Rc::clone(&startup_error);
    app.connect_startup(move |app| {
        am_ui::load_base_stylesheet();
        match PrimaryBackend::start() {
            Ok(backend) => {
                *backend_startup.borrow_mut() = Some(backend);
            }
            Err(err) => {
                tracing::error!("主实例后端初始化失败: {err:#}");
                *startup_error_slot.borrow_mut() = Some(err);
                app.quit();
            }
        }
    });

    let backend_activate = std::rc::Rc::clone(&backend_slot);
    app.connect_activate(move |app| {
        if let Some(existing) = app.active_window() {
            existing.present();
            return;
        }

        let Some((controller_ui, clock_ui, backend_tx_ui, ui_rx)) =
            backend_activate.borrow_mut().as_mut().map(|backend| {
                (
                    backend.controller.clone(),
                    Arc::clone(&backend.clock_reader),
                    backend.backend_tx.clone(),
                    backend.ui_rx.take(),
                )
            })
        else {
            return;
        };

        let window = HesperWindow::new(app, Arc::clone(&clock_ui));
        #[cfg(feature = "online")]
        window.set_track_menu_capabilities(TrackMenuCapabilities::all());
        #[cfg(not(feature = "online"))]
        window.set_track_menu_capabilities(TrackMenuCapabilities {
            track_info: true,
            sleep_timer: true,
            ..TrackMenuCapabilities::none()
        });

        if !wired_once.replace(true)
            && let Some(ui_rx) = ui_rx
        {
            wire_glib_event_loops(&window, &controller_ui, &clock_ui, &backend_tx_ui, ui_rx);
        }

        // 关闭窗口时通知后端优雅停播并清理 PipeWire 流
        let backend_close = backend_tx_ui.clone();
        window.connect_close_request(move |window| {
            let _ = backend_close.try_send(BackendAction::Shutdown(window.last_page_key()));
            glib::Propagation::Proceed
        });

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
    if let Some(backend) = backend_slot.borrow_mut().take() {
        backend.shutdown();
    }
    if let Some(err) = startup_error.borrow_mut().take() {
        return Err(err);
    }

    if exit_code == glib::ExitCode::SUCCESS {
        Ok(())
    } else {
        anyhow::bail!("GTK 应用退出码非零: {:?}", exit_code)
    }
}

fn wire_glib_event_loops(
    window: &HesperWindow,
    controller: &am_core::PlaybackController,
    clock_reader: &Arc<dyn AudioClockReader>,
    backend_tx: &async_channel::Sender<BackendAction>,
    ui_rx: async_channel::Receiver<UiUpdate>,
) {
    let bridge_state = std::rc::Rc::new(std::cell::RefCell::new(UiBridgeState::default()));
    let idle_inhibitor =
        std::rc::Rc::new(std::cell::RefCell::new(WaylandIdleInhibitor::new(false)));

    let inhib_map = std::rc::Rc::clone(&idle_inhibitor);
    window.connect_map(move |win| {
        inhib_map.borrow_mut().reconcile(win);
    });

    let inhib_close = std::rc::Rc::clone(&idle_inhibitor);
    window.connect_close_request(move |_| {
        inhib_close.borrow_mut().release();
        glib::Propagation::Proceed
    });

    // 1. 消费 HesperWindow + Dialog + LyricsView 派发的 UiAction（零同步 I/O）
    let action_rx = window.action_receiver();
    let win_weak = window.downgrade();
    let ctrl_act = controller.clone();
    let backend_act = backend_tx.clone();
    let state_act = std::rc::Rc::clone(&bridge_state);
    let inhib_act = std::rc::Rc::clone(&idle_inhibitor);

    glib::MainContext::default().spawn_local(async move {
        while let Ok(action) = action_rx.recv().await {
            let Some(win) = win_weak.upgrade() else {
                break;
            };
            match action {
                UiAction::PlayPause => {
                    let snap = ctrl_act.snapshot();
                    match snap.state {
                        PlaybackState::Playing => {
                            let _ = ctrl_act.try_send(PlaybackCommand::Pause);
                        }
                        PlaybackState::Paused
                        | PlaybackState::Seeking { .. }
                        | PlaybackState::PreBuffering { .. }
                        | PlaybackState::DrainingForRateSwitch { .. } => {
                            let _ = ctrl_act.try_send(PlaybackCommand::Resume);
                        }
                        PlaybackState::Idle | PlaybackState::Error(_) => {
                            let _ = backend_act.try_send(BackendAction::ResumeOrStartQueue);
                        }
                    }
                }
                UiAction::Play => {
                    if matches!(
                        ctrl_act.snapshot().state,
                        PlaybackState::Idle | PlaybackState::Error(_)
                    ) {
                        let _ = backend_act.try_send(BackendAction::ResumeOrStartQueue);
                    } else {
                        let _ = ctrl_act.try_send(PlaybackCommand::Resume);
                    }
                }
                UiAction::Pause => {
                    let _ = ctrl_act.try_send(PlaybackCommand::Pause);
                }
                UiAction::Next => {
                    let _ = ctrl_act.try_send(PlaybackCommand::Next);
                }
                UiAction::Previous => {
                    let _ = ctrl_act.try_send(PlaybackCommand::Previous);
                }
                UiAction::Stop => {
                    let _ = ctrl_act.try_send(PlaybackCommand::Stop);
                }
                UiAction::SeekMs(ms) | UiAction::SeekLyric(ms) => {
                    let resume = matches!(action, UiAction::SeekLyric(_))
                        && matches!(ctrl_act.snapshot().state, PlaybackState::Paused);
                    if ctrl_act.try_send(PlaybackCommand::SeekMs(ms)).is_ok() && resume {
                        let _ = ctrl_act.try_send(PlaybackCommand::Resume);
                    }
                }
                UiAction::SetVolume(vol) => {
                    let _ = ctrl_act.try_send(PlaybackCommand::SetVolume(vol));
                }
                UiAction::SetStrictBitPerfect(strict) => {
                    let _ = ctrl_act.try_send(PlaybackCommand::SetStrictBitPerfect(strict));
                }
                UiAction::SearchSubmitted(request) => {
                    win.set_status_text(am_core::tr("Searching…"));
                    let id = request.request_id.into_bytes();
                    if backend_act
                        .try_send(BackendAction::SearchSubmitted(request))
                        .is_err()
                    {
                        win.complete_search(id, Err(am_core::tr("Search failed").to_owned()));
                    }
                }
                UiAction::OpenAppleMusic(url) => {
                    if url.starts_with("https://music.apple.com/") {
                        let weak = win.downgrade();
                        gtk::UriLauncher::new(&url).launch(
                            Some(&win),
                            gtk::gio::Cancellable::NONE,
                            move |result| {
                                if let Err(e) = result
                                    && let Some(win) = weak.upgrade()
                                {
                                    win.show_toast(e.message());
                                }
                            },
                        );
                    }
                }
                UiAction::RestoreDetail {
                    history_id,
                    request,
                } => {
                    if win.is_detail_request_current(request)
                        && let Some((target, item, page)) =
                            state_act.borrow().detail_history.get(&history_id)
                    {
                        win.present_detail_loading(item, page.clone());
                        let _ = backend_act.try_send(BackendAction::LoadDetail {
                            target: target.clone(),
                            request: Some(request),
                        });
                    }
                }
                UiAction::OpenSearchResult(item) => {
                    if item.kind == SearchResultKind::Song {
                        let _ = backend_act.try_send(BackendAction::OpenSearchResult(item));
                    } else {
                        open_detail(
                            &win,
                            &backend_act,
                            &state_act,
                            DetailTarget::Item {
                                item: Box::new(item),
                                library: false,
                                page: SidebarPage::Collection,
                            },
                            None,
                        );
                    }
                }
                UiAction::OpenTrackRelated {
                    track_id,
                    kind,
                    title,
                    artist,
                } => {
                    let name = if kind == SearchResultKind::Artist {
                        &artist
                    } else {
                        &title
                    };
                    let preview = detail_item(String::new(), kind, name.clone(), String::new());
                    open_detail(
                        &win,
                        &backend_act,
                        &state_act,
                        DetailTarget::TrackRelated {
                            track_id,
                            kind,
                            title,
                            artist,
                        },
                        Some(&preview),
                    );
                }
                UiAction::LoadLibrary { tab, reset } => {
                    let _ = backend_act.try_send(BackendAction::LoadLibrary { tab, reset });
                }
                UiAction::LoadHome { force } => {
                    let _ = backend_act.try_send(BackendAction::LoadHome { force });
                }
                UiAction::LoadNew { force, genre_id } => {
                    let _ = backend_act.try_send(BackendAction::LoadNew { force, genre_id });
                }
                UiAction::LoadRadio { force } => {
                    let _ = backend_act.try_send(BackendAction::LoadRadio { force });
                }
                UiAction::LoadSearchLanding { force } => {
                    let _ = backend_act.try_send(BackendAction::LoadSearchLanding { force });
                }
                UiAction::OpenDiscoveryItem(item) => {
                    let kind = match item.kind {
                        DiscoveryCardKind::Album => Some(SearchResultKind::Album),
                        DiscoveryCardKind::Artist => Some(SearchResultKind::Artist),
                        DiscoveryCardKind::Playlist => Some(SearchResultKind::Playlist),
                        _ => None,
                    };
                    if let Some(kind) = kind {
                        let mut preview = detail_item(item.id, kind, item.title, item.subtitle);
                        preview.artwork_url = item.artwork_url;
                        open_detail(
                            &win,
                            &backend_act,
                            &state_act,
                            DetailTarget::Item {
                                item: Box::new(preview),
                                library: item.is_library,
                                page: SidebarPage::Collection,
                            },
                            None,
                        );
                    } else {
                        let _ = backend_act.try_send(BackendAction::OpenDiscoveryItem(item));
                    }
                }
                UiAction::OpenBrowseCategory { title, target } => {
                    let _ =
                        backend_act.try_send(BackendAction::OpenBrowseCategory { title, target });
                }
                UiAction::PlayNewChartSongs { start_index } => {
                    let _ = backend_act.try_send(BackendAction::PlayNewChartSongs { start_index });
                }
                UiAction::PlayDrilldownSongs { start_index } => {
                    let _ = backend_act.try_send(BackendAction::PlayDrilldownSongs { start_index });
                }
                UiAction::LoadLibraryArtist { id, request } => {
                    let _ = backend_act.try_send(BackendAction::LoadLibraryArtist { id, request });
                }
                UiAction::PlayLibraryArtist {
                    name,
                    albums,
                    shuffle,
                } => {
                    let _ = backend_act.try_send(BackendAction::PlayLibraryArtist {
                        name,
                        albums,
                        shuffle,
                    });
                }
                UiAction::OpenLibraryItem(item) => {
                    if item.kind == SearchResultKind::Song {
                        let _ = backend_act.try_send(BackendAction::OpenLibraryItem(item));
                    } else {
                        open_detail(
                            &win,
                            &backend_act,
                            &state_act,
                            DetailTarget::Item {
                                item: Box::new(item),
                                library: true,
                                page: SidebarPage::Collection,
                            },
                            None,
                        );
                    }
                }
                UiAction::PrefetchDetail { item, library } => {
                    let _ = backend_act.try_send(BackendAction::LoadDetail {
                        target: DetailTarget::Item {
                            item: Box::new(item),
                            library,
                            page: SidebarPage::Collection,
                        },
                        request: None,
                    });
                }
                UiAction::OpenCollection { collection_id } => {
                    let item = win
                        .complete_album_preview(&collection_id)
                        .unwrap_or_else(|| {
                            detail_item(
                                collection_id,
                                SearchResultKind::Album,
                                "Album".into(),
                                String::new(),
                            )
                        });
                    open_detail(
                        &win,
                        &backend_act,
                        &state_act,
                        DetailTarget::Item {
                            item: Box::new(item),
                            library: false,
                            page: SidebarPage::Collection,
                        },
                        None,
                    );
                }
                UiAction::AddAlbumToLibrary { album_id } => {
                    let _ = backend_act.try_send(BackendAction::SetAlbumMembership {
                        album_id,
                        in_library: true,
                    });
                }
                UiAction::RemoveAlbumFromLibrary { album_id } => {
                    let _ = backend_act.try_send(BackendAction::SetAlbumMembership {
                        album_id,
                        in_library: false,
                    });
                }
                UiAction::ToggleArtistFavorite {
                    artist_id,
                    favorite,
                } => {
                    let _ = backend_act.try_send(BackendAction::ToggleArtistFavorite {
                        artist_id,
                        favorite,
                        account_epoch: state_act.borrow().account_epoch,
                    });
                }
                UiAction::OpenFavoriteSongs => {
                    if win.is_browsing_page(&SidebarPage::PlaylistsFavorites) {
                        let preview = detail_item(
                            String::new(),
                            SearchResultKind::Playlist,
                            am_core::tr("Favorite Songs").to_string(),
                            am_core::tr("Playlists").to_string(),
                        );
                        open_detail(
                            &win,
                            &backend_act,
                            &state_act,
                            DetailTarget::Favorites,
                            Some(&preview),
                        );
                    }
                }
                UiAction::OpenLibraryPlaylist { playlist_id, title } => {
                    let page = SidebarPage::UserPlaylist(playlist_id.clone());
                    if win.is_browsing_page(&page) {
                        let item = detail_item(
                            playlist_id,
                            SearchResultKind::Playlist,
                            title,
                            String::new(),
                        );
                        open_detail(
                            &win,
                            &backend_act,
                            &state_act,
                            DetailTarget::Item {
                                item: Box::new(item),
                                library: true,
                                page,
                            },
                            None,
                        );
                    }
                }
                UiAction::RefreshSidebarPlaylists => {
                    let _ = backend_act.try_send(BackendAction::RefreshSidebarPlaylists);
                }
                UiAction::LoadArtistTopSongs {
                    artist_id,
                    artist_name,
                    catalog_id,
                    request,
                } => {
                    let _ = backend_act.try_send(BackendAction::LoadArtistTopSongs {
                        artist_id,
                        artist_name,
                        catalog_id,
                        request,
                    });
                }
                UiAction::PlayArtistTopSongs { artist_id, shuffle } => {
                    let _ = backend_act
                        .try_send(BackendAction::PlayArtistTopSongs { artist_id, shuffle });
                }
                UiAction::PlayArtistTopSongsPage {
                    artist_id,
                    request,
                    shuffle,
                    track_index,
                } => {
                    let _ = backend_act.try_send(BackendAction::PlayArtistTopSongsPage {
                        artist_id,
                        request,
                        shuffle,
                        track_index,
                    });
                }
                UiAction::PlayArtistTrack {
                    artist_id,
                    track_index,
                } => {
                    let _ = backend_act.try_send(BackendAction::PlayArtistTrack {
                        artist_id,
                        track_index,
                    });
                }
                UiAction::PlayTrack { track_id } => {
                    let _ = backend_act.try_send(BackendAction::PlayTrack { track_id });
                }
                UiAction::EnqueueTrack { track_id } => {
                    let _ = backend_act.try_send(BackendAction::EnqueueTrack {
                        track_id,
                        next: false,
                    });
                }
                UiAction::EnqueueTrackNext { track_id } => {
                    let _ = backend_act.try_send(BackendAction::EnqueueTrack {
                        track_id,
                        next: true,
                    });
                }
                UiAction::PlayCollection { collection_id } => {
                    let _ = backend_act.try_send(BackendAction::PlayCollection { collection_id });
                }
                UiAction::ShuffleCollection { collection_id } => {
                    let _ =
                        backend_act.try_send(BackendAction::ShuffleCollection { collection_id });
                }
                UiAction::PlayCollectionTrack {
                    collection_id,
                    track_index,
                } => {
                    let _ = backend_act.try_send(BackendAction::PlayCollectionTrack {
                        collection_id,
                        track_index,
                    });
                }
                UiAction::EnqueueCollection { collection_id } => {
                    let _ =
                        backend_act.try_send(BackendAction::EnqueueCollection { collection_id });
                }
                UiAction::EnqueueCollectionNext {
                    collection_id,
                    is_playlist,
                } => {
                    let _ = backend_act.try_send(BackendAction::EnqueueCollectionNext {
                        collection_id,
                        is_playlist,
                    });
                }
                UiAction::AddCollectionToPlaylist {
                    collection_id,
                    is_playlist,
                    playlist_id,
                    playlist_name,
                } => {
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::AddCollectionToPlaylist {
                        collection_id,
                        is_playlist,
                        playlist_id,
                        playlist_name,
                        auth_generation,
                    });
                }
                UiAction::CreatePlaylistAndAdd {
                    name,
                    description,
                    source_collection_id,
                    is_playlist,
                } => {
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::CreatePlaylistAndAdd {
                        name,
                        description,
                        source_collection_id,
                        is_playlist,
                        auth_generation,
                    });
                }
                UiAction::CreatePlaylistWithTracks {
                    name,
                    description,
                    track_ids,
                } => {
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::CreatePlaylistWithTracks {
                        name,
                        description,
                        track_ids,
                        auth_generation,
                    });
                }
                UiAction::RemoveTrackFromPlaylist {
                    playlist_id,
                    track_id,
                    position,
                } => {
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::RemoveTrackFromPlaylist {
                        playlist_id,
                        track_id,
                        position,
                        auth_generation,
                    });
                }
                UiAction::AddPlaylistToLibrary { playlist_id } => {
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::AddPlaylistToLibrary {
                        playlist_id,
                        auth_generation,
                    });
                }
                UiAction::RemovePlaylistFromLibrary { playlist_id } => {
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::RemovePlaylistFromLibrary {
                        playlist_id,
                        auth_generation,
                    });
                }
                UiAction::SavePlaylistEdits {
                    playlist_id,
                    name,
                    description,
                } => {
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::SavePlaylistEdits {
                        playlist_id,
                        name,
                        description,
                        auth_generation,
                    });
                }
                UiAction::DeletePlaylist { playlist_id } => {
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::DeletePlaylist {
                        playlist_id,
                        auth_generation,
                    });
                }
                UiAction::TogglePinPlaylist {
                    playlist_id,
                    pinned,
                } => {
                    let _ = backend_act.try_send(BackendAction::TogglePinPlaylist {
                        playlist_id,
                        pinned,
                    });
                }
                UiAction::CopyCollectionLink {
                    collection_id,
                    is_playlist,
                } => {
                    let _ = backend_act.try_send(BackendAction::CopyCollectionLink {
                        collection_id,
                        is_playlist,
                    });
                }
                UiAction::CopyCollectionEmbedCode {
                    collection_id,
                    is_playlist,
                } => {
                    let _ = backend_act.try_send(BackendAction::CopyCollectionEmbedCode {
                        collection_id,
                        is_playlist,
                    });
                }
                UiAction::PlayArtistContext {
                    artist_id,
                    name,
                    shuffle,
                } => {
                    let _ = backend_act.try_send(BackendAction::PlayArtistContext {
                        artist_id,
                        name,
                        shuffle,
                    });
                }
                UiAction::ToggleArtistFavoriteContext {
                    artist_id,
                    favorite,
                } => {
                    let account_epoch = state_act.borrow().account_epoch;
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::ToggleArtistFavoriteContext {
                        artist_id,
                        favorite,
                        account_epoch,
                        auth_generation,
                    });
                }
                UiAction::LoadArtistFavorite {
                    artist_id,
                    catalog_id,
                } => {
                    let _ = backend_act.try_send(BackendAction::LoadArtistFavorite {
                        artist_id,
                        catalog_id,
                        account_epoch: state_act.borrow().account_epoch,
                    });
                }
                UiAction::CopyArtistLink { artist_id } => {
                    let _ = backend_act.try_send(BackendAction::CopyArtistLink { artist_id });
                }
                UiAction::CopyStationLink { station_id } => {
                    let _ = backend_act.try_send(BackendAction::CopyStationLink { station_id });
                }
                UiAction::CreateArtistStation { artist_id } => {
                    let _ = backend_act.try_send(BackendAction::CreateArtistStation { artist_id });
                }
                UiAction::TogglePinArtist { artist_id, pinned } => {
                    let _ =
                        backend_act.try_send(BackendAction::TogglePinArtist { artist_id, pinned });
                }
                UiAction::TogglePinAlbum { album_id, pinned } => {
                    let _ =
                        backend_act.try_send(BackendAction::TogglePinAlbum { album_id, pinned });
                }
                UiAction::TogglePinSong { song_id, pinned } => {
                    let _ = backend_act.try_send(BackendAction::TogglePinSong { song_id, pinned });
                }
                UiAction::SetEntityFavorite { kind, id, favorite } => {
                    let _ = backend_act.try_send(BackendAction::SetEntityFavorite {
                        kind,
                        id,
                        favorite,
                    });
                }
                UiAction::SuggestLessEntity { kind, id } => {
                    let _ = backend_act.try_send(BackendAction::SuggestLessEntity { kind, id });
                }
                UiAction::ClearQueue => {
                    let _ = backend_act.try_send(BackendAction::ClearQueue);
                }
                UiAction::ImportCookieFile(path) => {
                    let _ = backend_act.try_send(BackendAction::ImportCookieFile(path));
                }
                UiAction::ImportCookieText(text) => {
                    let _ = backend_act.try_send(BackendAction::ImportCookieText(text));
                }
                UiAction::ImportManualToken(token) => {
                    let _ = backend_act.try_send(BackendAction::ImportManualToken(token));
                }
                UiAction::SaveWrapperUrl(url) => {
                    let _ = backend_act.try_send(BackendAction::SaveWrapperUrl(url));
                }
                UiAction::CheckWrapperHealth(url) => {
                    let _ = backend_act.try_send(BackendAction::CheckWrapperHealth(url));
                }
                UiAction::RestoreWrapperSession(url) => {
                    let _ = backend_act.try_send(BackendAction::RestoreWrapperSession(url));
                }
                UiAction::WrapperLogin {
                    url,
                    apple_id,
                    password,
                } => {
                    let _ = backend_act.try_send(BackendAction::WrapperLogin {
                        url,
                        apple_id,
                        password,
                    });
                }
                UiAction::SubmitTwoFactorCode(code) => {
                    let _ = backend_act.try_send(BackendAction::SubmitTwoFactorCode(code));
                }
                UiAction::CancelTwoFactor => {
                    let _ = backend_act.try_send(BackendAction::CancelTwoFactor);
                }
                UiAction::RefreshAccountStatus => {
                    let _ = backend_act.try_send(BackendAction::RefreshAccountStatus);
                }
                UiAction::SetLyricsOffset {
                    sink_node_name,
                    mode,
                    offset_ms,
                } => {
                    let _ = backend_act.try_send(BackendAction::SetLyricsOffset {
                        sink_node_name,
                        mode,
                        offset_ms,
                    });
                }
                UiAction::SetIdleInhibitEnabled(enabled) => {
                    win.set_idle_inhibit_enabled(enabled);
                    inhib_act.borrow_mut().set_enabled(&win, enabled);
                    let _ = backend_act.try_send(BackendAction::SetIdleInhibitEnabled(enabled));
                }
                UiAction::SetAudioQualityPriority(priority) => {
                    win.set_audio_quality_priority(priority);
                    let _ = backend_act.try_send(BackendAction::SetAudioQualityPriority(priority));
                }
                UiAction::SwitchCurrentTrackQuality(tier) => {
                    let _ = backend_act.try_send(BackendAction::SwitchCurrentTrackQuality(tier));
                }
                UiAction::SetAtmosOutputMode(mode) => {
                    let _ = backend_act.try_send(BackendAction::SetAtmosOutputMode(mode));
                }
                UiAction::ImportCustomHrtf(path) => {
                    let _ = backend_act.try_send(BackendAction::ImportCustomHrtf(path));
                }
                UiAction::ResetCustomHrtf => {
                    let _ = backend_act.try_send(BackendAction::ResetCustomHrtf);
                }
                UiAction::ImportCustomSpeakerLayout(path) => {
                    let _ = backend_act.try_send(BackendAction::ImportCustomSpeakerLayout(path));
                }
                UiAction::ResetCustomSpeakerLayout => {
                    let _ = backend_act.try_send(BackendAction::ResetCustomSpeakerLayout);
                }
                UiAction::SetHdmiPassthroughEnabled(enabled) => {
                    win.set_hdmi_passthrough_enabled(enabled);
                    let _ = backend_act.try_send(BackendAction::SetHdmiPassthroughEnabled(enabled));
                }
                UiAction::SetLanguage(lang) => {
                    win.set_language(lang);
                    let _ = backend_act.try_send(BackendAction::SetLanguage(lang));
                }
                UiAction::RefreshCacheStats => {
                    let _ = backend_act.try_send(BackendAction::RefreshCacheStats);
                }
                UiAction::ClearDiskCache => {
                    let _ = backend_act.try_send(BackendAction::ClearDiskCache);
                }
                UiAction::RotateDeviceId => {
                    let _ = backend_act.try_send(BackendAction::RotateDeviceId);
                    win.show_toast("Requested device_id rotation");
                }
                UiAction::OpenAccountPage => {
                    let _ = backend_act.try_send(BackendAction::RefreshAccountStatus);
                }
                UiAction::OpenSettings => {
                    win.set_lyrics_open(false);
                    win.navigate_to(SidebarPage::Settings);
                }
                UiAction::OpenHiresGuide => {
                    present_hires_guide_dialog(&win, Some(win.action_sender()));
                }
                UiAction::CopyTextToClipboard { label, .. } => {
                    win.show_toast(&format!("Copied {label}"));
                }
                UiAction::ToggleLyricsPage => {
                    win.set_lyrics_open(!win.is_lyrics_open());
                }
                UiAction::SetLyricsOpen(open) => {
                    win.set_lyrics_open(open);
                }
                UiAction::ToggleQueueDrawer(open) => {
                    win.set_queue_drawer_open(open);
                }
                UiAction::SetShuffle(enabled) => {
                    let _ = backend_act.try_send(BackendAction::SetShuffle(enabled));
                }
                UiAction::CycleRepeatMode => {
                    let _ = backend_act.try_send(BackendAction::CycleRepeatMode);
                }
                UiAction::SetRepeatMode(repeat) => {
                    let _ = backend_act.try_send(BackendAction::SetRepeatMode(repeat));
                }
                UiAction::SetAutoplay(enabled) => {
                    let _ = backend_act.try_send(BackendAction::SetAutoplay(enabled));
                }
                UiAction::PlayQueueIndex(idx) => {
                    let _ = backend_act.try_send(BackendAction::PlayQueueIndex(idx));
                }
                UiAction::RemoveQueueIndex(idx) => {
                    let _ = backend_act.try_send(BackendAction::RemoveQueueIndex(idx));
                }
                UiAction::MoveQueueIndex {
                    from,
                    to,
                    promote_to_manual,
                    expected,
                } => {
                    let _ = backend_act.try_send(BackendAction::MoveQueueIndex {
                        from,
                        to,
                        promote_to_manual,
                        expected,
                    });
                }
                UiAction::ReplayHistoryTrack { track_id } => {
                    let _ = backend_act.try_send(BackendAction::ReplayHistoryTrack { track_id });
                }
                UiAction::RemoveHistoryIndex(idx) => {
                    let _ = backend_act.try_send(BackendAction::RemoveHistoryIndex(idx));
                }
                UiAction::ClearHistory => {
                    let _ = backend_act.try_send(BackendAction::ClearHistory);
                }
                UiAction::PrefetchLibrary => {
                    let _ = backend_act.try_send(BackendAction::PrefetchLibrary);
                }
                UiAction::LoadLibraryMore { tab } => {
                    let _ = backend_act.try_send(BackendAction::LoadLibraryMore { tab });
                }
                UiAction::PersistLastPage(page) => {
                    let _ = backend_act.try_send(BackendAction::PersistLastPage(page));
                }
                UiAction::SetFluidSettings(settings) => {
                    win.set_fluid_settings(settings);
                    let _ = backend_act.try_send(BackendAction::SetFluidSettings(settings));
                }
                UiAction::SetLongTitleScroll(enabled) => {
                    win.set_long_title_scroll(enabled);
                    let _ = backend_act.try_send(BackendAction::SetLongTitleScroll(enabled));
                }
                UiAction::SetLyricsBlendPlusLighter(enabled) => {
                    win.set_lyrics_blend_plus_lighter(enabled);
                    let _ = backend_act.try_send(BackendAction::SetLyricsBlendPlusLighter(enabled));
                }
                UiAction::SetLyricsShowTranslations(show) => {
                    win.set_lyrics_show_translations(show);
                    let _ = backend_act.try_send(BackendAction::SetLyricsShowTranslations(show));
                }
                UiAction::RequestArtworkThumbnail { url, target_px } => {
                    let _ = backend_act
                        .try_send(BackendAction::RequestArtworkThumbnail { url, target_px });
                }
                UiAction::SetTrackFavorite { track_id, favorite } => {
                    let (rating_op_seq, prev_favorite, prev_disliked) = {
                        let mut st = state_act.borrow_mut();
                        let prev_fav = st.active_track_favorite;
                        let prev_dis = st.active_track_disliked;
                        let seq = st.rating_op_seq.wrapping_add(1).max(1);
                        st.rating_op_seq = seq;
                        st.active_track_favorite = favorite;
                        if favorite {
                            st.active_track_disliked = false;
                        }
                        st.mark_row_rating(&track_id);
                        win.set_track_row_favorite(&track_id, favorite);
                        (seq, prev_fav, prev_dis)
                    };
                    let _ = backend_act.try_send(BackendAction::SetTrackFavorite {
                        track_id,
                        favorite,
                        rating_op_seq,
                        prev_favorite,
                        prev_disliked,
                    });
                }
                UiAction::SetTrackFavoriteFromList { track_id, favorite } => {
                    let mut state = state_act.borrow_mut();
                    let revision = state.mark_row_rating(&track_id);
                    let session = if state.active_track_id.as_deref() == Some(&track_id) {
                        state.rating_op_seq = state.rating_op_seq.wrapping_add(1).max(1);
                        Some((
                            state.active_session_id,
                            state.rating_op_seq,
                            state.active_track_disliked,
                        ))
                    } else {
                        None
                    };
                    let _ = backend_act.try_send(BackendAction::SetTrackFavoriteFromList {
                        track_id,
                        favorite,
                        revision,
                        session,
                    });
                }
                UiAction::SetTrackDisliked { track_id, disliked } => {
                    let (rating_op_seq, prev_favorite, prev_disliked) = {
                        let mut st = state_act.borrow_mut();
                        let prev_fav = st.active_track_favorite;
                        let prev_dis = st.active_track_disliked;
                        let seq = st.rating_op_seq.wrapping_add(1).max(1);
                        st.rating_op_seq = seq;
                        st.active_track_disliked = disliked;
                        if disliked {
                            st.active_track_favorite = false;
                        }
                        st.mark_row_rating(&track_id);
                        win.set_track_row_favorite(&track_id, st.active_track_favorite);
                        (seq, prev_fav, prev_dis)
                    };
                    let _ = backend_act.try_send(BackendAction::SetTrackDisliked {
                        track_id,
                        disliked,
                        rating_op_seq,
                        prev_favorite,
                        prev_disliked,
                    });
                }
                UiAction::AddTrackToLibrary { track_id } => {
                    let _ = backend_act.try_send(BackendAction::AddTrackToLibrary { track_id });
                }
                UiAction::RemoveTrackFromLibrary {
                    track_id,
                    library_id,
                } => {
                    let _ = backend_act.try_send(BackendAction::RemoveTrackFromLibrary {
                        track_id,
                        library_id,
                    });
                }
                UiAction::AddTrackToPlaylist { track_id } => {
                    let _ =
                        backend_act.try_send(BackendAction::RequestAddTrackToPlaylist { track_id });
                }
                UiAction::AddTrackToPlaylistTarget {
                    track_id,
                    playlist_id,
                    playlist_name,
                } => {
                    let auth_generation = state_act.borrow().auth_generation;
                    let _ = backend_act.try_send(BackendAction::ConfirmAddTrackToPlaylist {
                        track_id,
                        playlist_id,
                        playlist_name,
                        auth_generation,
                    });
                }
                UiAction::CopyTrackLink { track_id } => {
                    let _ = backend_act.try_send(BackendAction::CopyTrackLink { track_id });
                }
                UiAction::CopyTrackEmbedCode { track_id } => {
                    let _ = backend_act.try_send(BackendAction::CopyTrackEmbedCode { track_id });
                }
                UiAction::ViewTrackCredits { track_id } | UiAction::OpenTrackInfo { track_id } => {
                    let _ = backend_act.try_send(BackendAction::ViewTrackCredits { track_id });
                }
                UiAction::CreateTrackStation { track_id } => {
                    let _ = backend_act.try_send(BackendAction::CreateTrackStation { track_id });
                }
                UiAction::OpenSleepTimer => {
                    present_sleep_timer_dialog(
                        &win,
                        state_act.borrow().sleep_timer_label.as_deref(),
                        backend_act.clone(),
                    );
                }
            }
        }
    });

    // 2. 消费 Tokio 后端发往 GTK 主线程的状态/数据更新
    let win_weak = window.downgrade();
    let state_upd = std::rc::Rc::clone(&bridge_state);
    let inhib_upd = std::rc::Rc::clone(&idle_inhibitor);
    let backend_for_updates = backend_tx.clone();
    let backend_upd = backend_tx.clone();
    let thumb_pacer = ThumbnailInstallPacer::new(window.downgrade());

    glib::MainContext::default().spawn_local(async move {
        while let Ok(update) = ui_rx.recv().await {
            let Some(win) = win_weak.upgrade() else {
                break;
            };
            match update {
                UiUpdate::PlaybackSnapshot(snap) => {
                    win.bind_playback_snapshot(&snap);
                    inhib_upd
                        .borrow_mut()
                        .set_playing(&win, matches!(snap.state, PlaybackState::Playing));
                    let mut st = state_upd.borrow_mut();
                    let next_track_id = snap.current_track.as_ref().map(|t| t.track_id.clone());
                    let next_duration_ms = snap
                        .current_track
                        .as_ref()
                        .map(|t| t.duration_ms)
                        .unwrap_or(0);
                    if st.active_session_id == 0 {
                        st.active_track_id = next_track_id;
                        st.active_duration_ms = next_duration_ms;
                    } else if next_track_id == st.active_track_id {
                        if next_duration_ms > 0 {
                            st.active_duration_ms = next_duration_ms;
                        }
                        win.set_track_favorite(st.active_track_favorite);
                        win.set_track_disliked(st.active_track_disliked);
                    }

                    match &snap.state {
                        PlaybackState::Error(PlaybackError::ClockMismatch {
                            requested_hz,
                            actual_hz,
                            reason,
                        }) => {
                            let err_key = format!("{requested_hz}:{actual_hz}:{reason:?}");
                            if st.last_error_key.as_deref() != Some(&err_key) {
                                st.last_error_key = Some(err_key);
                                win.present_clock_mismatch_error(*requested_hz, *actual_hz, reason);
                            }
                            win.set_status_text(&format!(
                                "Strict Bit-Perfect Halted ({requested_hz} Hz != {actual_hz} Hz)"
                            ));
                        }
                        PlaybackState::Error(other) => {
                            let key = format!("{other}");
                            if st.last_error_key.as_deref() != Some(&key) {
                                st.last_error_key = Some(key);
                                win.show_toast(&other.to_string());
                            }
                            win.set_status_text(&other.to_string());
                        }
                        PlaybackState::DrainingForRateSwitch {
                            from_hz,
                            to_hz,
                            next_track_id,
                        } => {
                            st.last_error_key = None;
                            win.set_status_text(&format!(
                                "Switching DAC clock {from_hz} Hz -> {to_hz} Hz ({next_track_id})…"
                            ));
                        }
                        PlaybackState::PreBuffering { track_id, .. } => {
                            st.last_error_key = None;
                            win.set_status_text(&format!("Buffering {track_id}…"));
                        }
                        PlaybackState::Seeking { target_ms } => {
                            st.last_error_key = None;
                            win.set_status_text(&format!("Seeking to {} ms…", target_ms));
                        }
                        PlaybackState::Playing | PlaybackState::Paused | PlaybackState::Idle => {
                            st.last_error_key = None;
                        }
                    }
                }
                UiUpdate::TrackSelected {
                    session_id,
                    track_id,
                    duration_ms,
                    seek_ms,
                    reuse_visuals,
                } => {
                    let mut st = state_upd.borrow_mut();
                    st.select_track(session_id, &track_id, reuse_visuals);
                    st.active_duration_ms = duration_ms;
                    if !reuse_visuals {
                        st.active_track_favorite = false;
                        st.active_track_disliked = false;
                        st.rating_op_seq = 0;
                        win.set_has_lyrics(false);
                        if let Some(lv) = win.lyrics_view() {
                            lv.set_lyrics(None);
                        }
                        win.set_artwork_texture(None);
                        win.set_active_track_id(Some(&track_id));
                    }
                    win.set_playback_position_ms(seek_ms, duration_ms);
                }
                UiUpdate::SearchResults { request_id, result } => {
                    let ids = result.as_ref().map(|page| page.items.iter()
                        .filter(|item| item.kind == SearchResultKind::Song)
                        .map(|item| item.id.clone()).collect::<Vec<_>>()).unwrap_or_default();
                    let status = match &result {
                        Ok(_) => am_core::tr("Search"),
                        Err(_) => am_core::tr("Search failed"),
                    };
                    if win.complete_search(request_id, result.map(|page| *page)) {
                        win.set_status_text(status);
                        state_upd.borrow().request_track_row_sync(&backend_for_updates, ids.into_iter(), true);
                    }
                }
                UiUpdate::LibraryLoaded(vm) => {
                    win.set_library(&vm);
                    if vm.signed_in && vm.tab == LibraryTab::Songs {
                        state_upd.borrow().request_track_row_sync(
                            &backend_for_updates, vm.items.iter().map(|item| item.id.clone()), true,
                        );
                    }
                }
                UiUpdate::LibraryArtistLoaded { request, identity, albums } => {
                    let identity = identity.map(|(id, favorite)| {
                        let state = state_upd.borrow();
                        let favorite = id.as_ref().and_then(|id| state.artist_favorite_changes.get(id))
                            .copied().unwrap_or(favorite);
                        (id, favorite)
                    });
                    win.set_library_artist(request, identity, albums);
                }
                #[cfg(feature = "online")]
                UiUpdate::ResetLibraryArtists => {
                    win.reset_library_artists();
                }
                UiUpdate::SidebarPlaylistsLoaded(items) => {
                    win.set_sidebar_playlists(&items);
                }
                UiUpdate::PlaylistEditCompleted {
                    playlist_id,
                    name,
                    description,
                } => {
                    win.apply_playlist_edit(&playlist_id, &name, &description);
                    let _ = backend_for_updates.try_send(BackendAction::RefreshSidebarPlaylists);
                }
                UiUpdate::PlaylistDeleteCompleted { playlist_id } => {
                    win.remove_playlist_from_library(&playlist_id);
                    let _ = backend_for_updates.try_send(BackendAction::RefreshSidebarPlaylists);
                }
                UiUpdate::CollectionLoaded { request, vm, target_page, extras } => {
                    if !win.is_detail_request_current(request) { continue; }
                    win.finish_detail_loading();
                    extras.install(&win, &state_upd.borrow());
                    if let Some(url) = vm.artwork_url.as_deref() {
                        win.backfill_collection_artwork(&vm.id, url);
                    }
                    win.present_loaded_collection(&vm, target_page);
                    state_upd.borrow().request_track_row_sync(
                        &backend_for_updates, vm.tracks.iter().map(|track| track.track_id.clone()), false,
                    );
                    win.set_status_text(&format!(
                        "Loaded {} ({} tracks)",
                        vm.title,
                        vm.tracks.len()
                    ));
                }
                UiUpdate::CollectionTracksAppended {
                    request,
                    collection_id,
                    start_index,
                    tracks,
                    extras,
                    album_library_state,
                } => {
                    if !win.is_detail_request_current(request) {
                        continue;
                    }
                    extras.install(&win, &state_upd.borrow());
                    if let Some((album_id, in_library)) = album_library_state {
                        win.set_album_in_library(&album_id, in_library);
                    }
                    if !tracks.is_empty() {
                        state_upd.borrow().request_track_row_sync(
                            &backend_for_updates,
                            tracks.iter().map(|track| track.track_id.clone()),
                            false,
                        );
                    }
                    win.append_collection_tracks(&collection_id, start_index, &tracks);
                }
                UiUpdate::FavoriteSongsEmpty(request) => {
                    if !win.is_detail_request_current(request) { continue; }
                    win.finish_detail_loading();
                    win.present_empty_favorite_songs();
                    win.set_status_text("Favorite Songs playlist is currently empty");
                }
                UiUpdate::ArtistDetailLoaded { request, detail, extras } => {
                    if !win.is_detail_request_current(request) { continue; }
                    win.finish_detail_loading();
                    extras.install(&win, &state_upd.borrow());
                    win.present_artist_detail(&detail);
                    if let Some(id) = &detail.catalog_id {
                        let state = state_upd.borrow();
                        let favorite = state.artist_favorite_changes.get(id).copied().or(extras.artist_favorite);
                        win.set_artist_favorite(id, favorite);
                    }
                    state_upd.borrow().request_track_row_sync(
                        &backend_for_updates, detail.top_songs.iter().map(|track| track.track_id.clone()), false,
                    );
                    win.set_status_text(&format!("Loaded artist {}", detail.name));
                }
                UiUpdate::ArtistTopSongsLoaded { artist_id, request, result } => {
                    if win.set_artist_top_songs(&artist_id, request, result.as_deref().ok()) {
                        match result {
                            Ok(tracks) => state_upd.borrow().request_track_row_sync(
                                &backend_for_updates, tracks.into_iter().map(|track| track.track_id), false,
                            ),
                            Err(Some(message)) if win.is_browsing_page(&SidebarPage::ArtistTopSongs) => {
                                win.show_toast(&message);
                            }
                            Err(_) => {}
                        }
                    }
                }
                UiUpdate::DetailFailed { request, message } => {
                    if win.is_detail_request_current(request) {
                        win.set_detail_load_status(&message);
                        win.show_toast(&message);
                    }
                }
                UiUpdate::HomeLoaded(vm) => {
                    win.set_status_text(&vm.status_message);
                    win.set_home_data(&vm);
                }
                UiUpdate::NewLoaded(vm) => {
                    win.set_status_text(&vm.status_message);
                    win.set_new_data(&vm);
                }
                UiUpdate::RadioLoaded(vm) => {
                    win.set_status_text(&vm.status_message);
                    win.set_radio_data(&vm);
                }
                UiUpdate::SearchLandingLoaded(vm) => {
                    win.set_search_landing(&vm);
                }
                UiUpdate::BrowseDrilldownLoaded(vm) => {
                    win.set_status_text(&format!("Loaded {}", vm.title));
                    win.present_browse_drilldown(&vm);
                }
                UiUpdate::SignedInChanged {
                    signed_in,
                    auth_generation,
                } => {
                    let mut state = state_upd.borrow_mut();
                    state.account_epoch = state.account_epoch.wrapping_add(1);
                    state.auth_generation = auth_generation;
                    state.row_favorite_revisions.clear();
                    state.row_library_revisions.clear();
                    state.artist_favorite_changes.clear();
                    drop(state);
                    win.set_signed_in(signed_in);
                    win.clear_artist_menu_state();
                    win.clear_track_row_state();
                }
                UiUpdate::SyncDefaultStartupPage { signed_in } => {
                    if !win.has_user_navigated() {
                        win.restore_startup_page(SidebarPage::for_startup(None, signed_in));
                    }
                }
                UiUpdate::QueueUpdated {
                    tracks,
                    source_header,
                } => {
                    win.set_queue(&tracks, source_header.as_deref());
                }
                UiUpdate::HistoryUpdated(tracks) => {
                    win.set_history(&tracks);
                }
                UiUpdate::PlaybackControls(controls) => {
                    win.set_playback_controls(controls);
                }
                UiUpdate::LyricsLoaded {
                    session_id,
                    track_id,
                    lyrics,
                } => {
                    let st = state_upd.borrow();
                    if st.accepts_visuals(session_id, &track_id) {
                        let has_lyrics = lyrics.as_ref().is_some_and(|p| !p.is_empty());
                        if let Some(lv) = win.lyrics_view() {
                            lv.set_lyrics(lyrics);
                        }
                        win.lyrics_page().set_lyrics_track_id(has_lyrics.then_some(track_id));
                    }
                }
                UiUpdate::ArtworkLoaded {
                    session_id,
                    track_id,
                    bytes,
                    palette_pair,
                    mesh,
                } => {
                    let st = state_upd.borrow();
                    if st.accepts_visuals(session_id, &track_id) {
                        let gbytes = glib::Bytes::from_owned(bytes);
                        match gdk::Texture::from_bytes(&gbytes) {
                            Ok(tex) => win.set_artwork_texture(Some(&tex)),
                            Err(e) => {
                                warn!(track_id = %track_id, error = %e, "封面解码为 gdk::Texture 失败");
                            }
                        }
                        win.set_palette_pair(Some(palette_pair));
                        win.lyrics_page().set_cover_mesh(mesh);
                    }
                }
                UiUpdate::ArtworkCleared {
                    session_id,
                    track_id,
                } => {
                    let st = state_upd.borrow();
                    if st.accepts_visuals(session_id, &track_id) {
                        win.set_artwork_texture(None);
                        win.set_palette_pair(None);
                        win.lyrics_page().set_cover_mesh(None);
                    }
                }
                UiUpdate::ThumbnailDecoded(art) => thumb_pacer.enqueue(art, &win),
                UiUpdate::ThumbnailFailed { url, target_px } => {
                    win.mark_artwork_thumbnail_failed(&url, target_px);
                }
                UiUpdate::AuthStatus(status) => {
                    win.set_auth_status(&status);
                }
                UiUpdate::WrapperHealth(health) => {
                    win.set_wrapper_health(&health);
                }
                UiUpdate::DeviceOffset(offset) => win.set_offset_state(&offset),
                UiUpdate::DeviceId(id) => {
                    win.set_device_id(&id);
                }
                UiUpdate::InitialSettings {
                    strict,
                    volume,
                    idle_inhibit,
                    startup_page_key,
                    signed_in,
                    controls,
                    lyrics_blend_plus_lighter,
                    fluid,
                    long_title_scroll,
                    lyrics_show_translations,
                    audio_quality_priority,
                    atmos_output_mode,
                    custom_hrtf_name,
                    custom_speaker_layout_name,
                    hdmi_passthrough_enabled,
                    hdmi_passthrough_supported,
                    orender_ready,
                    language,
                    pinned_playlist_ids,
                    pinned_artist_ids,
                    pinned_album_ids,
                    pinned_song_ids,
                } => {
                    win.player_bar().set_volume_config(strict, volume);
                    win.set_playback_controls(controls);
                    win.set_idle_inhibit_enabled(idle_inhibit);
                    inhib_upd.borrow_mut().set_enabled(&win, idle_inhibit);
                    win.set_lyrics_blend_plus_lighter(lyrics_blend_plus_lighter);
                    win.set_fluid_settings(fluid);
                    win.set_long_title_scroll(long_title_scroll);
                    win.set_lyrics_show_translations(lyrics_show_translations);
                    win.set_atmos_renderer_hint(orender_ready);
                    win.set_audio_quality_priority(audio_quality_priority);
                    win.set_atmos_output_config(
                        atmos_output_mode,
                        custom_hrtf_name.as_deref(),
                        custom_speaker_layout_name.as_deref(),
                    );
                    win.set_hdmi_passthrough_enabled(hdmi_passthrough_enabled);
                    win.set_hdmi_passthrough_supported(hdmi_passthrough_supported);
                    win.set_pinned_playlists(&pinned_playlist_ids);
                    win.set_pinned_artists(&pinned_artist_ids);
                    win.set_pinned_albums(&pinned_album_ids);
                    win.set_pinned_songs(&pinned_song_ids);
                    win.set_language(language);
                    win.set_signed_in(signed_in);
                    win.restore_startup_page(SidebarPage::from_persist_key(&startup_page_key));
                }
                UiUpdate::IdleInhibitEnabled(enabled) => {
                    win.set_idle_inhibit_enabled(enabled);
                    inhib_upd.borrow_mut().set_enabled(&win, enabled);
                }
                UiUpdate::AtmosPreferences {
                    audio_quality_priority,
                    hdmi_passthrough_enabled,
                } => {
                    win.set_audio_quality_priority(audio_quality_priority);
                    win.set_hdmi_passthrough_enabled(hdmi_passthrough_enabled);
                }
                UiUpdate::AtmosOutputConfig {
                    mode,
                    custom_hrtf_name,
                    custom_speaker_layout_name,
                } => {
                    win.set_atmos_output_config(
                        mode,
                        custom_hrtf_name.as_deref(),
                        custom_speaker_layout_name.as_deref(),
                    );
                }
                UiUpdate::TrackQualityState(state) => {
                    win.set_track_quality_state(state.as_ref());
                }
                UiUpdate::HdmiPassthroughSupported(supported) => {
                    win.set_hdmi_passthrough_supported(supported);
                }
                UiUpdate::PinnedPlaylists(ids) => {
                    win.set_pinned_playlists(&ids);
                }
                UiUpdate::PinnedArtists(ids) => {
                    win.set_pinned_artists(&ids);
                }
                UiUpdate::PinnedAlbums(ids) => {
                    win.set_pinned_albums(&ids);
                }
                UiUpdate::PinnedSongs(ids) => {
                    win.set_pinned_songs(&ids);
                }
                UiUpdate::CollectionFavoriteChanged { id, favorite } => {
                    win.set_collection_favorite(&id, favorite);
                }
                UiUpdate::Language(lang) => {
                    win.set_language(lang);
                }
                UiUpdate::LyricsBlendPlusLighter(enabled) => {
                    win.set_lyrics_blend_plus_lighter(enabled);
                }
                UiUpdate::LongTitleScroll(enabled) => {
                    win.set_long_title_scroll(enabled);
                }
                UiUpdate::LyricsShowTranslations(show) => {
                    win.set_lyrics_show_translations(show);
                }
                UiUpdate::CacheCleared => {
                    win.clear_thumbnail_cache();
                }
                UiUpdate::CacheSummary { summary, can_clear } => {
                    win.set_cache_summary(&summary, can_clear);
                }
                UiUpdate::TrackRatingLoaded {
                    session_id,
                    track_id,
                    rating_op_seq,
                    favorite,
                    disliked,
                } => {
                    let mut st = state_upd.borrow_mut();
                    let seq_matches = match rating_op_seq {
                        None => st.rating_op_seq == 0,
                        Some(seq) => st.rating_op_seq == seq,
                    };
                    if st.active_session_id == session_id
                        && st.active_track_id.as_deref() == Some(&track_id)
                        && seq_matches
                    {
                        st.active_track_favorite = favorite;
                        st.active_track_disliked = disliked;
                        win.set_track_favorite(favorite);
                        win.set_track_disliked(disliked);
                        win.set_track_row_favorite(&track_id, favorite);
                    }
                }
                UiUpdate::TrackRowsSynced { mut favorites, library_ids, revision, account_epoch } => {
                    let state = state_upd.borrow();
                    if state.account_epoch == account_epoch {
                        favorites.retain(|(id, _)| {
                            state.row_favorite_revisions.get(id).is_none_or(|changed| *changed < revision)
                        });
                        win.set_track_row_favorites(&favorites);
                        for (id, library_id) in library_ids {
                            if state.row_library_revisions.get(&id).is_none_or(|changed| *changed <= revision) {
                                win.set_track_row_library_id(&id, library_id.as_deref());
                            }
                        }
                    }
                }
                UiUpdate::ListFavoriteChanged { track_id, favorite, revision, session } => {
                    let mut state = state_upd.borrow_mut();
                    if state.row_favorite_revisions.get(&track_id) == Some(&revision) {
                        win.set_track_row_favorite(&track_id, favorite);
                        if let Some((session_id, seq, disliked)) = session
                            && state.active_track_id.as_deref() == Some(&track_id)
                            && state.active_session_id == session_id
                            && state.rating_op_seq == seq
                        {
                            state.active_track_favorite = favorite;
                            state.active_track_disliked = disliked;
                            win.set_track_favorite(favorite);
                            win.set_track_disliked(disliked);
                        }
                    }
                }
                UiUpdate::TrackLibraryChanged { track_id, library_id } => {
                    let mut state = state_upd.borrow_mut();
                    let revision = state.next_row_revision();
                    state.row_library_revisions.insert(track_id.clone(), revision);
                    win.set_track_row_library_id(&track_id, library_id.as_deref());
                }
                UiUpdate::AlbumMembershipChanged { album_id, in_library } => win.set_album_in_library(&album_id, in_library),
                UiUpdate::ArtistFavoriteChanged { artist_id, favorite, account_epoch } => {
                    let mut state = state_upd.borrow_mut();
                    if account_epoch == state.account_epoch {
                        state.artist_favorite_changes.insert(artist_id.clone(), favorite);
                        win.set_artist_favorite(&artist_id, Some(favorite));
                    }
                }
                UiUpdate::ArtistFavoriteLoaded {
                    artist_id, catalog_id, favorite, account_epoch,
                } => {
                    let state = state_upd.borrow();
                    if account_epoch == state.account_epoch {
                        let favorite = catalog_id.as_ref()
                            .and_then(|id| state.artist_favorite_changes.get(id))
                            .or_else(|| state.artist_favorite_changes.get(&artist_id))
                            .copied().or(favorite);
                        win.set_artist_favorite_state(&artist_id, catalog_id.as_deref(), favorite);
                    }
                }
                UiUpdate::CopyTextToClipboard { text, toast } => {
                    win.clipboard().set_text(&text);
                    win.show_toast(&toast);
                }
                UiUpdate::ShowTrackCredits { basic, pending } => {
                    win.present_track_credits_dialog(basic, pending);
                }
                UiUpdate::ShowPlaylistPicker {
                    track_id,
                    track_title,
                    playlists,
                    auth_generation,
                } => {
                    if state_upd.borrow().auth_generation == auth_generation {
                        present_playlist_picker_dialog(
                            &win,
                            track_id,
                            &track_title,
                            playlists,
                            auth_generation,
                            backend_upd.clone(),
                        );
                    }
                }
                UiUpdate::SleepTimerStatus { label } => {
                    state_upd.borrow_mut().sleep_timer_label = label;
                }
                UiUpdate::RaiseWindow => {
                    win.present();
                }
                UiUpdate::QuitApp => {
                    inhib_upd.borrow_mut().release();
                    win.close();
                }
                UiUpdate::Toast(msg) => {
                    win.show_toast(&msg);
                }
                UiUpdate::Status(msg) => {
                    win.set_status_text(&msg);
                }
            }
        }
    });

    // 3. 轻量级 250ms (4 Hz) 状态汇总定时器（播放中进度条由 HesperPlayerBar / HesperLyricsPage 的 GdkFrameClock 帧回调平滑驱动）
    let win_weak = window.downgrade();
    let clock_pos = Arc::clone(clock_reader);
    let state_pos = std::rc::Rc::clone(&bridge_state);
    glib::timeout_add_local(Duration::from_millis(250), move || {
        let Some(win) = win_weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let now_pw_ns = (glib::monotonic_time().max(0) as u64).saturating_mul(1_000);
        let duration_ms = state_pos.borrow().active_duration_ms;
        if let Some(reading) = clock_pos.extrapolated_position_ms(now_pw_ns, 0) {
            state_pos.borrow_mut().current_lyrics_generation = reading.generation;
            win.set_playback_position_ms(reading.position_ms, duration_ms);
        }
        glib::ControlFlow::Continue
    });
}

fn present_sleep_timer_dialog(
    win: &HesperWindow,
    current_status: Option<&str>,
    backend_tx: async_channel::Sender<BackendAction>,
) {
    let body = match current_status {
        Some(status) => format!("当前状态：{status}"),
        None => "选择睡眠定时时长，到期后自动暂停播放".to_string(),
    };
    let dialog = adw::AlertDialog::builder()
        .heading("睡眠定时")
        .body(&body)
        .build();
    dialog.add_response("close", "取消");
    dialog.set_close_response("close");

    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    list_box.set_margin_top(6);
    list_box.set_margin_bottom(6);

    let options = [
        ("关闭定时", SleepTimerMode::Off),
        ("15 分钟后暂停", SleepTimerMode::Minutes(15)),
        ("30 分钟后暂停", SleepTimerMode::Minutes(30)),
        ("45 分钟后暂停", SleepTimerMode::Minutes(45)),
        ("60 分钟后暂停", SleepTimerMode::Minutes(60)),
        ("当前曲目播完后暂停", SleepTimerMode::EndOfTrack),
    ];

    for (label, mode) in options {
        let btn = gtk::Button::with_label(label);
        btn.add_css_class("flat");
        let tx = backend_tx.clone();
        let dlg_weak = dialog.downgrade();
        btn.connect_clicked(move |_| {
            let _ = tx.try_send(BackendAction::SetSleepTimer(mode));
            if let Some(d) = dlg_weak.upgrade() {
                d.force_close();
            }
        });
        list_box.append(&btn);
    }

    dialog.set_extra_child(Some(&list_box));
    dialog.present(Some(win));
}

fn present_playlist_picker_dialog(
    win: &HesperWindow,
    track_id: String,
    track_title: &str,
    playlists: Vec<(String, String)>,
    auth_generation: u64,
    backend_tx: async_channel::Sender<BackendAction>,
) {
    let dialog = adw::AlertDialog::builder()
        .heading(am_core::tr("Add to Playlist"))
        .body(format!(
            "{}「{track_title}」",
            am_core::tr("Choose a playlist for")
        ))
        .content_width(460)
        .build();
    dialog.add_css_class("hesper-m3-dialog");
    dialog.add_response("close", "取消");
    dialog.set_close_response("close");

    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    list_box.set_margin_top(6);
    list_box.set_margin_bottom(6);

    for (playlist_id, playlist_name) in playlists {
        let btn = gtk::Button::with_label(&playlist_name);
        btn.add_css_class("flat");
        let tx = backend_tx.clone();
        let tid = track_id.clone();
        let pid = playlist_id;
        let pname = playlist_name;
        let dlg_weak = dialog.downgrade();
        btn.connect_clicked(move |_| {
            let _ = tx.try_send(BackendAction::ConfirmAddTrackToPlaylist {
                track_id: tid.clone(),
                playlist_id: pid.clone(),
                playlist_name: pname.clone(),
                auth_generation,
            });
            if let Some(d) = dlg_weak.upgrade() {
                d.force_close();
            }
        });
        list_box.append(&btn);
    }

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .max_content_height(300)
        .propagate_natural_height(true)
        .child(&list_box)
        .build();

    dialog.set_extra_child(Some(&scroller));
    dialog.present(Some(win));
}

async fn run_backend_coordinator(
    engine: Arc<LocalPlaybackEngine>,
    mut cmd_rx: tokio::sync::mpsc::Receiver<PlaybackCommand>,
    backend_rx: async_channel::Receiver<BackendAction>,
    #[cfg_attr(not(feature = "online"), allow(unused_variables))] backend_tx: async_channel::Sender<
        BackendAction,
    >,
    ui_tx: async_channel::Sender<UiUpdate>,
    mpris_upd_tx: async_channel::Sender<MprisUpdate>,
) {
    let (mut config, config_path) =
        match tokio::task::spawn_blocking(HesperConfig::load_or_init).await {
            Ok(Ok(res)) => res,
            Ok(Err(e)) => {
                warn!("加载 config.toml 失败，使用内存默认配置: {e}");
                let fallback_path = HesperConfig::default_config_path()
                    .unwrap_or_else(|_| PathBuf::from("config.toml"));
                (HesperConfig::default(), fallback_path)
            }
            Err(e) => {
                warn!("加载配置任务异常: {e}");
                (HesperConfig::default(), PathBuf::from("config.toml"))
            }
        };

    let controls = config.playback_controls();
    let mut queue_engine: PlaybackQueueEngine<QueueTrack> = PlaybackQueueEngine::new(controls);
    let playback_session_path = config_path.with_file_name(PlaybackSession::FILE_NAME);
    let mut saved_session = match tokio::task::spawn_blocking({
        let path = playback_session_path.clone();
        move || PlaybackSession::load_at(&path)
    })
    .await
    {
        Ok(Ok(session)) => session,
        Ok(Err(err)) => {
            warn!("Could not load playback session: {err}");
            PlaybackSession::default()
        }
        Err(err) => {
            warn!("Playback session load task failed: {err}");
            PlaybackSession::default()
        }
    };
    for track in saved_session.history.iter().rev().cloned() {
        queue_engine.record_history(QueueTrack::from_session(track));
    }
    push_playback_history(&ui_tx, &queue_engine).await;

    engine.set_audio_preferences(
        config.audio_quality_priority,
        config.hdmi_passthrough_enabled,
    );
    engine.set_atmos_output_mode(config.atmos_output_mode);
    // 校验托管副本是否仍存在于数据目录（防止外部手动删除导致显示过时文件名）
    if config.custom_hrtf_name.is_some()
        && !HesperConfig::managed_custom_hrtf_path().is_ok_and(|p| p.is_file())
    {
        config.custom_hrtf_name = None;
    }
    if config.custom_speaker_layout_name.is_some()
        && !HesperConfig::managed_custom_speaker_layout_path().is_ok_and(|p| p.is_file())
    {
        config.custom_speaker_layout_name = None;
    }

    let (initial_sink, initial_hdmi_supported) = tokio::task::spawn_blocking({
        let eng = Arc::clone(&engine);
        move || {
            (
                eng.query_active_sink_name().unwrap_or_default(),
                eng.query_sink_supports_iec958_eac3(),
            )
        }
    })
    .await
    .unwrap_or_default();

    let mut strict = config.strict_bit_perfect;
    let mut volume = if strict {
        1.0
    } else {
        config.volume.clamp(0.0, 1.0)
    };
    let mut active_sink_name = initial_sink;
    let mut active_hdmi_supported = initial_hdmi_supported;
    let mut active_route_mode = if strict {
        OutputRouteMode::PcmBitPerfect
    } else {
        OutputRouteMode::PcmStandard
    };

    let cache_store: Option<Arc<XdgCacheStore>> =
        match tokio::task::spawn_blocking(XdgCacheStore::default_xdg).await {
            Ok(Ok(store)) => Some(Arc::new(store)),
            Ok(Err(e)) => {
                warn!("初始化 XDG 媒体缓存目录失败: {e}");
                None
            }
            Err(e) => {
                warn!("初始化 XDG 缓存任务异常: {e}");
                None
            }
        };

    engine.snapshot_sender().send_modify(|s| {
        s.strict_bit_perfect = strict;
        s.volume = volume;
        s.active_sink_name = active_sink_name.clone();
        s.route_mode = active_route_mode;
    });

    #[cfg(feature = "online")]
    let (http_client, amp_client, prefetch_coord) = match default_http_client() {
        Ok(http) => {
            let dev_provider = Arc::new(DeveloperTokenProvider::from_config(http.clone(), &config));
            let keyring = Arc::new(KeyringStore::new());
            let auth = Arc::new(AuthSessionManager::new(dev_provider, keyring));
            let amp = Arc::new(AmpClient::new(http.clone(), auth));
            let prefetch = Arc::new(PrefetchCoordinator::default());
            (Some(http), Some(amp), Some(prefetch))
        }
        Err(e) => {
            warn!("初始化在线 HTTP 客户端失败: {e}");
            (None, None, None)
        }
    };

    #[cfg(feature = "online")]
    let initial_signed_in = if let Some(amp) = amp_client.as_ref() {
        matches!(amp.auth().media_user_token().await, Ok(Some(_)))
    } else {
        false
    };
    #[cfg(not(feature = "online"))]
    let initial_signed_in = false;
    let startup_page_key = config
        .resolve_startup_page_key(initial_signed_in)
        .to_string();

    let _ = ui_tx
        .send(UiUpdate::InitialSettings {
            strict,
            volume,
            idle_inhibit: config.idle_inhibit_enabled,
            startup_page_key: startup_page_key.clone(),
            signed_in: initial_signed_in,
            controls,
            lyrics_blend_plus_lighter: config.lyrics_blend_plus_lighter,
            fluid: config.fluid,
            long_title_scroll: config.long_title_scroll,
            lyrics_show_translations: config.lyrics_show_translations,
            audio_quality_priority: config.audio_quality_priority,
            atmos_output_mode: config.atmos_output_mode,
            custom_hrtf_name: config.custom_hrtf_name.clone(),
            custom_speaker_layout_name: config.custom_speaker_layout_name.clone(),
            hdmi_passthrough_enabled: config.hdmi_passthrough_enabled,
            hdmi_passthrough_supported: active_hdmi_supported,
            orender_ready: am_audio::OrenderDiscovery::probe().is_ready(),
            language: config.language,
            pinned_playlist_ids: config.pinned_playlist_ids.clone(),
            pinned_artist_ids: config.pinned_artist_ids.clone(),
            pinned_album_ids: config.pinned_album_ids.clone(),
            pinned_song_ids: config.pinned_song_ids.clone(),
        })
        .await;
    let _ = mpris_upd_tx
        .send(MprisUpdate::PlaybackControls(controls))
        .await;
    push_cache_summary(cache_store.as_ref(), &ui_tx).await;
    let _ = ui_tx
        .send(UiUpdate::DeviceId(config.device_id.clone()))
        .await;
    let initial_offset = OffsetState::from_store(
        active_sink_name.clone(),
        active_route_mode,
        config.lyrics_offsets.clone(),
    );
    let _ = ui_tx.send(UiUpdate::DeviceOffset(initial_offset)).await;

    queue_engine.restore_queue(
        saved_session
            .tracks
            .iter()
            .cloned()
            .map(|track| {
                let origin = track.origin;
                (QueueTrack::from_session(track), origin)
            })
            .collect(),
        saved_session.current_index,
        saved_session.source.clone(),
        saved_session.shuffle_order.clone(),
    );
    #[cfg_attr(not(feature = "online"), allow(unused_mut))]
    let mut search_song_cache: HashMap<String, QueueTrack> = HashMap::new();
    // A new search drops the previous HTTP future. Poll it alongside playback,
    // so a slow storefront never blocks the coordinator's transport commands.
    let mut search_job: std::pin::Pin<Box<dyn Future<Output = SearchOutcome> + Send>> =
        Box::pin(std::future::pending());
    #[cfg_attr(not(feature = "online"), allow(unused_mut))]
    #[cfg(feature = "online")]
    let mut search_kind_cache: HashMap<String, SearchResultKind> = HashMap::new();
    #[cfg_attr(not(feature = "online"), allow(unused_mut, unused_variables))]
    let mut library_signed_in = initial_signed_in;
    #[cfg_attr(
        not(feature = "online"),
        allow(unused_mut, unused_variables, unused_assignments)
    )]
    let mut active_library_tab = SidebarPage::from_persist_key(&startup_page_key)
        .library_tab()
        .unwrap_or_default();
    #[cfg_attr(
        not(feature = "online"),
        allow(unused_mut, unused_variables, unused_assignments)
    )]
    let mut active_sidebar_page = SidebarPage::from_persist_key(&startup_page_key);
    #[cfg_attr(
        not(feature = "online"),
        allow(unused_mut, unused_variables, unused_assignments)
    )]
    let mut autoplay_in_flight = false;
    #[cfg_attr(not(feature = "online"), allow(unused_mut, unused_variables))]
    let mut autoplay_play_when_ready = false;
    #[cfg(feature = "online")]
    let mut last_autoplay_empty_seed: Option<String> = None;
    #[cfg_attr(
        not(feature = "online"),
        allow(unused_mut, unused_variables, unused_assignments)
    )]
    let mut station_cont_in_flight = false;
    #[cfg_attr(not(feature = "online"), allow(unused_mut, unused_variables))]
    let mut station_cont_play_when_ready = false;
    #[cfg(feature = "online")]
    let mut station_last_empty_id: Option<String> = None;
    #[cfg(feature = "online")]
    let artwork_sources = Arc::new(ArtworkSources {
        store: cache_store.clone(),
        ..Default::default()
    });

    #[cfg(feature = "online")]
    let mut storefront = "us".to_string();
    #[cfg(feature = "online")]
    let mut lib_cache = OnlineLibraryCache {
        artwork_sources: Arc::clone(&artwork_sources),
        detail_signed_in: library_signed_in,
        ..Default::default()
    };
    #[cfg(feature = "online")]
    let mut active_challenge_id: Option<String>;
    #[cfg(feature = "online")]
    let mut active_2fa_handle: Option<TwoFactorChallengeHandle> = None;
    #[cfg(feature = "online")]
    let mut current_online_plan: Option<(String, Arc<ResolvedOnlineTrackPlan>)> = None;
    #[cfg(feature = "online")]
    let mut prefetch_task: Option<tokio::task::JoinHandle<()>> = None;

    #[cfg(feature = "online")]
    let mut wrapper_client: Option<WrapperClient> = http_client
        .as_ref()
        .and_then(|http| WrapperClient::new(&config.wrapper_url, http.clone()).ok());
    #[cfg(feature = "online")]
    let mut wrapper_state: WrapperHealthState;

    let (worker_done_tx, mut worker_done_rx) =
        tokio::sync::mpsc::channel::<PlaybackWorkerOutcome>(8);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (lib_fetch_tx, mut lib_fetch_rx) = tokio::sync::mpsc::channel::<LibraryFetchOutcome>(16);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (sidebar_pl_tx, mut sidebar_pl_rx) =
        tokio::sync::mpsc::channel::<SidebarPlaylistsOutcome>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (detail_fetch_tx, mut detail_fetch_rx) =
        tokio::sync::mpsc::channel::<DetailFetchOutcome>(8);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (lib_mutation_tx, mut lib_mutation_rx) =
        tokio::sync::mpsc::channel::<LibraryMutationEvent>(8);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (autoplay_tx, mut autoplay_rx) = tokio::sync::mpsc::channel::<AutoplayFetchOutcome>(8);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (station_tx, mut station_rx) =
        tokio::sync::mpsc::channel::<Result<(String, String, Vec<QueueTrack>), String>>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (home_tx, mut home_rx) = tokio::sync::mpsc::channel::<HomeFetchOutcome>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (new_tx, mut new_rx) = tokio::sync::mpsc::channel::<NewFetchOutcome>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (radio_tx, mut radio_rx) = tokio::sync::mpsc::channel::<RadioFetchOutcome>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (search_landing_tx, mut search_landing_rx) =
        tokio::sync::mpsc::channel::<SearchLandingOutcome>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (drilldown_tx, mut drilldown_rx) = tokio::sync::mpsc::channel::<BrowseDrilldownOutcome>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables, unused_mut))]
    let (station_next_tx, mut station_next_rx) =
        tokio::sync::mpsc::channel::<StationContinuationOutcome>(4);
    #[cfg(feature = "online")]
    let disc_txs = DiscoverySenders {
        home: home_tx.clone(),
        new: new_tx.clone(),
        radio: radio_tx.clone(),
        search_landing: search_landing_tx.clone(),
    };
    let (sleep_fire_tx, mut sleep_fire_rx) = tokio::sync::mpsc::channel::<()>(2);
    let mut sleep_timer_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut sleep_after_current_track = false;
    let mut active_session_id: u64 = 0;
    let mut active_ctrl: Option<Arc<InteractiveTrackControl>> = None;
    if let Some(track) = queue_engine.current_track() {
        active_session_id = 1;
        engine.reset_clock_for_track_transition(saved_session.position_ms);
        let _ = ui_tx
            .send(UiUpdate::TrackSelected {
                session_id: active_session_id,
                track_id: track.id.clone(),
                duration_ms: track.duration_ms,
                seek_ms: saved_session.position_ms,
                reuse_visuals: false,
            })
            .await;
        engine.snapshot_sender().send_modify(|snapshot| {
            snapshot.current_track = Some(track.to_metadata());
            snapshot.state = PlaybackState::Paused;
        });
    }
    if !queue_engine.is_empty() {
        push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false).await;
    }
    #[cfg(feature = "online")]
    let restored_artwork_started = if let (Some(track), Some(amp)) =
        (queue_engine.current_track(), amp_client.as_ref())
        && track.artwork_url.is_some()
    {
        spawn_artwork_task(
            active_session_id,
            Arc::clone(amp),
            storefront.clone(),
            track.clone(),
            cache_store.clone(),
            ui_tx.clone(),
            mpris_upd_tx.clone(),
        );
        true
    } else {
        false
    };

    // 启动即后台异步探测账号会话、Wrapper v2 回环服务与动态用户歌单
    #[cfg(feature = "online")]
    {
        let (health, session_restored) = probe_wrapper_health_with_restore(
            http_client.as_ref(),
            &config.wrapper_url,
            &mut wrapper_client,
            true,
        )
        .await;
        wrapper_state = health.state;
        active_challenge_id = health.challenge_id.clone();
        let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
        if let Some(amp) = amp_client.as_ref() {
            sync_wrapper_credentials_if_needed(
                amp,
                wrapper_client.as_ref(),
                wrapper_state.is_authenticated_online(),
                session_restored,
            )
            .await;
            let (auth_st, detected_sf) = probe_auth_status(
                amp,
                &config.device_id,
                wrapper_state.is_authenticated_online(),
            )
            .await;
            if let Some(sf) = detected_sf {
                storefront = sf;
            }
            // Resolve the restored track's real source tier during startup so the
            // quality badge is populated before the first play action. Keep the
            // resolved plan in the same in-memory prefetch cache used by playback.
            if wrapper_state.is_authenticated_online()
                && let (Some(http), Some(wrapper), Some(track), Some(prefetch)) = (
                    http_client.as_ref(),
                    wrapper_client.as_ref(),
                    queue_engine.current_track(),
                    prefetch_coord.as_ref(),
                )
            {
                let target_quality = engine.audio_quality_priority();
                let http = http.clone();
                let amp = Arc::clone(amp);
                let wrapper = wrapper.clone();
                let prefetch = Arc::clone(prefetch);
                let track_id = track.id.clone();
                let storefront = storefront.clone();
                let ui_tx = ui_tx.clone();
                tokio::spawn(async move {
                    if let Ok(plan) = resolve_online_track_plan_with_priority(
                        &track_id,
                        &storefront,
                        target_quality,
                        &http,
                        Some(amp.as_ref()),
                        &wrapper,
                        WrapperPriority::P2BackgroundPrefetch,
                    )
                    .await
                    .map(Arc::new)
                    {
                        prefetch
                            .store_plan_for_priority(&track_id, target_quality, Arc::clone(&plan))
                            .await;
                        let _ = ui_tx
                            .send(UiUpdate::TrackQualityState(Some(
                                build_track_quality_state(&track_id, &plan, None, false),
                            )))
                            .await;
                    }
                });
            }
            if let Some(track) = queue_engine.current_track() {
                if !restored_artwork_started {
                    spawn_artwork_task(
                        active_session_id,
                        Arc::clone(amp),
                        storefront.clone(),
                        track.clone(),
                        cache_store.clone(),
                        ui_tx.clone(),
                        mpris_upd_tx.clone(),
                    );
                }
                spawn_lyrics_task(
                    active_session_id,
                    Arc::clone(amp),
                    storefront.clone(),
                    track.id.clone(),
                    cache_store.clone(),
                    ui_tx.clone(),
                );
                spawn_track_rating_task(
                    active_session_id,
                    Arc::clone(amp),
                    track.id.clone(),
                    ui_tx.clone(),
                );
            }
            let _ = ui_tx.send(UiUpdate::AuthStatus(auth_st.clone())).await;
            handle_auth_state_update(
                auth_st.has_media_user_token,
                false,
                &config,
                amp,
                &storefront,
                !wrapper_state.is_authenticated_online(),
                &mut library_signed_in,
                active_library_tab,
                &mut lib_cache,
                &lib_fetch_tx,
                &sidebar_pl_tx,
                &ui_tx,
            )
            .await;
            lib_cache.discovery.take_pending_auth_refresh();
            spawn_discovery_for_page_if_needed(
                &active_sidebar_page,
                false,
                amp,
                &storefront,
                library_signed_in,
                !wrapper_state.is_authenticated_online(),
                &mut lib_cache.discovery,
                &disc_txs,
                &ui_tx,
            )
            .await;
        }
    }

    let mut snap_watch = engine.controller().subscribe_snapshots();
    let mut event_rx = engine.controller().subscribe_events();
    let session_clock = engine.clock_reader();
    let mut last_session_save = Instant::now();
    let mut save_session_now = false;
    let mut last_saved_session_id = active_session_id;
    let mut hotplug_tick = tokio::time::interval(Duration::from_secs(1));
    hotplug_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_seen_topology = engine.topology_version();

    loop {
        tokio::select! {
            _ = hotplug_tick.tick() => {
                save_session_now |= last_session_save.elapsed() >= Duration::from_secs(5);
                let current_topo = engine.topology_version();
                if current_topo != last_seen_topology {
                    last_seen_topology = current_topo;
                    let eng = Arc::clone(&engine);
                    if let Ok((maybe_sink, hdmi_supported)) = tokio::task::spawn_blocking(move || {
                        (
                            eng.query_active_sink_name(),
                            eng.query_sink_supports_iec958_eac3(),
                        )
                    })
                    .await
                    {
                        if hdmi_supported != active_hdmi_supported {
                            active_hdmi_supported = hdmi_supported;
                            let _ = ui_tx
                                .send(UiUpdate::HdmiPassthroughSupported(hdmi_supported))
                                .await;
                        }
                        if active_ctrl.is_none()
                            && let Some(new_sink) = maybe_sink
                            && new_sink != active_sink_name
                        {
                            let prev = active_sink_name.clone();
                            engine.snapshot_sender().send_modify(|s| {
                                s.active_sink_name = new_sink.clone();
                            });
                            let _ = ui_tx
                                .send(UiUpdate::Status(format!(
                                    "Audio output changed ({prev} -> {new_sink})"
                                )))
                                .await;
                        }
                    }
                }
            }

            ev = event_rx.recv() => {
                if matches!(
                    ev,
                    Ok(PlaybackEvent::TrackChanged(_) | PlaybackEvent::Seeked { .. })
                ) {
                    save_session_now = true;
                }
                if let Ok(PlaybackEvent::AudioDeviceChanged {
                    previous_sink,
                    current_sink,
                    reconnected,
                }) = ev
                    && reconnected
                {
                    let label = if current_sink.is_empty() {
                        "default sink".to_string()
                    } else {
                        current_sink.clone()
                    };
                    let _ = ui_tx
                        .send(UiUpdate::Toast(format!(
                            "Audio device switched ({previous_sink} -> {label}); clock re-verified"
                        )))
                        .await;
                    let _ = ui_tx
                        .send(UiUpdate::Status(format!("Audio output active: {label}")))
                        .await;
                    let eng = Arc::clone(&engine);
                    if let Ok(hdmi_supported) =
                        tokio::task::spawn_blocking(move || eng.query_sink_supports_iec958_eac3())
                            .await
                        && hdmi_supported != active_hdmi_supported
                    {
                        active_hdmi_supported = hdmi_supported;
                        let _ = ui_tx
                            .send(UiUpdate::HdmiPassthroughSupported(hdmi_supported))
                            .await;
                    }
                }
            }

            changed = snap_watch.changed() => {
                if changed.is_ok() {
                    let snap = snap_watch.borrow_and_update().clone();
                    save_session_now |= matches!(snap.state, PlaybackState::Paused);
                    let sink_changed = !snap.active_sink_name.is_empty() && snap.active_sink_name != active_sink_name;
                    let mode_changed = snap.route_mode != active_route_mode;
                    if sink_changed {
                        active_sink_name = snap.active_sink_name.clone();
                    }
                    if mode_changed {
                        active_route_mode = snap.route_mode;
                    }
                    if sink_changed || mode_changed {
                        let state = OffsetState::for_device(
                            &active_sink_name,
                            active_route_mode,
                            &config.lyrics_offsets,
                        );
                        let _ = ui_tx.send(UiUpdate::DeviceOffset(state)).await;
                    }
                }
            }

            Some(lib_outcome) = lib_fetch_rx.recv() => {
                #[cfg(feature = "online")]
                {
                    let tab = lib_outcome.tab;
                    let tab_idx = library_tab_index(tab);
                    if lib_outcome.request_seq != lib_cache.pages[tab_idx].request_seq {
                        continue;
                    }
                    lib_cache.pages[tab_idx].in_flight = false;
                    match lib_outcome.result {
                        Ok(fetched) => {
                            for (sid, qt) in fetched.songs {
                                search_song_cache.insert(sid, qt);
                            }
                            for (cid, kind) in fetched.collection_kinds {
                                lib_cache.collection_kinds.insert(cid, kind);
                            }
                            for (aid, cid) in fetched.artist_catalog_ids {
                                if let Some(cid) = &cid {
                                    lib_cache.artist_library_ids.insert(cid.clone(), aid.clone());
                                }
                                lib_cache.artist_catalog_ids.insert(aid, cid);
                            }
                            if lib_outcome.reset {
                                lib_cache.pages[tab_idx].reset_keep_in_flight();
                            }
                            lib_cache.pages[tab_idx].append_page(
                                fetched.items,
                                fetched.next_offset,
                                fetched.total,
                                fetched.has_more,
                            );
                            lib_cache.pages[tab_idx].loaded_once = true;
                            lib_cache.pages[tab_idx].failed_reset = None;
                            lib_cache.pages[tab_idx].last_fetched_at = Some(Instant::now());
                            let vm = lib_cache.pages[tab_idx].to_view_model(tab, true);
                            let count = vm.items.len();
                            let _ = ui_tx.send(UiUpdate::LibraryLoaded(vm)).await;
                            if active_library_tab == tab {
                                let _ = ui_tx
                                    .send(UiUpdate::Status(format!(
                                        "{} synced ({count} items)",
                                        tab.title()
                                    )))
                                    .await;
                            }
                        }
                        Err(e) => {
                            if matches!(e, AmpError::Auth(_))
                                && let Some(amp) = amp_client.as_ref()
                            {
                                handle_auth_state_update(
                                    false,
                                    false,
                                    &config,
                                    amp,
                                    &storefront,
                                    !wrapper_state.is_authenticated_online(),
                                    &mut library_signed_in,
                                    active_library_tab,
                                    &mut lib_cache,
                                    &lib_fetch_tx,
                                    &sidebar_pl_tx,
                                    &ui_tx,
                                )
                                .await;
                            } else {
                                let state = &mut lib_cache.pages[tab_idx];
                                state.failed_reset = Some(lib_outcome.reset);
                                let vm = state.to_view_model(tab, library_signed_in);
                                let _ = ui_tx.send(UiUpdate::LibraryLoaded(vm)).await;
                            }
                            if active_library_tab == tab {
                                let _ = ui_tx.send(UiUpdate::Toast(e.user_toast_message())).await;
                            }
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = lib_outcome;
            }

            Some(sp_outcome) = sidebar_pl_rx.recv() => {
                #[cfg(feature = "online")]
                {
                    if sp_outcome.request_seq != lib_cache.sidebar_seq {
                        continue;
                    }
                    lib_cache.sidebar_in_flight = false;
                    match sp_outcome.result {
                        Ok(items) => {
                            lib_cache.favorite_playlist_id = items
                                .iter()
                                .find(|p| p.is_favorite_songs)
                                .map(|p| p.id.clone());
                            lib_cache.sidebar_playlists = items.clone();
                            lib_cache.sidebar_loaded_once = true;
                            let _ = ui_tx.send(UiUpdate::SidebarPlaylistsLoaded(items)).await;
                        }
                        Err(e) => {
                            if matches!(e, AmpError::Auth(_))
                                && let Some(amp) = amp_client.as_ref()
                            {
                                handle_auth_state_update(
                                    false,
                                    false,
                                    &config,
                                    amp,
                                    &storefront,
                                    !wrapper_state.is_authenticated_online(),
                                    &mut library_signed_in,
                                    active_library_tab,
                                    &mut lib_cache,
                                    &lib_fetch_tx,
                                    &sidebar_pl_tx,
                                    &ui_tx,
                                )
                                .await;
                            }
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = sp_outcome;
            }

            Some(outcome) = detail_fetch_rx.recv() => {
                #[cfg(feature = "online")]
                if let Some(amp) = amp_client.as_ref() {
                    if lib_cache.detail_in_flight.get(&outcome.key).map(|load| load.sequence) != Some(outcome.sequence) {
                        continue;
                    }
                    if outcome.complete {
                        lib_cache.detail_in_flight.remove(&outcome.key);
                    }
                    let progress = outcome.progress;
                    match outcome.result {
                        Ok(mut detail) => {
                            lib_cache.reconcile_album_membership(&mut detail.data, outcome.sequence);
                            if let Some(progress) = progress {
                                match &detail.data {
                                    DetailData::Collection(collection) => {
                                        search_song_cache.extend(collection.tracks.iter().map(|track| {
                                            (track.id.clone(), QueueTrack::from_catalog_song(track))
                                        }));
                                        if progress.initial {
                                            publish_detail(&mut lib_cache, &outcome.key, &detail, &storefront, amp, &queue_engine,
                                                &mut search_song_cache, &detail_fetch_tx, &ui_tx).await;
                                        } else if let Some((active, request, _)) = &lib_cache.active_detail
                                            && *active == outcome.key
                                        {
                                            let current = queue_engine.current_track().map(|track| track.id.as_str());
                                            let tracks = collection.tracks.iter().enumerate()
                                                .map(|(offset, track)| catalog_song_to_track_list_item(
                                                    progress.start_index + offset,
                                                    track,
                                                    current,
                                                ))
                                                .collect();
                                            let _ = ui_tx.send(UiUpdate::CollectionTracksAppended {
                                                request: *request,
                                                collection_id: collection.id.clone(),
                                                start_index: progress.start_index,
                                                tracks,
                                                extras: Arc::clone(&detail.extras),
                                                album_library_state: collection.album.as_ref().map(|album| {
                                                    (collection.id.clone(), album.in_library)
                                                }),
                                            }).await;
                                        }
                                    }
                                    DetailData::Artist(_) | DetailData::EmptyFavorites => {
                                        publish_detail(&mut lib_cache, &outcome.key, &detail, &storefront, amp, &queue_engine,
                                            &mut search_song_cache, &detail_fetch_tx, &ui_tx).await;
                                    }
                                }
                            } else if outcome.complete {
                                if let DetailData::Collection(collection) = &detail.data {
                                    lib_cache.playlist_removals_pending.remove(&collection.id);
                                }
                                lib_cache.cache_detail(&outcome.key, &detail);
                                if detail.streamed
                                    && let DetailData::Collection(collection) = &detail.data
                                {
                                    lib_cache.remember_visible_detail(&detail.data, true);
                                    search_song_cache.extend(collection.tracks.iter().map(|track| {
                                        (track.id.clone(), QueueTrack::from_catalog_song(track))
                                    }));
                                    if let Some((active, request, _)) = &lib_cache.active_detail
                                        && *active == outcome.key
                                    {
                                        let start = detail.progress_rows_sent.min(collection.tracks.len());
                                        let current = queue_engine.current_track().map(|track| track.id.as_str());
                                        let tracks = collection.tracks.iter().enumerate()
                                            .skip(start)
                                            .map(|(index, track)| catalog_song_to_track_list_item(index, track, current))
                                            .collect();
                                        let _ = ui_tx.send(UiUpdate::CollectionTracksAppended {
                                            request: *request,
                                            collection_id: collection.id.clone(),
                                            start_index: start,
                                            tracks,
                                            extras: Arc::clone(&detail.extras),
                                            album_library_state: collection.album.as_ref().map(|album| {
                                                (collection.id.clone(), album.in_library)
                                            }),
                                        }).await;
                                    }
                                } else {
                                    publish_detail(&mut lib_cache, &outcome.key, &detail, &storefront, amp, &queue_engine,
                                        &mut search_song_cache, &detail_fetch_tx, &ui_tx).await;
                                }
                            }
                        }
                        Err(error) => {
                            if let DetailKey::Collection { id, kind: CatalogCollectionKind::Playlist, .. } = &outcome.key
                                && lib_cache.playlist_removals_pending.remove(id)
                            {
                                lib_cache.details.remove(&outcome.key);
                                lib_cache.visible_details.retain(|data| {
                                    !matches!(data, DetailData::Collection(collection) if collection.id == *id)
                                });
                                lib_cache.complete_visible_collections.remove(id);
                            }
                            if let Some((key, request, _)) = &lib_cache.active_detail
                                && *key == outcome.key
                            {
                                let has_stale_detail = lib_cache
                                    .details
                                    .get(&outcome.key)
                                    .is_some_and(|entry| {
                                        entry.fetched_at.elapsed() < DETAIL_CACHE_MAX_AGE
                                    });
                                if !has_stale_detail {
                                    let _ = ui_tx.try_send(UiUpdate::DetailFailed {
                                        request: *request,
                                        message: error.user_toast_message(),
                                    });
                                }
                                if matches!(error, AmpError::Auth(_)) {
                                    handle_auth_state_update(false, false, &config, amp, &storefront,
                                        !wrapper_state.is_authenticated_online(), &mut library_signed_in,
                                        active_library_tab, &mut lib_cache, &lib_fetch_tx, &sidebar_pl_tx, &ui_tx).await;
                                }
                            }
                        }
                    }
                    lib_cache.prune_album_membership_writes();
                    lib_cache.prefetch_selected_artist(amp, &storefront, &detail_fetch_tx);
                }
                #[cfg(not(feature = "online"))]
                let _ = outcome;
            }

            Some(mut_ev) = lib_mutation_rx.recv() => {
                #[cfg(feature = "online")]
                if library_signed_in && let Some(amp) = amp_client.as_ref() {
                    let preview_mode = !wrapper_state.is_authenticated_online();
                    match mut_ev {
                        LibraryMutationEvent::AddedTrackToLibrary
                        | LibraryMutationEvent::RemovedTrackFromLibrary { .. }
                        | LibraryMutationEvent::AlbumMembershipChanged { .. } => {
                            match mut_ev {
                                LibraryMutationEvent::AlbumMembershipChanged { album_id, in_library } => {
                                    for id in lib_cache.update_album_membership(&album_id, in_library) {
                                        let _ = ui_tx.try_send(UiUpdate::AlbumMembershipChanged { album_id: id, in_library });
                                    }
                                }
                                LibraryMutationEvent::RemovedTrackFromLibrary { library_id } => {
                                    lib_cache.details.retain(|_, entry| {
                                        !matches!(&entry.ready.data, DetailData::Collection(collection)
                                            if collection.album.as_ref().is_some_and(|album| album.catalog_id.is_some())
                                                && collection.tracks.iter().any(|song| song.library_id.as_deref() == Some(&library_id)))
                                    });
                                }
                                _ => {}
                            }
                            for tab in [
                                LibraryTab::RecentlyAdded,
                                LibraryTab::Songs,
                                LibraryTab::Albums,
                            ] {
                                lib_cache.pages[library_tab_index(tab)].invalidate();
                                if active_library_tab == tab {
                                    spawn_library_tab_fetch(
                                        amp,
                                        &storefront,
                                        tab,
                                        0,
                                        true,
                                        preview_mode,
                                        &mut lib_cache.pages[library_tab_index(tab)],
                                        &lib_fetch_tx,
                                    );
                                }
                            }
                        }
                        LibraryMutationEvent::ChangedTrackFavorite => {
                            if let Some(fav_id) = lib_cache.favorite_playlist_id.clone() {
                                lib_cache.refresh_playlist_detail(amp, &storefront, &fav_id, &detail_fetch_tx);
                            } else {
                                lib_cache.cancel_detail(&DetailKey::Favorites);
                                if let Some((key @ DetailKey::Favorites, _, _)) = lib_cache.active_detail.clone() {
                                    lib_cache.fetch_detail(amp, &storefront, key, false, &detail_fetch_tx);
                                }
                            }
                            spawn_sidebar_playlists_fetch(
                                amp,
                                &mut lib_cache.sidebar_seq,
                                &mut lib_cache.sidebar_in_flight,
                                &sidebar_pl_tx,
                            );
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = mut_ev;
            }

            Some(ap_outcome) = autoplay_rx.recv() => {
                #[cfg_attr(not(feature = "online"), allow(unused_assignments))]
                {
                    autoplay_in_flight = false;
                }
                let play_now = autoplay_play_when_ready;
                autoplay_play_when_ready = false;

                #[cfg(feature = "online")]
                match ap_outcome.result {
                    Ok(songs) => {
                        let existing: HashSet<String> = queue_engine
                            .queue()
                            .iter()
                            .map(|t| t.id.clone())
                            .collect();
                        let mut new_tracks = Vec::new();
                        for song in songs {
                            if !existing.contains(&song.id) {
                                let qt = QueueTrack::from_catalog_song(&song);
                                search_song_cache.insert(qt.id.clone(), qt.clone());
                                new_tracks.push(qt);
                            }
                        }
                        let first_new_idx = queue_engine.len();
                        let added = queue_engine.extend_autoplay(new_tracks);
                        if added > 0 {
                            last_autoplay_empty_seed = None;
                            if play_now
                                && let Some(track) = queue_engine.select_index(first_new_idx).cloned()
                            {
                                push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    track,
                                    0,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                ).await;
                            } else {
                                push_queue(
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &queue_engine,
                                    active_ctrl.is_some(),
                                ).await;
                            }
                            let _ = ui_tx
                                .send(UiUpdate::Status(format!(
                                    "∞ Autoplay added {added} related tracks"
                                )))
                                .await;
                        } else {
                            last_autoplay_empty_seed = Some(ap_outcome.seed_track_id);
                            if play_now {
                                let eng = Arc::clone(&engine);
                                let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                                push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false).await;
                                let _ = ui_tx.send(UiUpdate::Status("∞ Autoplay found no more related tracks".to_string())).await;
                            }
                        }
                    }
                    Err(e) => {
                        last_autoplay_empty_seed = Some(ap_outcome.seed_track_id);
                        if play_now {
                            let eng = Arc::clone(&engine);
                            let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false).await;
                            let _ = ui_tx.send(UiUpdate::Toast(format!("∞ Autoplay failed: {e}"))).await;
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = (ap_outcome, play_now);
            }

            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    PlaybackCommand::Pause => {
                        if let Some(ctrl) = active_ctrl.as_ref() {
                            ctrl.set_paused(true);
                            let _ = engine.set_paused(true);
                        }
                        save_session_now = true;
                    }
                    PlaybackCommand::Resume => {
                        if let Some(ctrl) = active_ctrl.as_ref() {
                            ctrl.set_paused(false);
                            let _ = engine.set_paused(false);
                        } else if let Some(track) = queue_engine.current_track().cloned() {
                            #[cfg(feature = "online")]
                            {
                                let seek_ms = paused_resume_position(&engine, &track);
                                push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    track,
                                    seek_ms,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                ).await;
                            }
                            #[cfg(not(feature = "online"))]
                            {
                                let _ = track;
                                let _ = ui_tx.send(UiUpdate::Toast("当前构建未启用 online feature，仅支持无头 play-local".to_string())).await;
                            }
                        }
                    }
                    PlaybackCommand::SeekMs(ms) => {
                        #[cfg(feature = "online")]
                        let handled_online_seek = if active_ctrl.is_some()
                            && let Some(track) = queue_engine.current_track().cloned()
                            && current_online_plan
                                .as_ref()
                                .is_some_and(|(id, _)| id == &track.id)
                        {
                            active_session_id = active_session_id.wrapping_add(1);
                            start_track_session(
                                active_session_id,
                                track,
                                ms,
                                false,
                                true,
                                strict,
                                volume,
                                Arc::clone(&engine),
                                &mut active_ctrl,
                                &mut current_online_plan,
                                &mut prefetch_task,
                                &storefront,
                                amp_client.as_ref(),
                                http_client.as_ref(),
                                &config.wrapper_url,
                                &mut wrapper_client,
                                prefetch_coord.as_ref(),
                                &mut wrapper_state,
                                &queue_engine,
                                cache_store.as_ref(),
                                &ui_tx,
                                &mpris_upd_tx,
                                &worker_done_tx,
                            )
                            .await;
                            true
                        } else {
                            false
                        };
                        #[cfg(not(feature = "online"))]
                        let handled_online_seek = false;

                        if !handled_online_seek
                            && let Some(ctrl) = active_ctrl.as_ref()
                        {
                            ctrl.request_seek_ms(ms);
                        } else if !handled_online_seek
                            && let Some(track) = queue_engine.current_track()
                            && engine.controller().snapshot().state == PlaybackState::Paused
                        {
                            let seek_ms = seekable_position(ms, track.duration_ms);
                            engine.reset_clock_for_track_transition(seek_ms);
                            let _ = ui_tx.send(UiUpdate::TrackSelected {
                                session_id: active_session_id,
                                track_id: track.id.clone(),
                                duration_ms: track.duration_ms,
                                seek_ms,
                                reuse_visuals: true,
                            }).await;
                            let _ = engine.event_sender().send(PlaybackEvent::Seeked {
                                position_ms: seek_ms,
                            });
                            save_session_now = true;
                        }
                    }
                    PlaybackCommand::SetVolume(v) => {
                        let clamped = v.clamp(0.0, 1.0);
                        volume = if strict { 1.0 } else { clamped };
                        config.volume = volume;
                        persist_config_async(&config, &config_path);
                        if let Some(ctrl) = active_ctrl.as_ref() {
                            ctrl.set_volume(volume);
                        } else {
                            let _ = engine.set_volume(volume);
                            engine.snapshot_sender().send_modify(|s| s.volume = volume);
                        }
                    }
                    PlaybackCommand::SetStrictBitPerfect(next_strict) => {
                        strict = next_strict;
                        config.strict_bit_perfect = strict;
                        if strict {
                            volume = 1.0;
                            config.volume = 1.0;
                        }
                        persist_config_async(&config, &config_path);
                        if let Some(ctrl) = active_ctrl.as_ref() {
                            if strict {
                                ctrl.set_volume(1.0);
                            }
                            ctrl.set_strict(strict);
                        } else {
                            if strict {
                                let _ = engine.set_volume(1.0);
                            }
                            engine.snapshot_sender().send_modify(|s| {
                                s.strict_bit_perfect = strict;
                                s.route_mode = if strict {
                                    OutputRouteMode::PcmBitPerfect
                                } else {
                                    OutputRouteMode::PcmStandard
                                };
                                if strict {
                                    s.volume = 1.0;
                                }
                            });
                        }
                    }
                    PlaybackCommand::Next => {
                        match queue_engine.step_next() {
                            QueueAdvance::PlayIndex(next_idx) => {
                                if let Some(track) = queue_engine.queue().get(next_idx).cloned() {
                                    push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                                    #[cfg(feature = "online")]
                                    {
                                        active_session_id = active_session_id.wrapping_add(1);
                                        start_track_session(
                                            active_session_id,
                                            track.clone(),
                                            0,
                                            false,
                                            false,
                                            strict,
                                            volume,
                                            Arc::clone(&engine),
                                            &mut active_ctrl,
                                            &mut current_online_plan,
                                            &mut prefetch_task,
                                            &storefront,
                                            amp_client.as_ref(),
                                            http_client.as_ref(),
                                            &config.wrapper_url,
                                            &mut wrapper_client,
                                            prefetch_coord.as_ref(),
                                            &mut wrapper_state,
                                            &queue_engine,
                                            cache_store.as_ref(),
                                            &ui_tx,
                                            &mpris_upd_tx,
                                            &worker_done_tx,
                                        ).await;
                                        if matches!(queue_engine.source(), QueueSource::Station { .. }) {
                                            maybe_spawn_station_continuation(
                                                &queue_engine,
                                                &mut station_cont_in_flight,
                                                false,
                                                &mut station_cont_play_when_ready,
                                                &mut station_last_empty_id,
                                                amp_client.as_ref(),
                                                library_signed_in,
                                                &station_next_tx,
                                            );
                                        } else {
                                            maybe_spawn_autoplay_prefill(
                                                &queue_engine,
                                                &mut autoplay_in_flight,
                                                false,
                                                &mut autoplay_play_when_ready,
                                                &mut last_autoplay_empty_seed,
                                                amp_client.as_ref(),
                                                &storefront,
                                                Some(&track),
                                                &autoplay_tx,
                                            );
                                        }
                                    }
                                    #[cfg(not(feature = "online"))]
                                    let _ = track;
                                }
                            }
                            QueueAdvance::NeedAutoplay { seed_track_id } => {
                                #[cfg(feature = "online")]
                                {
                                    if matches!(queue_engine.source(), QueueSource::Station { .. }) {
                                        if maybe_spawn_station_continuation(
                                            &queue_engine,
                                            &mut station_cont_in_flight,
                                            true,
                                            &mut station_cont_play_when_ready,
                                            &mut station_last_empty_id,
                                            amp_client.as_ref(),
                                            library_signed_in,
                                            &station_next_tx,
                                        ) || station_cont_in_flight
                                        {
                                            let _ = ui_tx
                                                .send(UiUpdate::Status(
                                                    "Radio station fetching next tracks…".to_string(),
                                                ))
                                                .await;
                                        } else {
                                            let _ = ui_tx
                                                .send(UiUpdate::Status(
                                                    "Reached end of station queue".to_string(),
                                                ))
                                                .await;
                                        }
                                    } else {
                                        let seed_track = seed_track_id
                                            .as_deref()
                                            .and_then(|id| search_song_cache.get(id))
                                            .or_else(|| queue_engine.current_track())
                                            .or_else(|| queue_engine.history().first());
                                        if !maybe_spawn_autoplay_prefill(
                                            &queue_engine,
                                            &mut autoplay_in_flight,
                                            true,
                                            &mut autoplay_play_when_ready,
                                            &mut last_autoplay_empty_seed,
                                            amp_client.as_ref(),
                                            &storefront,
                                            seed_track,
                                            &autoplay_tx,
                                        ) && !autoplay_in_flight
                                        {
                                            let _ = ui_tx
                                                .send(UiUpdate::Status(
                                                    "Reached end of queue".to_string(),
                                                ))
                                                .await;
                                        } else {
                                            let _ = ui_tx
                                                .send(UiUpdate::Status(
                                                    "∞ Autoplay fetching related tracks…".to_string(),
                                                ))
                                                .await;
                                        }
                                    }
                                }
                                #[cfg(not(feature = "online"))]
                                let _ = seed_track_id;
                            }
                            QueueAdvance::Stop => {
                                #[cfg(feature = "online")]
                                {
                                    if matches!(queue_engine.source(), QueueSource::Station { .. })
                                        && (maybe_spawn_station_continuation(
                                            &queue_engine,
                                            &mut station_cont_in_flight,
                                            true,
                                            &mut station_cont_play_when_ready,
                                            &mut station_last_empty_id,
                                            amp_client.as_ref(),
                                            library_signed_in,
                                            &station_next_tx,
                                        ) || station_cont_in_flight)
                                    {
                                        let _ = ui_tx
                                            .send(UiUpdate::Status(
                                                "Radio station fetching next tracks…".to_string(),
                                            ))
                                            .await;
                                        continue;
                                    }
                                }
                                if let Some(ctrl) = active_ctrl.take() {
                                    ctrl.request_cancel();
                                }
                                let eng = Arc::clone(&engine);
                                let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                                push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false).await;
                                let _ = ui_tx.send(UiUpdate::Status("Reached end of queue".to_string())).await;
                            }
                        }
                    }
                    PlaybackCommand::Previous => {
                        match queue_engine.step_previous() {
                            QueueAdvance::PlayIndex(prev_idx) => {
                                if let Some(track) = queue_engine.queue().get(prev_idx).cloned() {
                                    push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                                    #[cfg(feature = "online")]
                                    {
                                        active_session_id = active_session_id.wrapping_add(1);
                                        start_track_session(
                                            active_session_id,
                                            track,
                                            0,
                                            false,
                                            false,
                                            strict,
                                            volume,
                                            Arc::clone(&engine),
                                            &mut active_ctrl,
                                            &mut current_online_plan,
                                            &mut prefetch_task,
                                            &storefront,
                                            amp_client.as_ref(),
                                            http_client.as_ref(),
                                            &config.wrapper_url,
                                            &mut wrapper_client,
                                            prefetch_coord.as_ref(),
                                            &mut wrapper_state,
                                            &queue_engine,
                                            cache_store.as_ref(),
                                            &ui_tx,
                                            &mpris_upd_tx,
                                            &worker_done_tx,
                                        ).await;
                                    }
                                    #[cfg(not(feature = "online"))]
                                    let _ = track;
                                }
                            }
                            QueueAdvance::NeedAutoplay { .. } | QueueAdvance::Stop => {}
                        }
                    }
                    PlaybackCommand::Stop => {
                        active_session_id = active_session_id.wrapping_add(1);
                        #[cfg(feature = "online")]
                        if let Some(h) = prefetch_task.take() {
                            h.abort();
                        }
                        if let Some(ctrl) = active_ctrl.take() {
                            ctrl.request_cancel();
                        }
                        let _ = ui_tx.send(UiUpdate::TrackQualityState(None)).await;
                        let eng = Arc::clone(&engine);
                        let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                    }
                    PlaybackCommand::PlayLocalFiles { paths } => {
                        if let Some(first_path) = paths.into_iter().next() {
                            active_session_id = active_session_id.wrapping_add(1);
                            let _ = ui_tx.send(UiUpdate::TrackQualityState(None)).await;
                            if let Some(ctrl) = active_ctrl.take() {
                                ctrl.request_cancel();
                            }
                            let ctrl = Arc::new(InteractiveTrackControl::new(strict, volume));
                            active_ctrl = Some(Arc::clone(&ctrl));
                            let title = first_path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("Local File")
                                .to_string();
                            let source = DecoderTrackSource {
                                track_id: format!("local-{}", active_session_id),
                                title,
                                artist: "Local Lossless".to_string(),
                                album: String::new(),
                                start_pts_ms: 0,
                                post_open_seek_ms: None,
                                open_decoder: Box::new(move |tok| {
                                    let dec = FfmpegDecoder::open_file(&first_path, tok)
                                        .map_err(|e| PlaybackError::AudioFailure(e.to_string()))?;
                                    Ok(Box::new(dec) as Box<dyn AudioDecoder>)
                                }),
                            };
                            spawn_interactive_worker(
                                active_session_id,
                                Arc::clone(&engine),
                                source,
                                ctrl,
                                true,
                                None,
                                worker_done_tx.clone(),
                            );
                        }
                    }
                }
            }

            Some(()) = sleep_fire_rx.recv() => {
                sleep_timer_task = None;
                sleep_after_current_track = false;
                let _ = ui_tx.send(UiUpdate::SleepTimerStatus { label: None }).await;
                if let Some(ctrl) = active_ctrl.as_ref() {
                    ctrl.set_paused(true);
                    let _ = engine.set_paused(true);
                }
                let _ = ui_tx
                    .send(UiUpdate::Toast("睡眠定时已到，已暂停播放".to_string()))
                    .await;
            }

            Some(station_res) = station_rx.recv() => {
                #[cfg(feature = "online")]
                match station_res {
                    Ok((station_id, station_name, tracks)) => {
                        if tracks.is_empty() {
                            let _ = ui_tx
                                .send(UiUpdate::Toast("未能获取到可播放电台曲目".to_string()))
                                .await;
                        } else {
                            last_autoplay_empty_seed = None;
                            station_last_empty_id = None;
                            for t in &tracks {
                                search_song_cache.insert(t.id.clone(), t.clone());
                            }
                            let count = tracks.len();
                            queue_engine.replace_queue_with_source(
                                tracks,
                                Some(0),
                                QueueSource::Station {
                                    id: station_id,
                                    name: station_name.clone(),
                                },
                            );
                            let first = queue_engine.current_track().cloned().expect("non-empty station");
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                            active_session_id = active_session_id.wrapping_add(1);
                            start_track_session(
                                active_session_id,
                                first.clone(),
                                0,
                                false,
                                false,
                                strict,
                                volume,
                                Arc::clone(&engine),
                                &mut active_ctrl,
                                &mut current_online_plan,
                                &mut prefetch_task,
                                &storefront,
                                amp_client.as_ref(),
                                http_client.as_ref(),
                                &config.wrapper_url,
                                &mut wrapper_client,
                                prefetch_coord.as_ref(),
                                &mut wrapper_state,
                                &queue_engine,
                                cache_store.as_ref(),
                                &ui_tx,
                                &mpris_upd_tx,
                                &worker_done_tx,
                            )
                            .await;
                            maybe_spawn_station_continuation(
                                &queue_engine,
                                &mut station_cont_in_flight,
                                false,
                                &mut station_cont_play_when_ready,
                                &mut station_last_empty_id,
                                amp_client.as_ref(),
                                library_signed_in,
                                &station_next_tx,
                            );
                            let _ = ui_tx
                                .send(UiUpdate::Toast(format!(
                                    "已开启电台「{station_name}」（{count} 首）"
                                )))
                                .await;
                        }
                    }
                    Err(msg) => {
                        let _ = ui_tx.send(UiUpdate::Toast(msg)).await;
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = station_res;
            }

            Some(home_outcome) = home_rx.recv() => {
                #[cfg(feature = "online")]
                {
                    if home_outcome.request_seq == lib_cache.discovery.home_seq {
                        lib_cache.discovery.home_in_flight = false;
                        match home_outcome.result {
                            Ok(data) => {
                                let preview = !wrapper_state.is_authenticated_online();
                                let vm = home_data_to_ui(
                                    &data,
                                    true,
                                    preview,
                                    &mut search_song_cache,
                                    &mut search_kind_cache,
                                    &mut lib_cache.collection_kinds,
                                );
                                lib_cache.discovery.home_cache = Some(CachedEntry {
                                    value: vm.clone(),
                                    fetched_at: Instant::now(),
                                    signed_in: true,
                                    genre_id: None,
                                });
                                let _ = ui_tx.send(UiUpdate::HomeLoaded(vm)).await;
                            }
                            Err(e) => {
                                if matches!(e, AmpError::Auth(_))
                                    && let Some(amp) = amp_client.as_ref()
                                {
                                    handle_auth_state_update(
                                        false,
                                        false,
                                        &config,
                                        amp,
                                        &storefront,
                                        !wrapper_state.is_authenticated_online(),
                                        &mut library_signed_in,
                                        active_library_tab,
                                        &mut lib_cache,
                                        &lib_fetch_tx,
                                        &sidebar_pl_tx,
                                        &ui_tx,
                                    )
                                    .await;
                                } else {
                                    let _ = ui_tx
                                        .send(UiUpdate::HomeLoaded(HomePageViewModel {
                                            signed_in: library_signed_in,
                                            shelves: Vec::new(),
                                            status_message: format!("Home load failed: {e}"),
                                        }))
                                        .await;
                                    let _ = ui_tx
                                        .send(UiUpdate::Toast(format!("Failed to load Home: {e}")))
                                        .await;
                                }
                            }
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = home_outcome;
            }

            Some(new_outcome) = new_rx.recv() => {
                #[cfg(feature = "online")]
                {
                    if new_outcome.request_seq == lib_cache.discovery.new_seq {
                        lib_cache.discovery.new_in_flight = false;
                        match new_outcome.result {
                            Ok(data) => {
                                let preview = !wrapper_state.is_authenticated_online();
                                let (vm, queue_tracks) = new_data_to_ui(
                                    &data,
                                    new_outcome.genre_id.clone(),
                                    preview,
                                    queue_engine.current_track().map(|t| t.id.as_str()),
                                    &mut search_song_cache,
                                    &mut search_kind_cache,
                                    &mut lib_cache.collection_kinds,
                                );
                                lib_cache.discovery.new_top_songs = queue_tracks;
                                lib_cache.discovery.new_cache = Some(CachedEntry {
                                    value: vm.clone(),
                                    fetched_at: Instant::now(),
                                    signed_in: new_outcome.signed_in,
                                    genre_id: new_outcome.genre_id,
                                });
                                let _ = ui_tx.send(UiUpdate::NewLoaded(vm)).await;
                            }
                            Err(e) => {
                                let _ = ui_tx
                                    .send(UiUpdate::NewLoaded(NewPageViewModel {
                                        selected_genre_id: new_outcome.genre_id,
                                        status_message: format!("Failed to load New: {e}"),
                                        ..Default::default()
                                    }))
                                    .await;
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(format!("Failed to load New: {e}")))
                                    .await;
                            }
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = new_outcome;
            }

            Some(radio_outcome) = radio_rx.recv() => {
                #[cfg(feature = "online")]
                {
                    if radio_outcome.request_seq == lib_cache.discovery.radio_seq {
                        lib_cache.discovery.radio_in_flight = false;
                        match radio_outcome.result {
                            Ok(data) => {
                                let preview = !wrapper_state.is_authenticated_online();
                                let vm = radio_data_to_ui(
                                    &data,
                                    radio_outcome.signed_in,
                                    preview,
                                    &mut search_song_cache,
                                    &mut search_kind_cache,
                                    &mut lib_cache.collection_kinds,
                                );
                                lib_cache.discovery.radio_cache = Some(CachedEntry {
                                    value: vm.clone(),
                                    fetched_at: Instant::now(),
                                    signed_in: radio_outcome.signed_in,
                                    genre_id: None,
                                });
                                let _ = ui_tx.send(UiUpdate::RadioLoaded(vm)).await;
                            }
                            Err(e) => {
                                if matches!(e, AmpError::Auth(_))
                                    && let Some(amp) = amp_client.as_ref()
                                {
                                    handle_auth_state_update(
                                        false,
                                        false,
                                        &config,
                                        amp,
                                        &storefront,
                                        !wrapper_state.is_authenticated_online(),
                                        &mut library_signed_in,
                                        active_library_tab,
                                        &mut lib_cache,
                                        &lib_fetch_tx,
                                        &sidebar_pl_tx,
                                        &ui_tx,
                                    )
                                    .await;
                                } else {
                                    let _ = ui_tx
                                        .send(UiUpdate::RadioLoaded(RadioPageViewModel {
                                            signed_in: library_signed_in,
                                            status_message: format!("Failed to load Radio: {e}"),
                                            ..Default::default()
                                        }))
                                        .await;
                                    let _ = ui_tx
                                        .send(UiUpdate::Toast(format!("Failed to load Radio: {e}")))
                                        .await;
                                }
                            }
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = radio_outcome;
            }

            outcome = &mut search_job => {
                search_job = Box::pin(std::future::pending());
                #[cfg(feature = "online")]
                {
                    let result = outcome.result.map(|data| {
                        Box::new(search_results_to_ui(
                            data, !wrapper_state.is_authenticated_online(),
                            &mut search_song_cache, &mut search_kind_cache,
                        ))
                    }).map_err(|err| format!("{}: {err}", am_core::tr("Search failed")));
                    let _ = ui_tx.send(UiUpdate::SearchResults { request_id: outcome.request_id, result }).await;
                }
                #[cfg(not(feature = "online"))]
                let _ = outcome;
            }

            Some(sl_outcome) = search_landing_rx.recv() => {
                #[cfg(feature = "online")]
                {
                    if sl_outcome.request_seq == lib_cache.discovery.search_landing_seq {
                        lib_cache.discovery.search_landing_in_flight = false;
                        match sl_outcome.result {
                            Ok(data) => {
                                let vm = search_landing_to_ui(&data);
                                lib_cache.discovery.search_landing_cache = Some(CachedEntry {
                                    value: vm.clone(),
                                    fetched_at: Instant::now(),
                                    signed_in: false,
                                    genre_id: None,
                                });
                                let _ = ui_tx.send(UiUpdate::SearchLandingLoaded(vm)).await;
                            }
                            Err(e) => {
                                let _ = ui_tx
                                    .send(UiUpdate::SearchLandingLoaded(SearchLandingViewModel {
                                        status_message: format!("Browse categories unavailable: {e}"),
                                        ..Default::default()
                                    }))
                                    .await;
                            }
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = sl_outcome;
            }

            Some(dd_outcome) = drilldown_rx.recv() => {
                #[cfg(feature = "online")]
                {
                    if dd_outcome.request_seq == lib_cache.discovery.drilldown_seq {
                        match dd_outcome.result {
                            Ok((shelves, songs, subtitle)) => {
                                let preview = !wrapper_state.is_authenticated_online();
                                let current_id = queue_engine.current_track().map(|t| t.id.as_str());
                                let ui_shelves = shelves
                                    .iter()
                                    .map(|s| {
                                        discovery_shelf_to_ui(
                                            s,
                                            preview,
                                            &mut search_song_cache,
                                            &mut search_kind_cache,
                                            &mut lib_cache.collection_kinds,
                                        )
                                    })
                                    .collect();
                                let mut queue_tracks = Vec::with_capacity(songs.len());
                                let mut ui_songs = Vec::with_capacity(songs.len());
                                for (idx, s) in songs.iter().enumerate() {
                                    let qt = QueueTrack::from_catalog_song(s);
                                    search_song_cache.insert(qt.id.clone(), qt.clone());
                                    queue_tracks.push(qt);
                                    ui_songs.push(catalog_song_to_track_list_item(idx, s, current_id));
                                }
                                lib_cache.discovery.drilldown_title = dd_outcome.title.clone();
                                lib_cache.discovery.drilldown_top_songs = queue_tracks;
                                let _ = ui_tx
                                    .send(UiUpdate::BrowseDrilldownLoaded(BrowseDrilldownViewModel {
                                        title: dd_outcome.title,
                                        subtitle,
                                        shelves: ui_shelves,
                                        songs: ui_songs,
                                    }))
                                    .await;
                            }
                            Err(e) => {
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(format!("Failed to load category: {e}")))
                                    .await;
                            }
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = dd_outcome;
            }

            Some(sc_outcome) = station_next_rx.recv() => {
                #[cfg_attr(not(feature = "online"), allow(unused_assignments))]
                {
                    station_cont_in_flight = false;
                }
                let play_now = station_cont_play_when_ready;
                station_cont_play_when_ready = false;

                #[cfg(feature = "online")]
                {
                    let matches_active_station = matches!(
                        queue_engine.source(),
                        QueueSource::Station { id, .. } if id == &sc_outcome.station_id
                    );
                    if !matches_active_station {
                        continue;
                    }
                    match sc_outcome.result {
                        Ok(songs) => {
                            let mut existing: HashSet<String> = queue_engine
                                .queue()
                                .iter()
                                .map(|t| t.id.clone())
                                .collect();
                            for h in queue_engine.history().iter().take(10) {
                                existing.insert(h.id.clone());
                            }
                            let mut new_tracks = Vec::new();
                            for song in songs {
                                if !existing.contains(&song.id) {
                                    existing.insert(song.id.clone());
                                    let qt = QueueTrack::from_catalog_song(&song);
                                    search_song_cache.insert(qt.id.clone(), qt.clone());
                                    new_tracks.push(qt);
                                }
                            }
                            let first_new_idx = queue_engine.len();
                            let added = queue_engine.extend(new_tracks);
                            if added > 0 {
                                station_last_empty_id = None;
                                if play_now
                                    && let Some(track) = queue_engine.select_index(first_new_idx).cloned()
                                {
                                    push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true)
                                        .await;
                                    active_session_id = active_session_id.wrapping_add(1);
                                    start_track_session(
                                        active_session_id,
                                        track,
                                        0,
                                        false,
                                        false,
                                        strict,
                                        volume,
                                        Arc::clone(&engine),
                                        &mut active_ctrl,
                                        &mut current_online_plan,
                                        &mut prefetch_task,
                                        &storefront,
                                        amp_client.as_ref(),
                                        http_client.as_ref(),
                                        &config.wrapper_url,
                                        &mut wrapper_client,
                                        prefetch_coord.as_ref(),
                                        &mut wrapper_state,
                                        &queue_engine,
                                        cache_store.as_ref(),
                                        &ui_tx,
                                        &mpris_upd_tx,
                                        &worker_done_tx,
                                    )
                                    .await;
                                } else {
                                    push_queue(
                                        &ui_tx,
                                        &mpris_upd_tx,
                                        &queue_engine,
                                        active_ctrl.is_some(),
                                    )
                                    .await;
                                }
                                let _ = ui_tx
                                    .send(UiUpdate::Status(format!(
                                        "Radio station queued {added} more tracks"
                                    )))
                                    .await;
                            } else {
                                station_last_empty_id = Some(sc_outcome.station_id);
                                if play_now {
                                    let eng = Arc::clone(&engine);
                                    let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain())
                                        .await;
                                    push_queue(
                                        &ui_tx,
                                        &mpris_upd_tx,
                                        &queue_engine,
                                        false,
                                    )
                                    .await;
                                    let _ = ui_tx
                                        .send(UiUpdate::Toast(
                                            "No more playable tracks available for this station"
                                                .to_string(),
                                        ))
                                        .await;
                                }
                            }
                        }
                        Err(e) => {
                            station_last_empty_id = Some(sc_outcome.station_id);
                            if play_now {
                                let eng = Arc::clone(&engine);
                                let _ =
                                    tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                                push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false)
                                    .await;
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(format!(
                                        "Radio station continuation failed: {e}"
                                    )))
                                    .await;
                            }
                        }
                    }
                }
                #[cfg(not(feature = "online"))]
                let _ = (sc_outcome, play_now);
            }

            Some(outcome) = worker_done_rx.recv() => {
                match outcome {
                    PlaybackWorkerOutcome::Started(track) => {
                        queue_engine.record_history(track);
                        save_session_now = true;
                        push_playback_history(&ui_tx, &queue_engine).await;
                    }
                    PlaybackWorkerOutcome::Finished { session_id, result } => {
                        if session_id != active_session_id {
                            continue;
                        }
                        active_ctrl = None;
                        match result {
                            Ok(TrackEndReason::Completed) => {
                                if sleep_after_current_track {
                                    sleep_after_current_track = false;
                                    let _ = ui_tx
                                        .send(UiUpdate::SleepTimerStatus { label: None })
                                        .await;
                                    let eng = Arc::clone(&engine);
                                    let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                                    push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false).await;
                                    let _ = ui_tx
                                        .send(UiUpdate::Toast("睡眠定时：当前曲目已播完并停止".to_string()))
                                        .await;
                                    continue;
                                }
                                match queue_engine.advance_on_complete() {
                                    QueueAdvance::PlayIndex(next_idx) => {
                                        if let Some(track) = queue_engine.queue().get(next_idx).cloned() {
                                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                                            #[cfg(feature = "online")]
                                            {
                                                active_session_id = active_session_id.wrapping_add(1);
                                                start_track_session(
                                                    active_session_id,
                                                    track.clone(),
                                                    0,
                                                    true,
                                                    false,
                                                    strict,
                                                    volume,
                                                    Arc::clone(&engine),
                                                    &mut active_ctrl,
                                                    &mut current_online_plan,
                                                    &mut prefetch_task,
                                                    &storefront,
                                                    amp_client.as_ref(),
                                                    http_client.as_ref(),
                                                    &config.wrapper_url,
                                                    &mut wrapper_client,
                                                    prefetch_coord.as_ref(),
                                                    &mut wrapper_state,
                                                    &queue_engine,
                                                    cache_store.as_ref(),
                                                    &ui_tx,
                                                    &mpris_upd_tx,
                                                    &worker_done_tx,
                                                ).await;
                                                if matches!(
                                                    queue_engine.source(),
                                                    QueueSource::Station { .. }
                                                ) {
                                                    maybe_spawn_station_continuation(
                                                        &queue_engine,
                                                        &mut station_cont_in_flight,
                                                        false,
                                                        &mut station_cont_play_when_ready,
                                                        &mut station_last_empty_id,
                                                        amp_client.as_ref(),
                                                        library_signed_in,
                                                        &station_next_tx,
                                                    );
                                                } else {
                                                    maybe_spawn_autoplay_prefill(
                                                        &queue_engine,
                                                        &mut autoplay_in_flight,
                                                        false,
                                                        &mut autoplay_play_when_ready,
                                                        &mut last_autoplay_empty_seed,
                                                        amp_client.as_ref(),
                                                        &storefront,
                                                        Some(&track),
                                                        &autoplay_tx,
                                                    );
                                                }
                                            }
                                            #[cfg(not(feature = "online"))]
                                            let _ = track;
                                        }
                                    }
                                    QueueAdvance::NeedAutoplay { seed_track_id } => {
                                        #[cfg(feature = "online")]
                                        {
                                            if matches!(
                                                queue_engine.source(),
                                                QueueSource::Station { .. }
                                            ) {
                                                if maybe_spawn_station_continuation(
                                                    &queue_engine,
                                                    &mut station_cont_in_flight,
                                                    true,
                                                    &mut station_cont_play_when_ready,
                                                    &mut station_last_empty_id,
                                                    amp_client.as_ref(),
                                                    library_signed_in,
                                                    &station_next_tx,
                                                ) || station_cont_in_flight
                                                {
                                                    let _ = ui_tx
                                                        .send(UiUpdate::Status(
                                                            "Radio station fetching next tracks…"
                                                                .to_string(),
                                                        ))
                                                        .await;
                                                } else {
                                                    let eng = Arc::clone(&engine);
                                                    let _ = tokio::task::spawn_blocking(move || {
                                                        eng.stop_and_drain()
                                                    })
                                                    .await;
                                                    push_queue(
                                                        &ui_tx,
                                                        &mpris_upd_tx,
                                                        &queue_engine,
                                                        false,
                                                    )
                                                    .await;
                                                    let _ = ui_tx
                                                        .send(UiUpdate::Status(
                                                            "Playback completed".to_string(),
                                                        ))
                                                        .await;
                                                }
                                            } else {
                                                let seed_track = seed_track_id
                                                    .as_deref()
                                                    .and_then(|id| search_song_cache.get(id))
                                                    .or_else(|| queue_engine.current_track())
                                                    .or_else(|| queue_engine.history().first());
                                                if maybe_spawn_autoplay_prefill(
                                                    &queue_engine,
                                                    &mut autoplay_in_flight,
                                                    true,
                                                    &mut autoplay_play_when_ready,
                                                    &mut last_autoplay_empty_seed,
                                                    amp_client.as_ref(),
                                                    &storefront,
                                                    seed_track,
                                                    &autoplay_tx,
                                                ) || autoplay_in_flight
                                                {
                                                    let _ = ui_tx
                                                        .send(UiUpdate::Status(
                                                            "∞ Autoplay fetching related tracks…"
                                                                .to_string(),
                                                        ))
                                                        .await;
                                                } else {
                                                    let eng = Arc::clone(&engine);
                                                    let _ = tokio::task::spawn_blocking(move || {
                                                        eng.stop_and_drain()
                                                    })
                                                    .await;
                                                    push_queue(
                                                        &ui_tx,
                                                        &mpris_upd_tx,
                                                        &queue_engine,
                                                        false,
                                                    )
                                                    .await;
                                                    let _ = ui_tx
                                                        .send(UiUpdate::Status(
                                                            "Playback completed".to_string(),
                                                        ))
                                                        .await;
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "online"))]
                                        {
                                            let _ = seed_track_id;
                                            let eng = Arc::clone(&engine);
                                            let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false).await;
                                            let _ = ui_tx.send(UiUpdate::Status("Playback completed".to_string())).await;
                                        }
                                    }
                                    QueueAdvance::Stop => {
                                        #[cfg(feature = "online")]
                                        {
                                            if matches!(
                                                queue_engine.source(),
                                                QueueSource::Station { .. }
                                            ) && (maybe_spawn_station_continuation(
                                                &queue_engine,
                                                &mut station_cont_in_flight,
                                                true,
                                                &mut station_cont_play_when_ready,
                                                &mut station_last_empty_id,
                                                amp_client.as_ref(),
                                                library_signed_in,
                                                &station_next_tx,
                                            ) || station_cont_in_flight)
                                            {
                                                let _ = ui_tx
                                                    .send(UiUpdate::Status(
                                                        "Radio station fetching next tracks…"
                                                            .to_string(),
                                                    ))
                                                    .await;
                                                continue;
                                            }
                                        }
                                        let eng = Arc::clone(&engine);
                                        let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                                        push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false).await;
                                        let _ = ui_tx.send(UiUpdate::Status("Playback completed".to_string())).await;
                                    }
                                }
                            }
                            Ok(TrackEndReason::SeekRestartRequired(target_ms)) => {
                                #[cfg(feature = "online")]
                                {
                                    if let Some(track) = queue_engine.current_track().cloned() {
                                        active_session_id = active_session_id.wrapping_add(1);
                                        start_track_session(
                                            active_session_id,
                                            track,
                                            target_ms,
                                            false,
                                            true,
                                            strict,
                                            volume,
                                            Arc::clone(&engine),
                                            &mut active_ctrl,
                                            &mut current_online_plan,
                                            &mut prefetch_task,
                                            &storefront,
                                            amp_client.as_ref(),
                                            http_client.as_ref(),
                                            &config.wrapper_url,
                                            &mut wrapper_client,
                                            prefetch_coord.as_ref(),
                                            &mut wrapper_state,
                                            &queue_engine,
                                            cache_store.as_ref(),
                                            &ui_tx,
                                            &mpris_upd_tx,
                                            &worker_done_tx,
                                        ).await;
                                    }
                                }
                                #[cfg(not(feature = "online"))]
                                let _ = target_ms;
                            }
                            Ok(TrackEndReason::Cancelled) => {}
                            Err(err) => {
                                #[cfg(feature = "online")]
                                if let Some(prefetch) = prefetch_coord.as_ref()
                                    && let Some(track) = queue_engine.current_track()
                                {
                                    prefetch.invalidate_plan(&track.id).await;
                                    prefetch.invalidate_temari(&track.id).await;
                                    if current_online_plan
                                        .as_ref()
                                        .is_some_and(|(id, _)| id == &track.id)
                                    {
                                        current_online_plan = None;
                                    }
                                }
                                engine.snapshot_sender().send_modify(|s| {
                                    s.state = PlaybackState::Error(err.clone());
                                });
                            }
                        }
                    }
                }
            }

            act = backend_rx.recv() => {
                let Ok(action) = act else { break; };
                #[cfg(feature = "online")]
                {
                    let generation = match &action {
                        BackendAction::PlaylistEditCommitted { auth_generation, .. } => Some(*auth_generation),
                        BackendAction::PlaylistDeleteCommitted { auth_generation, .. } => Some(*auth_generation),
                        BackendAction::PlaylistAddedToLibrary { auth_generation }
                        | BackendAction::PlaylistLibraryMutationFailed { auth_generation, .. } => Some(*auth_generation),
                        BackendAction::PlaylistTracksMutationCommitted { auth_generation, .. } => Some(*auth_generation),
                        BackendAction::PlaylistRemovalFailed { auth_generation, .. } => Some(*auth_generation),
                        BackendAction::CollectionContextActionReady { auth_generation, .. } => Some(*auth_generation),
                        BackendAction::AddCollectionToPlaylist { auth_generation, .. }
                        | BackendAction::CreatePlaylistAndAdd { auth_generation, .. }
                        | BackendAction::CreatePlaylistWithTracks { auth_generation, .. }
                        | BackendAction::RemoveTrackFromPlaylist { auth_generation, .. }
                        | BackendAction::AddPlaylistToLibrary { auth_generation, .. }
                        | BackendAction::RemovePlaylistFromLibrary { auth_generation, .. }
                        | BackendAction::SavePlaylistEdits { auth_generation, .. }
                        | BackendAction::DeletePlaylist { auth_generation, .. }
                        | BackendAction::ToggleArtistFavoriteContext { auth_generation, .. }
                        | BackendAction::ConfirmAddTrackToPlaylist { auth_generation, .. } => Some(*auth_generation),
                        _ => None,
                    };
                    if let Some(generation) = generation
                        && amp_client.as_ref().is_none_or(|amp| amp.auth_generation() != generation)
                    {
                        continue;
                    }
                }
                match action {
                    BackendAction::Shutdown(page) => {
                        if let Some(normalized) = page.and_then(am_core::normalize_last_page_key) {
                            config.last_page = Some(normalized.to_owned());
                        }
                        let snapshot = engine.controller().snapshot();
                        if let Some(h) = sleep_timer_task.take() {
                            h.abort();
                        }
                        let _ = sleep_after_current_track;
                        #[cfg(feature = "online")]
                        if let Some(h) = prefetch_task.take() {
                            h.abort();
                        }
                        if let Some(ctrl) = active_ctrl.take() {
                            ctrl.request_cancel();
                        }
                        while let Ok(update) = worker_done_rx.try_recv() {
                            if let PlaybackWorkerOutcome::Started(track) = update {
                                queue_engine.record_history(track);
                            }
                        }
                        let session = capture_playback_session(
                            &queue_engine,
                            session_clock.as_ref(),
                            &snapshot,
                        );
                        if session != saved_session {
                            save_playback_session(&playback_session_path, session).await;
                        }
                        persist_config_flush(&config, &config_path).await;
                        let eng = Arc::clone(&engine);
                        let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                        break;
                    }
                    BackendAction::SearchSubmitted(request) => {
                        let request_id = request.request_id.into_bytes();
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.clone() {
                            let sf = storefront.clone();
                            search_job = Box::pin(async move {
                                let section = request.section.and_then(api_search_section);
                                let result = amp.search_page(&sf, &request.query, request.library,
                                    section, request.offset, 20).await;
                                SearchOutcome { request_id, result }
                            });
                            continue;
                        }
                        let _ = ui_tx.send(UiUpdate::SearchResults {
                            request_id, result: Err("Online search unavailable".to_owned()),
                        }).await;
                    }
                    BackendAction::OpenSearchResult(item) => {
                        if let Some(track) = search_song_cache.get(&item.id).cloned() {
                            #[cfg(feature = "online")]
                            {
                                last_autoplay_empty_seed = None;
                            }
                            // 搜索结果内点播单曲：仅将该单曲入队
                            queue_engine.replace_single_track(track.clone(), QueueSource::SearchSingle);
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                            #[cfg(feature = "online")]
                            {
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    track.clone(),
                                    0,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                ).await;
                                // 搜索单曲开播时若开启了 ∞ 自动播放，立即在后台预填类似歌曲进「继续播放」
                                maybe_spawn_autoplay_prefill(
                                    &queue_engine,
                                    &mut autoplay_in_flight,
                                    false,
                                    &mut autoplay_play_when_ready,
                                    &mut last_autoplay_empty_seed,
                                    amp_client.as_ref(),
                                    &storefront,
                                    Some(&track),
                                    &autoplay_tx,
                                );
                            }
                        }
                    }
                    BackendAction::PrefetchLibrary => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            if !library_signed_in {
                                let (auth_st, detected_sf) = probe_auth_status(
                                    amp,
                                    &config.device_id,
                                    wrapper_state.is_authenticated_online(),
                                )
                                .await;
                                if let Some(sf) = detected_sf {
                                    storefront = sf;
                                }
                                let next_signed_in = auth_st.has_media_user_token;
                                let _ = ui_tx.send(UiUpdate::AuthStatus(auth_st)).await;
                                handle_auth_state_update(
                                    next_signed_in,
                                    false,
                                    &config,
                                    amp,
                                    &storefront,
                                    !wrapper_state.is_authenticated_online(),
                                    &mut library_signed_in,
                                    active_library_tab,
                                    &mut lib_cache,
                                    &lib_fetch_tx,
                                    &sidebar_pl_tx,
                                    &ui_tx,
                                )
                                .await;
                            } else {
                                spawn_library_prefetch_all(
                                    amp,
                                    &storefront,
                                    !wrapper_state.is_authenticated_online(),
                                    &mut lib_cache.pages,
                                    &lib_fetch_tx,
                                );
                            }
                        }
                    }
                    BackendAction::LoadLibrary { tab, reset } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            active_library_tab = tab;
                            let tab_idx = library_tab_index(tab);
                            if !library_signed_in {
                                let (auth_st, detected_sf) = probe_auth_status(
                                    amp,
                                    &config.device_id,
                                    wrapper_state.is_authenticated_online(),
                                )
                                .await;
                                if let Some(sf) = detected_sf {
                                    storefront = sf;
                                }
                                let next_signed_in = auth_st.has_media_user_token;
                                let _ = ui_tx.send(UiUpdate::AuthStatus(auth_st)).await;
                                handle_auth_state_update(
                                    next_signed_in,
                                    false,
                                    &config,
                                    amp,
                                    &storefront,
                                    !wrapper_state.is_authenticated_online(),
                                    &mut library_signed_in,
                                    active_library_tab,
                                    &mut lib_cache,
                                    &lib_fetch_tx,
                                    &sidebar_pl_tx,
                                    &ui_tx,
                                )
                                .await;
                            }
                            if !library_signed_in {
                                let vm = lib_cache.pages[tab_idx].to_view_model(tab, false);
                                let _ = ui_tx.send(UiUpdate::LibraryLoaded(vm)).await;
                            } else if reset {
                                // 手动刷新：不先清空旧列表，后台拉取完成后直接原地替换
                                spawn_library_tab_fetch(
                                    amp,
                                    &storefront,
                                    tab,
                                    0,
                                    true,
                                    !wrapper_state.is_authenticated_online(),
                                    &mut lib_cache.pages[tab_idx],
                                    &lib_fetch_tx,
                                );
                            } else {
                                let st = &lib_cache.pages[tab_idx];
                                let cache_fresh = st.is_fresh(LIBRARY_CACHE_TTL);
                                if st.loaded_once {
                                    // 已有内存缓存：前端已 0ms 切页；仅缓存过期时后台静默刷新，绝不误触发分页加载
                                    if !cache_fresh && !st.in_flight {
                                        spawn_library_tab_fetch(
                                            amp,
                                            &storefront,
                                            tab,
                                            0,
                                            true,
                                            !wrapper_state.is_authenticated_online(),
                                            &mut lib_cache.pages[tab_idx],
                                            &lib_fetch_tx,
                                        );
                                    }
                                } else {
                                    spawn_library_tab_fetch(
                                        amp,
                                        &storefront,
                                        tab,
                                        0,
                                        true,
                                        !wrapper_state.is_authenticated_online(),
                                        &mut lib_cache.pages[tab_idx],
                                        &lib_fetch_tx,
                                    );
                                }
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = reset;
                            let _ = ui_tx.send(UiUpdate::LibraryLoaded(LibraryViewModel {
                                tab,
                                signed_in: false,
                                status_message: "Online feature disabled".to_string(),
                                ..LibraryViewModel::default()
                            })).await;
                        }
                    }
                    BackendAction::LoadLibraryMore { tab } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let state = &mut lib_cache.pages[library_tab_index(tab)];
                            if state.in_flight {
                                continue;
                            }
                            if library_signed_in && (state.has_more || state.failed_reset.is_some()) {
                                let reset = state.failed_reset.unwrap_or(false);
                                let offset = if reset { 0 } else { state.next_offset };
                                spawn_library_tab_fetch(
                                    amp,
                                    &storefront,
                                    tab,
                                    offset,
                                    reset,
                                    !wrapper_state.is_authenticated_online(),
                                    state,
                                    &lib_fetch_tx,
                                );
                            } else {
                                let _ = ui_tx.send(UiUpdate::LibraryLoaded(
                                    state.to_view_model(tab, library_signed_in)
                                )).await;
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = tab;
                    }
                    BackendAction::OpenLibraryItem(item) => {
                        #[cfg(feature = "online")]
                        let resolved_track = {
                            let cached = search_song_cache.get(&item.id).cloned();
                            match cached {
                                Some(mut q) => {
                                    if !wrapper_state.is_authenticated_online()
                                        && q.preview_url.is_none()
                                        && let Some(amp) = amp_client.as_ref()
                                        && let Ok(full_song) = amp.fetch_catalog_song(&storefront, &q.id).await
                                    {
                                        q = QueueTrack::from_catalog_song(&full_song);
                                        search_song_cache.insert(q.id.clone(), q.clone());
                                    }
                                    Some(q)
                                }
                                None => {
                                    if let Some(amp) = amp_client.as_ref()
                                        && let Ok(full_song) = amp.fetch_catalog_song(&storefront, &item.id).await
                                    {
                                        let q = QueueTrack::from_catalog_song(&full_song);
                                        search_song_cache.insert(q.id.clone(), q.clone());
                                        Some(q)
                                    } else {
                                        None
                                    }
                                }
                            }
                        };
                        #[cfg(not(feature = "online"))]
                        let resolved_track = search_song_cache.get(&item.id).cloned();

                        if let Some(track) = resolved_track {
                            #[cfg(feature = "online")]
                            {
                                last_autoplay_empty_seed = None;
                            }
                            // 在资料库「Songs」视图点播时，将已加载的资料库曲目上下文自动入队
                            #[cfg(feature = "online")]
                            let lib_tracks: Vec<QueueTrack> = lib_cache.pages
                                [library_tab_index(LibraryTab::Songs)]
                            .items
                            .iter()
                            .filter_map(|it| search_song_cache.get(&it.id).cloned())
                            .collect();
                            #[cfg(not(feature = "online"))]
                            let lib_tracks: Vec<QueueTrack> = Vec::new();
                            if let Some(pos) =
                                lib_tracks.iter().position(|t| t.id == track.id)
                            {
                                queue_engine.replace_queue_with_source(
                                    lib_tracks,
                                    Some(pos),
                                    QueueSource::LibrarySongs,
                                );
                            } else {
                                queue_engine.replace_single_track(
                                    track.clone(),
                                    QueueSource::LibrarySongs,
                                );
                            }
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                            #[cfg(feature = "online")]
                            {
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    track.clone(),
                                    0,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                ).await;
                                maybe_spawn_autoplay_prefill(
                                    &queue_engine,
                                    &mut autoplay_in_flight,
                                    false,
                                    &mut autoplay_play_when_ready,
                                    &mut last_autoplay_empty_seed,
                                    amp_client.as_ref(),
                                    &storefront,
                                    Some(&track),
                                    &autoplay_tx,
                                );
                            }
                        }
                    }
                    BackendAction::LoadHome { force } => {
                        #[cfg(feature = "online")]
                        {
                            active_sidebar_page = SidebarPage::Home;
                        }
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            spawn_discovery_for_page_if_needed(
                                &SidebarPage::Home,
                                force,
                                amp,
                                &storefront,
                                library_signed_in,
                                !wrapper_state.is_authenticated_online(),
                                &mut lib_cache.discovery,
                                &disc_txs,
                                &ui_tx,
                            )
                            .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = force;
                            let _ = ui_tx
                                .send(UiUpdate::HomeLoaded(HomePageViewModel::default()))
                                .await;
                        }
                    }
                    BackendAction::LoadNew { force, genre_id } => {
                        #[cfg(feature = "online")]
                        {
                            active_sidebar_page = SidebarPage::New;
                        }
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let ttl = LIBRARY_CACHE_TTL;
                            if !force
                                && let Some(entry) = lib_cache.discovery.new_cache.as_ref()
                                && entry.fetched_at.elapsed() < ttl
                                && entry.signed_in == library_signed_in
                                && entry.genre_id == genre_id
                            {
                                let _ = ui_tx.send(UiUpdate::NewLoaded(entry.value.clone())).await;
                            } else {
                                spawn_new_fetch(
                                    amp,
                                    &storefront,
                                    library_signed_in,
                                    genre_id,
                                    &mut lib_cache.discovery,
                                    &disc_txs.new,
                                );
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = (force, genre_id);
                            let _ = ui_tx
                                .send(UiUpdate::NewLoaded(NewPageViewModel::default()))
                                .await;
                        }
                    }
                    BackendAction::LoadRadio { force } => {
                        #[cfg(feature = "online")]
                        {
                            active_sidebar_page = SidebarPage::Radio;
                        }
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            spawn_discovery_for_page_if_needed(
                                &SidebarPage::Radio,
                                force,
                                amp,
                                &storefront,
                                library_signed_in,
                                !wrapper_state.is_authenticated_online(),
                                &mut lib_cache.discovery,
                                &disc_txs,
                                &ui_tx,
                            )
                            .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = force;
                            let _ = ui_tx
                                .send(UiUpdate::RadioLoaded(RadioPageViewModel::default()))
                                .await;
                        }
                    }
                    BackendAction::LoadSearchLanding { force } => {
                        #[cfg(feature = "online")]
                        {
                            active_sidebar_page = SidebarPage::Search;
                        }
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            spawn_discovery_for_page_if_needed(
                                &SidebarPage::Search,
                                force,
                                amp,
                                &storefront,
                                library_signed_in,
                                !wrapper_state.is_authenticated_online(),
                                &mut lib_cache.discovery,
                                &disc_txs,
                                &ui_tx,
                            )
                            .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = force;
                            let _ = ui_tx
                                .send(UiUpdate::SearchLandingLoaded(SearchLandingViewModel::default()))
                                .await;
                        }
                    }
                    BackendAction::OpenDiscoveryItem(item) => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            match item.kind {
                                DiscoveryCardKind::Song => {
                                    let resolved = if let Some(cached) =
                                        search_song_cache.get(&item.id).cloned()
                                    {
                                        Some(cached)
                                    } else if let Ok(song) =
                                        amp.fetch_catalog_song(&storefront, &item.id).await
                                    {
                                        let qt = QueueTrack::from_catalog_song(&song);
                                        search_song_cache.insert(qt.id.clone(), qt.clone());
                                        Some(qt)
                                    } else {
                                        None
                                    };
                                    if let Some(track) = resolved {
                                        last_autoplay_empty_seed = None;
                                        queue_engine.enqueue_or_focus(track.clone());
                                        push_queue(
                                            &ui_tx,
                                            &mpris_upd_tx,
                                            &queue_engine,
                                            true,
                                        )
                                        .await;
                                        active_session_id = active_session_id.wrapping_add(1);
                                        start_track_session(
                                            active_session_id,
                                            track.clone(),
                                            0,
                                            false,
                                            false,
                                            strict,
                                            volume,
                                            Arc::clone(&engine),
                                            &mut active_ctrl,
                                            &mut current_online_plan,
                                            &mut prefetch_task,
                                            &storefront,
                                            amp_client.as_ref(),
                                            http_client.as_ref(),
                                            &config.wrapper_url,
                                            &mut wrapper_client,
                                            prefetch_coord.as_ref(),
                                            &mut wrapper_state,
                                            &queue_engine,
                                            cache_store.as_ref(),
                                            &ui_tx,
                                            &mpris_upd_tx,
                                            &worker_done_tx,
                                        )
                                        .await;
                                        if matches!(
                                            queue_engine.source(),
                                            QueueSource::Station { .. }
                                        ) {
                                            maybe_spawn_station_continuation(
                                                &queue_engine,
                                                &mut station_cont_in_flight,
                                                false,
                                                &mut station_cont_play_when_ready,
                                                &mut station_last_empty_id,
                                                amp_client.as_ref(),
                                                library_signed_in,
                                                &station_next_tx,
                                            );
                                        } else {
                                            maybe_spawn_autoplay_prefill(
                                                &queue_engine,
                                                &mut autoplay_in_flight,
                                                false,
                                                &mut autoplay_play_when_ready,
                                                &mut last_autoplay_empty_seed,
                                                amp_client.as_ref(),
                                                &storefront,
                                                Some(&track),
                                                &autoplay_tx,
                                            );
                                        }
                                    } else {
                                        let _ = ui_tx
                                            .send(UiUpdate::Toast(format!(
                                                "Track \"{}\" unavailable",
                                                item.title
                                            )))
                                            .await;
                                    }
                                }
                                DiscoveryCardKind::Album | DiscoveryCardKind::Playlist | DiscoveryCardKind::Artist => {}
                                DiscoveryCardKind::Station => {
                                    if !library_signed_in {
                                        let _ = ui_tx
                                            .send(UiUpdate::Toast(
                                                "Sign in via Account & Wrapper to stream on-demand Radio stations."
                                                    .to_string(),
                                            ))
                                            .await;
                                    } else {
                                        station_last_empty_id = None;
                                        let amp_bg = Arc::clone(amp);
                                        let sid = item.id.clone();
                                        let sname = item.title.clone();
                                        let tx = station_tx.clone();
                                        let _ = ui_tx
                                            .send(UiUpdate::Status(format!(
                                                "Starting station \"{}\"…",
                                                item.title
                                            )))
                                            .await;
                                        tokio::spawn(async move {
                                            let res = match amp_bg
                                                .fetch_station_next_tracks(&sid, 10)
                                                .await
                                            {
                                                Ok(songs) => {
                                                    let tracks = songs
                                                        .iter()
                                                        .map(QueueTrack::from_catalog_song)
                                                        .collect();
                                                    Ok((sid, sname, tracks))
                                                }
                                                Err(e) => Err(e.user_toast_message()),
                                            };
                                            let _ = tx.send(res).await;
                                        });
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = item;
                    }
                    BackendAction::OpenBrowseCategory { title, target } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            lib_cache.discovery.drilldown_seq =
                                lib_cache.discovery.drilldown_seq.wrapping_add(1);
                            let request_seq = lib_cache.discovery.drilldown_seq;
                            let amp_bg = Arc::clone(amp);
                            let sf = storefront.clone();
                            let signed_in = library_signed_in;
                            let tx = drilldown_tx.clone();
                            let _ = ui_tx
                                .send(UiUpdate::Status(format!("Loading \"{title}\"…")))
                                .await;
                            tokio::spawn(async move {
                                let res = match target {
                                BrowseCategoryTargetUi::Curator(cid) => amp_bg
                                        .fetch_curator_drilldown(&sf, &cid)
                                        .await
                                        .map(|shelves| {
                                            (
                                                shelves,
                                                Vec::new(),
                                                "Apple Music Curator".to_string(),
                                            )
                                        }),
                                    BrowseCategoryTargetUi::Grouping(gid) => amp_bg
                                        .fetch_editorial_grouping(&sf, &gid, signed_in)
                                        .await
                                        .map(|shelves| {
                                            (
                                                shelves,
                                                Vec::new(),
                                                "Apple Music Editorial".to_string(),
                                            )
                                        }),
                                    BrowseCategoryTargetUi::Charts { genre_id } => amp_bg
                                        .fetch_charts(&sf, genre_id.as_deref(), 20)
                                        .await
                                        .map(|charts| {
                                            let mut shelves = Vec::new();
                                            if !charts.albums.is_empty() {
                                                shelves.push(DiscoveryShelf {
                                                    id: "chart-albums".to_string(),
                                                    title: "Top Albums".to_string(),
                                                    is_hero: false,
                                                    is_wide_hero: false,
                                                    items: charts
                                                        .albums
                                                        .into_iter()
                                                        .map(|a| DiscoveryItem {
                                                            id: a.id,
                                                            kind: DiscoveryItemKind::Album,
                                                            title: a.name,
                                                            subtitle: a.subtitle,
                                                            artwork_url: a.artwork_url,
                                                            song: None,
                                                            is_library: false,
                                                            has_portrait_artwork: false,
                                                            has_wide_artwork: false,
                                                        })
                                                        .collect(),
                                                });
                                            }
                                            if !charts.playlists.is_empty() {
                                                shelves.push(DiscoveryShelf {
                                                    id: "chart-playlists".to_string(),
                                                    title: "Top Playlists".to_string(),
                                                    is_hero: false,
                                                    is_wide_hero: false,
                                                    items: charts
                                                        .playlists
                                                        .into_iter()
                                                        .map(|p| DiscoveryItem {
                                                            id: p.id,
                                                            kind: DiscoveryItemKind::Playlist,
                                                            title: p.name,
                                                            subtitle: p.subtitle,
                                                            artwork_url: p.artwork_url,
                                                            song: None,
                                                            is_library: false,
                                                            has_portrait_artwork: false,
                                                            has_wide_artwork: false,
                                                        })
                                                        .collect(),
                                                });
                                            }
                                            (
                                                shelves,
                                                charts.songs,
                                                "Apple Music Charts".to_string(),
                                            )
                                        }),
                                };
                                let _ = tx
                                    .send(BrowseDrilldownOutcome {
                                        request_seq,
                                        title,
                                        result: res,
                                    })
                                    .await;
                            });
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (title, target);
                    }
                    BackendAction::PlayNewChartSongs { start_index }
                    | BackendAction::PlayDrilldownSongs { start_index } => {
                        #[cfg(feature = "online")]
                        {
                            let (tracks, chart_name) = match &action {
                                BackendAction::PlayNewChartSongs { .. } => (
                                    lib_cache.discovery.new_top_songs.clone(),
                                    "Top Songs Chart".to_string(),
                                ),
                                BackendAction::PlayDrilldownSongs { .. } => (
                                    lib_cache.discovery.drilldown_top_songs.clone(),
                                    lib_cache.discovery.drilldown_title.clone(),
                                ),
                                _ => unreachable!(),
                            };
                            if !tracks.is_empty() {
                                last_autoplay_empty_seed = None;
                                let clamped = start_index.min(tracks.len().saturating_sub(1));
                                queue_engine.replace_queue_with_source(
                                    tracks,
                                    Some(clamped),
                                    QueueSource::Chart(chart_name),
                                );
                                if let Some(chosen) = queue_engine.current_track().cloned() {
                                    push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true)
                                        .await;
                                    active_session_id = active_session_id.wrapping_add(1);
                                    start_track_session(
                                        active_session_id,
                                        chosen.clone(),
                                        0,
                                        false,
                                        false,
                                        strict,
                                        volume,
                                        Arc::clone(&engine),
                                        &mut active_ctrl,
                                        &mut current_online_plan,
                                        &mut prefetch_task,
                                        &storefront,
                                        amp_client.as_ref(),
                                        http_client.as_ref(),
                                        &config.wrapper_url,
                                        &mut wrapper_client,
                                        prefetch_coord.as_ref(),
                                        &mut wrapper_state,
                                        &queue_engine,
                                        cache_store.as_ref(),
                                        &ui_tx,
                                        &mpris_upd_tx,
                                        &worker_done_tx,
                                    )
                                    .await;
                                    maybe_spawn_autoplay_prefill(
                                        &queue_engine,
                                        &mut autoplay_in_flight,
                                        false,
                                        &mut autoplay_play_when_ready,
                                        &mut last_autoplay_empty_seed,
                                        amp_client.as_ref(),
                                        &storefront,
                                        Some(&chosen),
                                        &autoplay_tx,
                                    );
                                }
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = start_index;
                    }
                    BackendAction::LoadDetail { target, request } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let page = match &target {
                                DetailTarget::Item { page, .. } => page.clone(),
                                DetailTarget::Favorites => SidebarPage::PlaylistsFavorites,
                                DetailTarget::TrackRelated { .. } => SidebarPage::Collection,
                            };
                            let key = lib_cache.detail_key(target);
                            if matches!(key, DetailKey::Favorites) && !library_signed_in {
                                if let Some(request) = request {
                                    let _ = ui_tx.try_send(UiUpdate::FavoriteSongsEmpty(request));
                                }
                                continue;
                            }
                            if let Some(request) = request {
                                lib_cache.active_detail = Some((key.clone(), request, page));
                                if let Some((cached, stale)) = lib_cache.get_detail_swr(&key) {
                                    publish_detail(&mut lib_cache, &key, &cached, &storefront, amp, &queue_engine,
                                        &mut search_song_cache, &detail_fetch_tx, &ui_tx).await;
                                    if stale {
                                        lib_cache.refresh_detail(amp, &storefront, key.clone(), &detail_fetch_tx);
                                    }
                                    continue;
                                }
                            }
                            lib_cache.fetch_detail(amp, &storefront, key, request.is_none(), &detail_fetch_tx);
                        } else if let Some(request) = request {
                            let _ = ui_tx.try_send(UiUpdate::DetailFailed { request, message: "Music service unavailable".into() });
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = target;
                            if let Some(request) = request {
                                let _ = ui_tx.try_send(UiUpdate::DetailFailed { request, message: "Online support is disabled".into() });
                            }
                        }
                    }
                    BackendAction::RefreshSidebarPlaylists => {
                        #[cfg(feature = "online")]
                        if library_signed_in && let Some(amp) = amp_client.as_ref() {
                            spawn_sidebar_playlists_fetch(
                                amp,
                                &mut lib_cache.sidebar_seq,
                                &mut lib_cache.sidebar_in_flight,
                                &sidebar_pl_tx,
                            );
                        }
                    }
                    BackendAction::LoadLibraryArtist { id, request } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            lib_cache.library_artist_request = request;
                            lib_cache.pending_artist_prefetch = None;
                            if let Some(task) = lib_cache.library_artist_load.take() {
                                task.abort();
                            }
                            let (amp, storefront, ui, backend) = (
                                Arc::clone(amp), storefront.clone(), ui_tx.clone(), backend_tx.clone(),
                            );
                            lib_cache.library_artist_load = Some(tokio::spawn(async move {
                                tokio::join!(
                                    async {
                                        if let Ok((artist, favorite)) = amp.fetch_library_artist(&id).await {
                                            let _ = backend.send(BackendAction::LibraryArtistIdentityReady {
                                                id: id.clone(), request, catalog_id: artist.catalog_id, favorite,
                                            }).await;
                                        }
                                    },
                                    async {
                                        let albums = amp.fetch_library_artist_albums(&storefront, &id, 100).await
                                            .map(|albums| albums.iter().map(|album| collection_summary_to_search_item(album, None)).collect())
                                            .map_err(|error| error.user_toast_message());
                                        let _ = ui.try_send(UiUpdate::LibraryArtistLoaded {
                                            request, identity: None, albums: Some(albums),
                                        });
                                    }
                                );
                            }));
                        } else {
                            let _ = ui_tx.try_send(UiUpdate::LibraryArtistLoaded {
                                request, identity: None, albums: Some(Err("Sign in to load saved albums".into())),
                            });
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = id;
                            let _ = ui_tx.try_send(UiUpdate::LibraryArtistLoaded {
                                request, identity: None, albums: Some(Err("Online support is disabled".into())),
                            });
                        }
                    }
                    #[cfg(feature = "online")]
                    BackendAction::LibraryArtistIdentityReady { id, request, catalog_id, favorite } => {
                        if library_signed_in && lib_cache.library_artist_request == request
                            && let Some(amp) = amp_client.as_ref()
                        {
                            lib_cache.artist_catalog_ids.insert(id.clone(), catalog_id.clone());
                            if let Some(catalog_id) = catalog_id.as_ref() {
                                lib_cache.artist_library_ids.insert(catalog_id.clone(), id);
                                lib_cache.pending_artist_prefetch = Some(catalog_id.clone());
                                lib_cache.prefetch_selected_artist(amp, &storefront, &detail_fetch_tx);
                            }
                            let _ = ui_tx.try_send(UiUpdate::LibraryArtistLoaded {
                                request, identity: Some((catalog_id, favorite)), albums: None,
                            });
                        }
                    }
                    BackendAction::PlayLibraryArtist { name, albums, shuffle } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            if let Some(task) = lib_cache.library_artist_play.take() {
                                task.abort();
                            }
                            lib_cache.library_artist_play_request = lib_cache.library_artist_play_request.wrapping_add(1);
                            let request = lib_cache.library_artist_play_request;
                            let session = active_session_id;
                            let (amp, storefront, ui, backend) =
                                (Arc::clone(amp), storefront.clone(), ui_tx.clone(), backend_tx.clone());
                            let _ = ui.try_send(UiUpdate::Status(format!("Loading saved albums by {name}…")));
                            lib_cache.library_artist_play = Some(tokio::spawn(async move {
                                match amp.fetch_library_artist_album_tracks(&storefront, &albums).await {
                                    Ok(tracks) => {
                                        let _ = backend.try_send(BackendAction::LibraryArtistPlaybackReady {
                                            request, session, name, shuffle, tracks,
                                            start_index: None, saved_albums: true,
                                        });
                                    }
                                    Err(error) => {
                                        let _ = ui.try_send(UiUpdate::Toast(error.user_toast_message()));
                                    }
                                }
                            }));
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (name, albums, shuffle);
                    }
                    BackendAction::LoadArtistTopSongs { artist_id, artist_name, catalog_id, request } => {
                        #[cfg(feature = "online")]
                        {
                            if let Some(task) = lib_cache.artist_top_songs_load.take() {
                                task.abort();
                            }
                            if let Some(amp) = amp_client.as_ref() {
                                lib_cache.artist_top_songs = Some(ArtistTopSongsPage {
                                    artist_id: artist_id.clone(),
                                    request,
                                    name: artist_name,
                                    tracks: Vec::new(),
                                });
                                let (amp, storefront, backend) =
                                    (Arc::clone(amp), storefront.clone(), backend_tx.clone());
                                lib_cache.artist_top_songs_load = Some(tokio::spawn(async move {
                                    let result = amp.fetch_artist_top_songs(&storefront, &catalog_id, 25).await;
                                    let _ = backend.send(BackendAction::ArtistTopSongsReady {
                                        artist_id, request, result,
                                    }).await;
                                }));
                                continue;
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (artist_name, catalog_id);
                        let _ = ui_tx.try_send(UiUpdate::ArtistTopSongsLoaded {
                            artist_id, request, result: Err(None),
                        });
                    }
                    #[cfg(feature = "online")]
                    BackendAction::ArtistTopSongsReady { artist_id, request, result } => {
                        let Some(page) = lib_cache.artist_top_songs.as_mut()
                            .filter(|page| page.artist_id == artist_id && page.request == request)
                        else {
                            continue;
                        };
                        lib_cache.artist_top_songs_load.take();
                        let result = match result {
                            Ok(tracks) => {
                                search_song_cache.extend(tracks.iter().map(|track| {
                                    (track.id.clone(), QueueTrack::from_catalog_song(track))
                                }));
                                let current = queue_engine.current_track().map(|track| track.id.as_str());
                                let rows = tracks.iter().enumerate().map(|(idx, track)| {
                                    catalog_song_to_track_list_item(idx, track, current)
                                }).collect();
                                page.tracks = tracks;
                                Ok(rows)
                            }
                            Err(error) => Err(error.is_auth_expired().then(|| error.user_toast_message())),
                        };
                        let _ = ui_tx.send(UiUpdate::ArtistTopSongsLoaded {
                            artist_id, request, result,
                        }).await;
                    }
                    BackendAction::PlayArtistTopSongs { ref artist_id, .. }
                    | BackendAction::PlayArtistTrack { ref artist_id, .. }
                    | BackendAction::PlayArtistTopSongsPage { ref artist_id, .. } => {
                        #[cfg(feature = "online")]
                        {
                            let (request, is_shuffle, req_index) = match &action {
                                BackendAction::PlayArtistTopSongs { shuffle, .. } => (None, *shuffle, None),
                                BackendAction::PlayArtistTrack { track_index, .. } => (None, false, Some(*track_index)),
                                BackendAction::PlayArtistTopSongsPage { request, shuffle, track_index, .. } => {
                                    (Some(*request), *shuffle, *track_index)
                                }
                                _ => unreachable!(),
                            };
                            let source = if let Some(request) = request {
                                lib_cache.artist_top_songs.as_ref()
                                    .filter(|page| page.artist_id == *artist_id && page.request == request)
                                    .map(|page| (&page.name, &page.tracks))
                            } else {
                                lib_cache.artist(artist_id).map(|detail| (&detail.name, &detail.top_songs))
                            };
                            let Some((name, tracks)) = source.map(|(name, tracks)| (name.clone(), tracks.clone())) else {
                                continue;
                            };
                            if let Some(task) = lib_cache.library_artist_play.take() {
                                task.abort();
                            }
                            lib_cache.library_artist_play_request = lib_cache.library_artist_play_request.wrapping_add(1);
                            let _ = backend_tx.try_send(BackendAction::LibraryArtistPlaybackReady {
                                request: lib_cache.library_artist_play_request,
                                session: active_session_id,
                                name,
                                shuffle: is_shuffle,
                                tracks,
                                start_index: req_index,
                                saved_albums: false,
                            });
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = artist_id;
                    }
                    #[cfg(feature = "online")]
                    BackendAction::LibraryArtistPlaybackReady {
                        request, session, name, shuffle: is_shuffle, tracks, start_index: req_index, saved_albums
                    } => {
                        if request != lib_cache.library_artist_play_request || session != active_session_id
                            || (saved_albums && !library_signed_in) {
                            continue;
                        }
                        if tracks.is_empty() {
                            let _ = ui_tx.try_send(UiUpdate::Toast("No playable songs for this artist".into()));
                        } else {
                            last_autoplay_empty_seed = None;
                            if is_shuffle && !queue_engine.controls().shuffle {
                                queue_engine.set_shuffle(true);
                                let next_controls = queue_engine.controls();
                                config.set_playback_controls(next_controls);
                                persist_config_async(&config, &config_path);
                                let _ = ui_tx.send(UiUpdate::PlaybackControls(next_controls)).await;
                                let _ = mpris_upd_tx
                                    .send(MprisUpdate::PlaybackControls(next_controls))
                                    .await;
                            }
                            let tracks: Vec<QueueTrack> = tracks
                                .iter()
                                .map(QueueTrack::from_catalog_song)
                                .collect();
                            let source = QueueSource::Artist(name);
                            if let Some(idx) = req_index {
                                let clamped = idx.min(tracks.len().saturating_sub(1));
                                queue_engine.replace_queue_with_source(tracks, Some(clamped), source);
                            } else if is_shuffle {
                                queue_engine.replace_queue_with_source(tracks, None, source);
                                let first_idx = queue_engine
                                    .ordered_display_indices()
                                    .first()
                                    .copied()
                                    .unwrap_or(0);
                                let _ = queue_engine.select_index(first_idx);
                            } else {
                                queue_engine.replace_queue_with_source(tracks, Some(0), source);
                            }
                            if let Some(chosen) = queue_engine.current_track().cloned() {
                                push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true)
                                    .await;
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    chosen.clone(),
                                    0,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                )
                                .await;
                                maybe_spawn_autoplay_prefill(
                                    &queue_engine,
                                    &mut autoplay_in_flight,
                                    false,
                                    &mut autoplay_play_when_ready,
                                    &mut last_autoplay_empty_seed,
                                    amp_client.as_ref(),
                                    &storefront,
                                    Some(&chosen),
                                    &autoplay_tx,
                                );
                            }
                        }
                    }
                    BackendAction::PlayTrack { track_id } => {
                        if let Some(existing_idx) = queue_engine.queue().iter().position(|t| t.id == track_id) {
                            let track = queue_engine.select_index(existing_idx).cloned().expect("valid idx");
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                            #[cfg(feature = "online")]
                            {
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    track.clone(),
                                    0,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                ).await;
                                if matches!(queue_engine.source(), QueueSource::Station { .. }) {
                                    maybe_spawn_station_continuation(
                                        &queue_engine,
                                        &mut station_cont_in_flight,
                                        false,
                                        &mut station_cont_play_when_ready,
                                        &mut station_last_empty_id,
                                        amp_client.as_ref(),
                                        library_signed_in,
                                        &station_next_tx,
                                    );
                                } else {
                                    maybe_spawn_autoplay_prefill(
                                        &queue_engine,
                                        &mut autoplay_in_flight,
                                        false,
                                        &mut autoplay_play_when_ready,
                                        &mut last_autoplay_empty_seed,
                                        amp_client.as_ref(),
                                        &storefront,
                                        Some(&track),
                                        &autoplay_tx,
                                    );
                                }
                            }
                            #[cfg(not(feature = "online"))]
                            let _ = track;
                        } else if let Some(track) = search_song_cache.get(&track_id).cloned() {
                            #[cfg(feature = "online")]
                            {
                                last_autoplay_empty_seed = None;
                            }
                            queue_engine.enqueue_or_focus(track.clone());
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                            #[cfg(feature = "online")]
                            {
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    track.clone(),
                                    0,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                ).await;
                                if matches!(queue_engine.source(), QueueSource::Station { .. }) {
                                    maybe_spawn_station_continuation(
                                        &queue_engine,
                                        &mut station_cont_in_flight,
                                        false,
                                        &mut station_cont_play_when_ready,
                                        &mut station_last_empty_id,
                                        amp_client.as_ref(),
                                        library_signed_in,
                                        &station_next_tx,
                                    );
                                } else {
                                    maybe_spawn_autoplay_prefill(
                                        &queue_engine,
                                        &mut autoplay_in_flight,
                                        false,
                                        &mut autoplay_play_when_ready,
                                        &mut last_autoplay_empty_seed,
                                        amp_client.as_ref(),
                                        &storefront,
                                        Some(&track),
                                        &autoplay_tx,
                                    );
                                }
                            }
                        }
                    }
                    BackendAction::EnqueueTrack { track_id, next } => {
                        if let Some(track) = search_song_cache
                            .get(&track_id)
                            .or_else(|| queue_engine.history().iter().find(|track| track.id == track_id))
                            .cloned()
                        {
                            let title = track.title.clone();
                            if next {
                                queue_engine.push_next(track);
                            } else {
                                queue_engine.push(track);
                            }
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, active_ctrl.is_some()).await;
                            let message = if next {
                                format!("Playing \"{title}\" next")
                            } else {
                                format!("Added \"{title}\" to queue")
                            };
                            let _ = ui_tx.send(UiUpdate::Toast(message)).await;
                        }
                    }
                    BackendAction::PlayCollection { ref collection_id }
                    | BackendAction::ShuffleCollection { ref collection_id }
                    | BackendAction::PlayCollectionTrack {
                        ref collection_id,
                        ..
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(col) = lib_cache.collection(collection_id)
                            && !col.tracks.is_empty()
                        {
                            let (is_shuffle, req_index) = match &action {
                                BackendAction::PlayCollection { .. } => (false, Some(0)),
                                BackendAction::ShuffleCollection { .. } => (true, None),
                                BackendAction::PlayCollectionTrack { track_index, .. } => {
                                    (false, Some(*track_index))
                                }
                                _ => unreachable!(),
                            };
                            last_autoplay_empty_seed = None;
                            if is_shuffle && !queue_engine.controls().shuffle {
                                queue_engine.set_shuffle(true);
                                let next_controls = queue_engine.controls();
                                config.set_playback_controls(next_controls);
                                persist_config_async(&config, &config_path);
                                let _ = ui_tx.send(UiUpdate::PlaybackControls(next_controls)).await;
                                let _ = mpris_upd_tx
                                    .send(MprisUpdate::PlaybackControls(next_controls))
                                    .await;
                            }
                            let tracks: Vec<QueueTrack> =
                                col.tracks.iter().map(QueueTrack::from_catalog_song).collect();
                            let source = match col.kind {
                                CatalogCollectionKind::Album => QueueSource::Album(col.name.clone()),
                                CatalogCollectionKind::Playlist => {
                                    QueueSource::Playlist(col.name.clone())
                                }
                            };
                            if let Some(idx) = req_index {
                                let clamped = idx.min(tracks.len().saturating_sub(1));
                                queue_engine.replace_queue_with_source(tracks, Some(clamped), source);
                            } else {
                                queue_engine.replace_queue_with_source(tracks, None, source);
                                let first_idx = queue_engine
                                    .ordered_display_indices()
                                    .first()
                                    .copied()
                                    .unwrap_or(0);
                                let _ = queue_engine.select_index(first_idx);
                            }
                            let chosen = queue_engine.current_track().cloned().expect("non-empty");
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                            active_session_id = active_session_id.wrapping_add(1);
                            start_track_session(
                                active_session_id,
                                chosen.clone(),
                                0,
                                false,
                                false,
                                strict,
                                volume,
                                Arc::clone(&engine),
                                &mut active_ctrl,
                                &mut current_online_plan,
                                &mut prefetch_task,
                                &storefront,
                                amp_client.as_ref(),
                                http_client.as_ref(),
                                &config.wrapper_url,
                                &mut wrapper_client,
                                prefetch_coord.as_ref(),
                                &mut wrapper_state,
                                &queue_engine,
                                cache_store.as_ref(),
                                &ui_tx,
                                &mpris_upd_tx,
                                &worker_done_tx,
                            ).await;
                            maybe_spawn_autoplay_prefill(
                                &queue_engine,
                                &mut autoplay_in_flight,
                                false,
                                &mut autoplay_play_when_ready,
                                &mut last_autoplay_empty_seed,
                                amp_client.as_ref(),
                                &storefront,
                                Some(&chosen),
                                &autoplay_tx,
                            );
                        } else if let Some(amp) = amp_client.as_ref() {
                            let op = match &action {
                                BackendAction::PlayCollection { .. } => CollectionContextOp::Play,
                                BackendAction::ShuffleCollection { .. } => CollectionContextOp::Shuffle,
                                BackendAction::PlayCollectionTrack { track_index, .. } => {
                                    CollectionContextOp::PlayTrack(*track_index)
                                }
                                _ => unreachable!(),
                            };
                            let kind = lib_cache
                                .collection_kinds
                                .get(collection_id)
                                .map(|k| match k {
                                    SearchResultKind::Playlist => CatalogCollectionKind::Playlist,
                                    _ => CatalogCollectionKind::Album,
                                })
                                .unwrap_or_else(|| {
                                    infer_collection_kind_from_id(collection_id, None)
                                });
                            spawn_collection_context_fetch(
                                Arc::clone(amp),
                                storefront.clone(),
                                collection_id.clone(),
                                kind,
                                op,
                                backend_tx.clone(),
                                ui_tx.clone(),
                            );
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = collection_id;
                    }
                    BackendAction::EnqueueCollection { collection_id } => {
                        #[cfg(feature = "online")]
                        if let Some(col) = lib_cache.collection(&collection_id) {
                            let added = queue_engine.extend(col.tracks.iter().map(QueueTrack::from_catalog_song));
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, active_ctrl.is_some()).await;
                            let _ = ui_tx.send(UiUpdate::Toast(format!("Queued {added} tracks"))).await;
                        } else if let Some(amp) = amp_client.as_ref() {
                            let kind = lib_cache
                                .collection_kinds
                                .get(&collection_id)
                                .map(|k| match k {
                                    SearchResultKind::Playlist => CatalogCollectionKind::Playlist,
                                    _ => CatalogCollectionKind::Album,
                                })
                                .unwrap_or_else(|| {
                                    infer_collection_kind_from_id(&collection_id, None)
                                });
                            spawn_collection_context_fetch(
                                Arc::clone(amp),
                                storefront.clone(),
                                collection_id,
                                kind,
                                CollectionContextOp::EnqueueLast,
                                backend_tx.clone(),
                                ui_tx.clone(),
                            );
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = collection_id;
                    }
                    BackendAction::EnqueueCollectionNext {
                        collection_id,
                        is_playlist,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(col) = lib_cache.collection(&collection_id) {
                            let tracks: Vec<QueueTrack> =
                                col.tracks.iter().map(QueueTrack::from_catalog_song).collect();
                            for track in tracks.into_iter().rev() {
                                queue_engine.push_next(track);
                            }
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, active_ctrl.is_some()).await;
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    am_core::tr("Queued tracks to play next").to_string(),
                                ))
                                .await;
                        } else if let Some(amp) = amp_client.as_ref() {
                            let kind = infer_collection_kind_from_id(&collection_id, Some(is_playlist));
                            spawn_collection_context_fetch(
                                Arc::clone(amp),
                                storefront.clone(),
                                collection_id,
                                kind,
                                CollectionContextOp::EnqueueNext,
                                backend_tx.clone(),
                                ui_tx.clone(),
                            );
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (collection_id, is_playlist);
                    }
                    BackendAction::AddCollectionToPlaylist {
                        collection_id,
                        is_playlist,
                        playlist_id,
                        playlist_name,
                        ..
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            if let Some(col) = lib_cache.collection(&collection_id) {
                                let song_ids: Vec<String> =
                                    col.tracks.iter().map(|t| t.id.clone()).collect();
                                spawn_add_songs_to_playlist(
                                    Arc::clone(amp),
                                    playlist_id,
                                    playlist_name,
                                    song_ids,
                                    ui_tx.clone(),
                                    backend_tx.clone(),
                                );
                            } else {
                                let kind = infer_collection_kind_from_id(&collection_id, Some(is_playlist));
                                spawn_collection_context_fetch(
                                    Arc::clone(amp),
                                    storefront.clone(),
                                    collection_id,
                                    kind,
                                    CollectionContextOp::AddToPlaylist {
                                        playlist_id,
                                        playlist_name,
                                    },
                                    backend_tx.clone(),
                                    ui_tx.clone(),
                                );
                            }
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::Toast("Sign in to edit playlists".to_string()))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (collection_id, is_playlist, playlist_id, playlist_name);
                    }
                    BackendAction::CreatePlaylistAndAdd {
                        name,
                        description,
                        source_collection_id,
                        is_playlist,
                        ..
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            if let Some(collection) = lib_cache.collection(&source_collection_id) {
                                let track_ids = collection_playlist_track_ids(collection);
                                spawn_create_playlist(
                                    Arc::clone(amp),
                                    name,
                                    description,
                                    track_ids,
                                    ui_tx.clone(),
                                    backend_tx.clone(),
                                );
                            } else {
                                let kind = infer_collection_kind_from_id(
                                    &source_collection_id,
                                    Some(is_playlist),
                                );
                                spawn_collection_context_fetch(
                                    Arc::clone(amp),
                                    storefront.clone(),
                                    source_collection_id,
                                    kind,
                                    CollectionContextOp::CreatePlaylist { name, description },
                                    backend_tx.clone(),
                                    ui_tx.clone(),
                                );
                            }
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    am_core::tr("Sign in to create playlists").to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (name, description, source_collection_id, is_playlist);
                    }
                    BackendAction::CreatePlaylistWithTracks {
                        name,
                        description,
                        track_ids,
                        ..
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            spawn_create_playlist(
                                Arc::clone(amp),
                                name,
                                description,
                                track_ids,
                                ui_tx.clone(),
                                backend_tx.clone(),
                            );
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    am_core::tr("Sign in to create playlists").to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (name, description, track_ids);
                    }
                    BackendAction::RemoveTrackFromPlaylist {
                        playlist_id,
                        track_id,
                        position,
                        auth_generation,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            if !lib_cache.playlist_removals_pending.insert(playlist_id.clone()) {
                                let _ = ui_tx.send(UiUpdate::Toast(am_core::tr("Updating playlist…").to_owned())).await;
                                continue;
                            }
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let backend = backend_tx.clone();
                            let id = playlist_id.clone();
                            tokio::spawn(async move {
                                if amp.auth_generation() != auth_generation { return; }
                                let result = amp
                                    .remove_track_from_library_playlist_at(
                                        &id,
                                        position,
                                        &track_id,
                                    )
                                    .await;
                                if amp.auth_generation() != auth_generation { return; }
                                match result {
                                    Ok(()) => {
                                        let _ = backend
                                            .send(BackendAction::PlaylistTracksMutationCommitted {
                                                playlist_id: id,
                                             auth_generation, })
                                            .await;
                                        let _ = ui
                                            .send(UiUpdate::Toast(
                                                am_core::tr("Removed track from playlist")
                                                    .to_string(),
                                            ))
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = backend.send(BackendAction::PlaylistRemovalFailed { playlist_id: id, auth_generation }).await;
                                        let _ = ui
                                            .send(UiUpdate::Toast(err.user_toast_message()))
                                            .await;
                                    }
                                }
                            });
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    am_core::tr("Sign in to edit playlists").to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (playlist_id, track_id, position, auth_generation);
                    }
                    #[cfg(feature = "online")]
                    BackendAction::CollectionContextActionReady { collection, op, .. } => {
                        let collection_id = collection.id.clone();
                        lib_cache.remember_visible_detail(&DetailData::Collection(Arc::clone(&collection)), true);
                        match op {
                            CollectionContextOp::Play => {
                                let _ = backend_tx.try_send(BackendAction::PlayCollection { collection_id });
                            }
                            CollectionContextOp::Shuffle => {
                                let _ = backend_tx.try_send(BackendAction::ShuffleCollection { collection_id });
                            }
                            CollectionContextOp::PlayTrack(track_index) => {
                                let _ = backend_tx.try_send(BackendAction::PlayCollectionTrack {
                                    collection_id,
                                    track_index,
                                });
                            }
                            CollectionContextOp::EnqueueLast => {
                                let _ = backend_tx.try_send(BackendAction::EnqueueCollection { collection_id });
                            }
                            CollectionContextOp::EnqueueNext => {
                                let tracks: Vec<QueueTrack> =
                                    collection.tracks.iter().map(QueueTrack::from_catalog_song).collect();
                                for track in tracks.into_iter().rev() {
                                    queue_engine.push_next(track);
                                }
                                push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, active_ctrl.is_some()).await;
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(
                                        am_core::tr("Queued tracks to play next").to_string(),
                                    ))
                                    .await;
                            }
                            CollectionContextOp::AddToPlaylist {
                                playlist_id,
                                playlist_name,
                            } => {
                                if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                                    let song_ids: Vec<String> =
                                        collection.tracks.iter().map(|t| t.id.clone()).collect();
                                    spawn_add_songs_to_playlist(
                                        Arc::clone(amp),
                                        playlist_id,
                                        playlist_name,
                                        song_ids,
                                        ui_tx.clone(),
                                        backend_tx.clone(),
                                    );
                                }
                            }
                            CollectionContextOp::CreatePlaylist { name, description } => {
                                if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                                    spawn_create_playlist(
                                        Arc::clone(amp),
                                        name,
                                        description,
                                        collection_playlist_track_ids(&collection),
                                        ui_tx.clone(),
                                        backend_tx.clone(),
                                    );
                                }
                            }
                        }
                    }
                    BackendAction::AddPlaylistToLibrary { playlist_id, auth_generation } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let backend = backend_tx.clone();
                            tokio::spawn(async move {
                                if amp.auth_generation() != auth_generation { return; }
                                let result = amp.add_playlist_to_library(&playlist_id).await;
                                if amp.auth_generation() != auth_generation { return; }
                                match result {
                                    Ok(()) => {
                                        let _ = backend
                                            .send(BackendAction::PlaylistAddedToLibrary {
                                                auth_generation,
                                            })
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = backend
                                            .send(BackendAction::PlaylistLibraryMutationFailed {
                                                message: err.user_toast_message(),
                                                auth_generation,
                                            })
                                            .await;
                                    }
                                }
                            });
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::Toast("Sign in to change your Library".to_string()))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (playlist_id, auth_generation);
                    }
                    BackendAction::RemovePlaylistFromLibrary { playlist_id, auth_generation } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let backend = backend_tx.clone();
                            let id = playlist_id.clone();
                            tokio::spawn(async move {
                                if amp.auth_generation() != auth_generation { return; }
                                let result = amp.remove_playlist_from_library(&id).await;
                                if amp.auth_generation() != auth_generation { return; }
                                match result {
                                    Ok(()) => {
                                        let _ = backend
                                            .send(BackendAction::PlaylistDeleteCommitted {
                                                playlist_id: id,
                                                deleted: false,
                                             auth_generation, })
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = backend
                                            .send(BackendAction::PlaylistLibraryMutationFailed {
                                                message: err.user_toast_message(),
                                                auth_generation,
                                            })
                                            .await;
                                    }
                                }
                            });
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    "Sign in to change your Library".to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (playlist_id, auth_generation);
                    }
                    BackendAction::SavePlaylistEdits {
                        playlist_id,
                        name,
                        description,
                        auth_generation,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            if lib_cache.playlist_removals_pending.contains(&playlist_id) {
                                let _ = ui_tx.send(UiUpdate::Toast(am_core::tr("Updating playlist…").to_owned())).await;
                                continue;
                            }
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let backend = backend_tx.clone();
                            let id = playlist_id;
                            tokio::spawn(async move {
                                if amp.auth_generation() != auth_generation { return; }
                                let result = amp.edit_library_playlist(&id, &name, &description).await;
                                if amp.auth_generation() != auth_generation { return; }
                                match result {
                                    Ok(()) => {
                                        let _ = backend
                                            .send(BackendAction::PlaylistEditCommitted {
                                                playlist_id: id,
                                                name,
                                                description,
                                             auth_generation, })
                                            .await;
                                        let _ = ui
                                            .send(UiUpdate::Toast(
                                                am_core::tr("Playlist updated").to_string(),
                                            ))
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(err.user_toast_message()))
                                            .await;
                                    }
                                }
                            });
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    "Sign in to edit playlists".to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (playlist_id, name, description, auth_generation);
                    }
                    BackendAction::PlaylistEditCommitted { playlist_id, name, description, .. } => {
                        #[cfg(feature = "online")]
                        lib_cache.apply_playlist_edit(&playlist_id, &name, &description);
                        let _ = ui_tx.send(UiUpdate::PlaylistEditCompleted {
                            playlist_id, name, description,
                        }).await;
                    }
                    BackendAction::DeletePlaylist { playlist_id, auth_generation } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let backend = backend_tx.clone();
                            let id = playlist_id.clone();
                            tokio::spawn(async move {
                                if amp.auth_generation() != auth_generation { return; }
                                let result = amp.delete_library_playlist(&id).await;
                                if amp.auth_generation() != auth_generation { return; }
                                match result {
                                    Ok(()) => {
                                        let _ = backend
                                            .send(BackendAction::PlaylistDeleteCommitted {
                                                playlist_id: id,
                                                deleted: true,
                                             auth_generation, })
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(err.user_toast_message()))
                                            .await;
                                    }
                                }
                            });
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    "Sign in to delete playlists".to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (playlist_id, auth_generation);
                    }
                    BackendAction::PlaylistDeleteCommitted {
                        playlist_id,
                        deleted,
                        ..
                    } => {
                        #[cfg(feature = "online")]
                        lib_cache.playlist_removals_pending.remove(&playlist_id);
                        config.pinned_playlist_ids.retain(|id| id != &playlist_id);
                        persist_config_async(&config, &config_path);
                        #[cfg(feature = "online")]
                        {
                            lib_cache.cancel_detail(&DetailKey::Collection {
                                kind: CatalogCollectionKind::Playlist,
                                library: true,
                                id: playlist_id.clone(),
                            });
                            lib_cache.visible_details.retain(|data| {
                                !matches!(data, DetailData::Collection(collection) if collection.id == playlist_id)
                            });
                        }
                        let _ = ui_tx
                            .send(UiUpdate::PlaylistDeleteCompleted {
                                playlist_id: playlist_id.clone(),
                            })
                            .await;
                        let _ = ui_tx
                            .send(UiUpdate::Toast(
                                am_core::tr(if deleted {
                                    "Playlist deleted"
                                } else {
                                    "Removed playlist from Library"
                                })
                                .to_string(),
                            ))
                            .await;
                        let _ = backend_tx
                            .send(BackendAction::RefreshSidebarPlaylists)
                            .await;
                        let _ = ui_tx
                            .send(UiUpdate::PinnedPlaylists(
                                config.pinned_playlist_ids.clone(),
                            ))
                            .await;
                    }
                    BackendAction::PlaylistAddedToLibrary { .. } => {
                        let _ = ui_tx
                            .send(UiUpdate::Toast(
                                am_core::tr("Added playlist to Library").to_string(),
                            ))
                            .await;
                        let _ = backend_tx
                            .send(BackendAction::RefreshSidebarPlaylists)
                            .await;
                    }
                    BackendAction::PlaylistLibraryMutationFailed { message, .. } => {
                        let _ = ui_tx.send(UiUpdate::Toast(message)).await;
                    }
                    BackendAction::PlaylistRemovalFailed { playlist_id, .. } => {
                        #[cfg(feature = "online")]
                        lib_cache.playlist_removals_pending.remove(&playlist_id);
                        let _ = playlist_id;
                    }
                    BackendAction::PlaylistTracksMutationCommitted { playlist_id, .. } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            for tab in [LibraryTab::Playlists, LibraryTab::RecentlyAdded] {
                                lib_cache.pages[library_tab_index(tab)].invalidate();
                            }
                            lib_cache.refresh_playlist_detail(
                                amp,
                                &storefront,
                                &playlist_id,
                                &detail_fetch_tx,
                            );
                            spawn_sidebar_playlists_fetch(
                                amp,
                                &mut lib_cache.sidebar_seq,
                                &mut lib_cache.sidebar_in_flight,
                                &sidebar_pl_tx,
                            );
                        }
                        let _ = playlist_id;
                    }
                    BackendAction::TogglePinPlaylist {
                        playlist_id,
                        pinned,
                    } => {
                        config.pinned_playlist_ids.retain(|id| id != &playlist_id);
                        if pinned {
                            config.pinned_playlist_ids.insert(0, playlist_id);
                        }
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::PinnedPlaylists(
                                config.pinned_playlist_ids.clone(),
                            ))
                            .await;
                        let _ = ui_tx
                            .send(UiUpdate::Toast(
                                am_core::tr(if pinned {
                                    "Pinned playlist"
                                } else {
                                    "Unpinned playlist"
                                })
                                .to_string(),
                            ))
                            .await;
                    }
                    BackendAction::CopyCollectionLink {
                        collection_id,
                        is_playlist,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let amp = Arc::clone(amp);
                            let sf = storefront.clone();
                            let ui = ui_tx.clone();
                            let kind = if is_playlist {
                                CatalogCollectionKind::Playlist
                            } else {
                                CatalogCollectionKind::Album
                            };
                            let cached_catalog_id = if !is_playlist && collection_id.starts_with("l.") {
                                lib_cache
                                    .collection(&collection_id)
                                    .and_then(|c| c.album.as_ref())
                                    .and_then(|a| a.catalog_id.clone())
                            } else {
                                None
                            };
                            tokio::spawn(async move {
                                let resolved = if let Some(cid) = cached_catalog_id {
                                    Ok(Some(cid))
                                } else {
                                    amp.resolve_catalog_collection_id(&collection_id, kind).await
                                };
                                match resolved {
                                    Ok(Some(cid)) => {
                                        let seg = if is_playlist { "playlist" } else { "album" };
                                        let url = format!("https://music.apple.com/{sf}/{seg}/{cid}");
                                        let _ = ui
                                            .send(UiUpdate::CopyTextToClipboard {
                                                text: url,
                                                toast: am_core::tr("Copied Apple Music link")
                                                    .to_string(),
                                            })
                                            .await;
                                    }
                                    Ok(None) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(
                                                am_core::tr(
                                                    "This personal playlist has no public shareable Apple Music link",
                                                )
                                                .to_string(),
                                            ))
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = ui.send(UiUpdate::Toast(err.user_toast_message())).await;
                                    }
                                }
                            });
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (collection_id, is_playlist);
                    }
                    BackendAction::CopyCollectionEmbedCode {
                        collection_id,
                        is_playlist,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let amp = Arc::clone(amp);
                            let sf = storefront.clone();
                            let ui = ui_tx.clone();
                            let kind = if is_playlist {
                                CatalogCollectionKind::Playlist
                            } else {
                                CatalogCollectionKind::Album
                            };
                            tokio::spawn(async move {
                                match amp
                                    .resolve_catalog_collection_id(&collection_id, kind)
                                    .await
                                {
                                    Ok(Some(catalog_id)) => {
                                        let segment = if is_playlist { "playlist" } else { "album" };
                                        let url = format!(
                                            "https://music.apple.com/{sf}/{segment}/{catalog_id}"
                                        );
                                        let code = apple_music_embed_iframe(&url, false);
                                        let _ = ui
                                            .send(UiUpdate::CopyTextToClipboard {
                                                text: code,
                                                toast: am_core::tr("Copied Apple Music embed code")
                                                    .to_string(),
                                            })
                                            .await;
                                    }
                                    Ok(None) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(
                                                am_core::tr("No public Apple Music link available")
                                                    .to_string(),
                                            ))
                                            .await;
                                    }
                                    Err(error) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(error.user_toast_message()))
                                            .await;
                                    }
                                }
                            });
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (collection_id, is_playlist);
                    }
                    BackendAction::PlayArtistContext {
                        artist_id,
                        name,
                        shuffle,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            if let Some(task) = lib_cache.library_artist_play.take() {
                                task.abort();
                            }
                            lib_cache.library_artist_play_request =
                                lib_cache.library_artist_play_request.wrapping_add(1);
                            let request = lib_cache.library_artist_play_request;
                            let session = active_session_id;
                            let (amp, sf, ui, backend) = (
                                Arc::clone(amp),
                                storefront.clone(),
                                ui_tx.clone(),
                                backend_tx.clone(),
                            );
                            lib_cache.library_artist_play = Some(tokio::spawn(async move {
                                let res = if artist_id.starts_with("r.") {
                                    match amp.fetch_library_artist_albums(&sf, &artist_id, 100).await {
                                        Ok(albums) => {
                                            let ids: Vec<String> =
                                                albums.into_iter().map(|a| a.id).collect();
                                            amp.fetch_library_artist_album_tracks(&sf, &ids)
                                                .await
                                                .map(|t| (t, true))
                                        }
                                        Err(e) => Err(e),
                                    }
                                } else {
                                    amp.fetch_artist_detail(&sf, None, Some(&artist_id))
                                        .await
                                        .map(|detail| (detail.top_songs, false))
                                };
                                match res {
                                    Ok((tracks, saved_albums)) if !tracks.is_empty() => {
                                        let _ = backend.try_send(
                                            BackendAction::LibraryArtistPlaybackReady {
                                                request,
                                                session,
                                                name,
                                                shuffle,
                                                tracks,
                                                start_index: None,
                                                saved_albums,
                                            },
                                        );
                                    }
                                    Ok(_) => {
                                        let _ = ui.try_send(UiUpdate::Toast(
                                            am_core::tr("No playable tracks found for this artist")
                                                .to_string(),
                                        ));
                                    }
                                    Err(err) => {
                                        let _ = ui.try_send(UiUpdate::Toast(err.user_toast_message()));
                                    }
                                }
                            }));
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (artist_id, name, shuffle);
                    }
                    BackendAction::LoadArtistFavorite { artist_id, catalog_id, account_epoch } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let catalog_id = catalog_id.or_else(|| {
                                if artist_id.starts_with("r.") {
                                    lib_cache.artist_catalog_ids.get(&artist_id).cloned().flatten()
                                } else {
                                    Some(artist_id.clone())
                                }
                            }).filter(|id| {
                                !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
                            });
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            tokio::spawn(async move {
                                let requested_catalog_id = catalog_id.clone();
                                let result = if let Some(catalog_id) = catalog_id {
                                    amp.artist_is_favorite(&catalog_id).await
                                        .map(|favorite| (Some(catalog_id), favorite))
                                } else if artist_id.starts_with("r.")
                                    && !artist_id.contains(['/', '?', '#'])
                                {
                                    amp.fetch_library_artist(&artist_id).await
                                        .map(|(artist, favorite)| (artist.catalog_id, favorite))
                                } else {
                                    Err(AmpError::NotFound(artist_id.clone()))
                                };
                                let (catalog_id, favorite) = match result {
                                    Ok((catalog_id, favorite)) => {
                                        (catalog_id, Some(favorite))
                                    }
                                    Err(_) => (requested_catalog_id, None),
                                };
                                let _ = ui.try_send(UiUpdate::ArtistFavoriteLoaded {
                                    artist_id, catalog_id, favorite, account_epoch,
                                });
                            });
                        } else {
                            let _ = ui_tx.try_send(UiUpdate::ArtistFavoriteLoaded {
                                artist_id, catalog_id, favorite: None, account_epoch,
                            });
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = ui_tx.try_send(UiUpdate::ArtistFavoriteLoaded {
                            artist_id, catalog_id, favorite: None, account_epoch,
                        });
                    }
                    BackendAction::ToggleArtistFavoriteContext {
                        artist_id,
                        favorite,
                        account_epoch,
                        auth_generation,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let cached_catalog = if artist_id.starts_with("r.") {
                                lib_cache
                                    .artist_catalog_ids
                                    .get(&artist_id)
                                    .cloned()
                                    .flatten()
                            } else {
                                Some(artist_id.clone())
                            };
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            tokio::spawn(async move {
                                if amp.auth_generation() != auth_generation { return; }
                                let resolved = if let Some(cid) = cached_catalog {
                                    Ok(Some(cid))
                                } else {
                                    amp.fetch_library_artist(&artist_id)
                                        .await
                                        .map(|(a, _)| a.catalog_id)
                                };
                                if amp.auth_generation() != auth_generation { return; }
                                match resolved {
                                    Ok(Some(cid)) => {
                                        if amp.auth_generation() != auth_generation { return; }
                                        let final_fav =
                                            match amp.set_artist_favorite(&cid, favorite).await {
                                                Ok(()) => favorite,
                                                Err(err) => {
                                                    if amp.auth_generation() != auth_generation { return; }
                                                    let _ = ui.try_send(UiUpdate::Toast(
                                                        err.user_toast_message(),
                                                    ));
                                                    !favorite
                                                }
                                            };
                                        if amp.auth_generation() != auth_generation { return; }
                                        let _ = ui.try_send(UiUpdate::ArtistFavoriteChanged {
                                            artist_id: cid,
                                            favorite: final_fav,
                                            account_epoch,
                                        });
                                    }
                                    Ok(None) => {
                                        let _ = ui.try_send(UiUpdate::Toast(
                                            am_core::tr("Catalog artist unavailable for favorite")
                                                .to_string(),
                                        ));
                                    }
                                    Err(err) => {
                                        let _ =
                                            ui.try_send(UiUpdate::Toast(err.user_toast_message()));
                                    }
                                }
                            });
                        } else {
                            let _ = ui_tx.try_send(UiUpdate::Toast(
                                am_core::tr("Sign in to favorite artists").to_string(),
                            ));
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (artist_id, favorite, account_epoch, auth_generation);
                    }
                    BackendAction::CopyArtistLink { artist_id } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let cached_catalog = if artist_id.starts_with("r.") {
                                lib_cache
                                    .artist_catalog_ids
                                    .get(&artist_id)
                                    .cloned()
                                    .flatten()
                            } else {
                                Some(artist_id.clone())
                            };
                            let amp = Arc::clone(amp);
                            let sf = storefront.clone();
                            let ui = ui_tx.clone();
                            tokio::spawn(async move {
                                let resolved = if let Some(cid) = cached_catalog {
                                    Ok(Some(cid))
                                } else {
                                    amp.fetch_library_artist(&artist_id)
                                        .await
                                        .map(|(a, _)| a.catalog_id)
                                };
                                match resolved {
                                    Ok(Some(cid)) => {
                                        let url =
                                            format!("https://music.apple.com/{sf}/artist/{cid}");
                                        let _ = ui
                                            .send(UiUpdate::CopyTextToClipboard {
                                                text: url,
                                                toast: am_core::tr("Copied Apple Music link")
                                                    .to_string(),
                                            })
                                            .await;
                                    }
                                    Ok(None) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(
                                                am_core::tr(
                                                    "No public Apple Music artist link available",
                                                )
                                                .to_string(),
                                            ))
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ =
                                            ui.send(UiUpdate::Toast(err.user_toast_message())).await;
                                    }
                                }
                            });
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = artist_id;
                    }
                    BackendAction::CopyStationLink { station_id } => {
                        #[cfg(feature = "online")]
                        {
                            let id = station_id.trim();
                            if id.is_empty() {
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(
                                        am_core::tr(
                                            "No public Apple Music station link available",
                                        )
                                        .to_string(),
                                    ))
                                    .await;
                            } else {
                                let url =
                                    format!("https://music.apple.com/{storefront}/station/{id}");
                                let _ = ui_tx
                                    .send(UiUpdate::CopyTextToClipboard {
                                        text: url,
                                        toast: am_core::tr("Copied Apple Music link").to_string(),
                                    })
                                    .await;
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = station_id;
                    }
                    BackendAction::CreateArtistStation { artist_id } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let sf = storefront.clone();
                            let tx = station_tx.clone();
                            let cached_catalog = if artist_id.starts_with("r.") {
                                lib_cache
                                    .artist_catalog_ids
                                    .get(&artist_id)
                                    .cloned()
                                    .flatten()
                            } else {
                                Some(artist_id.clone())
                            };
                            let _ = ui_tx
                                .send(UiUpdate::Status(
                                    am_core::tr("Creating artist station…").to_string(),
                                ))
                                .await;
                            tokio::spawn(async move {
                                let target_id = cached_catalog.unwrap_or(artist_id);
                                let res = match amp.create_artist_station(&sf, &target_id, 20).await
                                {
                                    Ok(station) => {
                                        let name = station.station_name.unwrap_or_else(|| {
                                            am_core::tr("Artist Station").to_string()
                                        });
                                        let tracks = station
                                            .tracks
                                            .iter()
                                            .map(QueueTrack::from_catalog_song)
                                            .collect();
                                        Ok((station.station_id, name, tracks))
                                    }
                                    Err(e) => Err(e.user_toast_message()),
                                };
                                let _ = tx.send(res).await;
                            });
                        } else {
                            let _ = artist_id;
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    am_core::tr("Sign in to create stations").to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = artist_id;
                            let _ = ui_tx
                                .send(UiUpdate::Toast("离线构建不支持创建相似电台".to_string()))
                                .await;
                        }
                    }
                    BackendAction::TogglePinArtist { artist_id, pinned } => {
                        config.pinned_artist_ids.retain(|id| id != &artist_id);
                        if pinned {
                            config.pinned_artist_ids.insert(0, artist_id);
                        }
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::PinnedArtists(config.pinned_artist_ids.clone()))
                            .await;
                        let _ = ui_tx
                            .send(UiUpdate::Toast(
                                am_core::tr(if pinned {
                                    "Pinned artist"
                                } else {
                                    "Unpinned artist"
                                })
                                .to_string(),
                            ))
                            .await;
                    }
                    BackendAction::TogglePinAlbum { album_id, pinned } => {
                        config.pinned_album_ids.retain(|id| id != &album_id);
                        if pinned {
                            config.pinned_album_ids.insert(0, album_id);
                        }
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::PinnedAlbums(config.pinned_album_ids.clone()))
                            .await;
                        let _ = ui_tx
                            .send(UiUpdate::Toast(
                                am_core::tr(if pinned {
                                    "Pinned album"
                                } else {
                                    "Unpinned album"
                                })
                                .to_string(),
                            ))
                            .await;
                    }
                    BackendAction::TogglePinSong { song_id, pinned } => {
                        config.pinned_song_ids.retain(|id| id != &song_id);
                        if pinned {
                            config.pinned_song_ids.insert(0, song_id);
                        }
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::PinnedSongs(config.pinned_song_ids.clone()))
                            .await;
                        let _ = ui_tx
                            .send(UiUpdate::Toast(
                                am_core::tr(if pinned {
                                    "Pinned song"
                                } else {
                                    "Unpinned song"
                                })
                                .to_string(),
                            ))
                            .await;
                    }
                    BackendAction::SetEntityFavorite { kind, id, favorite } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let resource_kind = match kind {
                                EntityRatingKind::Album => RatingResourceKind::Album,
                                EntityRatingKind::Playlist => RatingResourceKind::Playlist,
                                EntityRatingKind::Artist => RatingResourceKind::Artist,
                                EntityRatingKind::Station => RatingResourceKind::Station,
                            };
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let _ = ui_tx
                                .send(UiUpdate::CollectionFavoriteChanged {
                                    id: id.clone(),
                                    favorite,
                                })
                                .await;
                            tokio::spawn(async move {
                                let res = if favorite {
                                    amp.set_entity_rating(resource_kind, &id, SongRating::Love)
                                        .await
                                } else {
                                    amp.delete_entity_rating(resource_kind, &id).await
                                };
                                match res {
                                    Ok(()) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(
                                                am_core::tr(if favorite {
                                                    "Added to Favorites"
                                                } else {
                                                    "Removed from Favorites"
                                                })
                                                .to_string(),
                                            ))
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = ui
                                            .send(UiUpdate::CollectionFavoriteChanged {
                                                id,
                                                favorite: !favorite,
                                            })
                                            .await;
                                        let _ = ui
                                            .send(UiUpdate::Toast(err.user_toast_message()))
                                            .await;
                                    }
                                }
                            });
                        } else {
                            let _ = (kind, id, favorite);
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    am_core::tr("Sign in to rate items").to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = (kind, id, favorite);
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    am_core::tr("Sign in to rate items").to_string(),
                                ))
                                .await;
                        }
                    }
                    BackendAction::SuggestLessEntity { kind, id } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let resource_kind = match kind {
                                EntityRatingKind::Album => RatingResourceKind::Album,
                                EntityRatingKind::Playlist => RatingResourceKind::Playlist,
                                EntityRatingKind::Artist => RatingResourceKind::Artist,
                                EntityRatingKind::Station => RatingResourceKind::Station,
                            };
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            tokio::spawn(async move {
                                match amp
                                    .set_entity_rating(resource_kind, &id, SongRating::Dislike)
                                    .await
                                {
                                    Ok(()) => {
                                        if matches!(
                                            kind,
                                            EntityRatingKind::Album | EntityRatingKind::Playlist
                                        ) {
                                            let _ = ui
                                                .send(UiUpdate::CollectionFavoriteChanged {
                                                    id,
                                                    favorite: false,
                                                })
                                                .await;
                                        }
                                        let _ = ui
                                            .send(UiUpdate::Toast(
                                                am_core::tr("We’ll suggest less like this")
                                                    .to_string(),
                                            ))
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(err.user_toast_message()))
                                            .await;
                                    }
                                }
                            });
                        } else {
                            let _ = (kind, id);
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    am_core::tr("Sign in to rate items").to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = (kind, id);
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    am_core::tr("Sign in to rate items").to_string(),
                                ))
                                .await;
                        }
                    }
                    BackendAction::ClearQueue => {
                        #[cfg(feature = "online")]
                        {
                            last_autoplay_empty_seed = None;
                            if let Some(h) = prefetch_task.take() {
                                h.abort();
                            }
                        }
                        queue_engine.clear();
                        active_session_id = active_session_id.wrapping_add(1);
                        if let Some(ctrl) = active_ctrl.take() {
                            ctrl.request_cancel();
                        }
                        let eng = Arc::clone(&engine);
                        let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                        push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false).await;
                        let _ = ui_tx.send(UiUpdate::Toast("Cleared queue".to_string())).await;
                    }
                    BackendAction::SetShuffle(enabled) => {
                        queue_engine.set_shuffle(enabled);
                        let next_controls = queue_engine.controls();
                        config.set_playback_controls(next_controls);
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx.send(UiUpdate::PlaybackControls(next_controls)).await;
                        let _ = mpris_upd_tx
                            .send(MprisUpdate::PlaybackControls(next_controls))
                            .await;
                        push_queue(
                            &ui_tx,
                            &mpris_upd_tx,
                            &queue_engine,
                            active_ctrl.is_some(),
                        )
                        .await;
                        let _ = ui_tx
                            .send(UiUpdate::Status(format!(
                                "Shuffle: {}",
                                if enabled { "On" } else { "Off" }
                            )))
                            .await;
                    }
                    BackendAction::CycleRepeatMode | BackendAction::SetRepeatMode(_) => {
                        let next_repeat = match action {
                            BackendAction::CycleRepeatMode => queue_engine.controls().repeat.next_mode(),
                            BackendAction::SetRepeatMode(r) => r,
                            _ => unreachable!(),
                        };
                        queue_engine.set_repeat(next_repeat);
                        let next_controls = queue_engine.controls();
                        config.set_playback_controls(next_controls);
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx.send(UiUpdate::PlaybackControls(next_controls)).await;
                        let _ = mpris_upd_tx
                            .send(MprisUpdate::PlaybackControls(next_controls))
                            .await;
                        push_queue(
                            &ui_tx,
                            &mpris_upd_tx,
                            &queue_engine,
                            active_ctrl.is_some(),
                        )
                        .await;
                        let _ = ui_tx
                            .send(UiUpdate::Status(next_repeat.display_label().to_string()))
                            .await;
                        #[cfg(feature = "online")]
                        if matches!(queue_engine.source(), QueueSource::Station { .. }) {
                            maybe_spawn_station_continuation(
                                &queue_engine,
                                &mut station_cont_in_flight,
                                false,
                                &mut station_cont_play_when_ready,
                                &mut station_last_empty_id,
                                amp_client.as_ref(),
                                library_signed_in,
                                &station_next_tx,
                            );
                        } else if let Some(cur) = queue_engine.current_track().cloned() {
                            maybe_spawn_autoplay_prefill(
                                &queue_engine,
                                &mut autoplay_in_flight,
                                false,
                                &mut autoplay_play_when_ready,
                                &mut last_autoplay_empty_seed,
                                amp_client.as_ref(),
                                &storefront,
                                Some(&cur),
                                &autoplay_tx,
                            );
                        }
                    }
                    BackendAction::SetAutoplay(enabled) => {
                        #[cfg(feature = "online")]
                        {
                            last_autoplay_empty_seed = None;
                        }
                        let trimmed = queue_engine.set_autoplay(enabled);
                        let next_controls = queue_engine.controls();
                        config.set_playback_controls(next_controls);
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx.send(UiUpdate::PlaybackControls(next_controls)).await;
                        let _ = mpris_upd_tx
                            .send(MprisUpdate::PlaybackControls(next_controls))
                            .await;
                        push_queue(
                            &ui_tx,
                            &mpris_upd_tx,
                            &queue_engine,
                            active_ctrl.is_some(),
                        )
                        .await;
                        let _ = ui_tx
                            .send(UiUpdate::Status(if enabled {
                                "∞ Autoplay: On".to_string()
                            } else if trimmed > 0 {
                                format!("∞ Autoplay: Off (removed {trimmed} queued suggestions)")
                            } else {
                                "∞ Autoplay: Off".to_string()
                            }))
                            .await;
                        #[cfg(feature = "online")]
                        if enabled
                            && let Some(cur) = queue_engine.current_track().cloned()
                        {
                            maybe_spawn_autoplay_prefill(
                                &queue_engine,
                                &mut autoplay_in_flight,
                                false,
                                &mut autoplay_play_when_ready,
                                &mut last_autoplay_empty_seed,
                                amp_client.as_ref(),
                                &storefront,
                                Some(&cur),
                                &autoplay_tx,
                            );
                        }
                    }
                    BackendAction::PlayQueueIndex(idx) => {
                        if let Some(track) = queue_engine.play_queue_index(idx).cloned() {
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                            #[cfg(feature = "online")]
                            {
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    track.clone(),
                                    0,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                ).await;
                                if matches!(queue_engine.source(), QueueSource::Station { .. }) {
                                    maybe_spawn_station_continuation(
                                        &queue_engine,
                                        &mut station_cont_in_flight,
                                        false,
                                        &mut station_cont_play_when_ready,
                                        &mut station_last_empty_id,
                                        amp_client.as_ref(),
                                        library_signed_in,
                                        &station_next_tx,
                                    );
                                } else {
                                    maybe_spawn_autoplay_prefill(
                                        &queue_engine,
                                        &mut autoplay_in_flight,
                                        false,
                                        &mut autoplay_play_when_ready,
                                        &mut last_autoplay_empty_seed,
                                        amp_client.as_ref(),
                                        &storefront,
                                        Some(&track),
                                        &autoplay_tx,
                                    );
                                }
                            }
                            #[cfg(not(feature = "online"))]
                            let _ = track;
                        }
                    }
                    BackendAction::RemoveQueueIndex(idx) => {
                        match queue_engine.remove_at(idx) {
                            RemoveQueueOutcome::RemovedCurrentAdvance(_) => {
                                if let Some(track) = queue_engine.current_track().cloned() {
                                    push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                                    #[cfg(feature = "online")]
                                    {
                                        active_session_id = active_session_id.wrapping_add(1);
                                        start_track_session(
                                            active_session_id,
                                            track.clone(),
                                            0,
                                            false,
                                            false,
                                            strict,
                                            volume,
                                            Arc::clone(&engine),
                                            &mut active_ctrl,
                                            &mut current_online_plan,
                                            &mut prefetch_task,
                                            &storefront,
                                            amp_client.as_ref(),
                                            http_client.as_ref(),
                                            &config.wrapper_url,
                                            &mut wrapper_client,
                                            prefetch_coord.as_ref(),
                                            &mut wrapper_state,
                                            &queue_engine,
                                            cache_store.as_ref(),
                                            &ui_tx,
                                            &mpris_upd_tx,
                                            &worker_done_tx,
                                        ).await;
                                        maybe_spawn_autoplay_prefill(
                                            &queue_engine,
                                            &mut autoplay_in_flight,
                                            false,
                                            &mut autoplay_play_when_ready,
                                            &mut last_autoplay_empty_seed,
                                            amp_client.as_ref(),
                                            &storefront,
                                            Some(&track),
                                            &autoplay_tx,
                                        );
                                    }
                                    #[cfg(not(feature = "online"))]
                                    let _ = track;
                                }
                            }
                            RemoveQueueOutcome::RemovedCurrentEmpty => {
                                active_session_id = active_session_id.wrapping_add(1);
                                if let Some(ctrl) = active_ctrl.take() {
                                    ctrl.request_cancel();
                                }
                                let eng = Arc::clone(&engine);
                                let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                                push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, false).await;
                            }
                            RemoveQueueOutcome::RemovedOther => {
                                push_queue(
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &queue_engine,
                                    active_ctrl.is_some(),
                                )
                                .await;
                                #[cfg(feature = "online")]
                                if let Some(cur) = queue_engine.current_track().cloned() {
                                    maybe_spawn_autoplay_prefill(
                                        &queue_engine,
                                        &mut autoplay_in_flight,
                                        false,
                                        &mut autoplay_play_when_ready,
                                        &mut last_autoplay_empty_seed,
                                        amp_client.as_ref(),
                                        &storefront,
                                        Some(&cur),
                                        &autoplay_tx,
                                    );
                                }
                            }
                            RemoveQueueOutcome::OutOfBounds => {}
                        }
                    }
                    BackendAction::MoveQueueIndex {
                        from,
                        to,
                        promote_to_manual,
                        expected,
                    } => {
                        if apply_queue_move(
                            &mut queue_engine,
                            &expected,
                            from,
                            to,
                            promote_to_manual,
                        ) {
                            save_session_now = true;
                        }
                        // Reconcile the optimistic drop even if the queue changed during the drag.
                        push_queue(
                            &ui_tx,
                            &mpris_upd_tx,
                            &queue_engine,
                            active_ctrl.is_some(),
                        )
                        .await;
                    }
                    BackendAction::ReplayHistoryTrack { track_id } => {
                        let track_opt = queue_engine
                            .history()
                            .iter()
                            .find(|t| t.id == track_id)
                            .cloned()
                            .or_else(|| search_song_cache.get(&track_id).cloned());
                        if let Some(track) = track_opt {
                            search_song_cache.insert(track.id.clone(), track.clone());
                            queue_engine.replay_history_track(track.clone());
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                            #[cfg(feature = "online")]
                            {
                                last_autoplay_empty_seed = None;
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    track.clone(),
                                    0,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                ).await;
                                if matches!(queue_engine.source(), QueueSource::Station { .. }) {
                                    maybe_spawn_station_continuation(
                                        &queue_engine,
                                        &mut station_cont_in_flight,
                                        false,
                                        &mut station_cont_play_when_ready,
                                        &mut station_last_empty_id,
                                        amp_client.as_ref(),
                                        library_signed_in,
                                        &station_next_tx,
                                    );
                                } else {
                                    maybe_spawn_autoplay_prefill(
                                        &queue_engine,
                                        &mut autoplay_in_flight,
                                        false,
                                        &mut autoplay_play_when_ready,
                                        &mut last_autoplay_empty_seed,
                                        amp_client.as_ref(),
                                        &storefront,
                                        Some(&track),
                                        &autoplay_tx,
                                    );
                                }
                            }
                        }
                    }
                    BackendAction::RemoveHistoryIndex(idx) => {
                        if queue_engine.remove_history_at(idx).is_some() {
                            save_session_now = true;
                            push_playback_history(&ui_tx, &queue_engine).await;
                        }
                    }
                    BackendAction::ClearHistory => {
                        queue_engine.clear_history();
                        save_session_now = true;
                        push_playback_history(&ui_tx, &queue_engine).await;
                        let _ = ui_tx.send(UiUpdate::Toast("Cleared playback history".to_string())).await;
                    }
                    BackendAction::ResumeOrStartQueue => {
                        if let Some(ctrl) = active_ctrl.as_ref() {
                            ctrl.set_paused(false);
                            let _ = engine.set_paused(false);
                            continue;
                        }
                        let start_idx = queue_engine
                            .current_index()
                            .or_else(|| (!queue_engine.is_empty()).then_some(0));
                        if let Some(idx) = start_idx
                            && let Some(track) = queue_engine.select_index(idx).cloned()
                        {
                            push_queue(&ui_tx, &mpris_upd_tx, &queue_engine, true).await;
                            #[cfg(feature = "online")]
                            {
                                let seek_ms = paused_resume_position(&engine, &track);
                                active_session_id = active_session_id.wrapping_add(1);
                                start_track_session(
                                    active_session_id,
                                    track,
                                    seek_ms,
                                    false,
                                    false,
                                    strict,
                                    volume,
                                    Arc::clone(&engine),
                                    &mut active_ctrl,
                                    &mut current_online_plan,
                                    &mut prefetch_task,
                                    &storefront,
                                    amp_client.as_ref(),
                                    http_client.as_ref(),
                                    &config.wrapper_url,
                                    &mut wrapper_client,
                                    prefetch_coord.as_ref(),
                                    &mut wrapper_state,
                                    &queue_engine,
                                    cache_store.as_ref(),
                                    &ui_tx,
                                    &mpris_upd_tx,
                                    &worker_done_tx,
                                ).await;
                            }
                            #[cfg(not(feature = "online"))]
                            let _ = track;
                        }
                    }
                    BackendAction::ImportCookieFile(path) => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            match tokio::fs::read_to_string(&path).await {
                                Ok(raw) => {
                                    let now = am_api::auth::current_unix_secs();
                                    match parse_media_user_token_from_netscape_cookies(&raw, now) {
                                        Ok(tok) => {
                                            if let Err(e) = amp.auth().import_media_user_token(tok).await {
                                                let _ = ui_tx.send(UiUpdate::Toast(format!("Keyring error: {e}"))).await;
                                            } else {
                                                let (st, sf) = probe_auth_status(
                                                    amp,
                                                    &config.device_id,
                                                    wrapper_state.is_authenticated_online(),
                                                )
                                                .await;
                                                if let Some(s) = sf {
                                                    storefront = s;
                                                }
                                                let next_signed_in = st.has_media_user_token;
                                                let _ = ui_tx.send(UiUpdate::AuthStatus(st)).await;
                                                handle_auth_state_update(
                                                    next_signed_in,
                                                    true,
                                                    &config,
                                                    amp,
                                                    &storefront,
                                                    !wrapper_state.is_authenticated_online(),
                                                    &mut library_signed_in,
                                                    active_library_tab,
                                                    &mut lib_cache,
                                                    &lib_fetch_tx,
                                                    &sidebar_pl_tx,
                                                    &ui_tx,
                                                )
                                                .await;
                                                let _ = ui_tx.send(UiUpdate::Toast("Imported Netscape cookie into system keyring".to_string())).await;
                                            }
                                        }
                                        Err(e) => {
                                            let _ = ui_tx.send(UiUpdate::Toast(format!("Cookie import failed: {e}"))).await;
                                        }
                                    }
                                }
                                Err(e) => {
                                    let _ = ui_tx.send(UiUpdate::Toast(format!("Failed to read cookie file: {e}"))).await;
                                }
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = path;
                    }
                    BackendAction::ImportCookieText(text) => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let now = am_api::auth::current_unix_secs();
                            match parse_media_user_token_from_netscape_cookies(&text, now) {
                                Ok(tok) => {
                                    if let Err(e) = amp.auth().import_media_user_token(tok).await {
                                        let _ = ui_tx.send(UiUpdate::Toast(format!("Keyring error: {e}"))).await;
                                    } else {
                                        let (st, sf) = probe_auth_status(
                                            amp,
                                            &config.device_id,
                                            wrapper_state.is_authenticated_online(),
                                        )
                                        .await;
                                        if let Some(s) = sf {
                                            storefront = s;
                                        }
                                        let next_signed_in = st.has_media_user_token;
                                        let _ = ui_tx.send(UiUpdate::AuthStatus(st)).await;
                                        handle_auth_state_update(
                                            next_signed_in,
                                            true,
                                            &config,
                                            amp,
                                            &storefront,
                                            !wrapper_state.is_authenticated_online(),
                                            &mut library_signed_in,
                                            active_library_tab,
                                            &mut lib_cache,
                                            &lib_fetch_tx,
                                            &sidebar_pl_tx,
                                            &ui_tx,
                                        )
                                        .await;
                                        let _ = ui_tx.send(UiUpdate::Toast("Imported cookies into system keyring".to_string())).await;
                                    }
                                }
                                Err(e) => {
                                    let _ = ui_tx.send(UiUpdate::Toast(format!("Cookie text invalid: {e}"))).await;
                                }
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = text;
                    }
                    BackendAction::ImportManualToken(token_raw) => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            match validate_media_user_token(&token_raw) {
                                Ok(tok) => {
                                    if let Err(e) = amp.auth().import_media_user_token(tok).await {
                                        let _ = ui_tx.send(UiUpdate::Toast(format!("Keyring error: {e}"))).await;
                                    } else {
                                        let (st, sf) = probe_auth_status(
                                            amp,
                                            &config.device_id,
                                            wrapper_state.is_authenticated_online(),
                                        )
                                        .await;
                                        if let Some(s) = sf {
                                            storefront = s;
                                        }
                                        let next_signed_in = st.has_media_user_token;
                                        let _ = ui_tx.send(UiUpdate::AuthStatus(st)).await;
                                        handle_auth_state_update(
                                            next_signed_in,
                                            true,
                                            &config,
                                            amp,
                                            &storefront,
                                            !wrapper_state.is_authenticated_online(),
                                            &mut library_signed_in,
                                            active_library_tab,
                                            &mut lib_cache,
                                            &lib_fetch_tx,
                                            &sidebar_pl_tx,
                                            &ui_tx,
                                        )
                                        .await;
                                        let _ = ui_tx.send(UiUpdate::Toast("Saved media-user-token to keyring".to_string())).await;
                                    }
                                }
                                Err(e) => {
                                    let _ = ui_tx.send(UiUpdate::Toast(format!("Invalid token: {e}"))).await;
                                }
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = token_raw;
                    }
                    BackendAction::SaveWrapperUrl(url) => {
                        if let Ok(validated) = validate_wrapper_loopback_url(&url) {
                            config.wrapper_url = validated.as_str().trim_end_matches('/').to_string();
                            persist_config_async(&config, &config_path);
                        }
                    }
                    BackendAction::CheckWrapperHealth(url) => {
                        #[cfg(feature = "online")]
                        {
                            let (health, session_restored) = probe_wrapper_health_with_restore(
                                http_client.as_ref(),
                                &url,
                                &mut wrapper_client,
                                true,
                            )
                            .await;
                            wrapper_state = health.state;
                            active_challenge_id = health.challenge_id.clone();
                            let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                            if let Some(amp) = amp_client.as_ref() {
                                sync_wrapper_credentials_if_needed(
                                    amp,
                                    wrapper_client.as_ref(),
                                    wrapper_state.is_authenticated_online(),
                                    session_restored,
                                )
                                .await;
                                let (auth_st, detected_sf) = probe_auth_status(
                                    amp,
                                    &config.device_id,
                                    wrapper_state.is_authenticated_online(),
                                )
                                .await;
                                if let Some(sf) = detected_sf {
                                    storefront = sf;
                                }
                                let next_signed_in = auth_st.has_media_user_token;
                                let _ = ui_tx.send(UiUpdate::AuthStatus(auth_st)).await;
                                handle_auth_state_update(
                                    next_signed_in,
                                    false,
                                    &config,
                                    amp,
                                    &storefront,
                                    !wrapper_state.is_authenticated_online(),
                                    &mut library_signed_in,
                                    active_library_tab,
                                    &mut lib_cache,
                                    &lib_fetch_tx,
                                    &sidebar_pl_tx,
                                    &ui_tx,
                                )
                                .await;
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = url;
                    }
                    BackendAction::RestoreWrapperSession(url) => {
                        #[cfg(feature = "online")]
                        {
                            let _ = ui_tx
                                .send(UiUpdate::Status(
                                    "Restoring cached Wrapper v2 session…".to_string(),
                                ))
                                .await;
                            let (health, session_restored) = probe_wrapper_health_with_restore(
                                http_client.as_ref(),
                                &url,
                                &mut wrapper_client,
                                true,
                            )
                            .await;
                            let restored_state = health.state;
                            let restored_detail = health.detail.clone();
                            wrapper_state = restored_state;
                            active_challenge_id = health.challenge_id.clone();
                            let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                            if let Some(amp) = amp_client.as_ref() {
                                sync_wrapper_credentials_if_needed(
                                    amp,
                                    wrapper_client.as_ref(),
                                    wrapper_state.is_authenticated_online(),
                                    session_restored || wrapper_state.is_authenticated_online(),
                                )
                                .await;
                                let (auth_st, detected_sf) = probe_auth_status(
                                    amp,
                                    &config.device_id,
                                    wrapper_state.is_authenticated_online(),
                                )
                                .await;
                                if let Some(sf) = detected_sf {
                                    storefront = sf;
                                }
                                let next_signed_in = auth_st.has_media_user_token;
                                let _ = ui_tx.send(UiUpdate::AuthStatus(auth_st)).await;
                                handle_auth_state_update(
                                    next_signed_in,
                                    true,
                                    &config,
                                    amp,
                                    &storefront,
                                    !wrapper_state.is_authenticated_online(),
                                    &mut library_signed_in,
                                    active_library_tab,
                                    &mut lib_cache,
                                    &lib_fetch_tx,
                                    &sidebar_pl_tx,
                                    &ui_tx,
                                )
                                .await;
                            }
                            let toast = match restored_state {
                                WrapperHealthState::Online => {
                                    "Wrapper v2 session restored".to_string()
                                }
                                WrapperHealthState::Unauthenticated => {
                                    "No cached Wrapper v2 session — please sign in".to_string()
                                }
                                WrapperHealthState::SessionExpired => {
                                    "Cached Wrapper v2 session expired — please sign in again"
                                        .to_string()
                                }
                                WrapperHealthState::Offline => {
                                    "Wrapper v2 offline — start loopback service first".to_string()
                                }
                                _ => format!("Wrapper v2 session restore failed: {restored_detail}"),
                            };
                            let _ = ui_tx.send(UiUpdate::Toast(toast)).await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = url;
                    }
                    BackendAction::WrapperLogin {
                        url,
                        apple_id,
                        password,
                    } => {
                        #[cfg(feature = "online")]
                        {
                            if let Ok(validated) = validate_wrapper_loopback_url(&url) {
                                let canonical = validated.as_str().trim_end_matches('/').to_string();
                                if config.wrapper_url != canonical {
                                    config.wrapper_url = canonical.clone();
                                    persist_config_async(&config, &config_path);
                                }
                                if let Some(http) = http_client.as_ref()
                                    && let Ok(c) = WrapperClient::new(&canonical, http.clone())
                                {
                                    wrapper_client = Some(c);
                                }
                            }
                            if let Some(client) = wrapper_client.as_ref() {
                                let _ = ui_tx
                                    .send(UiUpdate::Status("Signing in to Wrapper v2…".to_string()))
                                    .await;
                                match client.login(&apple_id, &password).await {
                                    Ok(LoginOutcome::Authenticated) => {
                                        active_2fa_handle = None;
                                        active_challenge_id = None;
                                        let (health, _) = probe_wrapper_health_with_restore(
                                            http_client.as_ref(),
                                            &config.wrapper_url,
                                            &mut wrapper_client,
                                            false,
                                        )
                                        .await;
                                        wrapper_state = health.state;
                                        let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                                        if let Some(amp) = amp_client.as_ref() {
                                            sync_wrapper_credentials_if_needed(
                                                amp,
                                                wrapper_client.as_ref(),
                                                wrapper_state.is_authenticated_online(),
                                                true,
                                            )
                                            .await;
                                            let (auth_st, detected_sf) = probe_auth_status(
                                                amp,
                                                &config.device_id,
                                                wrapper_state.is_authenticated_online(),
                                            )
                                            .await;
                                            if let Some(sf) = detected_sf {
                                                storefront = sf;
                                            }
                                            let next_signed_in = auth_st.has_media_user_token;
                                            let _ = ui_tx.send(UiUpdate::AuthStatus(auth_st)).await;
                                            handle_auth_state_update(
                                                next_signed_in,
                                                true,
                                                &config,
                                                amp,
                                                &storefront,
                                                !wrapper_state.is_authenticated_online(),
                                                &mut library_signed_in,
                                                active_library_tab,
                                                &mut lib_cache,
                                                &lib_fetch_tx,
                                                &sidebar_pl_tx,
                                                &ui_tx,
                                            )
                                            .await;
                                        }
                                        let _ = ui_tx
                                            .send(UiUpdate::Toast("Signed in to Wrapper v2".to_string()))
                                            .await;
                                    }
                                    Ok(LoginOutcome::TwoFactorRequired(handle)) => {
                                        active_challenge_id = Some(handle.challenge_id.clone());
                                        active_2fa_handle = Some(handle);
                                        wrapper_state = WrapperHealthState::Unauthenticated;
                                        let health = WrapperHealth {
                                            url: config.wrapper_url.clone(),
                                            state: WrapperHealthState::Unauthenticated,
                                            session_authenticated: false,
                                            detail: "Online — 2FA verification required".to_string(),
                                            two_factor_active: true,
                                            challenge_id: active_challenge_id.clone(),
                                            ..WrapperHealth::default()
                                        };
                                        let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                                        let _ = ui_tx
                                            .send(UiUpdate::Toast(
                                                "2FA verification required — enter the 6-digit code".to_string(),
                                            ))
                                            .await;
                                    }
                                    Err(e) => {
                                        let (health, _) = probe_wrapper_health_with_restore(
                                            http_client.as_ref(),
                                            &config.wrapper_url,
                                            &mut wrapper_client,
                                            false,
                                        )
                                        .await;
                                        wrapper_state = health.state;
                                        let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                                        let _ = ui_tx
                                            .send(UiUpdate::Toast(format!("Wrapper login failed: {e}")))
                                            .await;
                                    }
                                }
                            } else {
                                let _ = ui_tx
                                    .send(UiUpdate::Toast("Wrapper v2 client unavailable (check loopback URL)".to_string()))
                                    .await;
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (url, apple_id, password);
                    }
                    BackendAction::SubmitTwoFactorCode(code) => {
                        #[cfg(feature = "online")]
                        {
                            let submit_res = if let Some(handle) = active_2fa_handle.take() {
                                handle.submit_code(&code).await
                            } else if let Some(client) = wrapper_client.as_ref() {
                                let ch_id = active_challenge_id.clone().unwrap_or_default();
                                client.submit_challenge(&ch_id, &code).await
                            } else {
                                Ok(())
                            };
                            match submit_res {
                                Ok(()) => {
                                    let (health, _) = probe_wrapper_health_with_restore(
                                        http_client.as_ref(),
                                        &config.wrapper_url,
                                        &mut wrapper_client,
                                        false,
                                    )
                                    .await;
                                    wrapper_state = health.state;
                                    active_challenge_id = health.challenge_id.clone();
                                    let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                                    if let Some(amp) = amp_client.as_ref() {
                                        sync_wrapper_credentials_if_needed(
                                            amp,
                                            wrapper_client.as_ref(),
                                            wrapper_state.is_authenticated_online(),
                                            true,
                                        )
                                        .await;
                                        let (auth_st, detected_sf) = probe_auth_status(
                                            amp,
                                            &config.device_id,
                                            wrapper_state.is_authenticated_online(),
                                        )
                                        .await;
                                        if let Some(sf) = detected_sf {
                                            storefront = sf;
                                        }
                                        let next_signed_in = auth_st.has_media_user_token;
                                        let _ = ui_tx.send(UiUpdate::AuthStatus(auth_st)).await;
                                        handle_auth_state_update(
                                            next_signed_in,
                                            true,
                                            &config,
                                            amp,
                                            &storefront,
                                            !wrapper_state.is_authenticated_online(),
                                            &mut library_signed_in,
                                            active_library_tab,
                                            &mut lib_cache,
                                            &lib_fetch_tx,
                                            &sidebar_pl_tx,
                                            &ui_tx,
                                        )
                                        .await;
                                    }
                                    let _ = ui_tx.send(UiUpdate::Toast("Submitted 2FA verification code".to_string())).await;
                                }
                                Err(e) => {
                                    let _ = ui_tx.send(UiUpdate::Toast(format!("2FA submission failed: {e}"))).await;
                                }
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = code;
                    }
                    BackendAction::CancelTwoFactor => {
                        #[cfg(feature = "online")]
                        {
                            if let Some(handle) = active_2fa_handle.take() {
                                let _ = handle.cancel().await;
                            } else if let Some(client) = wrapper_client.as_ref() {
                                let ch_id = active_challenge_id.take().unwrap_or_default();
                                let _ = client.submit_challenge(&ch_id, "").await;
                            }
                            let (health, _) = probe_wrapper_health_with_restore(
                                http_client.as_ref(),
                                &config.wrapper_url,
                                &mut wrapper_client,
                                false,
                            )
                            .await;
                            wrapper_state = health.state;
                            active_challenge_id = health.challenge_id.clone();
                            let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                            let _ = ui_tx.send(UiUpdate::Toast("Cancelled 2FA challenge".to_string())).await;
                        }
                    }
                    BackendAction::RefreshAccountStatus => {
                        #[cfg(feature = "online")]
                        {
                            let (health, session_restored) = probe_wrapper_health_with_restore(
                                http_client.as_ref(),
                                &config.wrapper_url,
                                &mut wrapper_client,
                                true,
                            )
                            .await;
                            wrapper_state = health.state;
                            active_challenge_id = health.challenge_id.clone();
                            let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                            if let Some(amp) = amp_client.as_ref() {
                                sync_wrapper_credentials_if_needed(
                                    amp,
                                    wrapper_client.as_ref(),
                                    wrapper_state.is_authenticated_online(),
                                    session_restored,
                                )
                                .await;
                                let (st, sf) = probe_auth_status(
                                    amp,
                                    &config.device_id,
                                    wrapper_state.is_authenticated_online(),
                                )
                                .await;
                                if let Some(s) = sf {
                                    storefront = s;
                                }
                                let next_signed_in = st.has_media_user_token;
                                let _ = ui_tx.send(UiUpdate::AuthStatus(st)).await;
                                handle_auth_state_update(
                                    next_signed_in,
                                    true,
                                    &config,
                                    amp,
                                    &storefront,
                                    !wrapper_state.is_authenticated_online(),
                                    &mut library_signed_in,
                                    active_library_tab,
                                    &mut lib_cache,
                                    &lib_fetch_tx,
                                    &sidebar_pl_tx,
                                    &ui_tx,
                                )
                                .await;
                            }
                        }
                    }
                    BackendAction::SetIdleInhibitEnabled(enabled) => {
                        config.idle_inhibit_enabled = enabled;
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx.send(UiUpdate::IdleInhibitEnabled(enabled)).await;
                    }
                    BackendAction::SetAudioQualityPriority(priority) => {
                        config.audio_quality_priority = priority;
                        engine.set_audio_preferences(
                            config.audio_quality_priority,
                            config.hdmi_passthrough_enabled,
                        );
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::AtmosPreferences {
                                audio_quality_priority: config.audio_quality_priority,
                                hdmi_passthrough_enabled: config.hdmi_passthrough_enabled,
                            })
                            .await;
                    }
                    BackendAction::SwitchCurrentTrackQuality(tier) => {
                        #[cfg(feature = "online")]
                        if let Some(track) = queue_engine.current_track().cloned() {
                            let snap = engine.controller().snapshot();
                            let resume_ms = seekable_position(
                                clock_position_ms(engine.clock_reader().as_ref()),
                                track.duration_ms,
                            );
                            if let Some((id, plan)) = current_online_plan.as_ref()
                                && id == &track.id
                            {
                                let switching_state =
                                    build_track_quality_state(&track.id, plan, Some(tier), true);
                                let _ = ui_tx
                                    .send(UiUpdate::TrackQualityState(Some(switching_state)))
                                    .await;
                            }
                            // 仅临时切换当前曲目流，绝不修改全局 config.audio_quality_priority
                            current_online_plan = None;
                            active_session_id = active_session_id.wrapping_add(1);
                            let was_paused = matches!(snap.state, PlaybackState::Paused);
                            start_track_session_with_quality(
                                active_session_id,
                                track,
                                resume_ms,
                                false,
                                true,
                                strict,
                                volume,
                                Some(tier),
                                was_paused,
                                Arc::clone(&engine),
                                &mut active_ctrl,
                                &mut current_online_plan,
                                &mut prefetch_task,
                                &storefront,
                                amp_client.as_ref(),
                                http_client.as_ref(),
                                &config.wrapper_url,
                                &mut wrapper_client,
                                prefetch_coord.as_ref(),
                                &mut wrapper_state,
                                &queue_engine,
                                cache_store.as_ref(),
                                &ui_tx,
                                &mpris_upd_tx,
                                &worker_done_tx,
                            )
                            .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = tier;
                        }
                    }
                    BackendAction::SetAtmosOutputMode(mode) => {
                        config.atmos_output_mode = mode;
                        config.atmos_route_mode = mode.to_output_route_mode();
                        engine.set_atmos_output_mode(mode);
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::AtmosOutputConfig {
                                mode: config.atmos_output_mode,
                                custom_hrtf_name: config.custom_hrtf_name.clone(),
                                custom_speaker_layout_name: config
                                    .custom_speaker_layout_name
                                    .clone(),
                            })
                            .await;
                    }
                    BackendAction::ImportCustomHrtf(src_path) => {
                        let copy_res = tokio::task::spawn_blocking(move || {
                            let dst = HesperConfig::managed_custom_hrtf_path()?;
                            HesperConfig::copy_managed_file(&src_path, &dst)?;
                            let orig_name = src_path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("custom.sofa")
                                .to_string();
                            Ok::<String, std::io::Error>(orig_name)
                        })
                        .await;
                        match copy_res {
                            Ok(Ok(orig_name)) => {
                                config.custom_hrtf_name = Some(orig_name.clone());
                                persist_config_async(&config, &config_path);
                                let _ = ui_tx
                                    .send(UiUpdate::AtmosOutputConfig {
                                        mode: config.atmos_output_mode,
                                        custom_hrtf_name: config.custom_hrtf_name.clone(),
                                        custom_speaker_layout_name: config
                                            .custom_speaker_layout_name
                                            .clone(),
                                    })
                                    .await;
                                let msg = if am_core::active_language()
                                    == am_core::ResolvedLanguage::ZhCn
                                {
                                    format!("已导入自定义 HRTF：{orig_name}")
                                } else {
                                    format!("Imported custom HRTF: {orig_name}")
                                };
                                let _ = ui_tx.send(UiUpdate::Toast(msg)).await;
                            }
                            Ok(Err(e)) => {
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(format!("Failed to import HRTF: {e}")))
                                    .await;
                            }
                            Err(e) => {
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(format!("HRTF import task failed: {e}")))
                                    .await;
                            }
                        }
                    }
                    BackendAction::ResetCustomHrtf => {
                        let _ = tokio::task::spawn_blocking(|| {
                            if let Ok(dst) = HesperConfig::managed_custom_hrtf_path() {
                                let _ = HesperConfig::remove_managed_file(&dst);
                            }
                        })
                        .await;
                        config.custom_hrtf_name = None;
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::AtmosOutputConfig {
                                mode: config.atmos_output_mode,
                                custom_hrtf_name: None,
                                custom_speaker_layout_name: config
                                    .custom_speaker_layout_name
                                    .clone(),
                            })
                            .await;
                    }
                    BackendAction::ImportCustomSpeakerLayout(src_path) => {
                        let copy_res = tokio::task::spawn_blocking(move || {
                            let dst = HesperConfig::managed_custom_speaker_layout_path()?;
                            HesperConfig::copy_managed_file(&src_path, &dst)?;
                            let orig_name = src_path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("custom.yaml")
                                .to_string();
                            Ok::<String, std::io::Error>(orig_name)
                        })
                        .await;
                        match copy_res {
                            Ok(Ok(orig_name)) => {
                                config.custom_speaker_layout_name = Some(orig_name.clone());
                                persist_config_async(&config, &config_path);
                                let _ = ui_tx
                                    .send(UiUpdate::AtmosOutputConfig {
                                        mode: config.atmos_output_mode,
                                        custom_hrtf_name: config.custom_hrtf_name.clone(),
                                        custom_speaker_layout_name: config
                                            .custom_speaker_layout_name
                                            .clone(),
                                    })
                                    .await;
                                let msg = if am_core::active_language()
                                    == am_core::ResolvedLanguage::ZhCn
                                {
                                    format!("已导入自定义扬声器布局：{orig_name}")
                                } else {
                                    format!("Imported custom speaker layout: {orig_name}")
                                };
                                let _ = ui_tx.send(UiUpdate::Toast(msg)).await;
                            }
                            Ok(Err(e)) => {
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(format!(
                                        "Failed to import speaker layout: {e}"
                                    )))
                                    .await;
                            }
                            Err(e) => {
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(format!(
                                        "Speaker layout import task failed: {e}"
                                    )))
                                    .await;
                            }
                        }
                    }
                    BackendAction::ResetCustomSpeakerLayout => {
                        let _ = tokio::task::spawn_blocking(|| {
                            if let Ok(dst) = HesperConfig::managed_custom_speaker_layout_path() {
                                let _ = HesperConfig::remove_managed_file(&dst);
                            }
                        })
                        .await;
                        config.custom_speaker_layout_name = None;
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::AtmosOutputConfig {
                                mode: config.atmos_output_mode,
                                custom_hrtf_name: config.custom_hrtf_name.clone(),
                                custom_speaker_layout_name: None,
                            })
                            .await;
                    }
                    BackendAction::SetHdmiPassthroughEnabled(enabled) => {
                        config.hdmi_passthrough_enabled = enabled;
                        engine.set_audio_preferences(
                            config.audio_quality_priority,
                            config.hdmi_passthrough_enabled,
                        );
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::AtmosPreferences {
                                audio_quality_priority: config.audio_quality_priority,
                                hdmi_passthrough_enabled: config.hdmi_passthrough_enabled,
                            })
                            .await;
                    }
                    BackendAction::SetLanguage(lang) => {
                        config.language = lang;
                        am_core::set_active_language(lang);
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx.send(UiUpdate::Language(lang)).await;
                    }
                    BackendAction::RefreshCacheStats => {
                        push_cache_summary(cache_store.as_ref(), &ui_tx).await;
                    }
                    BackendAction::ClearDiskCache => {
                        if let Some(store) = cache_store.as_ref() {
                            let s = Arc::clone(store);
                            match tokio::task::spawn_blocking(move || s.clear_media_cache()).await {
                                Ok(Ok(cleared)) => {
                                    let _ = ui_tx.send(UiUpdate::CacheCleared).await;
                                    let _ = ui_tx
                                        .send(UiUpdate::Toast(format!(
                                            "Cleared {} ({} cached files)",
                                            format_human_size(cleared.total_bytes()),
                                            cleared.total_files()
                                        )))
                                        .await;
                                }
                                Ok(Err(e)) => {
                                    let _ = ui_tx
                                        .send(UiUpdate::Toast(format!("Failed to clear cache: {e}")))
                                        .await;
                                }
                                Err(e) => {
                                    let _ = ui_tx
                                        .send(UiUpdate::Toast(format!("Cache clear task failed: {e}")))
                                        .await;
                                }
                            }
                        }
                        push_cache_summary(cache_store.as_ref(), &ui_tx).await;
                    }
                    BackendAction::PersistLastPage(page) => {
                        #[cfg(feature = "online")]
                        if let Some(active) = am_core::normalize_persisted_page_key(&page) {
                            active_sidebar_page = SidebarPage::from_persist_key(active);
                        }
                        if let Some(norm) = am_core::normalize_last_page_key(&page)
                            && config.last_page.as_deref() != Some(norm)
                        {
                            config.last_page = Some(norm.to_string());
                            persist_config_async(&config, &config_path);
                        }
                    }
                    BackendAction::SetFluidSettings(settings) => {
                        config.fluid = settings;
                        persist_config_async(&config, &config_path);
                    }
                    BackendAction::SetLongTitleScroll(enabled) => {
                        config.long_title_scroll = enabled;
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx.send(UiUpdate::LongTitleScroll(enabled)).await;
                    }
                    BackendAction::SetLyricsBlendPlusLighter(enabled) => {
                        config.lyrics_blend_plus_lighter = enabled;
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx
                            .send(UiUpdate::LyricsBlendPlusLighter(enabled))
                            .await;
                    }
                    BackendAction::SetLyricsShowTranslations(show) => {
                        config.lyrics_show_translations = show;
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx.send(UiUpdate::LyricsShowTranslations(show)).await;
                    }
                    BackendAction::RequestArtworkThumbnail { url, target_px } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            spawn_artwork_thumbnail_task(
                                Arc::clone(amp),
                                Arc::clone(&artwork_sources),
                                url,
                                target_px,
                                ui_tx.clone(),
                            );
                            continue;
                        }
                        let _ = ui_tx.send(UiUpdate::ThumbnailFailed { url, target_px }).await;
                    }
                    BackendAction::SetLyricsOffset {
                        sink_node_name,
                        mode,
                        offset_ms,
                    } => {
                        let target_sink = if sink_node_name.trim().is_empty() {
                            active_sink_name.clone()
                        } else {
                            sink_node_name
                        };
                        config.lyrics_offsets.set_ms(target_sink, mode, offset_ms);
                        persist_config_async(&config, &config_path);
                        let state = OffsetState::for_device(
                            &active_sink_name, active_route_mode, &config.lyrics_offsets,
                        );
                        let _ = ui_tx.send(UiUpdate::DeviceOffset(state)).await;
                    }
                    BackendAction::RotateDeviceId => {
                        let next_id = config.rotate_device_id().to_string();
                        persist_config_async(&config, &config_path);
                        let _ = ui_tx.send(UiUpdate::DeviceId(next_id)).await;
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let (st, _) = probe_auth_status(amp, &config.device_id, wrapper_state.is_authenticated_online()).await;
                            let _ = ui_tx.send(UiUpdate::AuthStatus(st)).await;
                        }
                    }
                    BackendAction::SetTrackFavorite {
                        track_id,
                        favorite,
                        rating_op_seq,
                        prev_favorite,
                        prev_disliked,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let mut_tx = lib_mutation_tx.clone();
                            let session = active_session_id;
                            tokio::spawn(async move {
                                let res = if favorite {
                                    amp.love_song(&track_id).await
                                } else {
                                    amp.unlove_song(&track_id).await
                                };
                                match res {
                                    Ok(()) => {
                                        let _ = mut_tx.send(LibraryMutationEvent::ChangedTrackFavorite).await;
                                        let _ = ui
                                            .send(UiUpdate::TrackRatingLoaded {
                                                session_id: session,
                                                track_id,
                                                rating_op_seq: Some(rating_op_seq),
                                                favorite,
                                                disliked: false,
                                            })
                                            .await;
                                        let _ = ui
                                            .send(UiUpdate::Toast(if favorite {
                                                "已添加到喜爱".to_string()
                                            } else {
                                                "已取消喜爱".to_string()
                                            }))
                                            .await;
                                    }
                                    Err(e) => {
                                        let _ = ui
                                            .send(UiUpdate::TrackRatingLoaded {
                                                session_id: session,
                                                track_id,
                                                rating_op_seq: Some(rating_op_seq),
                                                favorite: prev_favorite,
                                                disliked: prev_disliked,
                                            })
                                            .await;
                                        let _ = ui.send(UiUpdate::Toast(e.user_toast_message())).await;
                                    }
                                }
                            });
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::TrackRatingLoaded {
                                    session_id: active_session_id,
                                    track_id,
                                    rating_op_seq: Some(rating_op_seq),
                                    favorite: prev_favorite,
                                    disliked: prev_disliked,
                                })
                                .await;
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    "请先登录 Apple Music 账号后再操作喜爱".to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = favorite;
                            let _ = ui_tx
                                .send(UiUpdate::TrackRatingLoaded {
                                    session_id: active_session_id,
                                    track_id,
                                    rating_op_seq: Some(rating_op_seq),
                                    favorite: prev_favorite,
                                    disliked: prev_disliked,
                                })
                                .await;
                            let _ = ui_tx
                                .send(UiUpdate::Toast("离线构建不支持在线喜爱操作".to_string()))
                                .await;
                        }
                    }
                    BackendAction::SetTrackDisliked {
                        track_id,
                        disliked,
                        rating_op_seq,
                        prev_favorite,
                        prev_disliked,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let session = active_session_id;
                            tokio::spawn(async move {
                                let res = if disliked {
                                    amp.dislike_song(&track_id).await
                                } else {
                                    amp.delete_song_rating(&track_id).await
                                };
                                match res {
                                    Ok(()) => {
                                        let _ = ui
                                            .send(UiUpdate::TrackRatingLoaded {
                                                session_id: session,
                                                track_id,
                                                rating_op_seq: Some(rating_op_seq),
                                                favorite: false,
                                                disliked,
                                            })
                                            .await;
                                        let _ = ui
                                            .send(UiUpdate::Toast(if disliked {
                                                "已标记减少推荐".to_string()
                                            } else {
                                                "已取消减少推荐".to_string()
                                            }))
                                            .await;
                                    }
                                    Err(e) => {
                                        let _ = ui
                                            .send(UiUpdate::TrackRatingLoaded {
                                                session_id: session,
                                                track_id,
                                                rating_op_seq: Some(rating_op_seq),
                                                favorite: prev_favorite,
                                                disliked: prev_disliked,
                                            })
                                            .await;
                                        let _ = ui.send(UiUpdate::Toast(e.user_toast_message())).await;
                                    }
                                }
                            });
                        } else {
                            let _ = ui_tx
                                .send(UiUpdate::TrackRatingLoaded {
                                    session_id: active_session_id,
                                    track_id,
                                    rating_op_seq: Some(rating_op_seq),
                                    favorite: prev_favorite,
                                    disliked: prev_disliked,
                                })
                                .await;
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    "请先登录 Apple Music 账号后再操作减少推荐".to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = disliked;
                            let _ = ui_tx
                                .send(UiUpdate::TrackRatingLoaded {
                                    session_id: active_session_id,
                                    track_id,
                                    rating_op_seq: Some(rating_op_seq),
                                    favorite: prev_favorite,
                                    disliked: prev_disliked,
                                })
                                .await;
                            let _ = ui_tx
                                .send(UiUpdate::Toast("离线构建不支持减少推荐操作".to_string()))
                                .await;
                        }
                    }
                    BackendAction::SyncTrackRows { ids, sync_favorites, revision, account_epoch } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            tokio::spawn(async move {
                                let (rating_error, library_error) = tokio::join!(
                                    async {
                                        if !sync_favorites {
                                            return None;
                                        }
                                        match amp.fetch_favorite_song_ids(&ids).await {
                                            Ok(ratings) => {
                                                let favorites = ids.iter()
                                                    .map(|id| (id.clone(), ratings.contains(id)))
                                                    .collect();
                                                let _ = ui.try_send(UiUpdate::TrackRowsSynced {
                                                    favorites, library_ids: Vec::new(), revision, account_epoch,
                                                });
                                                None
                                            }
                                            Err(error) => Some(error),
                                        }
                                    },
                                    async {
                                        match amp.fetch_library_song_ids(&ids).await {
                                            Ok(library) => {
                                                // Keep relationships supplied by the listing when the lookup omits them.
                                                let library_ids = library.into_iter()
                                                    .map(|(id, library_id)| (id, Some(library_id)))
                                                    .collect();
                                                let _ = ui.try_send(UiUpdate::TrackRowsSynced {
                                                    favorites: Vec::new(), library_ids, revision, account_epoch,
                                                });
                                                None
                                            }
                                            Err(error) => Some(error),
                                        }
                                    },
                                );
                                if let Some(error) = rating_error.iter().chain(library_error.iter())
                                    .find(|error| error.is_auth_expired()) {
                                    let _ = ui.send(UiUpdate::Toast(error.user_toast_message())).await;
                                }
                            });
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (ids, sync_favorites, revision, account_epoch);
                    }
                    BackendAction::SetTrackFavoriteFromList { track_id, favorite, revision, session } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let mut_tx = lib_mutation_tx.clone();
                            tokio::spawn(async move {
                                let result = if favorite {
                                    amp.love_song(&track_id).await
                                } else {
                                    amp.unlove_song(&track_id).await
                                };
                                if let Err(error) = result {
                                    let _ = ui.send(UiUpdate::Toast(error.user_toast_message())).await;
                                    return;
                                }
                                let _ = ui.send(UiUpdate::ListFavoriteChanged {
                                    track_id, favorite, revision,
                                    session: session.map(|(id, sequence, disliked)| (id, sequence, disliked && !favorite)),
                                }).await;
                                let _ = mut_tx.send(LibraryMutationEvent::ChangedTrackFavorite).await;
                            });
                        } else {
                            let _ = ui_tx.send(UiUpdate::Toast("Sign in to change Favorites".into())).await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (track_id, favorite, revision, session);
                    }
                    BackendAction::SetAlbumMembership { album_id, in_library } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let mut_tx = lib_mutation_tx.clone();
                            let mutation_id = if in_library && album_id.starts_with("l.") {
                                lib_cache.collection(&album_id).and_then(|collection| collection.album.as_ref())
                                    .and_then(|album| album.catalog_id.clone()).unwrap_or_else(|| album_id.clone())
                            } else { album_id.clone() };
                            tokio::spawn(async move {
                                let result = if in_library { amp.add_album_to_library(&mutation_id).await }
                                    else { amp.remove_album_from_library(&mutation_id).await };
                                match result {
                                    Ok(()) => {
                                        let _ = mut_tx.send(LibraryMutationEvent::AlbumMembershipChanged { album_id, in_library }).await;
                                        let _ = ui.try_send(UiUpdate::Toast(if in_library { "Added album to Library" } else { "Removed album from Library" }.into()));
                                    }
                                    Err(error) => { let _ = ui.try_send(UiUpdate::Toast(error.user_toast_message())); }
                                }
                            });
                        } else {
                            let _ = ui_tx.try_send(UiUpdate::Toast("Sign in to change your Library".into()));
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (album_id, in_library);
                    }
                    BackendAction::ToggleArtistFavorite { artist_id, favorite, account_epoch } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            tokio::spawn(async move {
                                let favorite = match amp.set_artist_favorite(&artist_id, favorite).await {
                                    Ok(()) => favorite,
                                    Err(error) => {
                                        let _ = ui.try_send(UiUpdate::Toast(error.user_toast_message()));
                                        !favorite
                                    }
                                };
                                let _ = ui.try_send(UiUpdate::ArtistFavoriteChanged { artist_id, favorite, account_epoch });
                            });
                        } else {
                            let _ = ui_tx.try_send(UiUpdate::Toast("Sign in to favorite artists".into()));
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (artist_id, favorite, account_epoch);
                    }
                    BackendAction::RemoveTrackFromLibrary { track_id, library_id } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let mut_tx = lib_mutation_tx.clone();
                            tokio::spawn(async move {
                                match amp.remove_song_from_library(&library_id).await {
                                    Ok(()) => {
                                        let _ = ui.send(UiUpdate::TrackLibraryChanged {
                                            track_id, library_id: None,
                                        }).await;
                                        let _ = mut_tx.send(LibraryMutationEvent::RemovedTrackFromLibrary { library_id }).await;
                                        let _ = ui.send(UiUpdate::Toast("Removed song from Library".into())).await;
                                    }
                                    Err(error) => {
                                        let _ = ui.send(UiUpdate::Toast(error.user_toast_message())).await;
                                    }
                                }
                            });
                        } else {
                            let _ = ui_tx.send(UiUpdate::Toast("Sign in to remove songs from Library".into())).await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = (track_id, library_id);
                    }
                    BackendAction::AddTrackToLibrary { track_id } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let ui = ui_tx.clone();
                            let mut_tx = lib_mutation_tx.clone();
                            tokio::spawn(async move {
                                let original_id = track_id.clone();
                                let catalog_id = if !track_id.chars().all(|c| c.is_ascii_digit()) {
                                    amp.resolve_catalog_song_id(&track_id)
                                        .await
                                        .unwrap_or(track_id)
                                } else {
                                    track_id
                                };
                                match amp.add_song_to_library(&catalog_id).await {
                                    Ok(()) => {
                                        if let Ok(ids) = amp
                                            .fetch_library_song_ids(std::slice::from_ref(
                                                &catalog_id,
                                            ))
                                            .await
                                            && let Some(library_id) = ids.get(&catalog_id)
                                        {
                                            let _ = ui
                                                .send(UiUpdate::TrackLibraryChanged {
                                                    track_id: catalog_id.clone(),
                                                    library_id: Some(library_id.clone()),
                                                })
                                                .await;
                                            if original_id != catalog_id {
                                                let _ = ui
                                                    .send(UiUpdate::TrackLibraryChanged {
                                                        track_id: original_id,
                                                        library_id: Some(library_id.clone()),
                                                    })
                                                    .await;
                                            }
                                        }
                                        let _ = mut_tx
                                            .send(LibraryMutationEvent::AddedTrackToLibrary)
                                            .await;
                                        let _ = ui
                                            .send(UiUpdate::Toast("已添加到资料库".to_string()))
                                            .await;
                                    }
                                    Err(e) => {
                                        let _ = ui.send(UiUpdate::Toast(e.user_toast_message())).await;
                                    }
                                }
                            });
                        } else {
                            let _ = (track_id,);
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    "请先登录 Apple Music 账号后再添加到资料库".to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = track_id;
                            let _ = ui_tx
                                .send(UiUpdate::Toast("离线构建不支持添加到资料库".to_string()))
                                .await;
                        }
                    }
                    BackendAction::RequestAddTrackToPlaylist { track_id } => {
                        let track_title = queue_engine
                            .current_track()
                            .filter(|t| t.id == track_id)
                            .or_else(|| search_song_cache.get(&track_id))
                            .map(|t| t.title.clone())
                            .unwrap_or_else(|| "当前曲目".to_string());
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let auth_generation = amp.auth_generation();
                            let cached_playlists: Vec<(String, String)> = lib_cache
                                .sidebar_playlists
                                .iter()
                                .filter(|p| p.can_edit == Some(true) && !p.is_favorite_songs)
                                .map(|p| (p.id.clone(), p.name.clone()))
                                .collect();
                            if !cached_playlists.is_empty() {
                                let _ = ui_tx
                                    .send(UiUpdate::ShowPlaylistPicker {
                                        track_id,
                                        track_title,
                                        playlists: cached_playlists,
                                        auth_generation,
                                    })
                                    .await;
                            } else {
                                let amp = Arc::clone(amp);
                                let ui = ui_tx.clone();
                                tokio::spawn(async move {
                                    let result = amp.fetch_sidebar_playlists(50, 0).await;
                                    if amp.auth_generation() != auth_generation { return; }
                                    match result {
                                        Ok(page) => {
                                            let playlists: Vec<(String, String)> = page
                                                .items
                                                .into_iter()
                                                    .filter(|p| {
                                                        p.can_edit == Some(true)
                                                            && !p.is_favorite_songs
                                                    })
                                                .map(|p| (p.id, p.name))
                                                .collect();
                                            if playlists.is_empty() {
                                                let _ = ui
                                                    .send(UiUpdate::Toast(
                                                        am_core::tr("No playlists available")
                                                            .to_string(),
                                                    ))
                                                    .await;
                                            } else {
                                                let _ = ui
                                                    .send(UiUpdate::ShowPlaylistPicker {
                                                        track_id,
                                                        track_title,
                                                        playlists,
                                                        auth_generation,
                                                    })
                                                    .await;
                                            }
                                        }
                                        Err(e) => {
                                            let _ = ui
                                                .send(UiUpdate::Toast(e.user_toast_message()))
                                                .await;
                                        }
                                    }
                                });
                            }
                        } else {
                            let _ = (track_id, track_title);
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    "请先登录 Apple Music 账号后再添加到播放列表".to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = (track_id, track_title);
                            let _ = ui_tx
                                .send(UiUpdate::Toast("离线构建不支持添加到播放列表".to_string()))
                                .await;
                        }
                    }
                    BackendAction::ConfirmAddTrackToPlaylist {
                        track_id,
                        playlist_id,
                        playlist_name,
                        auth_generation,
                    } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            spawn_add_songs_to_playlist(
                                Arc::clone(amp), playlist_id, playlist_name, vec![track_id],
                                ui_tx.clone(), backend_tx.clone(),
                            );
                        } else {
                            let _ = (track_id, playlist_id, playlist_name, auth_generation);
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    "请先登录 Apple Music 账号后再添加到播放列表".to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = (track_id, playlist_id, playlist_name, auth_generation);
                            let _ = ui_tx
                                .send(UiUpdate::Toast("离线构建不支持添加到播放列表".to_string()))
                                .await;
                        }
                    }
                    BackendAction::CopyTrackLink { track_id } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let amp = Arc::clone(amp);
                            let sf = storefront.clone();
                            let ui = ui_tx.clone();
                            tokio::spawn(async move {
                                let catalog_id = if !track_id.chars().all(|c| c.is_ascii_digit()) {
                                    amp.resolve_catalog_song_id(&track_id)
                                        .await
                                        .unwrap_or(track_id)
                                } else {
                                    track_id
                                };
                                let url = format!("https://music.apple.com/{sf}/song/{catalog_id}");
                                let _ = ui
                                    .send(UiUpdate::CopyTextToClipboard {
                                        text: url,
                                        toast: "已复制 Apple Music 曲目链接".to_string(),
                                    })
                                    .await;
                            });
                        } else {
                            let url = format!("https://music.apple.com/{storefront}/song/{track_id}");
                            let _ = ui_tx
                                .send(UiUpdate::CopyTextToClipboard {
                                    text: url,
                                    toast: "已复制曲目链接".to_string(),
                                })
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = ui_tx
                                .send(UiUpdate::CopyTextToClipboard {
                                    text: track_id,
                                    toast: "已复制曲目 ID".to_string(),
                                })
                                .await;
                        }
                    }
                    BackendAction::CopyTrackEmbedCode { track_id } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref() {
                            let amp = Arc::clone(amp);
                            let sf = storefront.clone();
                            let ui = ui_tx.clone();
                            tokio::spawn(async move {
                                match amp.resolve_catalog_song_id(&track_id).await {
                                    Ok(catalog_id)
                                        if catalog_id.bytes().all(|byte| byte.is_ascii_digit()) =>
                                    {
                                        let url = format!(
                                            "https://music.apple.com/{sf}/song/{catalog_id}"
                                        );
                                        let code = apple_music_embed_iframe(&url, true);
                                        let _ = ui
                                            .send(UiUpdate::CopyTextToClipboard {
                                                text: code,
                                                toast: am_core::tr("Copied Apple Music embed code")
                                                    .to_string(),
                                            })
                                            .await;
                                    }
                                    Ok(_) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(
                                                am_core::tr("No public Apple Music link available")
                                                    .to_string(),
                                            ))
                                            .await;
                                    }
                                    Err(error) => {
                                        let _ = ui
                                            .send(UiUpdate::Toast(error.user_toast_message()))
                                            .await;
                                    }
                                }
                            });
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = track_id;
                    }
                    BackendAction::ViewTrackCredits { track_id } => {
                        let track = search_song_cache.get(&track_id).or_else(|| {
                            queue_engine.queue().iter().chain(queue_engine.history())
                                .find(|track| track.id == track_id)
                        });
                        let basic = basic_track_credits(&track_id, track, &engine.controller().snapshot());
                        #[cfg(feature = "online")]
                        let pending = amp_client.as_ref()
                            .filter(|_| track_id.starts_with("i.") || (!track_id.is_empty()
                                && track_id.bytes().all(|b| b.is_ascii_digit())))
                            .map(|amp| {
                                let amp = Arc::clone(amp);
                                let sf = storefront.clone();
                                let ui = ui_tx.clone();
                                let credits = basic.clone();
                                let store = cache_store.clone();
                                let (tx, rx) = async_channel::bounded(2);
                                tokio::spawn(async move {
                                    tokio::select! {
                                        _ = tx.closed() => {}
                                        result = load_credits(&amp, &sf, &track_id, credits, store.as_ref(), &tx) => {
                                            if let Err(e) = result && e.is_auth_expired() {
                                                let _ = ui.send(UiUpdate::Toast(e.user_toast_message())).await;
                                            }
                                        }
                                    }
                                });
                                rx
                            });
                        #[cfg(not(feature = "online"))]
                        let pending = None;
                        let _ = ui_tx.send(UiUpdate::ShowTrackCredits { basic, pending }).await;
                    }
                    BackendAction::CreateTrackStation { track_id } => {
                        #[cfg(feature = "online")]
                        if let Some(amp) = amp_client.as_ref().filter(|_| library_signed_in) {
                            let amp = Arc::clone(amp);
                            let sf = storefront.clone();
                            let tx = station_tx.clone();
                            let _ = ui_tx
                                .send(UiUpdate::Status("正在创建类似歌曲电台…".to_string()))
                                .await;
                            tokio::spawn(async move {
                                let catalog_id = if !track_id.chars().all(|c| c.is_ascii_digit()) {
                                    amp.resolve_catalog_song_id(&track_id)
                                        .await
                                        .unwrap_or(track_id)
                                } else {
                                    track_id
                                };
                                let res = match amp.create_song_station(&sf, &catalog_id, 20).await
                                {
                                    Ok(station) => {
                                        let name = station
                                            .station_name
                                            .unwrap_or_else(|| "类似歌曲电台".to_string());
                                        let tracks = station
                                            .tracks
                                            .iter()
                                            .map(QueueTrack::from_catalog_song)
                                            .collect();
                                        Ok((station.station_id, name, tracks))
                                    }
                                    Err(e) => Err(e.user_toast_message()),
                                };
                                let _ = tx.send(res).await;
                            });
                        } else {
                            let _ = track_id;
                            let _ = ui_tx
                                .send(UiUpdate::Toast(
                                    "请先登录 Apple Music 账号后再创建电台".to_string(),
                                ))
                                .await;
                        }
                        #[cfg(not(feature = "online"))]
                        {
                            let _ = track_id;
                            let _ = ui_tx
                                .send(UiUpdate::Toast("离线构建不支持创建相似电台".to_string()))
                                .await;
                        }
                    }
                    BackendAction::SetSleepTimer(mode) => {
                        if let Some(h) = sleep_timer_task.take() {
                            h.abort();
                        }
                        match mode {
                            SleepTimerMode::Off => {
                                sleep_after_current_track = false;
                                let _ = ui_tx.send(UiUpdate::SleepTimerStatus { label: None }).await;
                                let _ = ui_tx
                                    .send(UiUpdate::Toast("已关闭睡眠定时".to_string()))
                                    .await;
                            }
                            SleepTimerMode::Minutes(mins) => {
                                sleep_after_current_track = false;
                                let fire_tx = sleep_fire_tx.clone();
                                sleep_timer_task = Some(tokio::spawn(async move {
                                    tokio::time::sleep(Duration::from_secs(mins * 60)).await;
                                    let _ = fire_tx.send(()).await;
                                }));
                                let label = format!("{mins} 分钟后暂停");
                                let _ = ui_tx
                                    .send(UiUpdate::SleepTimerStatus {
                                        label: Some(label.clone()),
                                    })
                                    .await;
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(format!("睡眠定时已设定：{label}")))
                                    .await;
                            }
                            SleepTimerMode::EndOfTrack => {
                                sleep_after_current_track = true;
                                let label = "当前曲目播完后停止".to_string();
                                let _ = ui_tx
                                    .send(UiUpdate::SleepTimerStatus {
                                        label: Some(label.clone()),
                                    })
                                    .await;
                                let _ = ui_tx
                                    .send(UiUpdate::Toast(format!("睡眠定时已设定：{label}")))
                                    .await;
                            }
                        }
                    }
                }
            }
        }
        if save_session_now
            || last_saved_session_id != active_session_id
            || saved_session.current_index != queue_engine.current_index()
        {
            save_session_now = false;
            last_saved_session_id = active_session_id;
            last_session_save = Instant::now();
            let session = capture_playback_session(
                &queue_engine,
                session_clock.as_ref(),
                &engine.controller().snapshot(),
            );
            if session != saved_session
                && save_playback_session(&playback_session_path, session.clone()).await
            {
                saved_session = session;
            }
        }
        #[cfg(feature = "online")]
        if lib_cache.discovery.take_pending_auth_refresh()
            && let Some(amp) = amp_client.as_ref()
        {
            spawn_discovery_for_page_if_needed(
                &active_sidebar_page,
                true,
                amp,
                &storefront,
                library_signed_in,
                !wrapper_state.is_authenticated_online(),
                &mut lib_cache.discovery,
                &disc_txs,
                &ui_tx,
            )
            .await;
        }
    }
}

#[cfg(feature = "online")]
const LIBRARY_CACHE_TTL: Duration = Duration::from_secs(300);

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct LibraryFetchResultData {
    items: Vec<SearchResultItem>,
    songs: Vec<(String, QueueTrack)>,
    collection_kinds: Vec<(String, SearchResultKind)>,
    artist_catalog_ids: Vec<(String, Option<String>)>,
    next_offset: u32,
    total: Option<u64>,
    has_more: bool,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct LibraryFetchOutcome {
    tab: LibraryTab,
    reset: bool,
    request_seq: u64,
    #[cfg(feature = "online")]
    result: Result<LibraryFetchResultData, am_api::amp::AmpError>,
    #[cfg(not(feature = "online"))]
    result: Result<LibraryFetchResultData, String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct SidebarPlaylistsOutcome {
    request_seq: u64,
    #[cfg(feature = "online")]
    result: Result<Vec<SidebarPlaylistItem>, am_api::amp::AmpError>,
    #[cfg(not(feature = "online"))]
    result: Result<Vec<SidebarPlaylistItem>, String>,
}

struct DetailFetchOutcome {
    #[cfg(feature = "online")]
    key: DetailKey,
    #[cfg(feature = "online")]
    sequence: u64,
    #[cfg(feature = "online")]
    result: Result<ReadyDetail, AmpError>,
    #[cfg(feature = "online")]
    complete: bool,
    #[cfg(feature = "online")]
    progress: Option<DetailProgress>,
}

#[cfg(feature = "online")]
struct DetailProgress {
    start_index: usize,
    initial: bool,
}

#[cfg(feature = "online")]
#[derive(Default)]
struct DetailProgressState {
    first_event_sent: bool,
    collection_rows_sent: usize,
}

#[derive(Default)]
struct DetailExtras {
    favorites: Vec<(String, bool)>,
    artist_favorite: Option<bool>,
    collection_favorite: Option<(String, bool)>,
}

/// One transfer to GTK per pending UI request. Installation releases the
/// slot in the window and hands the pixel allocation to GdkMemoryTexture.
struct DetailArtwork {
    url: String,
    target_px: u32,
    image: am_ui::DecodedRgbaImage,
    palette: Option<PalettePair>,
}

impl DetailArtwork {
    fn install(self, win: &HesperWindow) {
        let image = self.image;
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            image.width as i32,
            image.height as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(image.pixels),
            image.width as usize * 4,
        )
        .upcast();
        win.set_artwork_thumbnail_with_luminance(
            &self.url,
            self.target_px,
            &texture,
            image.luminance,
        );
        if let Some(palette) = self.palette {
            win.set_detail_artwork_palette(&self.url, palette);
        }
    }
}

/// 封面纹理主线程分帧回灌限流器：
/// - 高分辨率详情/Hero 封面（`target_px >= 600`）优先即时注入；
/// - 曲目行小缩略图突发批次按每帧最多 `THUMBNAIL_INSTALLS_PER_FRAME` 张平滑注入，避免冷加载大歌单时单帧涌入几十张 GPU 纹理造成掉帧。
const THUMBNAIL_INSTALLS_PER_FRAME: usize = 4;

#[derive(Clone)]
struct ThumbnailInstallPacer {
    win: glib::WeakRef<HesperWindow>,
    state: std::rc::Rc<std::cell::RefCell<ThumbnailInstallQueue>>,
}

#[derive(Default)]
struct ThumbnailInstallQueue {
    pending: std::collections::VecDeque<DetailArtwork>,
    pump_active: bool,
    installed_in_burst: usize,
}

impl ThumbnailInstallPacer {
    fn new(win: glib::WeakRef<HesperWindow>) -> Self {
        Self {
            win,
            state: std::rc::Rc::new(std::cell::RefCell::new(ThumbnailInstallQueue::default())),
        }
    }

    fn enqueue(&self, art: DetailArtwork, win: &HesperWindow) {
        if art.target_px >= 600 {
            art.install(win);
            return;
        }
        let immediate = {
            let mut q = self.state.borrow_mut();
            if !q.pump_active
                && q.pending.is_empty()
                && q.installed_in_burst < THUMBNAIL_INSTALLS_PER_FRAME
            {
                q.installed_in_burst += 1;
                Some(art)
            } else {
                q.pending.push_back(art);
                None
            }
        };
        if let Some(art) = immediate {
            art.install(win);
        }
        self.ensure_pump();
    }

    fn ensure_pump(&self) {
        let mut q = self.state.borrow_mut();
        if q.pump_active {
            return;
        }
        q.pump_active = true;
        let state = std::rc::Rc::clone(&self.state);
        let win_weak = self.win.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
            let Some(win) = win_weak.upgrade() else {
                let mut q = state.borrow_mut();
                q.pending.clear();
                q.pump_active = false;
                q.installed_in_burst = 0;
                return glib::ControlFlow::Break;
            };
            let mut batch = Vec::with_capacity(THUMBNAIL_INSTALLS_PER_FRAME);
            let more = {
                let mut q = state.borrow_mut();
                for _ in 0..THUMBNAIL_INSTALLS_PER_FRAME {
                    if let Some(item) = q.pending.pop_front() {
                        batch.push(item);
                    } else {
                        break;
                    }
                }
                if q.pending.is_empty() {
                    q.pump_active = false;
                    q.installed_in_burst = 0;
                    false
                } else {
                    true
                }
            };
            for item in batch {
                item.install(&win);
            }
            if more {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }
}

impl DetailExtras {
    fn install(&self, win: &HesperWindow, state: &UiBridgeState) {
        for (id, favorite) in &self.favorites {
            if !state.row_favorite_revisions.contains_key(id) {
                win.set_track_row_favorite(id, *favorite);
            }
        }
        if let Some((id, favorite)) = &self.collection_favorite {
            win.set_collection_favorite(id, *favorite);
        }
    }
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
async fn fetch_ready_detail(
    amp: &AmpClient<KeyringStore>,
    storefront: &str,
    key: &DetailKey,
    favorite_id: Option<String>,
    library_artist_id: Option<String>,
    artwork_sources: &ArtworkSources,
    signed_in: bool,
    progress_tx: Option<&tokio::sync::mpsc::Sender<DetailFetchOutcome>>,
    progress_sequence: u64,
) -> Result<ReadyDetail, AmpError> {
    let mut progress = DetailProgressState::default();
    let data = fetch_detail_data(
        amp,
        storefront,
        key,
        favorite_id,
        library_artist_id.as_deref(),
        progress_tx,
        progress_sequence,
        &mut progress,
    )
    .await?;
    let (tracks, artist_id, cover_url, hero_url, collection_rating_target) = match &data {
        DetailData::Collection(collection) => (
            collection.tracks.as_slice(),
            None,
            collection.artwork_url.as_deref(),
            None,
            Some((
                if collection.album.is_some() {
                    RatingResourceKind::Album
                } else {
                    RatingResourceKind::Playlist
                },
                collection.id.clone(),
            )),
        ),
        DetailData::Artist(artist) => (
            artist.top_songs.as_slice(),
            artist.catalog_id.as_deref(),
            artist
                .latest_release
                .as_ref()
                .and_then(|release| release.album.artwork_url.as_deref()),
            artist.artwork_url.as_deref(),
            None,
        ),
        DetailData::EmptyFavorites => (&[][..], None, None, None, None),
    };
    let ids: Vec<_> = tracks.iter().map(|track| track.id.clone()).collect();
    // A progressive first page already bound these URLs. For prefetched
    // details only warm the encoded source. The UI requests its own sizes.
    let (_, (favorites, artist_favorite, collection_favorite)) = tokio::join!(
        async {
            if !progress.first_event_sent && artwork_sources.store.is_some() {
                tokio::join!(
                    artwork_sources.warm(amp, cover_url),
                    artwork_sources.warm(amp, hero_url),
                );
            }
        },
        async {
            if !signed_in {
                return (Vec::new(), None, None);
            }
            let (favorites, artist_favorite, collection_favorite) = tokio::join!(
                amp.fetch_favorite_song_ids(&ids),
                async { amp.artist_is_favorite(artist_id?).await.ok() },
                async {
                    let (kind, cid) = collection_rating_target?;
                    let rating = amp.fetch_entity_rating(kind, &cid).await.ok()?;
                    Some((cid, rating == Some(SongRating::Love)))
                }
            );
            let favorites = favorites
                .map(|favorites| {
                    ids.into_iter()
                        .map(|id| {
                            let favorite = favorites.contains(&id);
                            (id, favorite)
                        })
                        .collect()
                })
                .unwrap_or_default();
            (favorites, artist_favorite, collection_favorite)
        }
    );
    Ok(ReadyDetail {
        data,
        extras: Arc::new(DetailExtras {
            favorites,
            artist_favorite,
            collection_favorite,
        }),
        complete: true,
        streamed: progress.first_event_sent,
        progress_rows_sent: progress.collection_rows_sent,
    })
}

#[cfg(feature = "online")]
enum CollectionContextOp {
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

#[cfg(feature = "online")]
fn infer_collection_kind_from_id(
    collection_id: &str,
    hint_is_playlist: Option<bool>,
) -> CatalogCollectionKind {
    if let Some(is_playlist) = hint_is_playlist {
        return if is_playlist {
            CatalogCollectionKind::Playlist
        } else {
            CatalogCollectionKind::Album
        };
    }
    if collection_id.starts_with("p.") || collection_id.starts_with("pl.") {
        CatalogCollectionKind::Playlist
    } else {
        CatalogCollectionKind::Album
    }
}

#[cfg(feature = "online")]
fn spawn_collection_context_fetch(
    amp: Arc<AmpClient<KeyringStore>>,
    storefront: String,
    collection_id: String,
    kind: CatalogCollectionKind,
    op: CollectionContextOp,
    backend_tx: async_channel::Sender<BackendAction>,
    ui_tx: async_channel::Sender<UiUpdate>,
) {
    let auth_generation = amp.auth_generation();
    tokio::spawn(async move {
        if amp.auth_generation() != auth_generation {
            return;
        }
        let is_library = collection_id.starts_with("l.") || collection_id.starts_with("p.");
        let fetched = if is_library {
            amp.fetch_library_collection(&storefront, kind, &collection_id)
                .await
        } else {
            amp.fetch_catalog_collection(&storefront, kind, &collection_id)
                .await
        };
        if amp.auth_generation() != auth_generation {
            return;
        }
        match fetched {
            Ok(collection) => {
                let _ = backend_tx
                    .send(BackendAction::CollectionContextActionReady {
                        collection: Arc::new(collection),
                        op,
                        auth_generation,
                    })
                    .await;
            }
            Err(err) => {
                let _ = ui_tx.send(UiUpdate::Toast(err.user_toast_message())).await;
            }
        }
    });
}

#[cfg(feature = "online")]
fn spawn_add_songs_to_playlist(
    amp: Arc<AmpClient<KeyringStore>>,
    playlist_id: String,
    playlist_name: String,
    song_ids: Vec<String>,
    ui_tx: async_channel::Sender<UiUpdate>,
    backend_tx: async_channel::Sender<BackendAction>,
) {
    let auth_generation = amp.auth_generation();
    tokio::spawn(async move {
        if amp.auth_generation() != auth_generation {
            return;
        }
        if song_ids.is_empty() {
            let _ = ui_tx
                .send(UiUpdate::Toast("No tracks available to add".to_string()))
                .await;
            return;
        }
        let refs: Vec<&str> = song_ids.iter().map(String::as_str).collect();
        let result = amp.add_songs_to_playlist(&playlist_id, &refs).await;
        if amp.auth_generation() != auth_generation {
            return;
        }
        match result {
            Ok(()) => {
                let _ = backend_tx
                    .send(BackendAction::PlaylistTracksMutationCommitted {
                        playlist_id,
                        auth_generation,
                    })
                    .await;
                let _ = ui_tx
                    .send(UiUpdate::Toast(format!(
                        "Added {} tracks to {}",
                        refs.len(),
                        playlist_name
                    )))
                    .await;
            }
            Err(err) => {
                let _ = ui_tx.send(UiUpdate::Toast(err.user_toast_message())).await;
            }
        }
    });
}

#[cfg(feature = "online")]
fn collection_playlist_track_ids(collection: &am_api::amp::CatalogCollection) -> Vec<String> {
    collection
        .tracks
        .iter()
        .map(|track| track.library_id.as_deref().unwrap_or(&track.id).to_owned())
        .collect()
}

#[cfg(feature = "online")]
fn spawn_create_playlist(
    amp: Arc<AmpClient<KeyringStore>>,
    name: String,
    description: String,
    track_ids: Vec<String>,
    ui_tx: async_channel::Sender<UiUpdate>,
    backend_tx: async_channel::Sender<BackendAction>,
) {
    let auth_generation = amp.auth_generation();
    tokio::spawn(async move {
        if amp.auth_generation() != auth_generation {
            return;
        }
        let result = amp
            .create_library_playlist_with_tracks(&name, &description, &track_ids)
            .await;
        if amp.auth_generation() != auth_generation {
            return;
        }
        match result {
            Ok(playlist_id) => {
                let _ = backend_tx
                    .send(BackendAction::RefreshSidebarPlaylists)
                    .await;
                let _ = ui_tx
                    .send(UiUpdate::Toast(am_core::tr("Playlist created").to_string()))
                    .await;
                let _ = playlist_id;
            }
            Err(error) => {
                let _ = ui_tx
                    .send(UiUpdate::Toast(error.user_toast_message()))
                    .await;
            }
        }
    });
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
enum LibraryMutationEvent {
    AddedTrackToLibrary,
    RemovedTrackFromLibrary { library_id: String },
    AlbumMembershipChanged { album_id: String, in_library: bool },
    ChangedTrackFavorite,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct AutoplayFetchOutcome {
    seed_track_id: String,
    #[cfg(feature = "online")]
    result: Result<Vec<CatalogSong>, am_api::amp::AmpError>,
    #[cfg(not(feature = "online"))]
    result: Result<Vec<()>, String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct HomeFetchOutcome {
    request_seq: u64,
    #[cfg(feature = "online")]
    result: Result<HomePageData, AmpError>,
    #[cfg(not(feature = "online"))]
    result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct NewFetchOutcome {
    request_seq: u64,
    signed_in: bool,
    genre_id: Option<String>,
    #[cfg(feature = "online")]
    result: Result<NewPageData, AmpError>,
    #[cfg(not(feature = "online"))]
    result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct RadioFetchOutcome {
    request_seq: u64,
    signed_in: bool,
    #[cfg(feature = "online")]
    result: Result<RadioPageData, AmpError>,
    #[cfg(not(feature = "online"))]
    result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct SearchOutcome {
    #[cfg(feature = "online")]
    request_id: [u8; 16],
    #[cfg(feature = "online")]
    result: Result<CatalogSearchResults, AmpError>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct SearchLandingOutcome {
    request_seq: u64,
    #[cfg(feature = "online")]
    result: Result<SearchLandingData, AmpError>,
    #[cfg(not(feature = "online"))]
    result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct BrowseDrilldownOutcome {
    request_seq: u64,
    title: String,
    #[cfg(feature = "online")]
    result: Result<(Vec<DiscoveryShelf>, Vec<CatalogSong>, String), AmpError>,
    #[cfg(not(feature = "online"))]
    result: Result<(), String>,
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct StationContinuationOutcome {
    station_id: String,
    #[cfg(feature = "online")]
    result: Result<Vec<CatalogSong>, AmpError>,
    #[cfg(not(feature = "online"))]
    result: Result<(), String>,
}

#[cfg(feature = "online")]
struct DiscoverySenders {
    home: tokio::sync::mpsc::Sender<HomeFetchOutcome>,
    new: tokio::sync::mpsc::Sender<NewFetchOutcome>,
    radio: tokio::sync::mpsc::Sender<RadioFetchOutcome>,
    search_landing: tokio::sync::mpsc::Sender<SearchLandingOutcome>,
}

#[cfg(feature = "online")]
struct CachedEntry<T> {
    value: T,
    fetched_at: Instant,
    signed_in: bool,
    genre_id: Option<String>,
}

#[cfg(feature = "online")]
#[derive(Default)]
struct DiscoveryCache {
    home_cache: Option<CachedEntry<HomePageViewModel>>,
    home_in_flight: bool,
    home_seq: u64,
    new_cache: Option<CachedEntry<NewPageViewModel>>,
    new_in_flight: bool,
    new_seq: u64,
    radio_cache: Option<CachedEntry<RadioPageViewModel>>,
    radio_in_flight: bool,
    radio_seq: u64,
    search_landing_cache: Option<CachedEntry<SearchLandingViewModel>>,
    search_landing_in_flight: bool,
    search_landing_seq: u64,
    drilldown_seq: u64,
    new_top_songs: Vec<QueueTrack>,
    drilldown_top_songs: Vec<QueueTrack>,
    drilldown_title: String,
    pending_auth_refresh: bool,
}

#[cfg(feature = "online")]
impl DiscoveryCache {
    fn invalidate_for_auth(&mut self) {
        self.home_cache = None;
        self.home_in_flight = false;
        self.home_seq = self.home_seq.wrapping_add(1);
        self.new_cache = None;
        self.new_in_flight = false;
        self.new_seq = self.new_seq.wrapping_add(1);
        self.radio_cache = None;
        self.radio_in_flight = false;
        self.radio_seq = self.radio_seq.wrapping_add(1);
        self.pending_auth_refresh = true;
    }

    fn take_pending_auth_refresh(&mut self) -> bool {
        let was = self.pending_auth_refresh;
        self.pending_auth_refresh = false;
        was
    }
}

#[cfg(feature = "online")]
const DETAIL_CACHE_TTL: Duration = Duration::from_secs(420);
#[cfg(feature = "online")]
const DETAIL_CACHE_MAX_AGE: Duration = Duration::from_secs(1800);
#[cfg(feature = "online")]
const DETAIL_CACHE_CAPACITY: usize = 48;

#[cfg(feature = "online")]
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum DetailKey {
    Collection {
        id: String,
        kind: CatalogCollectionKind,
        library: bool,
    },
    Artist(String),
    LibraryArtist(String),
    Related {
        track_id: String,
        kind: SearchResultKind,
        title: String,
        artist: String,
    },
    Favorites,
}

#[cfg(feature = "online")]
#[derive(Clone)]
enum DetailData {
    Collection(Arc<am_api::amp::CatalogCollection>),
    Artist(Arc<ArtistDetail>),
    EmptyFavorites,
}

#[cfg(feature = "online")]
#[derive(Clone)]
struct ReadyDetail {
    data: DetailData,
    extras: Arc<DetailExtras>,
    complete: bool,
    streamed: bool,
    progress_rows_sent: usize,
}

#[cfg(feature = "online")]
struct CachedDetail {
    ready: ReadyDetail,
    fetched_at: Instant,
    last_used: u64,
}

#[cfg(feature = "online")]
struct DetailLoad {
    sequence: u64,
    prefetch: bool,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(feature = "online")]
impl OnlineLibraryCache {
    fn detail_key(&self, target: DetailTarget) -> DetailKey {
        match target {
            DetailTarget::Item { item, library, .. } => {
                if item.kind == SearchResultKind::Artist {
                    let library = item.id.starts_with("r.")
                        || (library && !item.id.bytes().all(|b| b.is_ascii_digit()));
                    if library {
                        self.artist_catalog_ids
                            .get(&item.id)
                            .and_then(|id| id.clone())
                            .map_or_else(|| DetailKey::LibraryArtist(item.id), DetailKey::Artist)
                    } else {
                        DetailKey::Artist(item.id)
                    }
                } else {
                    DetailKey::Collection {
                        kind: if item.kind == SearchResultKind::Playlist {
                            CatalogCollectionKind::Playlist
                        } else {
                            CatalogCollectionKind::Album
                        },
                        library: library || item.id.starts_with("l.") || item.id.starts_with("p."),
                        id: item.id,
                    }
                }
            }
            DetailTarget::TrackRelated {
                track_id,
                kind,
                title,
                artist,
            } => DetailKey::Related {
                track_id,
                kind,
                title,
                artist,
            },
            DetailTarget::Favorites => DetailKey::Favorites,
        }
    }

    fn get_detail(&mut self, key: &DetailKey) -> Option<ReadyDetail> {
        let cached = self.details.get_mut(key)?;
        if cached.fetched_at.elapsed() >= DETAIL_CACHE_TTL {
            self.details.remove(key);
            return None;
        }
        self.detail_sequence = self.detail_sequence.wrapping_add(1);
        cached.last_used = self.detail_sequence;
        Some(cached.ready.clone())
    }

    /// Return usable detail data even when stale so the UI can render it while a
    /// background refresh runs. Data older than the maximum stale age is evicted.
    fn get_detail_swr(&mut self, key: &DetailKey) -> Option<(ReadyDetail, bool)> {
        let cached = self.details.get_mut(key)?;
        let age = cached.fetched_at.elapsed();
        if age >= DETAIL_CACHE_MAX_AGE {
            self.details.remove(key);
            return None;
        }
        self.detail_sequence = self.detail_sequence.wrapping_add(1);
        cached.last_used = self.detail_sequence;
        Some((cached.ready.clone(), age >= DETAIL_CACHE_TTL))
    }

    fn refresh_detail(
        &mut self,
        amp: &Arc<AmpClient<KeyringStore>>,
        storefront: &str,
        key: DetailKey,
        tx: &tokio::sync::mpsc::Sender<DetailFetchOutcome>,
    ) {
        self.fetch_detail_with_cache(amp, storefront, key, false, true, tx);
    }

    fn cache_detail(&mut self, key: &DetailKey, ready: &ReadyDetail) {
        if !ready.complete {
            return;
        }
        if self.details.len() >= DETAIL_CACHE_CAPACITY
            && !self.details.contains_key(key)
            && let Some(oldest) = self
                .details
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
        {
            self.details.remove(&oldest);
        }
        self.detail_sequence = self.detail_sequence.wrapping_add(1);
        self.details.insert(
            key.clone(),
            CachedDetail {
                ready: ready.clone(),
                fetched_at: Instant::now(),
                last_used: self.detail_sequence,
            },
        );
    }

    fn collection(&self, id: &str) -> Option<&am_api::amp::CatalogCollection> {
        self.visible_details
            .iter()
            .rev()
            .filter(|data| {
                matches!(data, DetailData::Collection(collection)
                if self.complete_visible_collections.contains(&collection.id))
            })
            .chain(
                self.details
                    .values()
                    .filter(|entry| {
                        entry.ready.complete && entry.fetched_at.elapsed() < DETAIL_CACHE_MAX_AGE
                    })
                    .map(|entry| &entry.ready.data),
            )
            .find_map(|data| match data {
                DetailData::Collection(collection) if collection.id == id => {
                    Some(collection.as_ref())
                }
                _ => None,
            })
    }

    fn artist(&self, id: &str) -> Option<&ArtistDetail> {
        self.visible_details
            .iter()
            .rev()
            .chain(
                self.details
                    .values()
                    .filter(|entry| {
                        entry.ready.complete && entry.fetched_at.elapsed() < DETAIL_CACHE_MAX_AGE
                    })
                    .map(|entry| &entry.ready.data),
            )
            .find_map(|data| match data {
                DetailData::Artist(artist) if artist.id == id => Some(artist.as_ref()),
                _ => None,
            })
    }

    fn remember_visible_detail(&mut self, data: &DetailData, complete: bool) {
        let id = |data: &DetailData| match data {
            DetailData::Collection(_) => 0,
            DetailData::Artist(_) => 1,
            DetailData::EmptyFavorites => 0,
        };
        if let DetailData::Collection(collection) = data {
            self.complete_visible_collections.clear();
            if complete {
                self.complete_visible_collections
                    .insert(collection.id.clone());
            }
        }
        self.visible_details
            .retain(|previous| id(previous) != id(data));
        self.visible_details.push(data.clone());
    }

    fn cancel_detail(&mut self, key: &DetailKey) {
        self.details.remove(key);
        if let Some(load) = self.detail_in_flight.remove(key) {
            load.task.abort();
        }
    }

    fn apply_playlist_edit(&mut self, id: &str, name: &str, description: &str) {
        // A pre-write fetch must never restore the old title after a successful edit.
        let keys: Vec<_> = self.detail_in_flight.keys().filter(|key| {
            matches!(key, DetailKey::Collection { id: key_id, kind: CatalogCollectionKind::Playlist, .. } if key_id == id)
        }).cloned().collect();
        for key in keys {
            if let Some(load) = self.detail_in_flight.remove(&key) {
                load.task.abort();
            }
        }
        let update = |data: &mut DetailData| {
            if let DetailData::Collection(collection) = data
                && collection.kind == CatalogCollectionKind::Playlist
                && collection.id == id
            {
                let collection = Arc::make_mut(collection);
                collection.name = name.to_owned();
                collection.description = Some(description.to_owned());
            }
        };
        self.visible_details.iter_mut().for_each(update);
        for cached in self.details.values_mut() {
            update(&mut cached.ready.data);
        }
        for playlist in self
            .sidebar_playlists
            .iter_mut()
            .filter(|item| item.id == id)
        {
            playlist.name = name.to_owned();
            playlist.description = Some(description.to_owned());
        }
        for page in &mut self.pages {
            for item in page.items.iter_mut().filter(|item| item.id == id) {
                item.title = name.to_owned();
            }
        }
    }

    fn update_album_membership(&mut self, album_id: &str, in_library: bool) -> HashSet<String> {
        let data = || {
            self.visible_details
                .iter()
                .chain(self.details.values().map(|entry| &entry.ready.data))
        };
        let mut ids = HashSet::from([album_id.to_owned()]);
        for detail in data() {
            if let DetailData::Collection(collection) = detail
                && let Some(catalog_id) = collection
                    .album
                    .as_ref()
                    .and_then(|album| album.catalog_id.as_ref())
                && (album_id == collection.id || album_id == catalog_id)
            {
                ids.extend([collection.id.clone(), catalog_id.clone()]);
            }
        }
        let update_visible = |detail: &mut DetailData| match detail {
            DetailData::Collection(collection) if ids.contains(&collection.id) => {
                if let Some(album) = Arc::make_mut(collection).album.as_mut() {
                    album.in_library = in_library;
                }
            }
            DetailData::Artist(artist)
                if artist
                    .latest_release
                    .as_ref()
                    .is_some_and(|release| ids.contains(&release.album.id)) =>
            {
                if let Some(release) = Arc::make_mut(artist).latest_release.as_mut() {
                    release.in_library = in_library;
                }
            }
            _ => {}
        };
        self.visible_details.iter_mut().for_each(update_visible);
        self.details.retain(|_, entry| match &entry.ready.data {
            DetailData::Collection(collection) => !ids.contains(&collection.id),
            DetailData::Artist(artist) => {
                !artist
                    .latest_release
                    .as_ref()
                    .is_some_and(|release| ids.contains(&release.album.id))
                    && !artist
                        .library_albums
                        .iter()
                        .any(|album| ids.contains(&album.id))
            }
            DetailData::EmptyFavorites => true,
        });
        if !self.detail_in_flight.is_empty() {
            self.detail_sequence = self.detail_sequence.wrapping_add(1);
            for id in &ids {
                self.album_membership_writes
                    .insert(id.clone(), (self.detail_sequence, in_library));
            }
        }
        ids
    }

    fn reconcile_album_membership(&self, data: &mut DetailData, fetch_sequence: u64) {
        let current = |id: &str| {
            self.album_membership_writes
                .get(id)
                .copied()
                .filter(|(written_at, _)| *written_at >= fetch_sequence)
        };
        match data {
            DetailData::Collection(collection) => {
                if let Some(album) = collection.album.as_ref()
                    && let Some((_, in_library)) = [
                        current(&collection.id),
                        album.catalog_id.as_deref().and_then(current),
                    ]
                    .into_iter()
                    .flatten()
                    .max_by_key(|(written_at, _)| *written_at)
                    && let Some(album) = Arc::make_mut(collection).album.as_mut()
                {
                    album.in_library = in_library;
                }
            }
            DetailData::Artist(artist) => {
                if let Some(release) = artist.latest_release.as_ref()
                    && let Some((_, in_library)) = current(&release.album.id)
                    && let Some(release) = Arc::make_mut(artist).latest_release.as_mut()
                {
                    release.in_library = in_library;
                }
            }
            DetailData::EmptyFavorites => {}
        }
    }

    fn prune_album_membership_writes(&mut self) {
        let oldest_fetch = self
            .detail_in_flight
            .values()
            .map(|load| load.sequence)
            .min();
        self.album_membership_writes.retain(|_, (written_at, _)| {
            oldest_fetch.is_some_and(|sequence| sequence <= *written_at)
        });
    }

    fn refresh_playlist_detail(
        &mut self,
        amp: &Arc<AmpClient<KeyringStore>>,
        storefront: &str,
        id: &str,
        tx: &tokio::sync::mpsc::Sender<DetailFetchOutcome>,
    ) {
        let playlist = DetailKey::Collection {
            id: id.to_owned(),
            kind: CatalogCollectionKind::Playlist,
            library: true,
        };
        self.cancel_detail(&playlist);
        let affects_favorites = self.favorite_playlist_id.as_deref() == Some(id);
        if affects_favorites {
            self.cancel_detail(&DetailKey::Favorites);
        }
        let key = self
            .active_detail
            .as_ref()
            .filter(|(key, _, _)| affects_favorites && *key == DetailKey::Favorites)
            .map(|(key, _, _)| key.clone())
            .unwrap_or(playlist);
        // Refresh even after navigating away so the positional mutation guard
        // can finish and the next visit cannot reuse a pre-write snapshot.
        self.fetch_detail(amp, storefront, key, false, tx);
    }

    fn fetch_detail(
        &mut self,
        amp: &Arc<AmpClient<KeyringStore>>,
        storefront: &str,
        key: DetailKey,
        prefetch: bool,
        tx: &tokio::sync::mpsc::Sender<DetailFetchOutcome>,
    ) {
        self.fetch_detail_with_cache(amp, storefront, key, prefetch, false, tx);
    }

    fn fetch_detail_with_cache(
        &mut self,
        amp: &Arc<AmpClient<KeyringStore>>,
        storefront: &str,
        key: DetailKey,
        prefetch: bool,
        force_refresh: bool,
        tx: &tokio::sync::mpsc::Sender<DetailFetchOutcome>,
    ) {
        if let Some(load) = self.detail_in_flight.get_mut(&key) {
            if !prefetch {
                load.prefetch = false;
            }
            return;
        }
        if (!force_refresh && self.get_detail(&key).is_some())
            || (prefetch && !self.has_detail_prefetch_slot())
        {
            return;
        }
        self.detail_sequence = self.detail_sequence.wrapping_add(1);
        let sequence = self.detail_sequence;
        let (amp, storefront, tx, requested) = (
            Arc::clone(amp),
            storefront.to_owned(),
            tx.clone(),
            key.clone(),
        );
        let favorite_id = self.favorite_playlist_id.clone();
        let library_artist_id = match &key {
            DetailKey::Artist(id) => self.artist_library_ids.get(id).cloned(),
            DetailKey::LibraryArtist(id) => Some(id.clone()),
            _ => None,
        };
        let artwork_sources = Arc::clone(&self.artwork_sources);
        let signed_in = self.detail_signed_in;
        let publish_progress = !prefetch && !force_refresh;
        let task = tokio::spawn(async move {
            let result = fetch_ready_detail(
                &amp,
                &storefront,
                &requested,
                favorite_id,
                library_artist_id,
                &artwork_sources,
                signed_in,
                publish_progress.then_some(&tx),
                sequence,
            )
            .await;
            let _ = tx
                .send(DetailFetchOutcome {
                    key: requested,
                    sequence,
                    result,
                    complete: true,
                    progress: None,
                })
                .await;
        });
        self.detail_in_flight.insert(
            key,
            DetailLoad {
                sequence,
                prefetch,
                task,
            },
        );
    }

    fn has_detail_prefetch_slot(&self) -> bool {
        self.detail_in_flight
            .values()
            .filter(|load| load.prefetch)
            .take(2)
            .count()
            < 2
    }

    fn prefetch_selected_artist(
        &mut self,
        amp: &Arc<AmpClient<KeyringStore>>,
        storefront: &str,
        tx: &tokio::sync::mpsc::Sender<DetailFetchOutcome>,
    ) {
        if self.has_detail_prefetch_slot()
            && let Some(id) = self.pending_artist_prefetch.take()
        {
            self.fetch_detail(amp, storefront, DetailKey::Artist(id), true, tx);
        }
    }
}

#[cfg(all(test, feature = "online"))]
mod detail_cache_tests {
    use super::*;

    fn playlist_detail() -> DetailData {
        DetailData::Collection(Arc::new(am_api::amp::CatalogCollection {
            id: "p.fixture".into(),
            kind: CatalogCollectionKind::Playlist,
            name: "Before".into(),
            subtitle: "Creator".into(),
            description: Some("Old description".into()),
            artwork_url: None,
            album: None,
            tracks: Vec::new(),
            can_edit: Some(true),
            can_delete: Some(true),
            catalog_id: None,
            is_favorite_songs: false,
        }))
    }

    #[tokio::test]
    async fn legacy_artwork_is_resized_and_tinted_on_demand() {
        use gtk::gdk_pixbuf::{Colorspace, Pixbuf};

        let http = default_http_client().unwrap();
        let dev = DeveloperTokenProvider::from_config(http.clone(), &HesperConfig::default());
        let auth = AuthSessionManager::new(Arc::new(dev), Arc::new(KeyringStore::new()));
        let amp = Arc::new(AmpClient::new(http, Arc::new(auth)));
        let dir = std::env::temp_dir().join(format!(
            "hesper-artwork-{}",
            am_core::config::generate_random_device_id()
        ));
        let store = Arc::new(XdgCacheStore::at(dir.clone()));
        let url = "fixture:640x360sr.jpg";
        let image = Pixbuf::new(Colorspace::Rgb, false, 8, 160, 90).unwrap();
        image.fill(0x4354aaff);
        let bytes = image.save_to_bufferv("png", &[]).unwrap();
        store
            .write_artwork(&format!("v3:800:{url}"), &bytes)
            .unwrap();
        let sources = Arc::new(ArtworkSources {
            store: Some(store),
            ..Default::default()
        });
        let (tx, rx) = async_channel::unbounded();
        for (target_px, width, height, tint) in [
            (80, 80, 45, false),
            (704, 160, 90, false),
            (am_ui::COLLECTION_ARTWORK_PX, 160, 90, true),
            (am_ui::ARTIST_BLUR_THUMBNAIL_PX, 96, 54, false),
            (am_ui::ARTIST_HERO_THUMBNAIL_PX, 160, 90, true),
        ] {
            spawn_artwork_thumbnail_task(
                Arc::clone(&amp),
                Arc::clone(&sources),
                url.to_owned(),
                target_px,
                tx.clone(),
            );
            let UiUpdate::ThumbnailDecoded(art) = rx.recv().await.unwrap() else {
                panic!("expected disk hit");
            };
            assert_eq!((art.image.width, art.image.height), (width, height));
            assert_eq!(art.palette.is_some(), tint);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn partial_collection_cannot_be_used_for_whole_collection_actions() {
        let mut cache = OnlineLibraryCache::default();
        let data = playlist_detail();
        cache.remember_visible_detail(&data, false);
        assert!(cache.collection("p.fixture").is_none());
        cache.remember_visible_detail(&data, true);
        assert!(cache.collection("p.fixture").is_some());
    }

    #[tokio::test]
    async fn successful_playlist_edit_updates_visible_swr_and_sidebar_and_cancels_old_fetch() {
        let mut cache = OnlineLibraryCache::default();
        let key = DetailKey::Collection {
            id: "p.fixture".into(),
            kind: CatalogCollectionKind::Playlist,
            library: true,
        };
        let ready = ReadyDetail {
            data: playlist_detail(),
            ..ready_detail(true)
        };
        cache.cache_detail(&key, &ready);
        cache.remember_visible_detail(&ready.data, true);
        cache.sidebar_playlists.push(SidebarPlaylistItem {
            id: "p.fixture".into(),
            name: "Before".into(),
            description: None,
            is_favorite_songs: false,
            can_edit: Some(true),
            can_delete: Some(true),
            catalog_id: None,
        });
        let task = tokio::spawn(std::future::pending::<()>());
        let abort = task.abort_handle();
        cache.detail_in_flight.insert(
            key.clone(),
            DetailLoad {
                sequence: 1,
                prefetch: false,
                task,
            },
        );
        cache.apply_playlist_edit("p.fixture", "After", "New description");
        assert!(!cache.detail_in_flight.contains_key(&key));
        tokio::task::yield_now().await;
        assert!(abort.is_finished());
        assert_eq!(cache.collection("p.fixture").unwrap().name, "After");
        let cached = cache.get_detail_swr(&key).unwrap().0;
        let DetailData::Collection(collection) = cached.data else {
            panic!("expected collection")
        };
        assert_eq!(collection.name, "After");
        assert_eq!(collection.description.as_deref(), Some("New description"));
        assert_eq!(cache.sidebar_playlists[0].name, "After");
    }

    fn ready_detail(complete: bool) -> ReadyDetail {
        ReadyDetail {
            data: DetailData::EmptyFavorites,
            extras: Arc::new(DetailExtras::default()),
            complete,
            streamed: false,
            progress_rows_sent: 0,
        }
    }

    #[test]
    fn detail_cache_returns_fresh_and_stale_values_with_swr_age_limit() {
        let key = DetailKey::Favorites;
        let mut cache = OnlineLibraryCache::default();
        cache.cache_detail(&key, &ready_detail(true));

        assert!(cache.get_detail_swr(&key).is_some_and(|(_, stale)| !stale));
        cache.details.get_mut(&key).unwrap().fetched_at =
            Instant::now() - DETAIL_CACHE_TTL - Duration::from_secs(1);
        assert!(cache.get_detail_swr(&key).is_some_and(|(_, stale)| stale));

        cache.details.get_mut(&key).unwrap().fetched_at =
            Instant::now() - DETAIL_CACHE_MAX_AGE - Duration::from_secs(1);
        assert!(cache.get_detail_swr(&key).is_none());
        assert!(!cache.details.contains_key(&key));
    }

    #[test]
    fn detail_cache_rejects_partial_stream_snapshots() {
        let key = DetailKey::Favorites;
        let mut cache = OnlineLibraryCache::default();
        cache.cache_detail(&key, &ready_detail(false));
        assert!(!cache.details.contains_key(&key));
    }
}

#[cfg(feature = "online")]
fn send_collection_progress(
    tx: &tokio::sync::mpsc::Sender<DetailFetchOutcome>,
    key: &DetailKey,
    sequence: u64,
    collection: &am_api::amp::CatalogCollection,
    page_start: usize,
    progress: &mut DetailProgressState,
    _complete: bool,
) {
    debug_assert!(page_start <= collection.tracks.len());
    let start_index = progress.collection_rows_sent.min(collection.tracks.len());
    let initial = !progress.first_event_sent;
    let mut page = collection.clone();
    page.tracks = collection.tracks[start_index..].to_vec();
    let result = tx.try_send(DetailFetchOutcome {
        key: key.clone(),
        sequence,
        result: Ok(ReadyDetail {
            data: DetailData::Collection(Arc::new(page)),
            extras: Arc::new(DetailExtras::default()),
            complete: false,
            streamed: true,
            progress_rows_sent: 0,
        }),
        complete: false,
        progress: Some(DetailProgress {
            start_index,
            initial,
        }),
    });
    if result.is_ok() {
        progress.first_event_sent = true;
        progress.collection_rows_sent = collection.tracks.len();
    }
}

#[cfg(feature = "online")]
fn send_artist_progress(
    tx: &tokio::sync::mpsc::Sender<DetailFetchOutcome>,
    key: &DetailKey,
    sequence: u64,
    detail: &ArtistDetail,
    progress: &mut DetailProgressState,
) {
    let initial = !progress.first_event_sent;
    if tx
        .try_send(DetailFetchOutcome {
            key: key.clone(),
            sequence,
            result: Ok(ReadyDetail {
                data: DetailData::Artist(Arc::new(detail.clone())),
                extras: Arc::new(DetailExtras::default()),
                complete: false,
                streamed: true,
                progress_rows_sent: 0,
            }),
            complete: false,
            progress: Some(DetailProgress {
                start_index: 0,
                initial,
            }),
        })
        .is_ok()
    {
        progress.first_event_sent = true;
    }
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
async fn fetch_detail_data(
    amp: &AmpClient<KeyringStore>,
    storefront: &str,
    key: &DetailKey,
    favorite_id: Option<String>,
    library_artist_id: Option<&str>,
    progress_tx: Option<&tokio::sync::mpsc::Sender<DetailFetchOutcome>>,
    sequence: u64,
    progress: &mut DetailProgressState,
) -> Result<DetailData, AmpError> {
    use CatalogCollectionKind::{Album, Playlist};
    match key {
        DetailKey::Collection {
            id,
            kind,
            library: true,
        } => {
            let tx = progress_tx.cloned();
            let key = key.clone();
            amp.fetch_library_collection_progressive(
                storefront,
                *kind,
                id,
                |collection, page_start, complete| {
                    if let Some(tx) = &tx {
                        send_collection_progress(
                            tx, &key, sequence, collection, page_start, progress, complete,
                        );
                    }
                },
            )
            .await
            .map(|data| DetailData::Collection(Arc::new(data)))
        }
        DetailKey::Collection {
            id,
            kind,
            library: false,
        } => {
            let tx = progress_tx.cloned();
            let key = key.clone();
            amp.fetch_catalog_collection_progressive(
                storefront,
                *kind,
                id,
                |collection, page_start, complete| {
                    if let Some(tx) = &tx {
                        send_collection_progress(
                            tx, &key, sequence, collection, page_start, progress, complete,
                        );
                    }
                },
            )
            .await
            .map(|data| DetailData::Collection(Arc::new(data)))
        }
        DetailKey::Artist(id) => {
            let tx = progress_tx.cloned();
            let key = key.clone();
            amp.fetch_artist_detail_progressive(storefront, library_artist_id, Some(id), |detail| {
                if let Some(tx) = &tx {
                    send_artist_progress(tx, &key, sequence, detail, progress);
                }
            })
            .await
            .map(|data| DetailData::Artist(Arc::new(data)))
        }
        DetailKey::LibraryArtist(id) => {
            let tx = progress_tx.cloned();
            let key = key.clone();
            amp.fetch_artist_detail_progressive(storefront, Some(id), None, |detail| {
                if let Some(tx) = &tx {
                    send_artist_progress(tx, &key, sequence, detail, progress);
                }
            })
            .await
            .map(|data| DetailData::Artist(Arc::new(data)))
        }
        DetailKey::Related {
            track_id,
            kind,
            title,
            artist,
        } => {
            let id = resolve_track_related(amp, storefront, track_id, *kind, title, artist).await?;
            if *kind == SearchResultKind::Artist {
                let library = id.starts_with("r.");
                let tx = progress_tx.cloned();
                let key = key.clone();
                amp.fetch_artist_detail_progressive(
                    storefront,
                    library.then_some(id.as_str()),
                    (!library).then_some(id.as_str()),
                    |detail| {
                        if let Some(tx) = &tx {
                            send_artist_progress(tx, &key, sequence, detail, progress);
                        }
                    },
                )
                .await
                .map(|data| DetailData::Artist(Arc::new(data)))
            } else {
                let tx = progress_tx.cloned();
                let key = key.clone();
                amp.fetch_catalog_collection_progressive(
                    storefront,
                    Album,
                    &id,
                    |collection, page_start, complete| {
                        if let Some(tx) = &tx {
                            send_collection_progress(
                                tx, &key, sequence, collection, page_start, progress, complete,
                            );
                        }
                    },
                )
                .await
                .map(|data| DetailData::Collection(Arc::new(data)))
            }
        }
        DetailKey::Favorites => {
            let id = if favorite_id.is_some() {
                favorite_id
            } else {
                amp.find_favorite_songs_playlist().await?
            };
            let Some(id) = id else {
                return Ok(DetailData::EmptyFavorites);
            };
            let tx = progress_tx.cloned();
            let key = key.clone();
            match amp
                .fetch_library_collection_progressive(
                    storefront,
                    Playlist,
                    &id,
                    |collection, page_start, complete| {
                        if let Some(tx) = &tx {
                            send_collection_progress(
                                tx, &key, sequence, collection, page_start, progress, complete,
                            );
                        }
                    },
                )
                .await
            {
                Ok(data) => Ok(DetailData::Collection(Arc::new(data))),
                Err(AmpError::NotFound(_)) => Ok(DetailData::EmptyFavorites),
                Err(error) => Err(error),
            }
        }
    }
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
async fn publish_detail(
    cache: &mut OnlineLibraryCache,
    key: &DetailKey,
    ready: &ReadyDetail,
    storefront: &str,
    amp: &Arc<AmpClient<KeyringStore>>,
    queue: &PlaybackQueueEngine<QueueTrack>,
    songs: &mut HashMap<String, QueueTrack>,
    tx: &tokio::sync::mpsc::Sender<DetailFetchOutcome>,
    ui: &async_channel::Sender<UiUpdate>,
) {
    let Some((active, request, target_page)) = cache.active_detail.clone() else {
        return;
    };
    if active != *key {
        return;
    }
    let data = &ready.data;
    let extras = Arc::clone(&ready.extras);
    if ready.complete {
        cache.remember_visible_detail(data, ready.complete);
    }
    let current = queue.current_track().map(|track| track.id.as_str());
    let update = match data {
        DetailData::Collection(collection) => {
            if target_page == SidebarPage::PlaylistsFavorites {
                cache.favorite_playlist_id = Some(collection.id.clone());
            }
            if let Some(url) = collection
                .artwork_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
            {
                for page in &mut cache.pages {
                    for item in &mut page.items {
                        if item.id == collection.id && item.artwork_url.as_deref() != Some(url) {
                            item.artwork_url = Some(url.to_owned());
                        }
                    }
                }
            }
            songs.extend(
                collection
                    .tracks
                    .iter()
                    .map(|track| (track.id.clone(), QueueTrack::from_catalog_song(track))),
            );
            let vm = collection_to_ui(collection, current);
            if let Some(complete_id) = vm
                .album
                .as_ref()
                .and_then(|album| album.complete_album_id.clone())
            {
                cache.fetch_detail(
                    amp,
                    storefront,
                    DetailKey::Collection {
                        id: complete_id,
                        kind: CatalogCollectionKind::Album,
                        library: false,
                    },
                    true,
                    tx,
                );
            }
            UiUpdate::CollectionLoaded {
                request,
                vm,
                target_page,
                extras,
            }
        }
        DetailData::Artist(detail) => {
            songs.extend(
                detail
                    .top_songs
                    .iter()
                    .map(|track| (track.id.clone(), QueueTrack::from_catalog_song(track))),
            );
            UiUpdate::ArtistDetailLoaded {
                request,
                detail: artist_detail_to_ui(detail, false, current),
                extras,
            }
        }
        DetailData::EmptyFavorites => UiUpdate::FavoriteSongsEmpty(request),
    };
    let _ = ui.send(update).await;
}

#[cfg(feature = "online")]
struct ArtistTopSongsPage {
    artist_id: String,
    request: u64,
    name: String,
    tracks: Vec<CatalogSong>,
}

#[derive(Default)]
#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct OnlineLibraryCache {
    pages: [LibraryPageState; 6],
    collection_kinds: HashMap<String, SearchResultKind>,
    artist_catalog_ids: HashMap<String, Option<String>>,
    #[cfg(feature = "online")]
    artist_library_ids: HashMap<String, String>,
    #[cfg(feature = "online")]
    library_artist_request: u64,
    #[cfg(feature = "online")]
    pending_artist_prefetch: Option<String>,
    #[cfg(feature = "online")]
    library_artist_load: Option<tokio::task::JoinHandle<()>>,
    #[cfg(feature = "online")]
    library_artist_play: Option<tokio::task::JoinHandle<()>>,
    #[cfg(feature = "online")]
    library_artist_play_request: u64,
    #[cfg(feature = "online")]
    artist_top_songs: Option<ArtistTopSongsPage>,
    #[cfg(feature = "online")]
    artist_top_songs_load: Option<tokio::task::JoinHandle<()>>,
    sidebar_playlists: Vec<SidebarPlaylistItem>,
    favorite_playlist_id: Option<String>,
    sidebar_loaded_once: bool,
    sidebar_in_flight: bool,
    sidebar_seq: u64,
    #[cfg(feature = "online")]
    details: HashMap<DetailKey, CachedDetail>,
    #[cfg(feature = "online")]
    artwork_sources: Arc<ArtworkSources>,
    #[cfg(feature = "online")]
    detail_signed_in: bool,
    #[cfg(feature = "online")]
    visible_details: Vec<DetailData>,
    #[cfg(feature = "online")]
    complete_visible_collections: HashSet<String>,
    #[cfg(feature = "online")]
    playlist_removals_pending: HashSet<String>,
    #[cfg(feature = "online")]
    active_detail: Option<(DetailKey, u64, SidebarPage)>,
    #[cfg(feature = "online")]
    detail_in_flight: HashMap<DetailKey, DetailLoad>,
    #[cfg(feature = "online")]
    detail_sequence: u64,
    #[cfg(feature = "online")]
    album_membership_writes: HashMap<String, (u64, bool)>,
    #[cfg(feature = "online")]
    discovery: DiscoveryCache,
}

impl OnlineLibraryCache {
    #[cfg(feature = "online")]
    fn clear_user_caches(&mut self) {
        for page in &mut self.pages {
            page.reset_all();
        }
        self.collection_kinds.clear();
        self.artist_catalog_ids.clear();
        self.artist_library_ids.clear();
        self.library_artist_request = self.library_artist_request.wrapping_add(1);
        self.pending_artist_prefetch = None;
        if let Some(task) = self.library_artist_load.take() {
            task.abort();
        }
        if let Some(task) = self.library_artist_play.take() {
            task.abort();
        }
        self.library_artist_play_request = self.library_artist_play_request.wrapping_add(1);
        self.sidebar_playlists.clear();
        self.favorite_playlist_id = None;
        self.sidebar_loaded_once = false;
        self.sidebar_in_flight = false;
        self.sidebar_seq = self.sidebar_seq.wrapping_add(1);
        self.details.clear();
        self.visible_details.clear();
        self.complete_visible_collections.clear();
        self.playlist_removals_pending.clear();
        self.active_detail = None;
        self.album_membership_writes.clear();
        for (_, load) in self.detail_in_flight.drain() {
            load.task.abort();
        }
        self.discovery.invalidate_for_auth();
    }
}

#[derive(Default)]
#[cfg_attr(not(feature = "online"), allow(dead_code))]
struct LibraryPageState {
    items: Vec<SearchResultItem>,
    next_offset: u32,
    total: Option<u64>,
    has_more: bool,
    loaded_once: bool,
    in_flight: bool,
    failed_reset: Option<bool>,
    last_fetched_at: Option<Instant>,
    request_seq: u64,
}

impl LibraryPageState {
    #[cfg(feature = "online")]
    fn reset_keep_in_flight(&mut self) {
        self.items.clear();
        self.next_offset = 0;
        self.total = None;
        self.has_more = false;
    }

    #[cfg(feature = "online")]
    fn invalidate(&mut self) {
        self.loaded_once = false;
        self.in_flight = false;
        self.failed_reset = None;
        self.last_fetched_at = None;
        self.request_seq = self.request_seq.wrapping_add(1);
    }

    #[cfg(feature = "online")]
    fn reset_all(&mut self) {
        self.reset_keep_in_flight();
        self.invalidate();
    }

    #[cfg(feature = "online")]
    fn is_fresh(&self, ttl: Duration) -> bool {
        self.loaded_once && self.last_fetched_at.is_some_and(|t| t.elapsed() < ttl)
    }

    #[cfg(feature = "online")]
    fn append_page(
        &mut self,
        new_items: Vec<SearchResultItem>,
        next_offset: u32,
        total: Option<u64>,
        has_more: bool,
    ) {
        self.items.extend(new_items);
        self.next_offset = next_offset;
        self.total = total;
        self.has_more = has_more;
    }

    #[cfg(feature = "online")]
    fn to_view_model(&self, tab: LibraryTab, signed_in: bool) -> LibraryViewModel {
        let status_message = if !signed_in {
            am_core::tr("Sign in required to load personal library").to_string()
        } else if self.items.is_empty() && self.failed_reset.is_some() {
            am_core::tr("Could not load library").to_string()
        } else {
            let count = self
                .total
                .map(|total| total as usize)
                .unwrap_or(self.items.len());
            am_core::format_count(tab.count_unit(), count)
        };
        LibraryViewModel {
            tab,
            signed_in,
            items: self.items.clone(),
            total: self.total,
            has_more: self.has_more,
            page_failed: self.failed_reset.is_some(),
            status_message,
        }
    }
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
fn spawn_library_tab_fetch(
    amp: &Arc<AmpClient<KeyringStore>>,
    storefront: &str,
    tab: LibraryTab,
    offset: u32,
    reset: bool,
    preview_mode: bool,
    state: &mut LibraryPageState,
    tx: &tokio::sync::mpsc::Sender<LibraryFetchOutcome>,
) {
    if state.in_flight && !reset {
        return;
    }
    state.in_flight = true;
    state.request_seq = state.request_seq.wrapping_add(1);
    let request_seq = state.request_seq;
    let amp_bg = Arc::clone(amp);
    let sf = storefront.to_string();
    let tx_bg = tx.clone();
    tokio::spawn(async move {
        let mut local_songs = HashMap::new();
        let mut local_kinds = HashMap::new();
        let mut local_artist_ids = Vec::new();
        let res = load_library_page_for_tab(
            &amp_bg,
            &sf,
            tab,
            offset,
            preview_mode,
            &mut local_songs,
            &mut local_kinds,
            &mut local_artist_ids,
        )
        .await
        .map(
            |(items, next_offset, total, has_more)| LibraryFetchResultData {
                items,
                songs: local_songs.into_iter().collect(),
                collection_kinds: local_kinds.into_iter().collect(),
                artist_catalog_ids: local_artist_ids,
                next_offset,
                total,
                has_more,
            },
        );
        let _ = tx_bg
            .send(LibraryFetchOutcome {
                tab,
                reset,
                request_seq,
                result: res,
            })
            .await;
    });
}

#[cfg(feature = "online")]
fn spawn_library_prefetch_all(
    amp: &Arc<AmpClient<KeyringStore>>,
    storefront: &str,
    preview_mode: bool,
    pages: &mut [LibraryPageState; 6],
    tx: &tokio::sync::mpsc::Sender<LibraryFetchOutcome>,
) {
    for tab in [LibraryTab::Songs, LibraryTab::Albums, LibraryTab::Playlists] {
        let idx = library_tab_index(tab);
        if !pages[idx].is_fresh(LIBRARY_CACHE_TTL) && !pages[idx].in_flight {
            spawn_library_tab_fetch(
                amp,
                storefront,
                tab,
                0,
                true,
                preview_mode,
                &mut pages[idx],
                tx,
            );
        }
    }
}

#[cfg(feature = "online")]
fn spawn_sidebar_playlists_fetch(
    amp: &Arc<AmpClient<KeyringStore>>,
    seq: &mut u64,
    in_flight: &mut bool,
    tx: &tokio::sync::mpsc::Sender<SidebarPlaylistsOutcome>,
) {
    *seq = seq.wrapping_add(1);
    let request_seq = *seq;
    *in_flight = true;
    let amp_bg = Arc::clone(amp);
    let tx_bg = tx.clone();
    tokio::spawn(async move {
        let res = async {
            let mut items = Vec::new();
            let page1 = amp_bg.fetch_sidebar_playlists(100, 0).await?;
            items.extend(page1.items);
            if let Some(offset) = page1.next_offset
                && let Ok(page2) = amp_bg.fetch_sidebar_playlists(100, offset).await
            {
                items.extend(page2.items);
            }
            Ok(items
                .into_iter()
                .map(|p| SidebarPlaylistItem {
                    id: p.id,
                    name: p.name,
                    description: p.description,
                    is_favorite_songs: p.is_favorite_songs,
                    can_edit: p.can_edit,
                    can_delete: p.can_delete,
                    catalog_id: p.catalog_id,
                })
                .collect())
        }
        .await;
        let _ = tx_bg
            .send(SidebarPlaylistsOutcome {
                request_seq,
                result: res,
            })
            .await;
    });
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
async fn handle_auth_state_update(
    next_signed_in: bool,
    force_refresh: bool,
    config: &HesperConfig,
    amp: &Arc<AmpClient<KeyringStore>>,
    storefront: &str,
    preview_mode: bool,
    library_signed_in: &mut bool,
    active_library_tab: LibraryTab,
    lib_cache: &mut OnlineLibraryCache,
    lib_fetch_tx: &tokio::sync::mpsc::Sender<LibraryFetchOutcome>,
    sidebar_pl_tx: &tokio::sync::mpsc::Sender<SidebarPlaylistsOutcome>,
    ui_tx: &async_channel::Sender<UiUpdate>,
) {
    let was_signed_in = *library_signed_in;
    *library_signed_in = next_signed_in;
    lib_cache.detail_signed_in = next_signed_in;
    if was_signed_in != next_signed_in || force_refresh {
        amp.invalidate_library_catalog_index();
    }
    if was_signed_in != next_signed_in || force_refresh {
        lib_cache.discovery.invalidate_for_auth();
        let _ = ui_tx
            .send(UiUpdate::SignedInChanged {
                signed_in: next_signed_in,
                auth_generation: amp.auth_generation(),
            })
            .await;
        if config.last_page.is_none() {
            let _ = ui_tx
                .send(UiUpdate::SyncDefaultStartupPage {
                    signed_in: next_signed_in,
                })
                .await;
        }
    }
    if !next_signed_in {
        lib_cache.clear_user_caches();
        let _ = ui_tx
            .send(UiUpdate::SidebarPlaylistsLoaded(Vec::new()))
            .await;
        let vm = lib_cache.pages[library_tab_index(active_library_tab)]
            .to_view_model(active_library_tab, false);
        let _ = ui_tx.send(UiUpdate::LibraryLoaded(vm)).await;
        return;
    }

    if force_refresh {
        lib_cache.clear_user_caches();
        if was_signed_in {
            let _ = ui_tx.send(UiUpdate::ResetLibraryArtists).await;
        }
    }
    if (!was_signed_in || force_refresh || !lib_cache.sidebar_loaded_once)
        && !lib_cache.sidebar_in_flight
    {
        spawn_sidebar_playlists_fetch(
            amp,
            &mut lib_cache.sidebar_seq,
            &mut lib_cache.sidebar_in_flight,
            sidebar_pl_tx,
        );
    }
    spawn_library_prefetch_all(
        amp,
        storefront,
        preview_mode,
        &mut lib_cache.pages,
        lib_fetch_tx,
    );
    let active_idx = library_tab_index(active_library_tab);
    if !lib_cache.pages[active_idx].is_fresh(LIBRARY_CACHE_TTL)
        && !lib_cache.pages[active_idx].in_flight
    {
        spawn_library_tab_fetch(
            amp,
            storefront,
            active_library_tab,
            0,
            true,
            preview_mode,
            &mut lib_cache.pages[active_idx],
            lib_fetch_tx,
        );
    }
}

#[cfg(feature = "online")]
const AUTOPLAY_PREFILL_THRESHOLD: usize = 3;

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
fn maybe_spawn_autoplay_prefill(
    queue_engine: &PlaybackQueueEngine<QueueTrack>,
    in_flight: &mut bool,
    play_when_ready: bool,
    play_flag_slot: &mut bool,
    last_empty_seed: &mut Option<String>,
    amp_client: Option<&Arc<AmpClient<KeyringStore>>>,
    storefront: &str,
    seed_track: Option<&QueueTrack>,
    tx: &tokio::sync::mpsc::Sender<AutoplayFetchOutcome>,
) -> bool {
    if matches!(queue_engine.source(), QueueSource::Station { .. }) {
        return false;
    }
    let should_trigger = if play_when_ready {
        queue_engine.controls().autoplay
    } else {
        queue_engine.needs_autoplay_prefill(AUTOPLAY_PREFILL_THRESHOLD)
    };
    if !should_trigger {
        return false;
    }
    if play_when_ready {
        *play_flag_slot = true;
    }
    if *in_flight {
        return true;
    }
    let Some(amp) = amp_client else {
        *play_flag_slot = false;
        return false;
    };
    let seed = seed_track
        .or_else(|| queue_engine.current_track())
        .or_else(|| queue_engine.queue().last())
        .or_else(|| queue_engine.history().first());
    let Some(seed) = seed else {
        *play_flag_slot = false;
        return false;
    };
    if !play_when_ready && last_empty_seed.as_deref() == Some(seed.id.as_str()) {
        return false;
    }

    *in_flight = true;
    let amp_bg = Arc::clone(amp);
    let sf_bg = storefront.to_string();
    let seed_id = seed.id.clone();
    let seed_artist = seed.artist.clone();
    let mut exclude: HashSet<String> = queue_engine.queue().iter().map(|t| t.id.clone()).collect();
    for h in queue_engine.history().iter().take(30) {
        exclude.insert(h.id.clone());
    }
    let tx_bg = tx.clone();
    tokio::spawn(async move {
        let result = amp_bg
            .fetch_autoplay_tracks(&sf_bg, &seed_id, &seed_artist, &exclude, 8)
            .await;
        let _ = tx_bg
            .send(AutoplayFetchOutcome {
                seed_track_id: seed_id,
                result,
            })
            .await;
    });
    true
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
fn maybe_spawn_station_continuation(
    queue_engine: &PlaybackQueueEngine<QueueTrack>,
    in_flight: &mut bool,
    play_when_ready: bool,
    play_flag_slot: &mut bool,
    last_empty_station_id: &mut Option<String>,
    amp_client: Option<&Arc<AmpClient<KeyringStore>>>,
    signed_in: bool,
    tx: &tokio::sync::mpsc::Sender<StationContinuationOutcome>,
) -> bool {
    let QueueSource::Station { id: station_id, .. } = queue_engine.source() else {
        return false;
    };
    if !signed_in || queue_engine.controls().repeat != RepeatMode::Off {
        return false;
    }
    let should_trigger = play_when_ready
        || (!queue_engine.is_empty()
            && queue_engine.remaining_up_next_count() <= AUTOPLAY_PREFILL_THRESHOLD);
    if !should_trigger {
        return false;
    }
    if play_when_ready {
        *play_flag_slot = true;
    }
    if *in_flight {
        return true;
    }
    if !play_when_ready && last_empty_station_id.as_deref() == Some(station_id.as_str()) {
        return false;
    }
    let Some(amp) = amp_client else {
        *play_flag_slot = false;
        return false;
    };
    *in_flight = true;
    let amp_bg = Arc::clone(amp);
    let sid = station_id.clone();
    let tx_bg = tx.clone();
    tokio::spawn(async move {
        let result = amp_bg.fetch_station_next_tracks(&sid, 10).await;
        let _ = tx_bg
            .send(StationContinuationOutcome {
                station_id: sid,
                result,
            })
            .await;
    });
    true
}

#[cfg(feature = "online")]
fn spawn_new_fetch(
    amp: &Arc<AmpClient<KeyringStore>>,
    storefront: &str,
    signed_in: bool,
    genre_id: Option<String>,
    cache: &mut DiscoveryCache,
    tx: &tokio::sync::mpsc::Sender<NewFetchOutcome>,
) {
    if cache.new_in_flight
        && cache
            .new_cache
            .as_ref()
            .is_some_and(|c| c.genre_id == genre_id)
    {
        return;
    }
    cache.new_in_flight = true;
    cache.new_seq = cache.new_seq.wrapping_add(1);
    let request_seq = cache.new_seq;
    let amp_bg = Arc::clone(amp);
    let sf = storefront.to_string();
    let tx_bg = tx.clone();
    tokio::spawn(async move {
        let result = if let Some(ref gid) = genre_id {
            let (base_res, genre_charts_res) = tokio::join!(
                amp_bg.fetch_new_discovery(&sf, signed_in),
                amp_bg.fetch_charts(&sf, Some(gid), 20),
            );
            base_res.map(|mut data| {
                if let Ok(charts) = genre_charts_res {
                    data.top_songs = charts.songs;
                    data.top_albums = charts.albums;
                    data.top_playlists = charts.playlists;
                }
                data
            })
        } else {
            amp_bg.fetch_new_discovery(&sf, signed_in).await
        };
        let _ = tx_bg
            .send(NewFetchOutcome {
                request_seq,
                signed_in,
                genre_id,
                result,
            })
            .await;
    });
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
async fn spawn_discovery_for_page_if_needed(
    page: &SidebarPage,
    force: bool,
    amp: &Arc<AmpClient<KeyringStore>>,
    storefront: &str,
    signed_in: bool,
    _preview_mode: bool,
    cache: &mut DiscoveryCache,
    txs: &DiscoverySenders,
    ui_tx: &async_channel::Sender<UiUpdate>,
) {
    match page {
        SidebarPage::Home => {
            if !signed_in {
                let _ = ui_tx
                    .send(UiUpdate::HomeLoaded(HomePageViewModel {
                        signed_in: false,
                        shelves: Vec::new(),
                        status_message: "Sign in to load personalized Home recommendations"
                            .to_string(),
                    }))
                    .await;
                return;
            }
            if !force
                && let Some(entry) = cache.home_cache.as_ref()
                && entry.fetched_at.elapsed() < LIBRARY_CACHE_TTL
                && entry.signed_in
            {
                let _ = ui_tx.send(UiUpdate::HomeLoaded(entry.value.clone())).await;
                return;
            }
            if cache.home_in_flight && !force {
                return;
            }
            cache.home_in_flight = true;
            cache.home_seq = cache.home_seq.wrapping_add(1);
            let request_seq = cache.home_seq;
            let amp_bg = Arc::clone(amp);
            let sf = storefront.to_string();
            let tx_bg = txs.home.clone();
            tokio::spawn(async move {
                let result = amp_bg.fetch_home_recommendations(&sf).await;
                let _ = tx_bg
                    .send(HomeFetchOutcome {
                        request_seq,
                        result,
                    })
                    .await;
            });
        }
        SidebarPage::New => {
            if !force
                && let Some(entry) = cache.new_cache.as_ref()
                && entry.fetched_at.elapsed() < LIBRARY_CACHE_TTL
                && entry.signed_in == signed_in
                && entry.genre_id.is_none()
            {
                let _ = ui_tx.send(UiUpdate::NewLoaded(entry.value.clone())).await;
                return;
            }
            spawn_new_fetch(amp, storefront, signed_in, None, cache, &txs.new);
        }
        SidebarPage::Radio => {
            if !force
                && let Some(entry) = cache.radio_cache.as_ref()
                && entry.fetched_at.elapsed() < LIBRARY_CACHE_TTL
                && entry.signed_in == signed_in
            {
                let _ = ui_tx.send(UiUpdate::RadioLoaded(entry.value.clone())).await;
                return;
            }
            if cache.radio_in_flight && !force {
                return;
            }
            cache.radio_in_flight = true;
            cache.radio_seq = cache.radio_seq.wrapping_add(1);
            let request_seq = cache.radio_seq;
            let amp_bg = Arc::clone(amp);
            let sf = storefront.to_string();
            let tx_bg = txs.radio.clone();
            tokio::spawn(async move {
                let result = amp_bg.fetch_radio_discovery(&sf, signed_in).await;
                let _ = tx_bg
                    .send(RadioFetchOutcome {
                        request_seq,
                        signed_in,
                        result,
                    })
                    .await;
            });
        }
        SidebarPage::Search => {
            if !force
                && let Some(entry) = cache.search_landing_cache.as_ref()
                && entry.fetched_at.elapsed() < LIBRARY_CACHE_TTL
            {
                let _ = ui_tx
                    .send(UiUpdate::SearchLandingLoaded(entry.value.clone()))
                    .await;
                return;
            }
            if cache.search_landing_in_flight && !force {
                return;
            }
            cache.search_landing_in_flight = true;
            cache.search_landing_seq = cache.search_landing_seq.wrapping_add(1);
            let request_seq = cache.search_landing_seq;
            let amp_bg = Arc::clone(amp);
            let sf = storefront.to_string();
            let tx_bg = txs.search_landing.clone();
            tokio::spawn(async move {
                let result = amp_bg.fetch_search_landing(&sf).await;
                let _ = tx_bg
                    .send(SearchLandingOutcome {
                        request_seq,
                        result,
                    })
                    .await;
            });
        }
        _ => {}
    }
}

#[cfg(feature = "online")]
fn discovery_item_to_ui(
    item: &DiscoveryItem,
    song_cache: &mut HashMap<String, QueueTrack>,
    search_kinds: &mut HashMap<String, SearchResultKind>,
    lib_kinds: &mut HashMap<String, SearchResultKind>,
) -> DiscoveryCardItem {
    if let Some(ref song) = item.song {
        song_cache.insert(song.id.clone(), QueueTrack::from_catalog_song(song));
    }
    let kind = match item.kind {
        DiscoveryItemKind::Song => DiscoveryCardKind::Song,
        DiscoveryItemKind::Album => {
            let map = if item.is_library {
                lib_kinds
            } else {
                search_kinds
            };
            map.insert(item.id.clone(), SearchResultKind::Album);
            DiscoveryCardKind::Album
        }
        DiscoveryItemKind::Playlist => {
            let map = if item.is_library {
                lib_kinds
            } else {
                search_kinds
            };
            map.insert(item.id.clone(), SearchResultKind::Playlist);
            DiscoveryCardKind::Playlist
        }
        DiscoveryItemKind::Artist => DiscoveryCardKind::Artist,
        DiscoveryItemKind::Station => DiscoveryCardKind::Station,
    };
    DiscoveryCardItem {
        id: item.id.clone(),
        kind,
        title: item.title.clone(),
        subtitle: item.subtitle.clone(),
        artwork_url: item.artwork_url.clone(),
        is_library: item.is_library,
        has_portrait_artwork: item.has_portrait_artwork,
        has_wide_artwork: item.has_wide_artwork,
    }
}

#[cfg(feature = "online")]
fn discovery_shelf_to_ui(
    shelf: &DiscoveryShelf,
    _preview_mode: bool,
    song_cache: &mut HashMap<String, QueueTrack>,
    search_kinds: &mut HashMap<String, SearchResultKind>,
    lib_kinds: &mut HashMap<String, SearchResultKind>,
) -> DiscoveryShelfViewModel {
    DiscoveryShelfViewModel {
        id: shelf.id.clone(),
        title: shelf.title.clone(),
        is_hero: shelf.is_hero,
        is_wide_hero: shelf.is_wide_hero,
        items: shelf
            .items
            .iter()
            .map(|it| discovery_item_to_ui(it, song_cache, search_kinds, lib_kinds))
            .collect(),
    }
}

#[cfg(feature = "online")]
fn home_data_to_ui(
    data: &HomePageData,
    signed_in: bool,
    preview_mode: bool,
    song_cache: &mut HashMap<String, QueueTrack>,
    search_kinds: &mut HashMap<String, SearchResultKind>,
    lib_kinds: &mut HashMap<String, SearchResultKind>,
) -> HomePageViewModel {
    let shelves: Vec<DiscoveryShelfViewModel> = data
        .shelves
        .iter()
        .map(|s| discovery_shelf_to_ui(s, preview_mode, song_cache, search_kinds, lib_kinds))
        .collect();
    let count = shelves.len();
    HomePageViewModel {
        signed_in,
        shelves,
        status_message: am_core::format_count(am_core::CountUnit::Shelves, count),
    }
}

#[cfg(feature = "online")]
fn collection_summary_to_discovery_card(
    col: &CatalogCollectionSummary,
    search_kinds: &mut HashMap<String, SearchResultKind>,
) -> DiscoveryCardItem {
    let (kind, sk) = match col.kind {
        CatalogCollectionKind::Album => (DiscoveryCardKind::Album, SearchResultKind::Album),
        CatalogCollectionKind::Playlist => {
            (DiscoveryCardKind::Playlist, SearchResultKind::Playlist)
        }
    };
    search_kinds.insert(col.id.clone(), sk);
    DiscoveryCardItem {
        id: col.id.clone(),
        kind,
        title: col.name.clone(),
        subtitle: col.subtitle.clone(),
        artwork_url: col.artwork_url.clone(),
        is_library: false,
        has_portrait_artwork: false,
        has_wide_artwork: false,
    }
}

#[cfg(feature = "online")]
fn new_data_to_ui(
    data: &NewPageData,
    selected_genre_id: Option<String>,
    preview_mode: bool,
    current_track_id: Option<&str>,
    song_cache: &mut HashMap<String, QueueTrack>,
    search_kinds: &mut HashMap<String, SearchResultKind>,
    lib_kinds: &mut HashMap<String, SearchResultKind>,
) -> (NewPageViewModel, Vec<QueueTrack>) {
    let genres = data
        .genres
        .iter()
        .map(|g| GenreChipViewModel {
            id: g.id.clone(),
            name: g.name.clone(),
        })
        .collect();
    let shelves: Vec<DiscoveryShelfViewModel> = data
        .shelves
        .iter()
        .map(|s| discovery_shelf_to_ui(s, preview_mode, song_cache, search_kinds, lib_kinds))
        .collect();
    let mut queue_tracks = Vec::with_capacity(data.top_songs.len());
    let mut top_songs = Vec::with_capacity(data.top_songs.len());
    for (idx, s) in data.top_songs.iter().enumerate() {
        let qt = QueueTrack::from_catalog_song(s);
        song_cache.insert(qt.id.clone(), qt.clone());
        queue_tracks.push(qt);
        top_songs.push(catalog_song_to_track_list_item(idx, s, current_track_id));
    }
    let top_albums = data
        .top_albums
        .iter()
        .map(|a| collection_summary_to_discovery_card(a, search_kinds))
        .collect();
    let top_playlists = data
        .top_playlists
        .iter()
        .map(|p| collection_summary_to_discovery_card(p, search_kinds))
        .collect();
    let count = shelves.len();
    (
        NewPageViewModel {
            selected_genre_id,
            genres,
            shelves,
            top_songs,
            top_albums,
            top_playlists,
            status_message: am_core::format_count(am_core::CountUnit::Shelves, count),
        },
        queue_tracks,
    )
}

#[cfg(feature = "online")]
fn radio_data_to_ui(
    data: &RadioPageData,
    signed_in: bool,
    preview_mode: bool,
    song_cache: &mut HashMap<String, QueueTrack>,
    search_kinds: &mut HashMap<String, SearchResultKind>,
    lib_kinds: &mut HashMap<String, SearchResultKind>,
) -> RadioPageViewModel {
    let shelves: Vec<DiscoveryShelfViewModel> = data
        .shelves
        .iter()
        .map(|s| discovery_shelf_to_ui(s, preview_mode, song_cache, search_kinds, lib_kinds))
        .collect();
    let station_count: usize = shelves.iter().map(|s| s.items.len()).sum();
    RadioPageViewModel {
        signed_in,
        shelves,
        status_message: am_core::format_count(am_core::CountUnit::Stations, station_count),
    }
}

#[cfg(feature = "online")]
fn browse_category_to_ui(cat: &BrowseCategory) -> BrowseCategoryViewModel {
    let target = match &cat.target {
        BrowseCategoryTarget::Curator(id) => BrowseCategoryTargetUi::Curator(id.clone()),
        BrowseCategoryTarget::Grouping(id) => BrowseCategoryTargetUi::Grouping(id.clone()),
        BrowseCategoryTarget::Charts { genre_id } => BrowseCategoryTargetUi::Charts {
            genre_id: genre_id.clone(),
        },
    };
    BrowseCategoryViewModel {
        id: cat.id.clone(),
        name: cat.name.clone(),
        artwork_url: cat.artwork_url.clone(),
        bg_color: cat.bg_color.clone(),
        target,
    }
}

#[cfg(feature = "online")]
fn search_landing_to_ui(data: &SearchLandingData) -> SearchLandingViewModel {
    let categories = data
        .categories
        .iter()
        .map(browse_category_to_ui)
        .collect::<Vec<_>>();
    SearchLandingViewModel {
        categories,
        status_message: "Browse Categories".to_string(),
    }
}

#[cfg(feature = "online")]
fn sanitize_url_for_log(raw: &str) -> String {
    let base = raw.split(['?', '#']).next().unwrap_or("");
    let Some((scheme, rest)) = base.split_once("://") else {
        return "<invalid-url>".to_string();
    };
    let (authority, path_part) = match rest.split_once('/') {
        Some((auth, path)) => (auth, format!("/{path}")),
        None => (rest, String::new()),
    };
    let host = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if scheme.trim().is_empty() || host.trim().is_empty() {
        return "<invalid-url>".to_string();
    }
    format!("{scheme}://{host}{path_part}")
}

// All resolution buckets for a URL use the same compressed image, including
// the artist portrait and its blurred counterpart. A completed download lives
// only while there are concurrent consumers, never in the detail cache.
#[cfg(feature = "online")]
type ArtworkDownload = tokio::sync::OnceCell<Option<Arc<Vec<u8>>>>;

#[cfg(feature = "online")]
#[derive(Default)]
struct ArtworkSources {
    store: Option<Arc<XdgCacheStore>>,
    downloads: std::sync::Mutex<HashMap<String, std::sync::Weak<ArtworkDownload>>>,
}

#[cfg(feature = "online")]
impl ArtworkSources {
    fn download_slot(&self, url: &str) -> Arc<ArtworkDownload> {
        let mut slots = self.downloads.lock().unwrap_or_else(|e| e.into_inner());
        slots.retain(|_, slot| slot.strong_count() > 0);
        let slot = slots.entry(url.to_owned()).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let download = Arc::new(ArtworkDownload::new());
            *slot = Arc::downgrade(&download);
            download
        })
    }

    async fn cached(&self, url: &str) -> Option<Vec<u8>> {
        let store = self.store.clone()?;
        let url = url.to_owned();
        tokio::task::spawn_blocking(move || {
            // Older thumbnail keys stored the original encoded file too.
            store
                .read_artwork(&url)
                .or_else(|| {
                    [600, 160, 800, 640, 96]
                        .into_iter()
                        .find_map(|size| store.read_artwork(&format!("v3:{size}:{url}")))
                })
                .map(|(bytes, _)| bytes)
        })
        .await
        .ok()
        .flatten()
    }

    async fn download(
        &self,
        amp: &AmpClient<KeyringStore>,
        url: &str,
        slot: &ArtworkDownload,
    ) -> Option<Arc<Vec<u8>>> {
        slot.get_or_init(|| async {
            let Ok(bytes) = amp.download_bytes(url).await else {
                warn!("Artwork download failed for {}", sanitize_url_for_log(url));
                return None;
            };
            let bytes = Arc::new(bytes);
            if let Some(store) = self.store.clone() {
                let url = url.to_owned();
                let bytes = Arc::clone(&bytes);
                let _ =
                    tokio::task::spawn_blocking(move || store.write_artwork(&url, &bytes)).await;
            }
            Some(bytes)
        })
        .await
        .clone()
    }

    async fn warm(&self, amp: &AmpClient<KeyringStore>, url: Option<&str>) {
        if let Some(url) = url.map(str::trim).filter(|url| !url.is_empty()) {
            let slot = self.download_slot(url);
            if self.cached(url).await.is_none() {
                let _ = self.download(amp, url, &slot).await;
            }
        }
    }

    async fn thumbnail(
        &self,
        amp: &AmpClient<KeyringStore>,
        url: &str,
        target_px: u32,
    ) -> Option<(am_ui::DecodedRgbaImage, Option<PalettePair>)> {
        let slot = self.download_slot(url);
        let decode = move |bytes: Arc<Vec<u8>>| {
            tokio::task::spawn_blocking(move || {
                let tint = matches!(
                    target_px,
                    am_ui::COLLECTION_ARTWORK_PX | am_ui::ARTIST_HERO_THUMBNAIL_PX
                );
                decode_thumbnail_rgba_with_palette(&bytes, target_px, tint)
            })
        };
        if let Some(bytes) = self.cached(url).await
            && let Ok(Some(image)) = decode(Arc::new(bytes)).await
        {
            return Some(image);
        }
        // Missing or undecodable disk entry. Fetch one fresh copy for all sizes.
        decode(self.download(amp, url, &slot).await?)
            .await
            .ok()
            .flatten()
    }
}

#[cfg(feature = "online")]
fn spawn_artwork_thumbnail_task(
    amp: Arc<AmpClient<KeyringStore>>,
    sources: Arc<ArtworkSources>,
    url: String,
    target_px: u32,
    ui_tx: async_channel::Sender<UiUpdate>,
) {
    tokio::spawn(async move {
        let update = match sources.thumbnail(&amp, &url, target_px).await {
            Some((image, palette)) => UiUpdate::ThumbnailDecoded(DetailArtwork {
                url,
                target_px,
                image,
                palette,
            }),
            None => UiUpdate::ThumbnailFailed { url, target_px },
        };
        let _ = ui_tx.send(update).await;
    });
}

#[cfg(feature = "online")]
fn library_tab_index(tab: LibraryTab) -> usize {
    tab.index()
}

async fn push_cache_summary(
    cache_store: Option<&Arc<XdgCacheStore>>,
    ui_tx: &async_channel::Sender<UiUpdate>,
) {
    let Some(store) = cache_store.cloned() else {
        let _ = ui_tx
            .send(UiUpdate::CacheSummary {
                summary: "Cache directory unavailable".to_string(),
                can_clear: false,
            })
            .await;
        return;
    };
    if let Ok(stats) = tokio::task::spawn_blocking(move || store.stats()).await {
        let human = format_human_size(stats.total_bytes());
        let summary = format!(
            "{human} ({} files · {} artwork, {} lyrics)",
            stats.total_files(),
            stats.artwork_files,
            stats.lyrics_files
        );
        let _ = ui_tx
            .send(UiUpdate::CacheSummary {
                summary,
                can_clear: stats.total_files() > 0,
            })
            .await;
    }
}

#[cfg(feature = "online")]
fn collection_summary_to_search_item(
    col: &CatalogCollectionSummary,
    kind_override: Option<SearchResultKind>,
) -> SearchResultItem {
    let kind = kind_override.unwrap_or(match col.kind {
        CatalogCollectionKind::Album => SearchResultKind::Album,
        CatalogCollectionKind::Playlist => SearchResultKind::Playlist,
    });
    // 资料库卡片去掉冗余的 "Album · " / "Playlist · " 前缀，直接展示艺人/策展人等副标题。
    let trimmed_sub = col.subtitle.trim();
    let subtitle = if trimmed_sub.is_empty() {
        String::new()
    } else {
        am_core::translate_ui_text(trimmed_sub, am_core::active_language())
            .unwrap_or(trimmed_sub)
            .to_string()
    };
    SearchResultItem {
        id: col.id.clone(),
        kind,
        title: col.name.clone(),
        subtitle,
        artwork_url: col.artwork_url.clone(),
        audio_traits: Vec::new(),
        duration_ms: None,
        preview_only: false,
        track_row: None,
    }
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
async fn load_library_page_for_tab(
    amp: &AmpClient<KeyringStore>,
    storefront: &str,
    tab: LibraryTab,
    offset: u32,
    preview_mode: bool,
    song_cache: &mut HashMap<String, QueueTrack>,
    kind_cache: &mut HashMap<String, SearchResultKind>,
    artist_catalog_cache: &mut Vec<(String, Option<String>)>,
) -> Result<(Vec<SearchResultItem>, u32, Option<u64>, bool), am_api::amp::AmpError> {
    const PAGE_SIZE: u32 = 100;
    match tab {
        LibraryTab::RecentlyAdded => {
            let page = amp
                .fetch_library_recently_added(storefront, PAGE_SIZE, offset)
                .await?;
            let out = page
                .items
                .into_iter()
                .map(|col| {
                    let item = collection_summary_to_search_item(&col, None);
                    kind_cache.insert(col.id, item.kind);
                    item
                })
                .collect();
            Ok((
                out,
                page.next_offset.unwrap_or(offset),
                page.total,
                page.has_more,
            ))
        }
        LibraryTab::Artists => {
            let page = amp.fetch_library_artists(PAGE_SIZE, offset).await?;
            let out = page
                .items
                .into_iter()
                .map(|art| {
                    artist_catalog_cache.push((art.id.clone(), art.catalog_id));
                    let subtitle = art.genre.trim().to_string();
                    SearchResultItem {
                        id: art.id,
                        kind: SearchResultKind::Artist,
                        title: art.name,
                        subtitle,
                        artwork_url: art.artwork_url,
                        audio_traits: Vec::new(),
                        duration_ms: None,
                        preview_only: false,
                        track_row: None,
                    }
                })
                .collect();
            Ok((
                out,
                page.next_offset.unwrap_or(offset),
                page.total,
                page.has_more,
            ))
        }
        LibraryTab::Songs => {
            let page = amp
                .fetch_library_songs(storefront, PAGE_SIZE, offset)
                .await?;
            let out: Vec<SearchResultItem> = page
                .items
                .into_iter()
                .map(|song| {
                    let qt = QueueTrack::from_catalog_song(&song);
                    song_cache.insert(song.id.clone(), qt);
                    SearchResultItem {
                        id: song.id.clone(),
                        kind: SearchResultKind::Song,
                        title: song.name.clone(),
                        subtitle: song.artist_name.clone(),
                        artwork_url: song.artwork_url.clone(),
                        audio_traits: song.audio_traits.clone(),
                        duration_ms: Some(song.duration_ms),
                        preview_only: preview_mode,
                        track_row: Some(LibraryTrackRowMetadata {
                            album: song.album_name.clone(),
                            row_metadata: catalog_track_row_metadata(&song),
                        }),
                    }
                })
                .collect();
            Ok((
                out,
                page.next_offset.unwrap_or(offset),
                page.total,
                page.has_more,
            ))
        }
        LibraryTab::Albums => {
            let page = amp
                .fetch_library_albums(storefront, PAGE_SIZE, offset)
                .await?;
            let out = page
                .items
                .into_iter()
                .map(|alb| {
                    kind_cache.insert(alb.id.clone(), SearchResultKind::Album);
                    collection_summary_to_search_item(&alb, Some(SearchResultKind::Album))
                })
                .collect();
            Ok((
                out,
                page.next_offset.unwrap_or(offset),
                page.total,
                page.has_more,
            ))
        }
        LibraryTab::MadeForYou => {
            let items = amp.fetch_made_for_you_playlists().await?;
            let count = items.len() as u32;
            let out = items
                .into_iter()
                .map(|pl| {
                    kind_cache.insert(pl.id.clone(), SearchResultKind::Playlist);
                    collection_summary_to_search_item(&pl, Some(SearchResultKind::Playlist))
                })
                .collect();
            Ok((out, count, Some(u64::from(count)), false))
        }
        LibraryTab::Playlists => {
            let page = amp.fetch_sidebar_playlists(PAGE_SIZE, offset).await?;
            let out = page
                .items
                .into_iter()
                .map(|pl| {
                    kind_cache.insert(pl.id.clone(), SearchResultKind::Playlist);
                    collection_summary_to_search_item(&pl, Some(SearchResultKind::Playlist))
                })
                .collect();
            Ok((
                out,
                page.next_offset.unwrap_or(offset),
                page.total,
                page.has_more,
            ))
        }
    }
}

static CONFIG_SAVE_LOCK: std::sync::OnceLock<Arc<std::sync::Mutex<()>>> =
    std::sync::OnceLock::new();
static CONFIG_SAVE_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn config_save_lock() -> &'static Arc<std::sync::Mutex<()>> {
    CONFIG_SAVE_LOCK.get_or_init(|| Arc::new(std::sync::Mutex::new(())))
}

fn persist_config_async(config: &HesperConfig, path: &Path) {
    drop(schedule_config_save(config, path));
}

async fn persist_config_flush(config: &HesperConfig, path: &Path) {
    let _ = schedule_config_save(config, path).await;
}

fn schedule_config_save(config: &HesperConfig, path: &Path) -> tokio::task::JoinHandle<()> {
    use std::sync::atomic::Ordering::Relaxed;

    let revision = CONFIG_SAVE_REVISION.fetch_add(1, Relaxed) + 1;
    let cfg = config.clone();
    let p = path.to_path_buf();
    let lock = Arc::clone(config_save_lock());
    tokio::task::spawn_blocking(move || {
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if revision == CONFIG_SAVE_REVISION.load(Relaxed)
            && let Err(e) = cfg.save_at(&p)
        {
            warn!("持久化 config.toml 失败: {e}");
        }
    })
}

fn clock_position_ms(clock: &dyn AudioClockReader) -> u64 {
    let now_ns = (glib::monotonic_time().max(0) as u64).saturating_mul(1_000);
    clock
        .extrapolated_position_ms(now_ns, 0)
        .map_or(0, |reading| reading.position_ms)
}

fn seekable_position(position_ms: u64, duration_ms: u64) -> u64 {
    if duration_ms == 0 {
        position_ms
    } else {
        position_ms.min(duration_ms - 1)
    }
}

#[cfg(feature = "online")]
fn paused_resume_position(engine: &LocalPlaybackEngine, track: &QueueTrack) -> u64 {
    let snapshot = engine.controller().snapshot();
    if snapshot.state == PlaybackState::Paused
        && snapshot
            .current_track
            .is_some_and(|current| current.track_id == track.id)
    {
        seekable_position(
            clock_position_ms(engine.clock_reader().as_ref()),
            track.duration_ms,
        )
    } else {
        0
    }
}

fn capture_playback_session(
    queue: &PlaybackQueueEngine<QueueTrack>,
    clock: &dyn AudioClockReader,
    snapshot: &PlaybackSnapshot,
) -> PlaybackSession {
    let position_ms = queue.current_track().map_or(0, |track| {
        if matches!(snapshot.state, PlaybackState::Idle)
            || snapshot
                .current_track
                .as_ref()
                .is_some_and(|current| current.track_id.starts_with("local-"))
        {
            return 0;
        }
        let current = snapshot
            .current_track
            .as_ref()
            .filter(|current| current.track_id == track.id);
        let duration_ms = current.map_or(track.duration_ms, |current| current.duration_ms);
        seekable_position(clock_position_ms(clock), duration_ms)
    });
    PlaybackSession {
        tracks: queue
            .queue()
            .iter()
            .enumerate()
            .map(|(index, track)| track.to_session(queue.origin_at(index)))
            .collect(),
        history: queue
            .history()
            .iter()
            .map(|track| track.to_session(QueueEntryOrigin::Manual))
            .collect(),
        source: queue.source().clone(),
        current_index: queue.current_index(),
        position_ms,
        shuffle_order: queue.shuffle_order().to_vec(),
    }
}

async fn save_playback_session(path: &Path, session: PlaybackSession) -> bool {
    let path = path.to_path_buf();
    match tokio::task::spawn_blocking(move || session.save_at(&path)).await {
        Ok(Ok(())) => true,
        Ok(Err(err)) => {
            warn!("Could not save playback session: {err}");
            false
        }
        Err(err) => {
            warn!("Playback session save task failed: {err}");
            false
        }
    }
}

fn track_to_list_item(
    t: &QueueTrack,
    queue_index: usize,
    is_current: bool,
    is_playing: bool,
    is_autoplay: bool,
) -> TrackListItem {
    TrackListItem {
        track_id: t.id.clone(),
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        duration_ms: t.duration_ms,
        codec: t.codec_display(),
        sample_rate_hz: t.estimated_rate_hz(),
        bit_depth: t.estimated_bit_depth(),
        is_playing: is_current && is_playing,
        is_current,
        artwork_url: t.artwork_url.clone(),
        queue_index,
        is_autoplay,
        row_metadata: Default::default(),
    }
}

fn queue_reorder_snapshot_matches<'a>(
    expected: &[(usize, String)],
    actual: impl IntoIterator<Item = (usize, &'a str)>,
) -> bool {
    let mut actual = actual.into_iter();
    expected.iter().all(|(index, id)| {
        actual
            .next()
            .is_some_and(|(actual_index, actual_id)| *index == actual_index && id == actual_id)
    }) && actual.next().is_none()
}

fn apply_queue_move(
    queue: &mut PlaybackQueueEngine<QueueTrack>,
    expected: &[(usize, String)],
    from: usize,
    to: usize,
    promote_to_manual: bool,
) -> bool {
    let displayed = queue
        .ordered_display_indices()
        .into_iter()
        .filter_map(|index| {
            queue
                .queue()
                .get(index)
                .map(|track| (index, track.id.as_str()))
        });
    if !queue_reorder_snapshot_matches(expected, displayed) {
        return false;
    }
    if promote_to_manual {
        queue.promote_autoplay_at(from, to)
    } else {
        queue.move_at(from, to)
    }
}

async fn push_queue(
    ui_tx: &async_channel::Sender<UiUpdate>,
    mpris_upd_tx: &async_channel::Sender<MprisUpdate>,
    queue_engine: &PlaybackQueueEngine<QueueTrack>,
    is_playing: bool,
) {
    let cur = queue_engine.current_index();
    let queue_items: Vec<TrackListItem> = queue_engine
        .ordered_display_indices()
        .into_iter()
        .filter_map(|idx| {
            queue_engine.queue().get(idx).map(|t| {
                track_to_list_item(
                    t,
                    idx,
                    cur == Some(idx),
                    is_playing,
                    queue_engine.origin_at(idx) == QueueEntryOrigin::Autoplay,
                )
            })
        })
        .collect();
    let _ = mpris_upd_tx
        .send(MprisUpdate::QueueCapabilities {
            can_go_next: queue_engine.can_go_next(),
            can_go_previous: queue_engine.can_go_previous(),
            can_seek: !queue_engine.is_empty(),
        })
        .await;
    let has_manual = queue_items.iter().any(|item| !item.is_autoplay);
    let _ = ui_tx
        .send(UiUpdate::QueueUpdated {
            tracks: queue_items,
            source_header: has_manual
                .then(|| queue_engine.source().display_header())
                .flatten(),
        })
        .await;
}

async fn push_playback_history(
    ui_tx: &async_channel::Sender<UiUpdate>,
    queue_engine: &PlaybackQueueEngine<QueueTrack>,
) {
    let history_items = queue_engine
        .history()
        .iter()
        .enumerate()
        .map(|(idx, track)| track_to_list_item(track, idx, false, false, false))
        .collect();
    let _ = ui_tx.send(UiUpdate::HistoryUpdated(history_items)).await;
}

fn spawn_interactive_worker(
    session_id: u64,
    engine: Arc<LocalPlaybackEngine>,
    source: DecoderTrackSource,
    ctrl: Arc<InteractiveTrackControl>,
    supports_in_place_seek: bool,
    history_track: Option<QueueTrack>,
    done_tx: tokio::sync::mpsc::Sender<PlaybackWorkerOutcome>,
) {
    tokio::task::spawn_blocking(move || {
        let result =
            engine.play_interactive_source_with_start(source, ctrl, supports_in_place_seek, || {
                if let Some(track) = history_track {
                    let _ = done_tx.blocking_send(PlaybackWorkerOutcome::Started(track));
                }
            });
        let _ = done_tx.blocking_send(PlaybackWorkerOutcome::Finished { session_id, result });
    });
}

fn basic_track_credits(
    id: &str,
    track: Option<&QueueTrack>,
    snap: &PlaybackSnapshot,
) -> TrackCredits {
    if let Some(track) = track {
        return TrackCredits {
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            artwork_url: track.artwork_url.clone(),
            ..Default::default()
        };
    }
    let current = snap.current_track.as_ref().filter(|t| t.track_id == id);
    TrackCredits {
        title: current.map_or_else(|| id.to_owned(), |t| t.title.clone()),
        artist: current.map(|t| t.artist.clone()).unwrap_or_default(),
        album: current.map(|t| t.album.clone()).unwrap_or_default(),
        ..Default::default()
    }
}

/// Each dialog owns its two replies. Either section may arrive first or fail independently.
#[cfg(feature = "online")]
async fn load_credits(
    amp: &AmpClient<KeyringStore>,
    sf: &str,
    track_id: &str,
    mut credits: TrackCredits,
    store: Option<&Arc<XdgCacheStore>>,
    tx: &async_channel::Sender<TrackCreditsUpdate>,
) -> Result<(), AmpError> {
    let id = amp.resolve_catalog_song_id(track_id).await?;
    let metadata = async {
        let result = amp.fetch_song_credits(sf, &id).await?;
        apply_song_credits(&mut credits, result);
        let _ = tx.send(TrackCreditsUpdate::Metadata(credits)).await;
        Ok::<_, AmpError>(())
    };
    let lyrics = async {
        if let (Some(lyrics), _) = load_track_lyrics(amp, sf, &id, store).await? {
            let _ = tx.send(TrackCreditsUpdate::Lyrics(lyrics)).await;
        }
        Ok::<_, AmpError>(())
    };
    let (metadata, lyrics) = tokio::join!(metadata, lyrics);
    for result in [metadata, lyrics] {
        if let Err(error) = result
            && error.is_auth_expired()
        {
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(feature = "online")]
fn apply_song_credits(credits: &mut TrackCredits, result: am_api::amp::SongCredits) {
    let song = result.song;
    credits.title = song.name;
    credits.artist = song.artist_name;
    if !song.album_name.is_empty() {
        credits.album = song.album_name;
    }
    if song.artwork_url.is_some() {
        credits.artwork_url = song.artwork_url;
    }
    credits.release_date = result.release_date;
    let separator = match am_core::active_language() {
        am_core::ResolvedLanguage::ZhCn => "、",
        am_core::ResolvedLanguage::En => ", ",
    };
    credits.groups = result
        .groups
        .into_iter()
        .map(|group| am_ui::TrackCreditGroup {
            title: group.title,
            members: group
                .artists
                .into_iter()
                .map(|person| (person.name, person.roles.join(separator)))
                .collect(),
        })
        .collect();
}

#[cfg(feature = "online")]
fn spawn_track_rating_task(
    session_id: u64,
    amp: Arc<AmpClient<KeyringStore>>,
    track_id: String,
    ui_tx: async_channel::Sender<UiUpdate>,
) {
    tokio::spawn(async move {
        if !matches!(amp.auth().media_user_token().await, Ok(Some(_))) {
            return;
        }
        match amp.fetch_song_rating(&track_id).await {
            Ok(rating) => {
                let (favorite, disliked) = match rating {
                    Some(SongRating::Love) => (true, false),
                    Some(SongRating::Dislike) => (false, true),
                    None => (false, false),
                };
                let _ = ui_tx
                    .send(UiUpdate::TrackRatingLoaded {
                        session_id,
                        track_id: track_id.clone(),
                        rating_op_seq: None,
                        favorite,
                        disliked,
                    })
                    .await;
            }
            Err(e) => {
                tracing::debug!(
                    track_id = %track_id,
                    error = %e.user_toast_message(),
                    "异步查询曲目个人评分失败，保持默认未喜爱状态"
                );
            }
        }
        if !track_id.starts_with("i.")
            && let Ok(ids) = amp
                .fetch_library_song_ids(std::slice::from_ref(&track_id))
                .await
        {
            let library_id = ids.get(&track_id).cloned();
            let _ = ui_tx
                .send(UiUpdate::TrackLibraryChanged {
                    track_id,
                    library_id,
                })
                .await;
        }
    });
}

#[cfg(feature = "online")]
fn format_sample_rate_khz(hz: u32) -> String {
    if hz.is_multiple_of(1_000) {
        format!("{} kHz", hz / 1_000)
    } else {
        format!("{:.1} kHz", hz as f64 / 1_000.0)
    }
}

#[cfg(feature = "online")]
fn build_track_quality_state(
    track_id: &str,
    plan: &ResolvedOnlineTrackPlan,
    active_override: Option<am_core::AudioQualityPriority>,
    switching: bool,
) -> TrackQualityState {
    let active_tier = active_override.unwrap_or_else(|| plan.active_quality_priority());
    let options = am_core::AudioQualityPriority::ALL
        .into_iter()
        .map(|tier| {
            let best = plan.best_variant_for_tier(tier);
            let available = best.is_some();
            let detail = best.map(|v| match tier {
                am_core::AudioQualityPriority::DolbyAtmos => "E-AC-3 JOC".to_string(),
                am_core::AudioQualityPriority::HiResLossless
                | am_core::AudioQualityPriority::Lossless48k => {
                    let rate = format_sample_rate_khz(v.sample_rate_hz);
                    if v.bit_depth > 0 {
                        format!("{}-bit / {rate}", v.bit_depth)
                    } else {
                        rate
                    }
                }
                am_core::AudioQualityPriority::HighQualityAac => "256 kbps".to_string(),
            });
            am_ui::TrackQualityOption {
                tier,
                available,
                active: tier == active_tier,
                detail,
            }
        })
        .collect();
    // During a pending switch the selected option can differ from the resolved stream.
    let stream_description = match plan.quality_tier {
        OnlineQualityTier::HiResAlac {
            sample_rate_hz,
            bit_depth,
        } => format!(
            "Hi-Res ALAC {bit_depth}-bit / {}",
            format_sample_rate_khz(sample_rate_hz)
        ),
        OnlineQualityTier::LosslessAlac {
            sample_rate_hz,
            bit_depth,
        } => format!(
            "Lossless ALAC {bit_depth}-bit / {}",
            format_sample_rate_khz(sample_rate_hz)
        ),
        OnlineQualityTier::Aac256Fallback => "AAC 256 kbps Fallback".to_string(),
        OnlineQualityTier::DolbyAtmosEac3 { channels } => {
            format!("Dolby Atmos · E-AC-3 JOC ({channels}ch / 48 kHz)")
        }
    };
    TrackQualityState {
        track_id: track_id.to_string(),
        stream_description,
        switching,
        options,
    }
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
async fn start_track_session(
    session_id: u64,
    track: QueueTrack,
    seek_ms: u64,
    is_auto_advance: bool,
    is_same_track_seek: bool,
    strict: bool,
    volume: f32,
    engine: Arc<LocalPlaybackEngine>,
    active_ctrl: &mut Option<Arc<InteractiveTrackControl>>,
    current_online_plan: &mut Option<(String, Arc<ResolvedOnlineTrackPlan>)>,
    prefetch_task: &mut Option<tokio::task::JoinHandle<()>>,
    storefront: &str,
    amp_client: Option<&Arc<AmpClient<KeyringStore>>>,
    http_client: Option<&HttpClient>,
    wrapper_url: &str,
    wrapper_client: &mut Option<WrapperClient>,
    prefetch_coord: Option<&Arc<PrefetchCoordinator>>,
    wrapper_state: &mut WrapperHealthState,
    queue_engine: &PlaybackQueueEngine<QueueTrack>,
    cache_store: Option<&Arc<XdgCacheStore>>,
    ui_tx: &async_channel::Sender<UiUpdate>,
    mpris_upd_tx: &async_channel::Sender<MprisUpdate>,
    done_tx: &tokio::sync::mpsc::Sender<PlaybackWorkerOutcome>,
) {
    start_track_session_with_quality(
        session_id,
        track,
        seek_ms,
        is_auto_advance,
        is_same_track_seek,
        strict,
        volume,
        None,
        false,
        engine,
        active_ctrl,
        current_online_plan,
        prefetch_task,
        storefront,
        amp_client,
        http_client,
        wrapper_url,
        wrapper_client,
        prefetch_coord,
        wrapper_state,
        queue_engine,
        cache_store,
        ui_tx,
        mpris_upd_tx,
        done_tx,
    )
    .await;
}

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
async fn start_track_session_with_quality(
    session_id: u64,
    track: QueueTrack,
    seek_ms: u64,
    is_auto_advance: bool,
    is_same_track_seek: bool,
    strict: bool,
    volume: f32,
    quality_override: Option<am_core::AudioQualityPriority>,
    initial_paused: bool,
    engine: Arc<LocalPlaybackEngine>,
    active_ctrl: &mut Option<Arc<InteractiveTrackControl>>,
    current_online_plan: &mut Option<(String, Arc<ResolvedOnlineTrackPlan>)>,
    prefetch_task: &mut Option<tokio::task::JoinHandle<()>>,
    storefront: &str,
    amp_client: Option<&Arc<AmpClient<KeyringStore>>>,
    http_client: Option<&HttpClient>,
    wrapper_url: &str,
    wrapper_client: &mut Option<WrapperClient>,
    prefetch_coord: Option<&Arc<PrefetchCoordinator>>,
    wrapper_state: &mut WrapperHealthState,
    queue_engine: &PlaybackQueueEngine<QueueTrack>,
    cache_store: Option<&Arc<XdgCacheStore>>,
    ui_tx: &async_channel::Sender<UiUpdate>,
    mpris_upd_tx: &async_channel::Sender<MprisUpdate>,
    done_tx: &tokio::sync::mpsc::Sender<PlaybackWorkerOutcome>,
) {
    let t0_start = Instant::now();
    let next_track = queue_engine
        .peek_next_index()
        .and_then(|i| queue_engine.queue().get(i))
        .cloned();
    if let Some(prev) = active_ctrl.take() {
        prev.request_cancel();
    }
    if let Some(h) = prefetch_task.take() {
        h.abort();
    }

    // 切歌瞬间立即重置原子时钟与歌词基准并封锁旧代 PipeWire 回调，确保自动切歌/手动切歌绝不残留上一首末尾时间戳
    let eng_reset = Arc::clone(&engine);
    let _ = tokio::task::spawn_blocking(move || {
        if is_auto_advance {
            eng_reset.reset_clock_for_track_transition(seek_ms);
        } else {
            eng_reset.discard_active_stream_and_reset_clock(seek_ms);
        }
    })
    .await;

    // 在异步封面/歌词与音频流解析启动前先写入 active_session_id 与 active_track_id
    let snapshot = engine.controller().snapshot();
    let resume_restored_track = !is_same_track_seek
        && snapshot.state == PlaybackState::Paused
        && snapshot.badge == am_core::BitPerfectBadge::Inactive
        && snapshot
            .current_track
            .as_ref()
            .is_some_and(|current| current.track_id == track.id);
    // Startup already requested the restored artwork and lyrics. The first
    // lyric click resumes playback without starting a second mesh crossfade
    // or resetting the lyric springs while they move to the selected line.
    let reuse_visuals = is_same_track_seek || resume_restored_track;
    let _ = ui_tx
        .send(UiUpdate::TrackSelected {
            session_id,
            track_id: track.id.clone(),
            duration_ms: track.duration_ms,
            seek_ms,
            reuse_visuals,
        })
        .await;

    if !reuse_visuals && let Some(amp) = amp_client {
        spawn_lyrics_task(
            session_id,
            Arc::clone(amp),
            storefront.to_string(),
            track.id.clone(),
            cache_store.cloned(),
            ui_tx.clone(),
        );
        spawn_artwork_task(
            session_id,
            Arc::clone(amp),
            storefront.to_string(),
            track.clone(),
            cache_store.cloned(),
            ui_tx.clone(),
            mpris_upd_tx.clone(),
        );
    }
    if !is_same_track_seek && let Some(amp) = amp_client {
        spawn_track_rating_task(session_id, Arc::clone(amp), track.id.clone(), ui_tx.clone());
    }

    let ctrl = Arc::new(InteractiveTrackControl::new(strict, volume));
    if initial_paused {
        ctrl.set_paused(true);
    }
    *active_ctrl = Some(Arc::clone(&ctrl));

    // 若队列传入了资料库曲目 ID (`i.XXXX`)，先归一化为真实 Apple Music Catalog ID
    let effective_adam_id = if !track.id.chars().all(|c| c.is_ascii_digit())
        && let Some(amp) = amp_client
    {
        amp.resolve_catalog_song_id(&track.id)
            .await
            .unwrap_or_else(|_| track.id.clone())
    } else {
        track.id.clone()
    };

    // 启动时若因瞬态错误/离线未能建连，在用户发起播放/切歌时自动重探并尝试恢复缓存会话
    if !is_same_track_seek
        && matches!(
            *wrapper_state,
            WrapperHealthState::Error | WrapperHealthState::Offline
        )
    {
        let (health, session_restored) =
            probe_wrapper_health_with_restore(http_client, wrapper_url, wrapper_client, true).await;
        *wrapper_state = health.state;
        let _ = ui_tx.send(UiUpdate::WrapperHealth(health)).await;
        if wrapper_state.is_authenticated_online()
            && let Some(amp) = amp_client
        {
            sync_wrapper_credentials_if_needed(
                amp,
                wrapper_client.as_ref(),
                true,
                session_restored,
            )
            .await;
        }
    }

    // 优先走 Wrapper v2 + Temari 完整无损；若 Wrapper 离线或未登录则显式回退 previews 试听
    if wrapper_state.is_authenticated_online()
        && let (Some(http), Some(wrapper), Some(prefetch)) =
            (http_client, wrapper_client.as_ref(), prefetch_coord)
    {
        let target_quality = quality_override.unwrap_or_else(|| engine.audio_quality_priority());
        let reused_plan = if quality_override.is_none() {
            current_online_plan
                .as_ref()
                .filter(|(id, _)| id == &track.id || id == &effective_adam_id)
                .map(|(_, p)| Arc::clone(p))
        } else {
            None
        };

        let plan_hit_in_memory = reused_plan.is_some();
        let prefetched_plan = match reused_plan {
            Some(p) => Some(p),
            None => {
                prefetch
                    .cached_plan_for_priority(&effective_adam_id, target_quality)
                    .await
            }
        };
        let plan_hit_prefetch = !plan_hit_in_memory && prefetched_plan.is_some();

        tracing::debug!(
            track_id = %track.id,
            seek_ms,
            is_same_track_seek,
            ?target_quality,
            plan_hit_in_memory,
            plan_hit_prefetch,
            t0_dispatch_ms = t0_start.elapsed().as_millis() as u64,
            "[timing] track_session t0(dispatch)"
        );

        let plan_res = match prefetched_plan {
            Some(p) => Ok(p),
            None => {
                let _ = ui_tx
                    .send(UiUpdate::Status(format!(
                        "Resolving FairPlay stream for \"{}\"…",
                        track.title
                    )))
                    .await;
                let resolved = resolve_online_track_plan_with_priority(
                    &effective_adam_id,
                    storefront,
                    target_quality,
                    http,
                    amp_client.map(|a| a.as_ref()),
                    wrapper,
                    WrapperPriority::P0Realtime,
                )
                .await
                .map(Arc::new);
                if let Ok(ref p) = resolved {
                    prefetch
                        .store_plan_for_priority(&effective_adam_id, target_quality, Arc::clone(p))
                        .await;
                }
                resolved
            }
        };

        match plan_res {
            Ok(plan) => {
                *current_online_plan = Some((track.id.clone(), Arc::clone(&plan)));
                let quality_state = build_track_quality_state(&track.id, &plan, None, false);
                let tier_label = match plan.quality_tier {
                    OnlineQualityTier::DolbyAtmosEac3 { channels } => {
                        let orender_ready = am_audio::OrenderDiscovery::probe().is_ready();
                        let allow_passthrough = engine.hdmi_passthrough_enabled();
                        let route_state = engine.evaluate_atmos_route(
                            am_core::StreamMediaKind::DolbyAtmosEac3Joc,
                            48_000,
                            allow_passthrough,
                            orender_ready,
                        );
                        match route_state {
                            am_core::AudioFallbackState::PassthroughIec61937 => {
                                format!("Dolby Atmos ({channels}ch · HDMI IEC 61937)")
                            }
                            am_core::AudioFallbackState::AtmosSubprocessOrender => {
                                format!("Dolby Atmos ({channels}ch · Omniphony)")
                            }
                            am_core::AudioFallbackState::CoreEac3PcmFallback { .. } => {
                                format!("Dolby Atmos ({channels}ch · 5.1 Core PCM Fallback)")
                            }
                            _ => quality_state.stream_description.clone(),
                        }
                    }
                    _ => quality_state.stream_description.clone(),
                };
                let _ = ui_tx
                    .send(UiUpdate::TrackQualityState(Some(quality_state)))
                    .await;
                let _ = ui_tx
                    .send(UiUpdate::Status(format!(
                        "Playing \"{}\" · {tier_label}",
                        track.title
                    )))
                    .await;

                // 延迟 2 秒再在后台预热下一首（Audio Init/Seg0-1/Temari + 歌词 + 封面），绝不与当前首片 P0 抢占网络与 Wrapper
                if let (Some(next_track), Some(amp)) = (next_track, amp_client) {
                    let sf_bg = storefront.to_string();
                    let http_bg = http.clone();
                    let amp_bg = Arc::clone(amp);
                    let wrapper_bg = wrapper.clone();
                    let prefetch_bg = Arc::clone(prefetch);
                    let cache_bg = cache_store.cloned();
                    *prefetch_task = Some(tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        let next_adam_id = if !next_track.id.chars().all(|c| c.is_ascii_digit()) {
                            amp_bg
                                .resolve_catalog_song_id(&next_track.id)
                                .await
                                .unwrap_or_else(|_| next_track.id.clone())
                        } else {
                            next_track.id.clone()
                        };
                        let _ = prefetch_bg
                            .prefetch_upcoming_track(
                                amp_bg.auth(),
                                &http_bg,
                                Some(amp_bg.as_ref()),
                                &wrapper_bg,
                                &next_adam_id,
                                &sf_bg,
                                true,
                                20_000,
                            )
                            .await;
                        warm_next_track_metadata_cache(
                            amp_bg,
                            sf_bg,
                            next_track,
                            next_adam_id,
                            cache_bg,
                        )
                        .await;
                    }));
                }

                let start_seg = locate_segment_for_ms(&plan.playlist.segments, seek_ms);
                let seg_start_ms = plan
                    .playlist
                    .segments
                    .get(start_seg)
                    .map(|s| s.start_ms)
                    .unwrap_or(0);
                let fine_seek_ms = if seek_ms > seg_start_ms {
                    Some(seek_ms)
                } else {
                    None
                };

                let rt_handle = tokio::runtime::Handle::current();
                let http_c = http.clone();
                let wrapper_c = wrapper.clone();
                let prefetch_c = Arc::clone(prefetch);
                let plan_cloned = (*plan).clone();
                let source = DecoderTrackSource {
                    track_id: track.id.clone(),
                    title: track.title.clone(),
                    artist: track.artist.clone(),
                    album: track.album.clone(),
                    start_pts_ms: seg_start_ms,
                    post_open_seek_ms: fine_seek_ms,
                    open_decoder: Box::new(move |tok| {
                        let (reader, _) = OnlineFragmentReader::open_at_ms(
                            rt_handle,
                            http_c,
                            wrapper_c,
                            prefetch_c,
                            plan_cloned,
                            seek_ms,
                            Arc::clone(&tok),
                        );
                        let dec = FfmpegDecoder::open_reader(reader, Some("stream.m4a"), tok)
                            .map_err(|e| PlaybackError::AudioFailure(e.to_string()))?;
                        Ok(Box::new(dec) as Box<dyn AudioDecoder>)
                    }),
                };

                spawn_interactive_worker(
                    session_id,
                    engine,
                    source,
                    ctrl,
                    false,
                    Some(track),
                    done_tx.clone(),
                );
                return;
            }
            Err(e) => {
                warn!(track_id = %track.id, error = %e, "Wrapper 无损流解析失败");
                let mut auth_lost_toast: Option<&'static str> = None;
                if let am_api::stream::StreamError::Wrapper(ref w_err) = e {
                    if w_err.is_no_cached_session() {
                        *wrapper_state = WrapperHealthState::Unauthenticated;
                        let _ = ui_tx
                            .send(UiUpdate::WrapperHealth(WrapperHealth {
                                url: wrapper_url.to_string(),
                                state: WrapperHealthState::Unauthenticated,
                                session_authenticated: false,
                                detail: "Online — Not signed in".to_string(),
                                ..WrapperHealth::default()
                            }))
                            .await;
                        auth_lost_toast = Some(
                            "Wrapper v2 not signed in — please sign in under Account & Wrapper",
                        );
                    } else if w_err.is_recoverable_session_error() {
                        *wrapper_state = WrapperHealthState::SessionExpired;
                        let _ = ui_tx
                            .send(UiUpdate::WrapperHealth(WrapperHealth {
                                url: wrapper_url.to_string(),
                                state: WrapperHealthState::SessionExpired,
                                session_authenticated: false,
                                detail: "Online — Session expired".to_string(),
                                ..WrapperHealth::default()
                            }))
                            .await;
                        auth_lost_toast = Some(
                            "Wrapper v2 session expired — please sign in again under Account & Wrapper",
                        );
                    }
                }
                if track.preview_url.is_none() && !track.restored_from_disk {
                    let msg = auth_lost_toast
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("Online playback error: {e}"));
                    let _ = ui_tx.send(UiUpdate::Toast(msg)).await;
                    *active_ctrl = None;
                    return;
                }
                if let Some(msg) = auth_lost_toast {
                    let _ = ui_tx.send(UiUpdate::Toast(msg.to_string())).await;
                } else {
                    let _ = ui_tx
                        .send(UiUpdate::Toast(format!(
                            "Wrapper stream unavailable ({e}); falling back to Preview"
                        )))
                        .await;
                }
            }
        }
    }

    // Preview-only 显式兜底：明确区分「Wrapper 未登录/过期」与「Wrapper 离线」（绝不静默伪装无损）
    *current_online_plan = None;
    let _ = ui_tx.send(UiUpdate::TrackQualityState(None)).await;
    let Some(amp) = amp_client else {
        *active_ctrl = None;
        return;
    };
    let preview_url = match track.preview_url.clone() {
        Some(url) => Some(url),
        None if track.restored_from_disk => amp
            .fetch_catalog_song(storefront, &effective_adam_id)
            .await
            .ok()
            .and_then(|song| song.previews.into_iter().next().map(|preview| preview.url)),
        None => None,
    };
    let Some(preview_url) = preview_url else {
        *active_ctrl = None;
        let _ = ui_tx
            .send(UiUpdate::Toast(
                wrapper_state.no_preview_url_toast().to_string(),
            ))
            .await;
        return;
    };

    let status_hint = if wrapper_state.is_reachable_unauthenticated() {
        format!(
            "Preview mode: \"{}\" (sign in to Wrapper v2 under Account & Wrapper for full lossless)",
            track.title
        )
    } else {
        format!(
            "Preview mode: \"{}\" (start Wrapper v2 on 127.0.0.1 for full lossless)",
            track.title
        )
    };
    let _ = ui_tx.send(UiUpdate::Status(status_hint)).await;
    if !wrapper_state.is_authenticated_online() {
        let _ = ui_tx
            .send(UiUpdate::Toast(
                wrapper_state.preview_playback_toast().to_string(),
            ))
            .await;
    }

    match amp.download_preview_bytes(&preview_url).await {
        Ok(bytes) => {
            let source = DecoderTrackSource {
                track_id: track.id.clone(),
                title: format!("{} [Preview]", track.title),
                artist: track.artist.clone(),
                album: track.album.clone(),
                start_pts_ms: 0,
                post_open_seek_ms: (seek_ms > 0).then_some(seek_ms),
                open_decoder: Box::new(move |tok| {
                    let dec =
                        FfmpegDecoder::open_reader(Cursor::new(bytes), Some("preview.m4a"), tok)
                            .map_err(|e| PlaybackError::AudioFailure(e.to_string()))?;
                    Ok(Box::new(dec) as Box<dyn AudioDecoder>)
                }),
            };
            spawn_interactive_worker(
                session_id,
                engine,
                source,
                ctrl,
                true,
                Some(track),
                done_tx.clone(),
            );
        }
        Err(e) => {
            *active_ctrl = None;
            let _ = ui_tx
                .send(UiUpdate::Toast(format!("Failed to download preview: {e}")))
                .await;
        }
    }
}

#[cfg(feature = "online")]
async fn warm_next_track_metadata_cache(
    amp: Arc<AmpClient<KeyringStore>>,
    storefront: String,
    next_track: QueueTrack,
    next_adam_id: String,
    cache_store: Option<Arc<XdgCacheStore>>,
) {
    let Some(store) = cache_store else {
        return;
    };
    // 1. 预热歌词 TTML 到磁盘缓存
    let _ = load_track_lyrics(&amp, &storefront, &next_adam_id, Some(&store)).await;

    // 2. 预热封面字节到磁盘缓存
    let art_url = match next_track.artwork_url {
        Some(url) if !url.trim().is_empty() => Some(url),
        _ => amp
            .fetch_catalog_song(&storefront, &next_adam_id)
            .await
            .ok()
            .and_then(|s| s.artwork_url),
    };
    if let Some(url) = art_url {
        let has_art = {
            let st = Arc::clone(&store);
            let u = url.clone();
            tokio::task::spawn_blocking(move || st.read_artwork(&u).is_some())
                .await
                .unwrap_or(false)
        };
        if !has_art && let Ok(bytes) = amp.download_bytes(&url).await {
            let st = Arc::clone(&store);
            let _ = tokio::task::spawn_blocking(move || st.write_artwork(&url, &bytes)).await;
        }
    }
}

#[cfg(feature = "online")]
fn playable_lyrics(xml: &str) -> Option<ParsedLyrics> {
    am_lyrics::parse_ttml(xml)
        .ok()
        .filter(|lyrics| !lyrics.is_empty())
}

/// Playback, prefetch and credits must agree on which TTML is usable. Keep legacy
/// unlocalized cache entries available offline, but never cache an empty document.
#[cfg(feature = "online")]
async fn load_track_lyrics(
    amp: &AmpClient<KeyringStore>,
    storefront: &str,
    track_id: &str,
    cache: Option<&Arc<XdgCacheStore>>,
) -> Result<(Option<Arc<ParsedLyrics>>, bool), AmpError> {
    let id = amp.resolve_catalog_song_id(track_id).await?;
    let language = am_core::active_language();
    let locale = match language {
        am_core::ResolvedLanguage::ZhCn => "zh-Hans-CN",
        am_core::ResolvedLanguage::En => "en-US",
    };
    let cache_key = format!("{storefront}-{locale}");
    let mut offline = None;
    if let Some(store) = cache {
        let store = Arc::clone(store);
        let (key, sf, id) = (cache_key.clone(), storefront.to_owned(), id.clone());
        let cached = tokio::task::spawn_blocking(move || {
            let read = |sf: &str| {
                store
                    .read_lyrics_ttml(sf, &id)
                    .as_deref()
                    .and_then(playable_lyrics)
            };
            read(&key)
                .map(|lyrics| (lyrics, true))
                .or_else(|| read(&sf).map(|lyrics| (lyrics, false)))
        })
        .await
        .ok()
        .flatten();
        match cached {
            Some((lyrics, true)) => return Ok((Some(Arc::new(lyrics)), false)),
            Some((lyrics, false)) => offline = Some(Arc::new(lyrics)),
            None => {}
        }
    }
    let result = amp
        .fetch_song_lyrics(storefront, &id, language, |xml| {
            playable_lyrics(xml).map(|lyrics| (xml.to_owned(), lyrics))
        })
        .await;
    let (xml, lyrics) = match result {
        Ok(Some(found)) => found,
        Ok(None) => return Ok((offline, false)),
        Err(e) if offline.is_some() && !e.is_auth_expired() => return Ok((offline, false)),
        Err(e) => return Err(e),
    };
    let updated = if let Some(store) = cache {
        let store = Arc::clone(store);
        tokio::task::spawn_blocking(move || store.write_lyrics_ttml(&cache_key, &id, &xml).is_ok())
            .await
            .unwrap_or(false)
    } else {
        false
    };
    Ok((Some(Arc::new(lyrics)), updated))
}

#[cfg(feature = "online")]
fn spawn_lyrics_task(
    session_id: u64,
    amp_lyrics: Arc<AmpClient<KeyringStore>>,
    sf_lyrics: String,
    tid_lyrics: String,
    cache_lyrics: Option<Arc<XdgCacheStore>>,
    ui_lyrics: async_channel::Sender<UiUpdate>,
) {
    tokio::spawn(async move {
        let (parsed, cache_updated) =
            match load_track_lyrics(&amp_lyrics, &sf_lyrics, &tid_lyrics, cache_lyrics.as_ref())
                .await
            {
                Ok(result) => result,
                Err(error) => {
                    if error.is_auth_expired() {
                        let _ = ui_lyrics
                            .send(UiUpdate::Toast(error.user_toast_message()))
                            .await;
                    } else if !matches!(error, AmpError::Auth(_) | AmpError::NotFound(_)) {
                        warn!(error = %error.user_toast_message(), "获取在线歌词失败");
                    }
                    (None, false)
                }
            };
        let _ = ui_lyrics
            .send(UiUpdate::LyricsLoaded {
                session_id,
                track_id: tid_lyrics,
                lyrics: parsed,
            })
            .await;
        if cache_updated {
            push_cache_summary(cache_lyrics.as_ref(), &ui_lyrics).await;
        }
    });
}

#[cfg(feature = "online")]
fn spawn_artwork_task(
    session_id: u64,
    amp: Arc<AmpClient<KeyringStore>>,
    sf_art: String,
    track: QueueTrack,
    cache_store: Option<Arc<XdgCacheStore>>,
    ui_art: async_channel::Sender<UiUpdate>,
    mpris_upd_tx: async_channel::Sender<MprisUpdate>,
) {
    let tid_art = track.id;
    tokio::spawn(async move {
        let resolved_url = match track.artwork_url {
            Some(url) if !url.trim().is_empty() => Some(url),
            _ => {
                let effective_id = if tid_art.chars().all(|c| c.is_ascii_digit()) {
                    tid_art.clone()
                } else {
                    amp.resolve_catalog_song_id(&tid_art)
                        .await
                        .unwrap_or_else(|_| tid_art.clone())
                };
                match amp.fetch_catalog_song(&sf_art, &effective_id).await {
                    Ok(song) => song.artwork_url,
                    Err(e) => {
                        warn!(track_id = %tid_art, catalog_id = %effective_id, error = %e, "补查曲目目录封面 URL 失败");
                        None
                    }
                }
            }
        };
        let Some(url) = resolved_url else {
            let _ = ui_art
                .send(UiUpdate::ArtworkCleared {
                    session_id,
                    track_id: tid_art,
                })
                .await;
            return;
        };

        let cached_art = if let Some(store) = cache_store.as_ref() {
            let st = Arc::clone(store);
            let u = url.clone();
            tokio::task::spawn_blocking(move || st.read_artwork(&u))
                .await
                .ok()
                .flatten()
        } else {
            None
        };

        let mut cache_updated = false;
        let mut downloaded_fresh = false;
        let mut resolved_art: Option<(Vec<u8>, Option<PathBuf>)> = if let Some((bytes, path)) =
            cached_art
        {
            Some((bytes, Some(path)))
        } else {
            match amp.download_bytes(&url).await {
                Ok(bytes) => {
                    downloaded_fresh = true;
                    let local_path = if let Some(store) = cache_store.as_ref() {
                        let st = Arc::clone(store);
                        let u = url.clone();
                        let b = bytes.clone();
                        match tokio::task::spawn_blocking(move || st.write_artwork(&u, &b)).await {
                            Ok(Ok(p)) => {
                                cache_updated = true;
                                Some(p)
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    Some((bytes, local_path))
                }
                Err(e) => {
                    warn!(track_id = %tid_art, error = %e, "封面下载失败");
                    None
                }
            }
        };

        let Some((mut bytes, mut local_path)) = resolved_art.take() else {
            let _ = ui_art
                .send(UiUpdate::ArtworkCleared {
                    session_id,
                    track_id: tid_art,
                })
                .await;
            return;
        };

        let bytes_for_palette = bytes.clone();
        let mut palette_res =
            tokio::task::spawn_blocking(move || extract_playback_artwork(&bytes_for_palette)).await;

        // 若命中磁盘缓存但文件损坏无法解码，丢弃坏缓存并发起一次网络重下刷新
        if !downloaded_fresh
            && !matches!(palette_res, Ok(Ok(_)))
            && let Ok(fresh_bytes) = amp.download_bytes(&url).await
        {
            let fresh_local = if let Some(store) = cache_store.as_ref() {
                let st = Arc::clone(store);
                let u = url.clone();
                let b = fresh_bytes.clone();
                match tokio::task::spawn_blocking(move || st.write_artwork(&u, &b)).await {
                    Ok(Ok(p)) => {
                        cache_updated = true;
                        Some(p)
                    }
                    _ => local_path,
                }
            } else {
                local_path
            };
            bytes = fresh_bytes.clone();
            local_path = fresh_local;
            palette_res =
                tokio::task::spawn_blocking(move || extract_playback_artwork(&fresh_bytes)).await;
        }

        let _ = mpris_upd_tx
            .send(MprisUpdate::TrackArtwork {
                track_id: tid_art.clone(),
                local_path,
                remote_url: Some(url),
            })
            .await;

        let (palette_pair, mesh) = match palette_res {
            Ok(Ok((pair, mesh))) => (pair, Some(mesh)),
            Ok(Err(e)) => {
                warn!(track_id = %tid_art, error = %e, "封面取色失败，回退默认色板但保留封面图渲染");
                (PalettePair::default(), None)
            }
            Err(e) => {
                warn!(track_id = %tid_art, error = %e, "封面取色任务异常，回退默认色板");
                (PalettePair::default(), None)
            }
        };

        let _ = ui_art
            .send(UiUpdate::ArtworkLoaded {
                session_id,
                track_id: tid_art,
                bytes,
                palette_pair,
                mesh,
            })
            .await;

        if cache_updated {
            push_cache_summary(cache_store.as_ref(), &ui_art).await;
        }
    });
}

#[cfg(feature = "online")]
async fn resolve_track_related(
    amp: &AmpClient<KeyringStore>,
    storefront: &str,
    track_id: &str,
    kind: SearchResultKind,
    title: &str,
    artist: &str,
) -> Result<String, AmpError> {
    let matches_title = |name: &str| name.trim().to_lowercase() == title.trim().to_lowercase();
    if let Ok(catalog_id) = amp.resolve_catalog_song_id(track_id).await
        && let Ok(song) = amp.fetch_catalog_song(storefront, &catalog_id).await
    {
        let related_id = match kind {
            SearchResultKind::Artist => match song.artists.as_slice() {
                [artist] => Some(artist.id.clone()),
                artists => artists
                    .iter()
                    .find(|artist| artist.name.as_deref().is_some_and(matches_title))
                    .map(|artist| artist.id.clone()),
            },
            SearchResultKind::Album => song.album_id,
            _ => None,
        };
        if let Some(related_id) = related_id {
            return Ok(related_id);
        }
    }

    let term = match kind {
        SearchResultKind::Album => format!("{title} {artist}"),
        _ => title.to_owned(),
    };
    let results = amp.search_catalog(storefront, &term, 10).await?;
    match kind {
        SearchResultKind::Artist => results
            .artists
            .into_iter()
            .find(|item| matches_title(&item.name))
            .map(|item| item.id),
        SearchResultKind::Album => results
            .albums
            .into_iter()
            .find(|item| {
                matches_title(&item.name)
                    && item.subtitle.trim().to_lowercase() == artist.trim().to_lowercase()
            })
            .map(|item| item.id),
        _ => None,
    }
    .ok_or_else(|| AmpError::NotFound(title.to_owned()))
}

#[cfg(feature = "online")]
const SEARCH_SECTIONS: [(SearchSection, ApiSection); 10] = [
    (SearchSection::Songs, ApiSection::Songs),
    (SearchSection::Albums, ApiSection::Albums),
    (SearchSection::Artists, ApiSection::Artists),
    (SearchSection::Playlists, ApiSection::Playlists),
    (SearchSection::Stations, ApiSection::Stations),
    (SearchSection::RadioEpisodes, ApiSection::RadioEpisodes),
    (SearchSection::RadioShows, ApiSection::RadioShows),
    (SearchSection::Curators, ApiSection::Curators),
    (SearchSection::Categories, ApiSection::Categories),
    (SearchSection::RecordLabels, ApiSection::RecordLabels),
];

#[cfg(feature = "online")]
fn api_search_section(section: SearchSection) -> Option<ApiSection> {
    SEARCH_SECTIONS
        .iter()
        .find(|(ui, _)| *ui == section)
        .map(|(_, api)| *api)
}

#[cfg(feature = "online")]
fn search_results_to_ui(
    results: CatalogSearchResults,
    preview_mode: bool,
    song_cache: &mut HashMap<String, QueueTrack>,
    kind_cache: &mut HashMap<String, SearchResultKind>,
) -> SearchPage {
    let mut out = Vec::new();
    for song in &results.songs {
        let q = QueueTrack::from_catalog_song(song);
        song_cache.insert(song.id.clone(), q);
        kind_cache.insert(song.id.clone(), SearchResultKind::Song);
        out.push(SearchResultItem {
            id: song.id.clone(),
            kind: SearchResultKind::Song,
            title: song.name.clone(),
            subtitle: format!("{} — {}", song.artist_name, song.album_name),
            artwork_url: song.artwork_url.clone(),
            audio_traits: song.audio_traits.clone(),
            duration_ms: Some(song.duration_ms),
            preview_only: preview_mode,
            track_row: Some(LibraryTrackRowMetadata {
                album: song.album_name.clone(),
                row_metadata: catalog_track_row_metadata(song),
            }),
        });
    }
    for artist in &results.artists {
        kind_cache.insert(artist.id.clone(), SearchResultKind::Artist);
        let subtitle = if artist.genre.trim().is_empty() {
            "Artist".to_string()
        } else {
            format!("Artist · {}", artist.genre)
        };
        out.push(SearchResultItem {
            id: artist.id.clone(),
            kind: SearchResultKind::Artist,
            title: artist.name.clone(),
            subtitle,
            artwork_url: artist.artwork_url.clone(),
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        });
    }
    for album in &results.albums {
        kind_cache.insert(album.id.clone(), SearchResultKind::Album);
        out.push(SearchResultItem {
            id: album.id.clone(),
            kind: SearchResultKind::Album,
            title: album.name.clone(),
            subtitle: format!("Album · {}", album.subtitle),
            artwork_url: album.artwork_url.clone(),
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        });
    }
    for playlist in &results.playlists {
        kind_cache.insert(playlist.id.clone(), SearchResultKind::Playlist);
        out.push(SearchResultItem {
            id: playlist.id.clone(),
            kind: SearchResultKind::Playlist,
            title: playlist.name.clone(),
            subtitle: format!("Playlist · {}", playlist.subtitle),
            artwork_url: playlist.artwork_url.clone(),
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        });
    }
    let top = results
        .top
        .into_iter()
        .filter_map(|(section, id)| {
            let kind = match section {
                ApiSection::Artists => SearchResultKind::Artist,
                ApiSection::Albums => SearchResultKind::Album,
                ApiSection::Songs => SearchResultKind::Song,
                ApiSection::Playlists => SearchResultKind::Playlist,
                _ => return None,
            };
            Some((kind, id))
        })
        .collect();
    let media = [
        (SearchSection::Stations, results.stations),
        (SearchSection::RadioEpisodes, results.radio_episodes),
        (SearchSection::RadioShows, results.radio_shows),
        (SearchSection::Curators, results.curators),
        (SearchSection::Categories, results.categories),
        (SearchSection::RecordLabels, results.record_labels),
    ]
    .into_iter()
    .filter(|(_, items)| !items.is_empty())
    .map(|(section, items)| {
        (
            section,
            items
                .into_iter()
                .map(|m| SearchMedia {
                    id: m.id,
                    title: m.title,
                    subtitle: m.subtitle,
                    artwork_url: m.artwork_url,
                    url: m.url,
                    playable: m.playable,
                    curator_id: m.curator_id,
                })
                .collect(),
        )
    })
    .collect();
    let next = SEARCH_SECTIONS
        .iter()
        .filter_map(|(ui, api)| results.next_offsets.get(api).map(|offset| (*ui, *offset)))
        .collect();
    SearchPage {
        items: out,
        top,
        media,
        next,
    }
}

#[cfg(feature = "online")]
fn catalog_track_row_metadata(song: &CatalogSong) -> TrackRowMetadata {
    TrackRowMetadata {
        artists: artist_links(&song.artists),
        album_id: song.album_id.clone(),
        library_id: song.library_id.clone(),
        explicit: song.is_explicit,
        release_year: song.release_year.clone(),
        track_number: song.track_number,
        audio_traits: song.audio_traits.clone(),
    }
}

#[cfg(feature = "online")]
fn artist_links(artists: &[am_api::amp::ArtistRef]) -> Vec<ArtistLink> {
    artists
        .iter()
        .map(|artist| ArtistLink {
            id: artist.id.clone(),
            name: artist.name.clone(),
            is_library: artist.is_library,
        })
        .collect()
}

#[cfg(feature = "online")]
fn catalog_song_to_track_list_item(
    idx: usize,
    t: &CatalogSong,
    current_track_id: Option<&str>,
) -> TrackListItem {
    let qt = QueueTrack::from_catalog_song(t);
    TrackListItem {
        track_id: t.id.clone(),
        title: t.name.clone(),
        artist: t.artist_name.clone(),
        album: t.album_name.clone(),
        duration_ms: t.duration_ms,
        codec: qt.codec_display(),
        sample_rate_hz: qt.estimated_rate_hz(),
        bit_depth: qt.estimated_bit_depth(),
        is_playing: false,
        is_current: current_track_id == Some(t.id.as_str()),
        artwork_url: t.artwork_url.clone(),
        queue_index: idx,
        is_autoplay: false,
        row_metadata: catalog_track_row_metadata(t),
    }
}

#[cfg(feature = "online")]
fn collection_to_ui(
    col: &am_api::amp::CatalogCollection,
    current_track_id: Option<&str>,
) -> CollectionViewModel {
    CollectionViewModel {
        id: col.id.clone(),
        title: col.name.clone(),
        subtitle: col.subtitle.clone(),
        description: col.description.clone(),
        can_edit: col.can_edit,
        can_delete: col.can_delete,
        catalog_id: col.catalog_id.clone(),
        is_favorite_songs: col.is_favorite_songs,
        artwork_url: col.artwork_url.clone(),
        album: col.album.as_ref().map(|album| AlbumDetailViewModel {
            artists: artist_links(&album.artists),
            complete_album_id: album
                .catalog_track_count
                .filter(|&count| count as usize > col.tracks.len())
                .and(album.catalog_id.clone()),
            genre: album.genre.clone(),
            year: album.year.clone(),
            artwork_color: album.artwork_color.clone(),
            in_library: album.in_library,
            release_date: album.release_date.clone(),
            track_count: album.track_count,
            copyright: album.copyright.clone(),
            audio_traits: album.audio_traits.clone(),
        }),
        tracks: col
            .tracks
            .iter()
            .enumerate()
            .map(|(idx, t)| catalog_song_to_track_list_item(idx, t, current_track_id))
            .collect(),
    }
}

#[cfg(feature = "online")]
fn artist_detail_to_ui(
    detail: &ArtistDetail,
    _preview_mode: bool,
    current_track_id: Option<&str>,
) -> ArtistDetailViewModel {
    ArtistDetailViewModel {
        id: detail.id.clone(),
        catalog_id: detail.catalog_id.clone(),
        name: detail.name.clone(),
        genre: detail.genre.clone(),
        artwork_url: detail.artwork_url.clone(),
        artwork_focal_y_permille: detail.artwork_focal_y_permille,
        biography: detail.biography.clone(),
        latest_release: detail.latest_release.as_ref().map(|release| {
            ArtistLatestReleaseViewModel {
                album: collection_summary_to_search_item(
                    &release.album,
                    Some(SearchResultKind::Album),
                ),
                release_date: release.release_date.clone(),
                track_count: release.track_count,
                in_library: release.in_library,
                is_explicit: release.album.is_explicit,
            }
        }),
        library_albums: detail
            .library_albums
            .iter()
            .map(|alb| collection_summary_to_search_item(alb, Some(SearchResultKind::Album)))
            .collect(),
        top_songs: detail
            .top_songs
            .iter()
            .enumerate()
            .map(|(idx, t)| catalog_song_to_track_list_item(idx, t, current_track_id))
            .collect(),
        catalog_albums: detail
            .catalog_albums
            .iter()
            .map(|alb| collection_summary_to_search_item(alb, Some(SearchResultKind::Album)))
            .collect(),
        singles: detail
            .singles
            .iter()
            .map(|alb| collection_summary_to_search_item(alb, Some(SearchResultKind::Album)))
            .collect(),
        appears_on: detail
            .appears_on
            .iter()
            .map(|alb| collection_summary_to_search_item(alb, Some(SearchResultKind::Album)))
            .collect(),
    }
}

#[cfg(feature = "online")]
async fn sync_wrapper_credentials_if_needed(
    amp: &AmpClient<KeyringStore>,
    wrapper: Option<&WrapperClient>,
    wrapper_online: bool,
    force_refresh_from_wrapper: bool,
) {
    sync_wrapper_credentials_with_store(amp, wrapper, wrapper_online, force_refresh_from_wrapper)
        .await;
}

#[cfg(feature = "online")]
async fn sync_wrapper_credentials_with_store<S: am_api::auth::SecretStorage>(
    amp: &AmpClient<S>,
    wrapper: Option<&WrapperClient>,
    wrapper_online: bool,
    force_refresh_from_wrapper: bool,
) {
    if !wrapper_online {
        return;
    }
    let Some(client) = wrapper else {
        return;
    };
    let amp_reauth_required = matches!(
        amp.auth().session_state().await,
        AuthSessionState::ReauthRequired { .. }
    );
    let needs_sync = force_refresh_from_wrapper
        || amp_reauth_required
        || matches!(amp.auth().media_user_token().await, Ok(None));
    if needs_sync
        && let Ok(creds) = client.credentials().await
        && let Err(e) = amp
            .auth()
            .import_media_user_token(creds.music_user_token)
            .await
    {
        warn!(error = %e, "自动同步 Wrapper v2 media-user-token 至 keyring 失败");
    }
}

#[cfg(feature = "online")]
async fn probe_auth_status(
    amp: &AmpClient<KeyringStore>,
    device_id: &str,
    wrapper_online: bool,
) -> (AuthStatus, Option<String>) {
    let has_dev = amp.auth().developer_token(false).await.is_ok();
    let session_state = amp.auth().session_state().await;

    match amp.auth().media_user_token().await {
        Ok(Some(_)) => match amp.fetch_account_status().await {
            Ok(acc) => {
                let st = AuthStatus {
                    storefront: Some(acc.storefront.clone()),
                    subscription_active: Some(acc.subscription_active),
                    has_developer_token: has_dev,
                    has_media_user_token: true,
                    token_state: AuthTokenState::Ready,
                    preview_only: !wrapper_online,
                    device_id_preview: device_id.to_string(),
                    status_summary: format!(
                        "{} · {}",
                        acc.storefront.to_ascii_uppercase(),
                        if acc.subscription_active {
                            "Active Subscription"
                        } else {
                            "No Subscription"
                        }
                    ),
                };
                (st, Some(acc.storefront))
            }
            Err(e) => {
                let reauth = matches!(
                    amp.auth().session_state().await,
                    AuthSessionState::ReauthRequired { .. }
                );
                let st = AuthStatus {
                    storefront: None,
                    subscription_active: None,
                    has_developer_token: has_dev,
                    has_media_user_token: !reauth,
                    token_state: if reauth {
                        AuthTokenState::ReauthRequired {
                            reason: e.to_string(),
                        }
                    } else {
                        AuthTokenState::Ready
                    },
                    preview_only: !wrapper_online,
                    device_id_preview: device_id.to_string(),
                    status_summary: format!("Account check error: {e}"),
                };
                (st, None)
            }
        },
        Ok(None) => (
            AuthStatus {
                storefront: None,
                subscription_active: None,
                has_developer_token: has_dev,
                has_media_user_token: false,
                token_state: match session_state {
                    AuthSessionState::ReauthRequired { reason } => {
                        AuthTokenState::ReauthRequired { reason }
                    }
                    AuthSessionState::Ready => AuthTokenState::Unconfigured,
                },
                preview_only: !wrapper_online,
                device_id_preview: device_id.to_string(),
                status_summary: if has_dev {
                    "Not signed in (Preview-only mode)".to_string()
                } else {
                    "Developer token unavailable".to_string()
                },
            },
            None,
        ),
        Err(e) => (
            AuthStatus {
                storefront: None,
                subscription_active: None,
                has_developer_token: has_dev,
                has_media_user_token: false,
                token_state: AuthTokenState::ReauthRequired {
                    reason: e.to_string(),
                },
                preview_only: !wrapper_online,
                device_id_preview: device_id.to_string(),
                status_summary: e.to_string(),
            },
            None,
        ),
    }
}

#[cfg(feature = "online")]
fn classify_wrapper_session(
    session: Option<&am_api::wrapper::WrapperSessionStatus>,
) -> (WrapperHealthState, bool, bool, Option<String>, &'static str) {
    match session {
        Some(s) if s.is_two_factor_pending() => (
            WrapperHealthState::Unauthenticated,
            false,
            true,
            s.challenge_id.clone(),
            "Online — 2FA verification required",
        ),
        Some(s) if s.is_authenticated() => (
            WrapperHealthState::Online,
            true,
            false,
            None,
            "Online — Authenticated",
        ),
        Some(s) if s.is_session_expired() => (
            WrapperHealthState::SessionExpired,
            false,
            false,
            None,
            "Online — Session expired",
        ),
        Some(_) | None => (
            WrapperHealthState::Unauthenticated,
            false,
            false,
            None,
            "Online — Not signed in",
        ),
    }
}

#[cfg(feature = "online")]
const WRAPPER_SESSION_PROBE_MAX_ATTEMPTS: usize = 2;
#[cfg(feature = "online")]
const WRAPPER_SESSION_PROBE_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(feature = "online")]
const WRAPPER_SESSION_RESTORE_TIMEOUT: Duration = Duration::from_secs(20);
#[cfg(feature = "online")]
const WRAPPER_SESSION_PROBE_RETRY_DELAY: Duration = Duration::from_millis(250);

#[cfg(feature = "online")]
fn is_transient_wrapper_session_error(err: &am_api::wrapper::WrapperError) -> bool {
    matches!(
        err,
        am_api::wrapper::WrapperError::WorkerBusy
            | am_api::wrapper::WrapperError::Http(_)
            | am_api::wrapper::WrapperError::ApiStatus {
                status: 500..=599,
                ..
            }
    )
}

#[cfg(feature = "online")]
async fn attempt_wrapper_session_restore(
    client: &WrapperClient,
    raw_url: &str,
    info: &am_api::wrapper::WrapperInfo,
    restore_timeout: Duration,
) -> (WrapperHealth, bool) {
    match tokio::time::timeout(
        restore_timeout,
        client.restore_session(WrapperPriority::P0Realtime),
    )
    .await
    {
        Ok(Ok(())) => {
            info!("Wrapper v2 磁盘缓存会话已自动恢复 ({raw_url})");
            (
                WrapperHealth {
                    url: raw_url.to_string(),
                    state: WrapperHealthState::Online,
                    session_authenticated: true,
                    version: Some(info.version.clone()),
                    protocol_version: Some(info.protocol_version),
                    profile: info.profile.clone(),
                    detail: "Online — Authenticated".to_string(),
                    two_factor_active: false,
                    challenge_id: None,
                },
                true,
            )
        }
        Ok(Err(err)) if err.is_no_cached_session() => {
            info!("Wrapper v2 无磁盘缓存会话 ({raw_url}): {err}");
            (
                WrapperHealth {
                    url: raw_url.to_string(),
                    state: WrapperHealthState::Unauthenticated,
                    session_authenticated: false,
                    version: Some(info.version.clone()),
                    protocol_version: Some(info.protocol_version),
                    profile: info.profile.clone(),
                    detail: "Online — Not signed in".to_string(),
                    two_factor_active: false,
                    challenge_id: None,
                },
                false,
            )
        }
        Ok(Err(err)) if err.is_auth_or_session_expired() => {
            warn!("Wrapper v2 磁盘缓存会话已过期 ({raw_url}): {err}");
            (
                WrapperHealth {
                    url: raw_url.to_string(),
                    state: WrapperHealthState::SessionExpired,
                    session_authenticated: false,
                    version: Some(info.version.clone()),
                    protocol_version: Some(info.protocol_version),
                    profile: info.profile.clone(),
                    detail: "Online — Session expired".to_string(),
                    two_factor_active: false,
                    challenge_id: None,
                },
                false,
            )
        }
        Ok(Err(err)) => {
            warn!("Wrapper v2 会话恢复遇瞬态/服务端错误（不误判为未登录）({raw_url}): {err}");
            (
                WrapperHealth {
                    url: raw_url.to_string(),
                    state: WrapperHealthState::Error,
                    session_authenticated: false,
                    version: Some(info.version.clone()),
                    protocol_version: Some(info.protocol_version),
                    profile: info.profile.clone(),
                    detail: format!("Session restore busy/error ({err})"),
                    two_factor_active: false,
                    challenge_id: None,
                },
                false,
            )
        }
        Err(_) => {
            let secs = restore_timeout.as_secs();
            warn!("Wrapper v2 会话恢复超时 {secs}s（不误判为未登录）({raw_url})");
            (
                WrapperHealth {
                    url: raw_url.to_string(),
                    state: WrapperHealthState::Error,
                    session_authenticated: false,
                    version: Some(info.version.clone()),
                    protocol_version: Some(info.protocol_version),
                    profile: info.profile.clone(),
                    detail: format!("Session restore timed out after {secs}s"),
                    two_factor_active: false,
                    challenge_id: None,
                },
                false,
            )
        }
    }
}

#[cfg(feature = "online")]
#[cfg_attr(not(test), allow(dead_code))]
async fn probe_wrapper_health(
    http: Option<&HttpClient>,
    raw_url: &str,
    client_slot: &mut Option<WrapperClient>,
) -> WrapperHealth {
    probe_wrapper_health_with_restore(http, raw_url, client_slot, true)
        .await
        .0
}

#[cfg(feature = "online")]
async fn probe_wrapper_health_with_restore(
    http: Option<&HttpClient>,
    raw_url: &str,
    client_slot: &mut Option<WrapperClient>,
    auto_restore: bool,
) -> (WrapperHealth, bool) {
    probe_wrapper_health_with_timeouts(
        http,
        raw_url,
        client_slot,
        auto_restore,
        WRAPPER_SESSION_PROBE_ATTEMPT_TIMEOUT,
        WRAPPER_SESSION_RESTORE_TIMEOUT,
    )
    .await
}

#[cfg(feature = "online")]
async fn probe_wrapper_health_with_timeouts(
    http: Option<&HttpClient>,
    raw_url: &str,
    client_slot: &mut Option<WrapperClient>,
    auto_restore: bool,
    session_timeout: Duration,
    restore_timeout: Duration,
) -> (WrapperHealth, bool) {
    let Some(http_client) = http else {
        return (
            WrapperHealth {
                url: raw_url.to_string(),
                state: WrapperHealthState::Error,
                detail: "HTTP client unavailable".to_string(),
                ..WrapperHealth::default()
            },
            false,
        );
    };
    if let Err(e) = validate_wrapper_loopback_url(raw_url) {
        return (
            WrapperHealth {
                url: raw_url.to_string(),
                state: WrapperHealthState::Error,
                detail: e.to_string(),
                ..WrapperHealth::default()
            },
            false,
        );
    }

    let existing_matches = client_slot.as_ref().is_some_and(|existing| {
        am_api::wrapper::validate_loopback_url(raw_url)
            .map(|parsed| existing.base_url() == &parsed)
            .unwrap_or(false)
    });
    let client = if existing_matches {
        client_slot.as_ref().expect("checked").clone()
    } else {
        match WrapperClient::new(raw_url, http_client.clone()) {
            Ok(c) => {
                *client_slot = Some(c.clone());
                c
            }
            Err(e) => {
                return (
                    WrapperHealth {
                        url: raw_url.to_string(),
                        state: WrapperHealthState::Error,
                        detail: e.to_string(),
                        ..WrapperHealth::default()
                    },
                    false,
                );
            }
        }
    };

    if let Err(e) = client.health().await {
        info!("Wrapper v2 未连接 ({raw_url}): {e}");
        return (
            WrapperHealth {
                url: raw_url.to_string(),
                state: WrapperHealthState::Offline,
                detail: format!("Offline ({e})"),
                ..WrapperHealth::default()
            },
            false,
        );
    }

    match client.info().await {
        Ok(info) => {
            let mut last_err = String::new();
            let mut session_ok = None;
            for attempt in 0..WRAPPER_SESSION_PROBE_MAX_ATTEMPTS {
                match tokio::time::timeout(
                    session_timeout,
                    client.session_status(WrapperPriority::P0Realtime),
                )
                .await
                {
                    Ok(Ok(session)) => {
                        session_ok = Some(session);
                        break;
                    }
                    Ok(Err(e)) => {
                        let transient = is_transient_wrapper_session_error(&e);
                        last_err = e.to_string();
                        if !transient || attempt + 1 >= WRAPPER_SESSION_PROBE_MAX_ATTEMPTS {
                            break;
                        }
                        tokio::time::sleep(WRAPPER_SESSION_PROBE_RETRY_DELAY).await;
                    }
                    Err(_) => {
                        // 单次探测已等待完整超时窗口，不再立即二次重试以免撞上仍在持锁的 C++ worker (503 worker_busy)
                        last_err = format!("timed out after {}s", session_timeout.as_secs());
                        break;
                    }
                }
            }
            match session_ok {
                Some(session) => {
                    let (state, session_authenticated, two_factor_active, challenge_id, detail) =
                        classify_wrapper_session(Some(&session));
                    if auto_restore
                        && !two_factor_active
                        && matches!(
                            state,
                            WrapperHealthState::Unauthenticated
                                | WrapperHealthState::SessionExpired
                        )
                    {
                        return attempt_wrapper_session_restore(
                            &client,
                            raw_url,
                            &info,
                            restore_timeout,
                        )
                        .await;
                    }
                    (
                        WrapperHealth {
                            url: raw_url.to_string(),
                            state,
                            session_authenticated,
                            version: Some(info.version),
                            protocol_version: Some(info.protocol_version),
                            profile: info.profile,
                            detail: detail.to_string(),
                            two_factor_active,
                            challenge_id,
                        },
                        false,
                    )
                }
                None => {
                    warn!("Wrapper v2 会话状态探测瞬态失败（不误判为未登录）: {last_err}");
                    (
                        WrapperHealth {
                            url: raw_url.to_string(),
                            state: WrapperHealthState::Error,
                            session_authenticated: false,
                            version: Some(info.version),
                            protocol_version: Some(info.protocol_version),
                            profile: info.profile,
                            detail: format!("Session probe busy/error ({last_err})"),
                            two_factor_active: false,
                            challenge_id: None,
                        },
                        false,
                    )
                }
            }
        }
        Err(e) => (
            WrapperHealth {
                url: raw_url.to_string(),
                state: WrapperHealthState::Incompatible,
                detail: e.to_string(),
                ..WrapperHealth::default()
            },
            false,
        ),
    }
}

#[cfg(all(test, feature = "online"))]
mod wrapper_state_tests {
    use super::*;
    use am_api::wrapper::WrapperSessionStatus;

    #[test]
    fn classifies_wrapper_sessions_into_distinct_health_states() {
        let logged_out = WrapperSessionStatus {
            authenticated: false,
            state: Some("logged_out".to_string()),
            challenge_id: None,
        };
        let (state, authed, two_fa, ch, detail) = classify_wrapper_session(Some(&logged_out));
        assert_eq!(state, WrapperHealthState::Unauthenticated);
        assert!(!authed);
        assert!(!two_fa);
        assert!(ch.is_none());
        assert_eq!(detail, "Online — Not signed in");
        assert!(state.preview_playback_toast().contains("not signed in"));
        assert!(
            state
                .no_preview_url_toast()
                .contains("sign in to Wrapper v2")
        );

        let expired = WrapperSessionStatus {
            authenticated: false,
            state: Some("expired".to_string()),
            challenge_id: None,
        };
        let (state, authed, _, _, detail) = classify_wrapper_session(Some(&expired));
        assert_eq!(state, WrapperHealthState::SessionExpired);
        assert!(!authed);
        assert_eq!(detail, "Online — Session expired");
        assert!(state.preview_playback_toast().contains("not signed in"));

        let two_factor = WrapperSessionStatus {
            authenticated: false,
            state: Some("two_factor".to_string()),
            challenge_id: Some("ch-42".to_string()),
        };
        let (state, authed, two_fa, ch, detail) = classify_wrapper_session(Some(&two_factor));
        assert_eq!(state, WrapperHealthState::Unauthenticated);
        assert!(!authed);
        assert!(two_fa);
        assert_eq!(ch.as_deref(), Some("ch-42"));
        assert_eq!(detail, "Online — 2FA verification required");

        let authenticated = WrapperSessionStatus {
            authenticated: true,
            state: Some("authenticated".to_string()),
            challenge_id: None,
        };
        let (state, authed, two_fa, _, detail) = classify_wrapper_session(Some(&authenticated));
        assert_eq!(state, WrapperHealthState::Online);
        assert!(authed);
        assert!(!two_fa);
        assert_eq!(detail, "Online — Authenticated");

        let (state, authed, _, _, detail) = classify_wrapper_session(None);
        assert_eq!(state, WrapperHealthState::Unauthenticated);
        assert!(!authed);
        assert_eq!(detail, "Online — Not signed in");
    }

    #[test]
    fn transient_wrapper_session_probe_retry_classification_is_bounded() {
        use am_api::wrapper::WrapperError;

        assert_eq!(WRAPPER_SESSION_PROBE_MAX_ATTEMPTS, 2);
        assert!(is_transient_wrapper_session_error(
            &WrapperError::WorkerBusy
        ));
        assert!(is_transient_wrapper_session_error(
            &WrapperError::ApiStatus {
                status: 503,
                body: "busy".to_string(),
            }
        ));
        assert!(!is_transient_wrapper_session_error(
            &WrapperError::ApiStatus {
                status: 401,
                body: "unauthorized".to_string(),
            }
        ));
        assert!(!is_transient_wrapper_session_error(&WrapperError::Parse(
            "bad json".to_string()
        )));
        assert!(!is_transient_wrapper_session_error(
            &WrapperError::NonLoopbackUrl("http://example.com".to_string())
        ));
        assert!(WRAPPER_SESSION_PROBE_ATTEMPT_TIMEOUT >= Duration::from_secs(15));
    }

    async fn spawn_mock_wrapper_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, String) -> (u16, String, Duration) + Send + Sync + 'static,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock wrapper");
        let addr = listener.local_addr().expect("mock wrapper addr");
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_string();
                    let path = parts.next().unwrap_or("/").to_string();
                    let (status, body, delay) = handler(method, path);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let reason = match status {
                        200 => "OK",
                        403 => "Forbidden",
                        404 => "Not Found",
                        502 => "Bad Gateway",
                        503 => "Service Unavailable",
                        _ => "Error",
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), task)
    }

    const MOCK_INFO_JSON: &str = r#"{"version":"1.0.1","protocol_version":1,"context_format":"temari","decryption":"client_side","profile":"apple-music-1109-x86_64","architecture":"x86_64"}"#;

    #[tokio::test]
    async fn probe_wrapper_health_auto_restores_logged_out_and_expired_sessions() {
        for initial_state in ["logged_out", "expired"] {
            let restore_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let restore_calls_c = Arc::clone(&restore_calls);
            let initial_state = initial_state.to_string();
            let (base_url, server) = spawn_mock_wrapper_server(move |method, path| {
                match (method.as_str(), path.as_str()) {
                    ("GET", "/health") => (
                        200,
                        r#"{"status":"ok","version":"1.0.1"}"#.to_string(),
                        Duration::ZERO,
                    ),
                    ("GET", "/info") => (200, MOCK_INFO_JSON.to_string(), Duration::ZERO),
                    ("GET", "/session") => (
                        200,
                        format!(r#"{{"operations":0,"state":"{initial_state}","storefront":""}}"#),
                        Duration::ZERO,
                    ),
                    ("POST", "/session/restore") => {
                        restore_calls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        (
                            200,
                            r#"{"operations":0,"state":"authenticated","storefront":"us"}"#
                                .to_string(),
                            Duration::ZERO,
                        )
                    }
                    _ => (
                        404,
                        r#"{"error":{"code":"not_found"}}"#.to_string(),
                        Duration::ZERO,
                    ),
                }
            })
            .await;

            let http = default_http_client().expect("http");
            let mut slot = None;
            let (health, restored) =
                probe_wrapper_health_with_restore(Some(&http), &base_url, &mut slot, true).await;
            server.abort();

            assert!(restored);
            assert_eq!(health.state, WrapperHealthState::Online);
            assert!(health.session_authenticated);
            assert_eq!(health.detail, "Online — Authenticated");
            assert_eq!(
                restore_calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "must invoke POST /session/restore exactly once"
            );
        }
    }

    #[tokio::test]
    async fn probe_wrapper_health_classifies_restore_404_403_502_503_and_timeout() {
        let cases: &[(&str, u16, &str, Duration, Duration, WrapperHealthState)] = &[
            (
                "404 no_cached_session",
                404,
                r#"{"error":{"code":"no_cached_session","retryable":false,"restart_required":false}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::Unauthenticated,
            ),
            (
                "403 session_expired",
                403,
                r#"{"error":{"code":"session_expired","retryable":false,"restart_required":false}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::SessionExpired,
            ),
            (
                "403 authentication_required",
                403,
                r#"{"error":{"code":"authentication_required","retryable":false,"restart_required":false}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::SessionExpired,
            ),
            (
                "502 session_validation_failed",
                502,
                r#"{"error":{"code":"session_validation_failed","retryable":false,"restart_required":true}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::Error,
            ),
            (
                "503 worker_busy",
                503,
                r#"{"error":{"code":"worker_busy","retryable":true,"restart_required":false}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::Error,
            ),
            (
                "restore timeout",
                200,
                r#"{"state":"authenticated"}"#,
                Duration::from_millis(600),
                Duration::from_millis(120),
                WrapperHealthState::Error,
            ),
        ];

        let http = default_http_client().expect("http");
        for &(label, status, body, delay, restore_timeout, expected_state) in cases {
            let body_owned = body.to_string();
            let (base_url, server) = spawn_mock_wrapper_server(move |method, path| {
                match (method.as_str(), path.as_str()) {
                    ("GET", "/health") => (
                        200,
                        r#"{"status":"ok","version":"1.0.1"}"#.to_string(),
                        Duration::ZERO,
                    ),
                    ("GET", "/info") => (200, MOCK_INFO_JSON.to_string(), Duration::ZERO),
                    ("GET", "/session") => (
                        200,
                        r#"{"operations":0,"state":"logged_out","storefront":""}"#.to_string(),
                        Duration::ZERO,
                    ),
                    ("POST", "/session/restore") => (status, body_owned.clone(), delay),
                    _ => (
                        404,
                        r#"{"error":{"code":"not_found"}}"#.to_string(),
                        Duration::ZERO,
                    ),
                }
            })
            .await;

            let mut slot = None;
            let (health, restored) = probe_wrapper_health_with_timeouts(
                Some(&http),
                &base_url,
                &mut slot,
                true,
                WRAPPER_SESSION_PROBE_ATTEMPT_TIMEOUT,
                restore_timeout,
            )
            .await;
            server.abort();

            assert!(!restored, "case `{label}` must not report restored=true");
            assert_eq!(
                health.state, expected_state,
                "case `{label}` expected {expected_state:?}, got {:?} ({})",
                health.state, health.detail
            );
            assert!(!health.session_authenticated, "case `{label}`");
        }
    }

    #[tokio::test]
    async fn probe_wrapper_health_tolerates_slow_cold_session_recovery_over_4s() {
        let session_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let session_calls_c = Arc::clone(&session_calls);
        let (base_url, server) = spawn_mock_wrapper_server(move |method, path| {
            match (method.as_str(), path.as_str()) {
                ("GET", "/health") => (
                    200,
                    r#"{"status":"ok","version":"1.0.1"}"#.to_string(),
                    Duration::ZERO,
                ),
                ("GET", "/info") => (200, MOCK_INFO_JSON.to_string(), Duration::ZERO),
                ("GET", "/session") => {
                    session_calls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    // 模拟冷 worker session.recovered 超过旧 4s 阈值（4.3s）
                    (
                        200,
                        r#"{"operations":0,"state":"authenticated","storefront":"us"}"#.to_string(),
                        Duration::from_millis(4_300),
                    )
                }
                _ => (
                    404,
                    r#"{"error":{"code":"not_found"}}"#.to_string(),
                    Duration::ZERO,
                ),
            }
        })
        .await;

        let http = default_http_client().expect("http");
        let mut slot = None;
        let health = probe_wrapper_health(Some(&http), &base_url, &mut slot).await;
        server.abort();

        assert_eq!(health.state, WrapperHealthState::Online);
        assert!(health.session_authenticated);
        assert_eq!(
            session_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "slow >4s cold recovery must succeed on first attempt without premature retry"
        );
    }

    #[tokio::test]
    async fn sync_wrapper_credentials_refreshes_on_reauth_required_and_force_refresh() {
        use am_api::auth::{AuthCallError, AuthError, SecretStorage, SecretString};
        use tokio::sync::Mutex;

        struct MemStore {
            slot: Mutex<Option<SecretString>>,
        }
        impl SecretStorage for MemStore {
            async fn save_media_user_token(&self, token: &SecretString) -> Result<(), AuthError> {
                *self.slot.lock().await = Some(token.clone());
                Ok(())
            }
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(self.slot.lock().await.clone())
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                *self.slot.lock().await = None;
                Ok(())
            }
        }

        let (base_url, server) =
            spawn_mock_wrapper_server(|method, path| match (method.as_str(), path.as_str()) {
                ("GET", "/session/credentials") => (
                    200,
                    r#"{"dev_token":"dev_fresh","music_user_token":"mut_fresh_from_wrapper"}"#
                        .to_string(),
                    Duration::ZERO,
                ),
                _ => (404, "{}".to_string(), Duration::ZERO),
            })
            .await;

        let http = default_http_client().expect("http");
        let wrapper = WrapperClient::new(&base_url, http.clone()).expect("wrapper");
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            "http://127.0.0.1:1/",
            Some("override_dev_tok".to_string()),
            None,
        ));
        let store = Arc::new(MemStore {
            slot: Mutex::new(Some(SecretString::new("stale_mut_tok".to_string()))),
        });
        let auth = Arc::new(AuthSessionManager::new(dev, Arc::clone(&store)));
        let amp = AmpClient::new(http, Arc::clone(&auth));

        // 1. 触发 ReauthRequired 状态
        let _ = auth
            .execute_with_auth_recovery::<(), &str, _, _>(false, true, |_dev, _mut_tok| async {
                Err(AuthCallError::Unauthorized {
                    status: 401,
                    detail: "expired".to_string(),
                })
            })
            .await;
        assert!(matches!(
            auth.session_state().await,
            AuthSessionState::ReauthRequired { .. }
        ));

        // 2. AMP 处于 ReauthRequired 时，即使 force_refresh=false 也必须同步覆盖并恢复 Ready
        sync_wrapper_credentials_with_store(&amp, Some(&wrapper), true, false).await;
        assert_eq!(auth.session_state().await, AuthSessionState::Ready);
        assert_eq!(
            store
                .slot
                .lock()
                .await
                .as_ref()
                .map(|s| s.expose().to_string())
                .as_deref(),
            Some("mut_fresh_from_wrapper")
        );

        // 3. 当 store 内已有旧 token，force_refresh=true（刚完成登录/恢复）也必须覆盖为最新 token
        *store.slot.lock().await = Some(SecretString::new("older_token".to_string()));
        sync_wrapper_credentials_with_store(&amp, Some(&wrapper), true, true).await;
        assert_eq!(
            store
                .slot
                .lock()
                .await
                .as_ref()
                .map(|s| s.expose().to_string())
                .as_deref(),
            Some("mut_fresh_from_wrapper")
        );

        server.abort();
    }
}

#[cfg(all(test, feature = "online"))]
mod live_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "需要本地回环已登录的 Wrapper v2 1.0.1 服务与实时网络"]
    async fn live_fetches_track_artwork_palette_and_word_lyrics() {
        let cfg = HesperConfig::default();
        let http = default_http_client().expect("http client");
        let wrapper = WrapperClient::new(&cfg.wrapper_url, http.clone()).expect("wrapper url");
        let health = wrapper.health().await.expect("wrapper health");
        assert_eq!(health.status, "ok");

        let dev = Arc::new(DeveloperTokenProvider::from_config(http.clone(), &cfg));
        let keyring = Arc::new(KeyringStore::new());
        let auth = Arc::new(AuthSessionManager::new(dev, keyring));
        let amp = AmpClient::new(http, auth);

        sync_wrapper_credentials_if_needed(&amp, Some(&wrapper), true, false).await;
        let acc = amp.fetch_account_status().await.expect("account status");
        assert!(!acc.storefront.is_empty());

        let track_id = "1800580288";
        let song = amp
            .fetch_catalog_song(&acc.storefront, track_id)
            .await
            .expect("catalog song");
        let artwork_url = song.artwork_url.expect("song artwork_url");
        let artwork_bytes = amp
            .download_bytes(&artwork_url)
            .await
            .expect("artwork bytes");
        assert!(!artwork_bytes.is_empty());

        let pair = am_ui::extract_palette_pair_from_image_bytes(&artwork_bytes)
            .expect("palette extraction from artwork");
        assert!(pair.dark.is_dark && !pair.light.is_dark);
        assert_ne!(pair.dark.surface_tint, pair.light.surface_tint);

        let gbytes = glib::Bytes::from_owned(artwork_bytes.clone());
        let tex = gdk::Texture::from_bytes(&gbytes).expect("gdk::Texture::from_bytes");
        assert!(tex.width() > 0 && tex.height() > 0);

        let ttml = amp
            .fetch_song_lyrics_ttml(&acc.storefront, track_id)
            .await
            .expect("lyrics request")
            .expect("syllable-lyrics TTML");
        let parsed = am_lyrics::parse_ttml(&ttml).expect("parse word-level TTML");
        assert_eq!(parsed.timing_mode, am_lyrics::LyricsTimingMode::Word);
        assert!(!parsed.lines.is_empty());
        assert!(parsed.lines.iter().any(|l| !l.syllables.is_empty()));

        println!(
            "[live artwork+lyrics] track_id={} storefront={} artwork_bytes={} texture={}x{} timing={:?} lines={}",
            track_id,
            acc.storefront,
            artwork_bytes.len(),
            tex.width(),
            tex.height(),
            parsed.timing_mode,
            parsed.lines.len()
        );
    }
}

#[cfg(test)]
mod lyric_loading_tests {
    use super::*;

    #[test]
    fn pending_artwork_and_lyrics_survive_resume_and_seek_but_not_reselection() {
        let mut ui = UiBridgeState::default();
        ui.select_track(1, "i.song", false);
        ui.select_track(2, "i.song", true);
        ui.select_track(3, "i.song", true);
        assert!(ui.accepts_visuals(1, "i.song"));
        assert!(!ui.accepts_visuals(1, "i.other"));
        ui.select_track(4, "i.other", false);
        assert!(!ui.accepts_visuals(1, "i.song"));
        ui.select_track(5, "i.song", false);
        assert!(!ui.accepts_visuals(1, "i.song"));
        assert!(ui.accepts_visuals(5, "i.song"));
    }

    #[cfg(feature = "online")]
    #[test]
    fn unusable_documents_cannot_mask_line_lyrics() {
        for xml in ["<tt>", "<tt/>", "<tt><body><p> </p></body></tt>"] {
            assert!(playable_lyrics(xml).is_none());
        }
        assert!(playable_lyrics("<tt><body><p>line</p></body></tt>").is_some());
    }
}

#[cfg(test)]
mod track_credit_tests {
    use super::*;

    #[test]
    fn fallback_never_substitutes_an_unrelated_playing_track() {
        let snapshot = PlaybackSnapshot {
            current_track: Some(TrackMetadata {
                track_id: "123".into(),
                title: "Playing song".into(),
                artist: "Playing artist".into(),
                album: "Playing album".into(),
                codec: "FLAC".into(),
                sample_rate_hz: 44_100,
                bit_depth: 16,
                channels: 2,
                duration_ms: 90_000,
            }),
            ..Default::default()
        };
        let other = basic_track_credits("456", None, &snapshot);
        assert_eq!(other.title, "456");
        assert!(other.artist.is_empty() && other.album.is_empty());
        let playing = basic_track_credits("123", None, &snapshot);
        assert_eq!(playing.title, "Playing song");
        assert_eq!(playing.artist, "Playing artist");
        assert!(playing.groups.is_empty());
    }
}

#[cfg(test)]
mod queue_reorder_snapshot_tests {
    use super::{
        PlaybackQueueEngine, QueueEntryOrigin, QueueTrack, SessionTrack, apply_queue_move,
        queue_reorder_snapshot_matches,
    };

    fn track(id: &str) -> QueueTrack {
        QueueTrack::from_session(SessionTrack {
            id: id.into(),
            title: id.into(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            artwork_url: None,
            audio_traits: vec![],
            origin: QueueEntryOrigin::Manual,
        })
    }

    #[test]
    fn stale_drop_cannot_reorder_or_promote_an_autoplay_entry() {
        let mut queue = PlaybackQueueEngine::default();
        queue.replace_queue(vec![track("playing"), track("one"), track("two")], Some(0));
        queue.extend_autoplay([track("auto")]);
        let mut expected = vec![
            (0, "playing".into()),
            (1, "one".into()),
            (2, "two".into()),
            (3, "auto".into()),
        ];
        // Autoplay can append a recommendation while all drag indices remain valid.
        queue.extend_autoplay([track("new")]);

        assert!(!apply_queue_move(&mut queue, &expected, 2, 1, false));
        assert_eq!(queue.queue()[1].id, "one");
        assert_eq!(queue.queue()[2].id, "two");
        assert!(!apply_queue_move(&mut queue, &expected, 3, 3, true));
        assert_eq!(queue.origin_at(3), QueueEntryOrigin::Autoplay);

        expected.push((4, "new".into()));
        assert!(!apply_queue_move(&mut queue, &expected, 0, 1, false));
        assert!(apply_queue_move(&mut queue, &expected, 3, 3, true));
        assert_eq!(queue.origin_at(3), QueueEntryOrigin::Manual);
        assert!(apply_queue_move(&mut queue, &expected, 2, 1, false));
        assert_eq!(queue.queue()[1].id, "two");
        assert_eq!(queue.queue()[2].id, "one");
    }

    #[test]
    fn accepts_the_unchanged_queue_including_duplicate_tracks() {
        let snapshot = vec![(1, "one".into()), (2, "one".into()), (3, "two".into())];
        assert!(queue_reorder_snapshot_matches(
            &snapshot,
            [(1, "one"), (2, "one"), (3, "two")]
        ));
    }

    #[test]
    fn rejects_queue_changes_before_the_ui_consumes_a_refresh() {
        let snapshot = vec![(1, "one".into()), (2, "two".into())];
        for actual in [
            vec![(1, "two"), (2, "one")],
            vec![(1, "one")],
            vec![(1, "one"), (2, "two"), (3, "three")],
            vec![(2, "one"), (3, "two")],
        ] {
            assert!(!queue_reorder_snapshot_matches(&snapshot, actual));
        }
    }
}
