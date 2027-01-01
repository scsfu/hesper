use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use am_api::amp::{
    AmpClient, ArtistDetail, BrowseCategory, BrowseCategoryTarget, CatalogCollectionKind,
    CatalogCollectionSummary, CatalogSearchResults, CatalogSong, DiscoveryItem, DiscoveryItemKind,
    DiscoveryShelf, HomePageData, NewPageData, RadioPageData, SearchLandingData,
    SearchSection as ApiSection,
};
use am_api::auth::KeyringStore;
use am_core::{PlaybackQueueEngine, QueueSource, RepeatMode};
use am_ui::{
    AlbumDetailViewModel, ArtistDetailViewModel, ArtistLatestReleaseViewModel, ArtistLink,
    BrowseCategoryTargetUi, BrowseCategoryViewModel, CollectionViewModel, DiscoveryCardItem,
    DiscoveryCardKind, DiscoveryShelfViewModel, GenreChipViewModel, HomePageViewModel,
    LibraryTrackRowMetadata, NewPageViewModel, RadioPageViewModel, SearchLandingViewModel,
    SearchMedia, SearchPage, SearchResultItem, SearchResultKind, SearchSection, SidebarPage,
    TrackListItem, TrackRowMetadata,
};

use super::cache::{DiscoveryCache, LIBRARY_CACHE_TTL};
use super::types::{
    AutoplayFetchOutcome, DiscoverySenders, HomeFetchOutcome, NewFetchOutcome, QueueTrack,
    RadioFetchOutcome, SearchLandingOutcome, StationContinuationOutcome, UiUpdate,
};

#[cfg(feature = "online")]
const AUTOPLAY_PREFILL_THRESHOLD: usize = 3;

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
pub(super) fn maybe_spawn_autoplay_prefill(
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
    if am_core::is_live_track_id(&seed.id) {
        *play_flag_slot = false;
        return false;
    }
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
pub(super) fn maybe_spawn_station_continuation(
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
pub(super) fn spawn_new_fetch(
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
pub(super) async fn spawn_discovery_for_page_if_needed(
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
    storefront: &str,
    song_cache: &mut HashMap<String, QueueTrack>,
    search_kinds: &mut HashMap<String, SearchResultKind>,
    lib_kinds: &mut HashMap<String, SearchResultKind>,
) -> DiscoveryCardItem {
    if let Some(ref song) = item.song {
        song_cache.insert(song.id.clone(), QueueTrack::from_catalog_song(song));
    }
    let kind = match &item.kind {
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
        DiscoveryItemKind::RadioEpisode(url) => DiscoveryCardKind::RadioEpisode(
            am_api::amp::station_link(storefront, &item.id, url.as_deref()),
        ),
        DiscoveryItemKind::Browse(target) => DiscoveryCardKind::Browse(browse_target_to_ui(target)),
        DiscoveryItemKind::RadioLink(url) => DiscoveryCardKind::AppleMusic(url.clone()),
        DiscoveryItemKind::Station
        | DiscoveryItemKind::LiveStation
        | DiscoveryItemKind::RadioEpisodeStream => DiscoveryCardKind::Station,
    };
    DiscoveryCardItem {
        badge: item.badge.clone(),
        station_url: item.station_url.clone(),
        id: if matches!(
            item.kind,
            DiscoveryItemKind::LiveStation | DiscoveryItemKind::RadioEpisodeStream
        ) {
            am_core::live_track_id(&item.id)
        } else {
            item.id.clone()
        },
        kind,
        title: item.title.clone(),
        subtitle: match &item.kind {
            DiscoveryItemKind::LiveStation
                if item.subtitle.is_empty() || item.subtitle == "LIVE" =>
            {
                "Live Radio".to_owned()
            }
            DiscoveryItemKind::LiveStation => {
                format!("{} · {}", am_core::tr("Live Radio"), item.subtitle)
            }
            DiscoveryItemKind::RadioEpisode(_) | DiscoveryItemKind::RadioEpisodeStream
                if item.subtitle.is_empty() =>
            {
                "Radio Episodes".to_owned()
            }
            DiscoveryItemKind::Browse(
                BrowseCategoryTarget::RadioShow(_) | BrowseCategoryTarget::Curator(_),
            ) if item.subtitle.is_empty() => "Radio Shows".to_owned(),
            _ => item.subtitle.clone(),
        },
        artwork_url: item.artwork_url.clone(),
        is_library: item.is_library,
        has_portrait_artwork: item.has_portrait_artwork,
        has_wide_artwork: item.has_wide_artwork,
    }
}

#[cfg(feature = "online")]
pub(super) fn discovery_shelf_to_ui(
    shelf: &DiscoveryShelf,
    storefront: &str,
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
            .map(|it| discovery_item_to_ui(it, storefront, song_cache, search_kinds, lib_kinds))
            .collect(),
    }
}

#[cfg(feature = "online")]
pub(super) fn home_data_to_ui(
    data: &HomePageData,
    signed_in: bool,
    storefront: &str,
    song_cache: &mut HashMap<String, QueueTrack>,
    search_kinds: &mut HashMap<String, SearchResultKind>,
    lib_kinds: &mut HashMap<String, SearchResultKind>,
) -> HomePageViewModel {
    let shelves: Vec<DiscoveryShelfViewModel> = data
        .shelves
        .iter()
        .map(|s| discovery_shelf_to_ui(s, storefront, song_cache, search_kinds, lib_kinds))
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
        badge: None,
        station_url: None,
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
pub(super) fn new_data_to_ui(
    data: &NewPageData,
    selected_genre_id: Option<String>,
    storefront: &str,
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
        .map(|s| discovery_shelf_to_ui(s, storefront, song_cache, search_kinds, lib_kinds))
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
pub(super) fn radio_data_to_ui(
    data: &RadioPageData,
    signed_in: bool,
    storefront: &str,
    song_cache: &mut HashMap<String, QueueTrack>,
    search_kinds: &mut HashMap<String, SearchResultKind>,
    lib_kinds: &mut HashMap<String, SearchResultKind>,
) -> RadioPageViewModel {
    let shelves: Vec<DiscoveryShelfViewModel> = data
        .shelves
        .iter()
        .map(|s| discovery_shelf_to_ui(s, storefront, song_cache, search_kinds, lib_kinds))
        .collect();
    let count = shelves.len();
    RadioPageViewModel {
        signed_in,
        shelves,
        status_message: am_core::format_count(am_core::CountUnit::Shelves, count),
    }
}

#[cfg(feature = "online")]
fn browse_target_to_ui(target: &BrowseCategoryTarget) -> BrowseCategoryTargetUi {
    match target {
        BrowseCategoryTarget::Room(id) => BrowseCategoryTargetUi::Room(id.clone()),
        BrowseCategoryTarget::RadioShow(id) => BrowseCategoryTargetUi::RadioShow(id.clone()),
        BrowseCategoryTarget::Curator(id) => BrowseCategoryTargetUi::Curator(id.clone()),
        BrowseCategoryTarget::Grouping(id) => BrowseCategoryTargetUi::Grouping(id.clone()),
        BrowseCategoryTarget::Charts { genre_id } => BrowseCategoryTargetUi::Charts {
            genre_id: genre_id.clone(),
        },
    }
}

#[cfg(feature = "online")]
fn browse_category_to_ui(cat: &BrowseCategory) -> BrowseCategoryViewModel {
    BrowseCategoryViewModel {
        id: cat.id.clone(),
        name: cat.name.clone(),
        artwork_url: cat.artwork_url.clone(),
        bg_color: cat.bg_color.clone(),
        target: browse_target_to_ui(&cat.target),
    }
}

#[cfg(feature = "online")]
pub(super) fn search_landing_to_ui(data: &SearchLandingData) -> SearchLandingViewModel {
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
pub(super) fn collection_summary_to_search_item(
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
pub(super) fn api_search_section(section: SearchSection) -> Option<ApiSection> {
    SEARCH_SECTIONS
        .iter()
        .find(|(ui, _)| *ui == section)
        .map(|(_, api)| *api)
}

#[cfg(feature = "online")]
pub(super) fn search_results_to_ui(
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
    let in_library = results
        .in_library
        .into_iter()
        .filter_map(|((section, id), saved)| {
            let (ui, _) = SEARCH_SECTIONS.iter().find(|(_, api)| *api == section)?;
            Some(((ui.kind()?, id), saved))
        })
        .collect();
    let top = results
        .top
        .into_iter()
        .filter_map(|(section, id)| {
            let (ui, _) = SEARCH_SECTIONS.iter().find(|(_, api)| *api == section)?;
            (ui.kind().is_some()
                || matches!(ui, SearchSection::Stations | SearchSection::RadioEpisodes))
            .then_some((*ui, id))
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
                    id: if m.is_stream {
                        am_core::live_track_id(&m.id)
                    } else {
                        m.id
                    },
                    title: m.title,
                    subtitle: m.subtitle,
                    artwork_url: m.artwork_url,
                    url: m.url,
                    playable: m.playable,
                    browse_target: m.browse_target.as_ref().map(browse_target_to_ui),
                })
                .collect(),
        )
    })
    .collect();
    let next = SEARCH_SECTIONS
        .iter()
        .filter_map(|(ui, api)| results.next_offsets.get(api).map(|offset| (*ui, *offset)))
        .collect();
    let section_order = results
        .section_order
        .into_iter()
        .filter_map(|section| {
            if section == ApiSection::Top {
                return Some(SearchSection::Top);
            }
            SEARCH_SECTIONS
                .iter()
                .find(|(_, api)| *api == section)
                .map(|(ui, _)| *ui)
        })
        .collect();
    SearchPage {
        section_order,
        items: out,
        in_library,
        top,
        media,
        next,
    }
}

#[cfg(feature = "online")]
pub(super) fn catalog_track_row_metadata(song: &CatalogSong) -> TrackRowMetadata {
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
pub(super) fn catalog_song_to_track_list_item(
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
pub(super) fn collection_to_ui(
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
            motion_artwork_url: album.motion_artwork_url.clone(),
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
pub(super) fn artist_detail_to_ui(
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
        motion_artwork_url: detail.motion_artwork_url.clone(),
        logo_url: detail.logo_url.clone(),
        avatar_only: detail.avatar_only,
        artwork_focal_y_permille: detail.artwork_focal_y_permille,
        motion_focal_y_permille: detail.motion_focal_y_permille,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radio_cards_keep_station_queue_ids_separate_from_live_and_web_destinations() {
        let card = |kind| {
            discovery_item_to_ui(
                &DiscoveryItem {
                    badge: None,
                    station_url: None,
                    id: "ra.demo".into(),
                    kind,
                    title: "Example".into(),
                    subtitle: String::new(),
                    artwork_url: None,
                    has_portrait_artwork: false,
                    has_wide_artwork: false,
                    song: None,
                    is_library: false,
                },
                "cn",
                &mut HashMap::new(),
                &mut HashMap::new(),
                &mut HashMap::new(),
            )
        };
        let station = card(DiscoveryItemKind::Station);
        assert_eq!(station.kind, DiscoveryCardKind::Station);
        assert_eq!(station.id, "ra.demo");
        let live = card(DiscoveryItemKind::LiveStation);
        assert_eq!(live.kind, DiscoveryCardKind::Station);
        assert_eq!(am_core::live_station_id(&live.id), Some("ra.demo"));
        let replay = card(DiscoveryItemKind::RadioEpisodeStream);
        assert_eq!(replay.kind, DiscoveryCardKind::Station);
        assert_eq!(am_core::live_station_id(&replay.id), Some("ra.demo"));
        assert_eq!(replay.subtitle, "Radio Episodes");
        let url = "https://music.apple.com/us/station/demo/ra.demo";
        let episode = card(DiscoveryItemKind::RadioEpisode(Some(url.into())));
        assert_eq!(
            episode.kind,
            DiscoveryCardKind::RadioEpisode(Some(url.into()))
        );
        assert_eq!(
            card(DiscoveryItemKind::RadioEpisode(None)).kind,
            DiscoveryCardKind::RadioEpisode(Some(
                "https://music.apple.com/cn/station/ra.demo".into()
            ))
        );
        let room = card(DiscoveryItemKind::Browse(BrowseCategoryTarget::Room(
            "123".into(),
        )));
        assert_eq!(
            room.kind,
            DiscoveryCardKind::Browse(BrowseCategoryTargetUi::Room("123".into()))
        );
    }
}
