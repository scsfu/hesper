//! Hesper GTK4 + libadwaita 桌面总装入口：Tokio ↔ GLib `async-channel` ↔ PipeWire RT 三域闭环。

use std::collections::HashMap;
#[cfg(feature = "online")]
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::{AdwDialogExt, AlertDialogExt};
#[cfg(feature = "online")]
use am_api::amp::{
    AmpClient, AmpError, CatalogCollectionKind, DiscoveryItem, DiscoveryItemKind, DiscoveryShelf,
    RatingResourceKind, SongRating, default_http_client,
};
#[cfg(feature = "online")]
use am_api::auth::{
    AuthSessionManager, DeveloperTokenProvider, KeyringStore,
    parse_media_user_token_from_netscape_cookies, validate_media_user_token,
};
#[cfg(feature = "online")]
use am_api::stream::{
    PrefetchCoordinator, ResolvedOnlineTrackPlan, resolve_online_track_plan_with_priority,
};
#[cfg(feature = "online")]
use am_api::wrapper::{LoginOutcome, TwoFactorChallengeHandle, WrapperClient, WrapperPriority};
use am_audio::{
    AudioDecoder, DecoderTrackSource, FfmpegDecoder, InteractiveTrackControl, LocalPlaybackEngine,
    TrackEndReason,
};
use am_core::{
    AudioClockReader, HesperConfig, OutputRouteMode, PlaybackCommand, PlaybackError, PlaybackEvent,
    PlaybackQueueEngine, PlaybackSession, PlaybackState, QueueAdvance, QueueSource,
    RemoveQueueOutcome, XdgCacheStore, format_human_size,
};
#[cfg(not(feature = "online"))]
use am_ui::LibraryViewModel;
#[cfg(feature = "online")]
use am_ui::{
    BrowseCategoryTargetUi, BrowseDrilldownViewModel, EntityRatingKind, WrapperHealth,
    WrapperHealthState,
};
use am_ui::{
    DiscoveryCardKind, HesperWindow, HomePageViewModel, LibraryTab, NewPageViewModel, OffsetState,
    RadioPageViewModel, SearchLandingViewModel, SearchResultKind, SidebarPage,
    TrackMenuCapabilities, UiAction, present_hires_guide_dialog, validate_wrapper_loopback_url,
};
use gtk4 as gtk;
use gtk4::{gdk, glib, prelude::*};
use libadwaita as adw;
use tracing::warn;

use crate::idle_inhibit::WaylandIdleInhibitor;
use crate::mpris::MprisUpdate;

mod artwork;
#[cfg(feature = "online")]
mod auth_wrapper;
mod cache;
#[cfg(feature = "online")]
mod discovery_ui;
mod playback;
mod types;

use artwork::ThumbnailInstallPacer;
#[cfg(feature = "online")]
use artwork::{ArtworkSources, spawn_artwork_task, spawn_artwork_thumbnail_task};
#[cfg(feature = "online")]
use auth_wrapper::{
    handle_auth_state_update, probe_auth_status, probe_wrapper_health_with_restore,
    sync_wrapper_credentials_if_needed,
};
use cache::push_cache_summary;
#[cfg(feature = "online")]
use cache::{
    ArtistTopSongsPage, CachedEntry, DETAIL_CACHE_MAX_AGE, DetailData, DetailKey,
    LIBRARY_CACHE_TTL, OnlineLibraryCache, collection_playlist_track_ids,
    infer_collection_kind_from_id, library_tab_index, publish_detail, spawn_add_songs_to_playlist,
    spawn_collection_context_fetch, spawn_create_playlist, spawn_library_prefetch_all,
    spawn_library_tab_fetch, spawn_sidebar_playlists_fetch,
};
#[cfg(feature = "online")]
use discovery_ui::{
    api_search_section, catalog_song_to_track_list_item, collection_summary_to_search_item,
    discovery_shelf_to_ui, home_data_to_ui, maybe_spawn_autoplay_prefill,
    maybe_spawn_station_continuation, new_data_to_ui, radio_data_to_ui, search_landing_to_ui,
    search_results_to_ui, spawn_discovery_for_page_if_needed, spawn_new_fetch,
};
use playback::{
    apply_queue_move, basic_track_credits, capture_playback_session, persist_config_async,
    persist_config_flush, push_playback_history, push_queue, save_playback_session,
    seekable_position, spawn_interactive_worker,
};
#[cfg(feature = "online")]
use playback::{
    build_track_quality_state, clock_position_ms, load_credits, paused_resume_position,
    spawn_lyrics_task, spawn_track_rating_task, start_track_session,
    start_track_session_with_quality,
};
use types::{
    AutoplayFetchOutcome, BackendAction, BrowseDrilldownOutcome, DetailFetchOutcome, DetailTarget,
    HomeFetchOutcome, LibraryFetchOutcome, LibraryMutationEvent, NewFetchOutcome,
    PlaybackWorkerOutcome, PrimaryBackend, QueueTrack, RadioFetchOutcome, SearchLandingOutcome,
    SearchOutcome, SidebarPlaylistsOutcome, SleepTimerMode, StationContinuationOutcome,
    UiBridgeState, UiUpdate, detail_item, open_detail,
};
#[cfg(feature = "online")]
use types::{CollectionContextOp, DiscoverySenders, apple_music_embed_iframe};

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

#[cfg(test)]
mod tests;
