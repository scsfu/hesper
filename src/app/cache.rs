use std::collections::HashMap;
#[cfg(feature = "online")]
use std::collections::HashSet;
use std::sync::Arc;
#[cfg(feature = "online")]
use std::time::Duration;
use std::time::Instant;

#[cfg(all(test, feature = "online"))]
use am_api::amp::default_http_client;
#[cfg(feature = "online")]
use am_api::amp::{
    AmpClient, AmpError, ArtistDetail, CatalogCollectionKind, CatalogSong, RatingResourceKind,
    SongRating,
};
#[cfg(feature = "online")]
use am_api::auth::KeyringStore;
#[cfg(all(test, feature = "online"))]
use am_api::auth::{AuthSessionManager, DeveloperTokenProvider};
#[cfg(all(test, feature = "online"))]
use am_core::HesperConfig;
#[cfg(feature = "online")]
use am_core::PlaybackQueueEngine;
use am_core::{XdgCacheStore, format_human_size};
use am_ui::{HesperWindow, SearchResultItem, SearchResultKind, SidebarPlaylistItem};
#[cfg(feature = "online")]
use am_ui::{
    HomePageViewModel, LibraryTab, LibraryTrackRowMetadata, LibraryViewModel, NewPageViewModel,
    RadioPageViewModel, SearchLandingViewModel, SidebarPage,
};
#[cfg(all(test, feature = "online"))]
use gtk4 as gtk;

#[cfg(feature = "online")]
use super::artwork::ArtworkSources;
#[cfg(all(test, feature = "online"))]
use super::artwork::spawn_artwork_thumbnail_task;
#[cfg(feature = "online")]
use super::discovery_ui::{
    artist_detail_to_ui, catalog_track_row_metadata, collection_summary_to_search_item,
    collection_to_ui,
};
#[cfg(feature = "online")]
use super::playback::resolve_track_related;
#[cfg(feature = "online")]
use super::types::{
    BackendAction, CollectionContextOp, DetailFetchOutcome, DetailProgress, DetailProgressState,
    DetailTarget, LibraryFetchOutcome, LibraryFetchResultData, QueueTrack, SidebarPlaylistsOutcome,
};
use super::types::{UiBridgeState, UiUpdate};

#[cfg(feature = "online")]
pub(super) const LIBRARY_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(super) struct DetailExtras {
    favorites: Vec<(String, bool)>,
    pub(super) artist_favorite: Option<bool>,
    collection_favorite: Option<(String, bool)>,
}

impl DetailExtras {
    pub(super) fn install(&self, win: &HesperWindow, state: &UiBridgeState) {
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
    artwork_sources: &ArtworkSources,
    signed_in: bool,
    prefetch: bool,
    progress_tx: Option<&tokio::sync::mpsc::Sender<DetailFetchOutcome>>,
    progress_sequence: u64,
) -> Result<ReadyDetail, AmpError> {
    let mut progress = DetailProgressState::default();
    let data = fetch_detail_data(
        amp,
        storefront,
        key,
        favorite_id,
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
            if (prefetch || !progress.first_event_sent) && artwork_sources.store.is_some() {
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
pub(super) fn infer_collection_kind_from_id(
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
pub(super) fn spawn_collection_context_fetch(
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
pub(super) fn spawn_add_songs_to_playlist(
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
pub(super) fn collection_playlist_track_ids(
    collection: &am_api::amp::CatalogCollection,
) -> Vec<String> {
    collection
        .tracks
        .iter()
        .map(|track| track.library_id.as_deref().unwrap_or(&track.id).to_owned())
        .collect()
}

#[cfg(feature = "online")]
pub(super) fn spawn_create_playlist(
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

#[cfg(feature = "online")]
pub(super) struct CachedEntry<T> {
    pub(super) value: T,
    pub(super) fetched_at: Instant,
    pub(super) signed_in: bool,
    pub(super) genre_id: Option<String>,
}

#[cfg(feature = "online")]
#[derive(Default)]
pub(super) struct DiscoveryCache {
    pub(super) home_cache: Option<CachedEntry<HomePageViewModel>>,
    pub(super) home_in_flight: bool,
    pub(super) home_seq: u64,
    pub(super) new_cache: Option<CachedEntry<NewPageViewModel>>,
    pub(super) new_in_flight: bool,
    pub(super) new_seq: u64,
    pub(super) radio_cache: Option<CachedEntry<RadioPageViewModel>>,
    pub(super) radio_in_flight: bool,
    pub(super) radio_seq: u64,
    pub(super) search_landing_cache: Option<CachedEntry<SearchLandingViewModel>>,
    pub(super) search_landing_in_flight: bool,
    pub(super) search_landing_seq: u64,
    pub(super) drilldown_seq: u64,
    pub(super) new_top_songs: Vec<QueueTrack>,
    pub(super) drilldown_top_songs: Vec<QueueTrack>,
    pub(super) drilldown_title: String,
    pending_auth_refresh: bool,
}

#[cfg(feature = "online")]
impl DiscoveryCache {
    pub(super) fn invalidate_for_auth(&mut self) {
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

    pub(super) fn take_pending_auth_refresh(&mut self) -> bool {
        let was = self.pending_auth_refresh;
        self.pending_auth_refresh = false;
        was
    }
}

#[cfg(feature = "online")]
const DETAIL_CACHE_TTL: Duration = Duration::from_secs(420);
#[cfg(feature = "online")]
pub(super) const DETAIL_CACHE_MAX_AGE: Duration = Duration::from_secs(1800);
#[cfg(feature = "online")]
const DETAIL_CACHE_CAPACITY: usize = 48;

#[cfg(feature = "online")]
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum DetailKey {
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
pub(super) enum DetailData {
    Collection(Arc<am_api::amp::CatalogCollection>),
    Artist(Arc<ArtistDetail>),
    EmptyFavorites,
}

#[cfg(feature = "online")]
#[derive(Clone)]
pub(super) struct ReadyDetail {
    pub(super) data: DetailData,
    pub(super) extras: Arc<DetailExtras>,
    complete: bool,
    pub(super) streamed: bool,
    pub(super) progress_rows_sent: usize,
}

#[cfg(feature = "online")]
pub(super) struct CachedDetail {
    pub(super) ready: ReadyDetail,
    pub(super) fetched_at: Instant,
    last_used: u64,
}

#[cfg(feature = "online")]
pub(super) struct DetailLoad {
    pub(super) sequence: u64,
    prefetch: bool,
    // A click can arrive after a hover prefetch has already published the
    // artist's core, while latest release and favorite status are pending.
    pub(super) artist_preview: Option<ReadyDetail>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(feature = "online")]
impl OnlineLibraryCache {
    pub(super) fn detail_key(&self, target: DetailTarget) -> DetailKey {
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
    pub(super) fn get_detail_swr(&mut self, key: &DetailKey) -> Option<(ReadyDetail, bool)> {
        if let Some(load) = self.detail_in_flight.get_mut(key)
            && let Some(preview) = &load.artist_preview
        {
            load.prefetch = false;
            return Some((preview.clone(), false));
        }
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

    pub(super) fn refresh_detail(
        &mut self,
        amp: &Arc<AmpClient<KeyringStore>>,
        storefront: &str,
        key: DetailKey,
        tx: &tokio::sync::mpsc::Sender<DetailFetchOutcome>,
    ) {
        self.fetch_detail_with_cache(amp, storefront, key, false, true, tx);
    }

    pub(super) fn cache_detail(&mut self, key: &DetailKey, ready: &ReadyDetail) {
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

    pub(super) fn collection(&self, id: &str) -> Option<&am_api::amp::CatalogCollection> {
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

    pub(super) fn artist(&self, id: &str) -> Option<&ArtistDetail> {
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

    pub(super) fn remember_visible_detail(&mut self, data: &DetailData, complete: bool) {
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

    pub(super) fn cancel_detail(&mut self, key: &DetailKey) {
        self.details.remove(key);
        if let Some(load) = self.detail_in_flight.remove(key) {
            load.task.abort();
        }
    }

    pub(super) fn apply_playlist_edit(&mut self, id: &str, name: &str, description: &str) {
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

    pub(super) fn update_album_membership(
        &mut self,
        album_id: &str,
        in_library: bool,
    ) -> HashSet<String> {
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
            DetailData::Artist(artist) => artist
                .latest_release
                .as_ref()
                .is_none_or(|release| !ids.contains(&release.album.id)),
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

    pub(super) fn reconcile_album_membership(&self, data: &mut DetailData, fetch_sequence: u64) {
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

    pub(super) fn prune_album_membership_writes(&mut self) {
        let oldest_fetch = self
            .detail_in_flight
            .values()
            .map(|load| load.sequence)
            .min();
        self.album_membership_writes.retain(|_, (written_at, _)| {
            oldest_fetch.is_some_and(|sequence| sequence <= *written_at)
        });
    }

    pub(super) fn refresh_playlist_detail(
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

    pub(super) fn fetch_detail(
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
        let artwork_sources = Arc::clone(&self.artwork_sources);
        let signed_in = self.detail_signed_in;
        let artist = matches!(
            key,
            DetailKey::Artist(_)
                | DetailKey::LibraryArtist(_)
                | DetailKey::Related {
                    kind: SearchResultKind::Artist,
                    ..
                }
        );
        let publish_progress = !force_refresh && (!prefetch || artist);
        let task = tokio::spawn(async move {
            let result = fetch_ready_detail(
                &amp,
                &storefront,
                &requested,
                favorite_id,
                &artwork_sources,
                signed_in,
                prefetch,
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
                artist_preview: None,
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

    pub(super) fn prefetch_selected_artist(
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

    #[test]
    fn empty_playlist_is_published_only_after_pagination_finishes() {
        let DetailData::Collection(playlist) = playlist_detail() else {
            unreachable!()
        };
        let key = DetailKey::Collection {
            id: playlist.id.clone(),
            kind: CatalogCollectionKind::Playlist,
            library: true,
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let mut progress = DetailProgressState::default();
        send_collection_progress(&tx, &key, 1, &playlist, 0, &mut progress, false);
        assert!(rx.is_empty());
        send_collection_progress(&tx, &key, 1, &playlist, 0, &mut progress, true);
        assert!(rx.try_recv().unwrap().progress.unwrap().initial);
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
                artist_preview: None,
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
    fn artist_cache_tracks_membership_only_for_the_latest_release() {
        let mut cache = OnlineLibraryCache::default();
        let key = DetailKey::Artist("123".into());
        let artist = am_api::amp::parse_catalog_artist_detail_json(
            &r#"{"data":[{"id":"123","views":{
                "latest-release":{"data":[{"id":"42","attributes":{"name":"Latest"}}]},
                "full-albums":{"data":[{"id":"41","attributes":{"name":"Older"}}]}
            }}]}"#
                .parse()
                .unwrap(),
            "123",
        )
        .unwrap();
        let ready = ReadyDetail {
            data: DetailData::Artist(Arc::new(artist)),
            ..ready_detail(true)
        };
        cache.cache_detail(&key, &ready);
        cache.remember_visible_detail(&ready.data, true);
        cache.update_album_membership("41", true);
        assert!(cache.details.contains_key(&key));
        cache.update_album_membership("42", true);
        assert!(!cache.details.contains_key(&key));
        let artist = cache.artist("123").unwrap();
        assert!(artist.latest_release.as_ref().unwrap().in_library);
    }

    #[tokio::test]
    async fn artist_preview_survives_a_busy_channel_and_a_click_after_hover() {
        let mut cache = OnlineLibraryCache::default();
        let key = DetailKey::Artist("504189".into());
        let artist = am_api::amp::parse_catalog_artist_detail_json(
            &r#"{"data":[{"id":"504189","attributes":{"name":"Karajan"}}]}"#
                .parse()
                .unwrap(),
            "504189",
        )
        .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let permit = tx.reserve().await.unwrap();
        let mut progress = DetailProgressState::default();
        send_artist_progress(&tx, &key, 1, &artist, &mut progress);
        assert!(progress.first_event_sent);
        drop(permit);
        drop(tx);
        let preview = rx.recv().await.unwrap().result.unwrap();
        cache.detail_in_flight.insert(
            key.clone(),
            DetailLoad {
                sequence: 1,
                prefetch: true,
                artist_preview: Some(preview),
                task: tokio::spawn(std::future::pending()),
            },
        );
        let (ready, stale) = cache.get_detail_swr(&key).unwrap();
        assert!(matches!(ready.data, DetailData::Artist(a) if *a == artist));
        assert!(!ready.complete && !stale);
        assert!(!cache.detail_in_flight[&key].prefetch);
        assert!(!cache.details.contains_key(&key));
        cache.cancel_detail(&key);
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
    complete: bool,
) {
    debug_assert!(page_start <= collection.tracks.len());
    // An empty first page can still have a next cursor. Keep the loading
    // state until the first track arrives or the playlist is confirmed empty.
    if !complete
        && collection.kind == CatalogCollectionKind::Playlist
        && collection.tracks.is_empty()
    {
        return;
    }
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
    let outcome = DetailFetchOutcome {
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
    };
    match tx.try_send(outcome) {
        Ok(()) => {}
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
        Err(tokio::sync::mpsc::error::TrySendError::Full(outcome)) => {
            // This is the only preview. Don't drop it behind a burst of
            // collection pages. The receiver checks the load sequence.
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = tx.send(outcome).await;
            });
        }
    }
    progress.first_event_sent = true;
}

#[cfg(feature = "online")]
async fn fetch_detail_data(
    amp: &AmpClient<KeyringStore>,
    storefront: &str,
    key: &DetailKey,
    favorite_id: Option<String>,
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
            amp.fetch_artist_detail_progressive(storefront, None, Some(id), |detail| {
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
pub(super) async fn publish_detail(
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
    // The initial artist payload already contains all playable top songs.
    // Make them addressable while library and favorite metadata is pending.
    if ready.complete || matches!(data, DetailData::Artist(_)) {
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
pub(super) struct ArtistTopSongsPage {
    pub(super) artist_id: String,
    pub(super) request: u64,
    pub(super) name: String,
    pub(super) tracks: Vec<CatalogSong>,
    pub(super) next: Option<String>,
}

#[derive(Default)]
#[cfg_attr(not(feature = "online"), allow(dead_code))]
pub(super) struct OnlineLibraryCache {
    pub(super) pages: [LibraryPageState; 6],
    pub(super) collection_kinds: HashMap<String, SearchResultKind>,
    pub(super) artist_catalog_ids: HashMap<String, Option<String>>,
    #[cfg(feature = "online")]
    pub(super) library_artist_request: u64,
    #[cfg(feature = "online")]
    pub(super) pending_artist_prefetch: Option<String>,
    #[cfg(feature = "online")]
    pub(super) library_artist_load: Option<tokio::task::JoinHandle<()>>,
    #[cfg(feature = "online")]
    pub(super) library_artist_play: Option<tokio::task::JoinHandle<()>>,
    #[cfg(feature = "online")]
    pub(super) library_artist_play_request: u64,
    #[cfg(feature = "online")]
    pub(super) artist_top_songs: Option<ArtistTopSongsPage>,
    #[cfg(feature = "online")]
    pub(super) artist_top_songs_load: Option<tokio::task::JoinHandle<()>>,
    pub(super) sidebar_playlists: Vec<SidebarPlaylistItem>,
    pub(super) favorite_playlist_id: Option<String>,
    pub(super) sidebar_loaded_once: bool,
    pub(super) sidebar_in_flight: bool,
    pub(super) sidebar_seq: u64,
    #[cfg(feature = "online")]
    pub(super) details: HashMap<DetailKey, CachedDetail>,
    #[cfg(feature = "online")]
    pub(super) artwork_sources: Arc<ArtworkSources>,
    #[cfg(feature = "online")]
    pub(super) detail_signed_in: bool,
    #[cfg(feature = "online")]
    pub(super) visible_details: Vec<DetailData>,
    #[cfg(feature = "online")]
    pub(super) complete_visible_collections: HashSet<String>,
    #[cfg(feature = "online")]
    pub(super) playlist_removals_pending: HashSet<String>,
    #[cfg(feature = "online")]
    pub(super) active_detail: Option<(DetailKey, u64, SidebarPage)>,
    #[cfg(feature = "online")]
    pub(super) detail_in_flight: HashMap<DetailKey, DetailLoad>,
    #[cfg(feature = "online")]
    pub(super) detail_sequence: u64,
    #[cfg(feature = "online")]
    pub(super) album_membership_writes: HashMap<String, (u64, bool)>,
    #[cfg(feature = "online")]
    pub(super) discovery: DiscoveryCache,
}

impl OnlineLibraryCache {
    #[cfg(feature = "online")]
    pub(super) fn clear_user_caches(&mut self) {
        for page in &mut self.pages {
            page.reset_all();
        }
        self.collection_kinds.clear();
        self.artist_catalog_ids.clear();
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
pub(super) struct LibraryPageState {
    pub(super) items: Vec<SearchResultItem>,
    pub(super) next_offset: u32,
    total: Option<u64>,
    pub(super) has_more: bool,
    pub(super) loaded_once: bool,
    pub(super) in_flight: bool,
    pub(super) failed_reset: Option<bool>,
    pub(super) last_fetched_at: Option<Instant>,
    pub(super) request_seq: u64,
}

impl LibraryPageState {
    #[cfg(feature = "online")]
    pub(super) fn reset_keep_in_flight(&mut self) {
        self.items.clear();
        self.next_offset = 0;
        self.total = None;
        self.has_more = false;
    }

    #[cfg(feature = "online")]
    pub(super) fn invalidate(&mut self) {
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
    pub(super) fn is_fresh(&self, ttl: Duration) -> bool {
        self.loaded_once && self.last_fetched_at.is_some_and(|t| t.elapsed() < ttl)
    }

    #[cfg(feature = "online")]
    pub(super) fn append_page(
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
    pub(super) fn to_view_model(&self, tab: LibraryTab, signed_in: bool) -> LibraryViewModel {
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
pub(super) fn spawn_library_tab_fetch(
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
pub(super) fn spawn_library_prefetch_all(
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
pub(super) fn spawn_sidebar_playlists_fetch(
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
pub(super) fn library_tab_index(tab: LibraryTab) -> usize {
    tab.index()
}

pub(super) async fn push_cache_summary(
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
