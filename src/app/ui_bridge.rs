use super::*;

pub(super) fn wire_glib_event_loops(
    window: &HesperWindow,
    controller: &am_core::PlaybackController,
    clock_reader: &Arc<dyn AudioClockReader>,
    backend_tx: &async_channel::Sender<BackendAction>,
    ui_rx: async_channel::Receiver<UiUpdate>,
) {
    #[cfg(feature = "online")]
    {
        let backend = backend_tx.clone();
        window.set_motion_loader(move |request| {
            let _ = backend.try_send(BackendAction::LoadMotion(artwork::MotionJob::Play(request)));
        });
        let backend = backend_tx.clone();
        window.set_motion_preloader(move |track_id, target_px| {
            let _ = backend.try_send(BackendAction::LoadMotion(artwork::MotionJob::Preload {
                track_id,
                target_px,
            }));
        });
    }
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
                UiAction::OpenAppleMusic(url) => launch_apple_music(&win, &url),
                UiAction::OpenRadioEpisode { title, url } => {
                    present_radio_episode(&win, &title, url);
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
                UiAction::CopyStationLink { station_id, url } => {
                    let _ =
                        backend_act.try_send(BackendAction::CopyStationLink { station_id, url });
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
                UiAction::SetMotionArtwork(enabled) => {
                    win.set_motion_artwork(enabled);
                    let _ = backend_act.try_send(BackendAction::SetMotionArtwork(enabled));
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
                    cleared,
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
                        // Keep the bar's outgoing cover until this session
                        // delivers ArtworkLoaded or ArtworkCleared.
                        win.lyrics_page().set_artwork_texture(None);
                        win.set_active_track_id(Some(&track_id));
                    }
                    win.set_playback_position_ms(seek_ms, duration_ms);
                    if let Some(cleared) = cleared {
                        let _ = cleared.send(());
                    }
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
                    album,
                } => {
                    if !win.is_detail_request_current(request) {
                        continue;
                    }
                    extras.install(&win, &state_upd.borrow());
                    if let Some(album) = album {
                        win.set_album_in_library(&collection_id, album.in_library);
                        win.backfill_album_artwork(
                            &collection_id, album.artwork_url.as_deref(), album.motion_artwork_url.as_deref(),
                        );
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
                UiUpdate::ArtistTopSongsLoaded { artist_id, request, start, has_more, result } => {
                    if win.set_artist_top_songs_page(&artist_id, request, start, has_more, result.as_deref().ok()) {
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
                    win.apply_account_change(signed_in);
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
                                win.set_artwork_texture(None);
                                warn!(target: "hesper::app", track_id = %track_id, error = %e, "封面解码为 gdk::Texture 失败");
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
                    motion_artwork,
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
                    win.set_motion_artwork(motion_artwork);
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
                UiUpdate::CatalogItemAdded { kind, id, auth_generation } => {
                    if state_upd.borrow().auth_generation == auth_generation {
                        win.sync_search_add(kind, &id, true);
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

fn launch_apple_music(win: &HesperWindow, url: &str) {
    if !url.starts_with("https://music.apple.com/") {
        return;
    }
    let weak = win.downgrade();
    gtk::UriLauncher::new(url).launch(Some(win), gtk::gio::Cancellable::NONE, move |result| {
        if let Err(e) = result
            && let Some(win) = weak.upgrade()
        {
            win.show_toast(e.message());
        }
    });
}

fn present_radio_episode(win: &HesperWindow, title: &str, url: Option<String>) {
    let body = am_core::tr("This episode has no playable audio station.");
    let dialog = adw::AlertDialog::builder()
        .heading(title)
        .heading_use_markup(false)
        .body(body)
        .body_use_markup(false)
        .build();
    dialog.add_css_class("hesper-m3-dialog");
    dialog.add_response("close", am_core::tr("Close"));
    dialog.set_close_response("close");
    if let Some(url) = url.filter(|u| u.starts_with("https://music.apple.com/")) {
        dialog.add_response("open", am_core::tr("Open in Apple Music"));
        let weak = win.downgrade();
        dialog.connect_response(Some("open"), move |_, _| {
            if let Some(win) = weak.upgrade() {
                launch_apple_music(&win, &url);
            }
        });
    }
    dialog.present(Some(win));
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
