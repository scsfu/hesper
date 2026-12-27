use super::*;

impl BackendCoordinator {
    pub(super) async fn library_fetched(&mut self, lib_outcome: LibraryFetchOutcome) -> LoopStep {
        #[cfg(feature = "online")]
        {
            let tab = lib_outcome.tab;
            let tab_idx = library_tab_index(tab);
            if lib_outcome.request_seq != self.lib_cache.pages[tab_idx].request_seq {
                return LoopStep::SelectAgain;
            }
            self.lib_cache.pages[tab_idx].in_flight = false;
            match lib_outcome.result {
                Ok(fetched) => {
                    for (sid, qt) in fetched.songs {
                        self.search_song_cache.insert(sid, qt);
                    }
                    for (cid, kind) in fetched.collection_kinds {
                        self.lib_cache.collection_kinds.insert(cid, kind);
                    }
                    for (aid, cid) in fetched.artist_catalog_ids {
                        if let Some(cid) = &cid {
                            self.lib_cache
                                .artist_library_ids
                                .insert(cid.clone(), aid.clone());
                        }
                        self.lib_cache.artist_catalog_ids.insert(aid, cid);
                    }
                    if lib_outcome.reset {
                        self.lib_cache.pages[tab_idx].reset_keep_in_flight();
                    }
                    self.lib_cache.pages[tab_idx].append_page(
                        fetched.items,
                        fetched.next_offset,
                        fetched.total,
                        fetched.has_more,
                    );
                    self.lib_cache.pages[tab_idx].loaded_once = true;
                    self.lib_cache.pages[tab_idx].failed_reset = None;
                    self.lib_cache.pages[tab_idx].last_fetched_at = Some(Instant::now());
                    let vm = self.lib_cache.pages[tab_idx].to_view_model(tab, true);
                    let count = vm.items.len();
                    let _ = self.ui_tx.send(UiUpdate::LibraryLoaded(vm)).await;
                    if self.active_library_tab == tab {
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Status(format!(
                                "{} synced ({count} items)",
                                tab.title()
                            )))
                            .await;
                    }
                }
                Err(e) => {
                    if matches!(e, AmpError::Auth(_))
                        && let Some(amp) = self.amp_client.as_ref()
                    {
                        handle_auth_state_update(
                            false,
                            false,
                            &self.config,
                            amp,
                            &self.storefront,
                            !self.wrapper_state.is_authenticated_online(),
                            &mut self.library_signed_in,
                            self.active_library_tab,
                            &mut self.lib_cache,
                            &self.lib_fetch_tx,
                            &self.sidebar_pl_tx,
                            &self.ui_tx,
                        )
                        .await;
                    } else {
                        let state = &mut self.lib_cache.pages[tab_idx];
                        state.failed_reset = Some(lib_outcome.reset);
                        let vm = state.to_view_model(tab, self.library_signed_in);
                        let _ = self.ui_tx.send(UiUpdate::LibraryLoaded(vm)).await;
                    }
                    if self.active_library_tab == tab {
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(e.user_toast_message()))
                            .await;
                    }
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = lib_outcome;
        LoopStep::FinishIteration
    }

    pub(super) async fn sidebar_playlists_fetched(
        &mut self,
        sp_outcome: SidebarPlaylistsOutcome,
    ) -> LoopStep {
        #[cfg(feature = "online")]
        {
            if sp_outcome.request_seq != self.lib_cache.sidebar_seq {
                return LoopStep::SelectAgain;
            }
            self.lib_cache.sidebar_in_flight = false;
            match sp_outcome.result {
                Ok(items) => {
                    self.lib_cache.favorite_playlist_id = items
                        .iter()
                        .find(|p| p.is_favorite_songs)
                        .map(|p| p.id.clone());
                    self.lib_cache.sidebar_playlists = items.clone();
                    self.lib_cache.sidebar_loaded_once = true;
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::SidebarPlaylistsLoaded(items))
                        .await;
                }
                Err(e) => {
                    if matches!(e, AmpError::Auth(_))
                        && let Some(amp) = self.amp_client.as_ref()
                    {
                        handle_auth_state_update(
                            false,
                            false,
                            &self.config,
                            amp,
                            &self.storefront,
                            !self.wrapper_state.is_authenticated_online(),
                            &mut self.library_signed_in,
                            self.active_library_tab,
                            &mut self.lib_cache,
                            &self.lib_fetch_tx,
                            &self.sidebar_pl_tx,
                            &self.ui_tx,
                        )
                        .await;
                    }
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = sp_outcome;
        LoopStep::FinishIteration
    }

    pub(super) async fn detail_fetched(&mut self, outcome: DetailFetchOutcome) -> LoopStep {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            if self
                .lib_cache
                .detail_in_flight
                .get(&outcome.key)
                .map(|load| load.sequence)
                != Some(outcome.sequence)
            {
                return LoopStep::SelectAgain;
            }
            if outcome.complete {
                self.lib_cache.detail_in_flight.remove(&outcome.key);
            }
            let progress = outcome.progress;
            match outcome.result {
                Ok(mut detail) => {
                    self.lib_cache
                        .reconcile_album_membership(&mut detail.data, outcome.sequence);
                    if let Some(progress) = progress {
                        match &detail.data {
                            DetailData::Collection(collection) => {
                                self.search_song_cache.extend(collection.tracks.iter().map(
                                    |track| {
                                        (track.id.clone(), QueueTrack::from_catalog_song(track))
                                    },
                                ));
                                if progress.initial {
                                    publish_detail(
                                        &mut self.lib_cache,
                                        &outcome.key,
                                        &detail,
                                        &self.storefront,
                                        amp,
                                        &self.queue_engine,
                                        &mut self.search_song_cache,
                                        &self.detail_fetch_tx,
                                        &self.ui_tx,
                                    )
                                    .await;
                                } else if let Some((active, request, _)) =
                                    &self.lib_cache.active_detail
                                    && *active == outcome.key
                                {
                                    let current = self
                                        .queue_engine
                                        .current_track()
                                        .map(|track| track.id.as_str());
                                    let tracks = collection
                                        .tracks
                                        .iter()
                                        .enumerate()
                                        .map(|(offset, track)| {
                                            catalog_song_to_track_list_item(
                                                progress.start_index + offset,
                                                track,
                                                current,
                                            )
                                        })
                                        .collect();
                                    let _ = self
                                        .ui_tx
                                        .send(UiUpdate::CollectionTracksAppended {
                                            request: *request,
                                            collection_id: collection.id.clone(),
                                            start_index: progress.start_index,
                                            tracks,
                                            extras: Arc::clone(&detail.extras),
                                            album: types::AlbumUpdate::from_collection(collection),
                                        })
                                        .await;
                                }
                            }
                            DetailData::Artist(_) | DetailData::EmptyFavorites => {
                                if matches!(detail.data, DetailData::Artist(_))
                                    && let Some(load) =
                                        self.lib_cache.detail_in_flight.get_mut(&outcome.key)
                                {
                                    load.artist_preview = Some(detail.clone());
                                }
                                publish_detail(
                                    &mut self.lib_cache,
                                    &outcome.key,
                                    &detail,
                                    &self.storefront,
                                    amp,
                                    &self.queue_engine,
                                    &mut self.search_song_cache,
                                    &self.detail_fetch_tx,
                                    &self.ui_tx,
                                )
                                .await;
                            }
                        }
                    } else if outcome.complete {
                        if let DetailData::Collection(collection) = &detail.data {
                            self.lib_cache
                                .playlist_removals_pending
                                .remove(&collection.id);
                        }
                        self.lib_cache.cache_detail(&outcome.key, &detail);
                        if detail.streamed
                            && let DetailData::Collection(collection) = &detail.data
                        {
                            self.lib_cache.remember_visible_detail(&detail.data, true);
                            self.search_song_cache
                                .extend(collection.tracks.iter().map(|track| {
                                    (track.id.clone(), QueueTrack::from_catalog_song(track))
                                }));
                            if let Some((active, request, _)) = &self.lib_cache.active_detail
                                && *active == outcome.key
                            {
                                let start = detail.progress_rows_sent.min(collection.tracks.len());
                                let current = self
                                    .queue_engine
                                    .current_track()
                                    .map(|track| track.id.as_str());
                                let tracks = collection
                                    .tracks
                                    .iter()
                                    .enumerate()
                                    .skip(start)
                                    .map(|(index, track)| {
                                        catalog_song_to_track_list_item(index, track, current)
                                    })
                                    .collect();
                                let _ = self
                                    .ui_tx
                                    .send(UiUpdate::CollectionTracksAppended {
                                        request: *request,
                                        collection_id: collection.id.clone(),
                                        start_index: start,
                                        tracks,
                                        extras: Arc::clone(&detail.extras),
                                        album: types::AlbumUpdate::from_collection(collection),
                                    })
                                    .await;
                            }
                        } else {
                            publish_detail(
                                &mut self.lib_cache,
                                &outcome.key,
                                &detail,
                                &self.storefront,
                                amp,
                                &self.queue_engine,
                                &mut self.search_song_cache,
                                &self.detail_fetch_tx,
                                &self.ui_tx,
                            )
                            .await;
                        }
                    }
                }
                Err(error) => {
                    if let DetailKey::Collection {
                        id,
                        kind: CatalogCollectionKind::Playlist,
                        ..
                    } = &outcome.key
                        && self.lib_cache.playlist_removals_pending.remove(id)
                    {
                        self.lib_cache.details.remove(&outcome.key);
                        self.lib_cache.visible_details.retain(|data| {
                            !matches!(
                                data,
                                DetailData::Collection(collection) if collection.id == *id
                            )
                        });
                        self.lib_cache.complete_visible_collections.remove(id);
                    }
                    if let Some((key, request, _)) = &self.lib_cache.active_detail
                        && *key == outcome.key
                    {
                        let has_stale_detail = self
                            .lib_cache
                            .details
                            .get(&outcome.key)
                            .is_some_and(|entry| entry.fetched_at.elapsed() < DETAIL_CACHE_MAX_AGE);
                        if !has_stale_detail {
                            let _ = self.ui_tx.try_send(UiUpdate::DetailFailed {
                                request: *request,
                                message: error.user_toast_message(),
                            });
                        }
                        if matches!(error, AmpError::Auth(_)) {
                            handle_auth_state_update(
                                false,
                                false,
                                &self.config,
                                amp,
                                &self.storefront,
                                !self.wrapper_state.is_authenticated_online(),
                                &mut self.library_signed_in,
                                self.active_library_tab,
                                &mut self.lib_cache,
                                &self.lib_fetch_tx,
                                &self.sidebar_pl_tx,
                                &self.ui_tx,
                            )
                            .await;
                        }
                    }
                }
            }
            self.lib_cache.prune_album_membership_writes();
            self.lib_cache
                .prefetch_selected_artist(amp, &self.storefront, &self.detail_fetch_tx);
        }
        #[cfg(not(feature = "online"))]
        let _ = outcome;
        LoopStep::FinishIteration
    }

    pub(super) async fn library_mutated(&mut self, mut_ev: LibraryMutationEvent) {
        #[cfg(feature = "online")]
        if self.library_signed_in
            && let Some(amp) = self.amp_client.as_ref()
        {
            let preview_mode = !self.wrapper_state.is_authenticated_online();
            match mut_ev {
                LibraryMutationEvent::AddedTrackToLibrary
                | LibraryMutationEvent::RemovedTrackFromLibrary { .. }
                | LibraryMutationEvent::AlbumMembershipChanged { .. } => {
                    match mut_ev {
                        LibraryMutationEvent::AlbumMembershipChanged {
                            album_id,
                            in_library,
                        } => {
                            for id in self
                                .lib_cache
                                .update_album_membership(&album_id, in_library)
                            {
                                let _ = self.ui_tx.try_send(UiUpdate::AlbumMembershipChanged {
                                    album_id: id,
                                    in_library,
                                });
                            }
                        }
                        LibraryMutationEvent::RemovedTrackFromLibrary { library_id } => {
                            self.lib_cache.details.retain(|_, entry| {
                                !matches!(
                                    &entry.ready.data,
                                    DetailData::Collection(collection)
                                        if collection.album.as_ref().is_some_and(|album| album.catalog_id.is_some())
                                            && collection.tracks.iter().any(|song| song.library_id.as_deref() == Some(&library_id))
                                )
                            });
                        }
                        _ => {}
                    }
                    for tab in [
                        LibraryTab::RecentlyAdded,
                        LibraryTab::Songs,
                        LibraryTab::Albums,
                    ] {
                        self.lib_cache.pages[library_tab_index(tab)].invalidate();
                        if self.active_library_tab == tab {
                            spawn_library_tab_fetch(
                                amp,
                                &self.storefront,
                                tab,
                                0,
                                true,
                                preview_mode,
                                &mut self.lib_cache.pages[library_tab_index(tab)],
                                &self.lib_fetch_tx,
                            );
                        }
                    }
                }
                LibraryMutationEvent::ChangedTrackFavorite => {
                    if let Some(fav_id) = self.lib_cache.favorite_playlist_id.clone() {
                        self.lib_cache.refresh_playlist_detail(
                            amp,
                            &self.storefront,
                            &fav_id,
                            &self.detail_fetch_tx,
                        );
                    } else {
                        self.lib_cache.cancel_detail(&DetailKey::Favorites);
                        if let Some((key @ DetailKey::Favorites, _, _)) =
                            self.lib_cache.active_detail.clone()
                        {
                            self.lib_cache.fetch_detail(
                                amp,
                                &self.storefront,
                                key,
                                false,
                                &self.detail_fetch_tx,
                            );
                        }
                    }
                    spawn_sidebar_playlists_fetch(
                        amp,
                        &mut self.lib_cache.sidebar_seq,
                        &mut self.lib_cache.sidebar_in_flight,
                        &self.sidebar_pl_tx,
                    );
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = mut_ev;
    }

    pub(super) async fn prefetch_library(&mut self) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            if !self.library_signed_in {
                let (auth_st, detected_sf) = probe_auth_status(
                    amp,
                    &self.config.device_id,
                    self.wrapper_state.is_authenticated_online(),
                )
                .await;
                if let Some(sf) = detected_sf {
                    self.storefront = sf;
                }
                let next_signed_in = auth_st.has_media_user_token;
                let _ = self.ui_tx.send(UiUpdate::AuthStatus(auth_st)).await;
                handle_auth_state_update(
                    next_signed_in,
                    false,
                    &self.config,
                    amp,
                    &self.storefront,
                    !self.wrapper_state.is_authenticated_online(),
                    &mut self.library_signed_in,
                    self.active_library_tab,
                    &mut self.lib_cache,
                    &self.lib_fetch_tx,
                    &self.sidebar_pl_tx,
                    &self.ui_tx,
                )
                .await;
            } else {
                spawn_library_prefetch_all(
                    amp,
                    &self.storefront,
                    !self.wrapper_state.is_authenticated_online(),
                    &mut self.lib_cache.pages,
                    &self.lib_fetch_tx,
                );
            }
        }
    }

    pub(super) async fn load_library(&mut self, tab: LibraryTab, reset: bool) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            self.active_library_tab = tab;
            let tab_idx = library_tab_index(tab);
            if !self.library_signed_in {
                let (auth_st, detected_sf) = probe_auth_status(
                    amp,
                    &self.config.device_id,
                    self.wrapper_state.is_authenticated_online(),
                )
                .await;
                if let Some(sf) = detected_sf {
                    self.storefront = sf;
                }
                let next_signed_in = auth_st.has_media_user_token;
                let _ = self.ui_tx.send(UiUpdate::AuthStatus(auth_st)).await;
                handle_auth_state_update(
                    next_signed_in,
                    false,
                    &self.config,
                    amp,
                    &self.storefront,
                    !self.wrapper_state.is_authenticated_online(),
                    &mut self.library_signed_in,
                    self.active_library_tab,
                    &mut self.lib_cache,
                    &self.lib_fetch_tx,
                    &self.sidebar_pl_tx,
                    &self.ui_tx,
                )
                .await;
            }
            if !self.library_signed_in {
                let vm = self.lib_cache.pages[tab_idx].to_view_model(tab, false);
                let _ = self.ui_tx.send(UiUpdate::LibraryLoaded(vm)).await;
            } else if reset {
                // 手动刷新：不先清空旧列表，后台拉取完成后直接原地替换
                spawn_library_tab_fetch(
                    amp,
                    &self.storefront,
                    tab,
                    0,
                    true,
                    !self.wrapper_state.is_authenticated_online(),
                    &mut self.lib_cache.pages[tab_idx],
                    &self.lib_fetch_tx,
                );
            } else {
                let st = &self.lib_cache.pages[tab_idx];
                let cache_fresh = st.is_fresh(LIBRARY_CACHE_TTL);
                if st.loaded_once {
                    // 已有内存缓存：前端已 0ms 切页；仅缓存过期时后台静默刷新，绝不误触发分页加载
                    if !cache_fresh && !st.in_flight {
                        spawn_library_tab_fetch(
                            amp,
                            &self.storefront,
                            tab,
                            0,
                            true,
                            !self.wrapper_state.is_authenticated_online(),
                            &mut self.lib_cache.pages[tab_idx],
                            &self.lib_fetch_tx,
                        );
                    }
                } else {
                    spawn_library_tab_fetch(
                        amp,
                        &self.storefront,
                        tab,
                        0,
                        true,
                        !self.wrapper_state.is_authenticated_online(),
                        &mut self.lib_cache.pages[tab_idx],
                        &self.lib_fetch_tx,
                    );
                }
            }
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = reset;
            let _ = self
                .ui_tx
                .send(UiUpdate::LibraryLoaded(LibraryViewModel {
                    tab,
                    signed_in: false,
                    status_message: "Online feature disabled".to_string(),
                    ..LibraryViewModel::default()
                }))
                .await;
        }
    }

    pub(super) async fn load_library_more(&mut self, tab: LibraryTab) -> LoopStep {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let state = &mut self.lib_cache.pages[library_tab_index(tab)];
            if state.in_flight {
                return LoopStep::SelectAgain;
            }
            if self.library_signed_in && (state.has_more || state.failed_reset.is_some()) {
                let reset = state.failed_reset.unwrap_or(false);
                let offset = if reset { 0 } else { state.next_offset };
                spawn_library_tab_fetch(
                    amp,
                    &self.storefront,
                    tab,
                    offset,
                    reset,
                    !self.wrapper_state.is_authenticated_online(),
                    state,
                    &self.lib_fetch_tx,
                );
            } else {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::LibraryLoaded(
                        state.to_view_model(tab, self.library_signed_in),
                    ))
                    .await;
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = tab;
        LoopStep::FinishIteration
    }

    pub(super) async fn open_library_item(&mut self, item: am_ui::SearchResultItem) {
        #[cfg(feature = "online")]
        let resolved_track = {
            let cached = self.search_song_cache.get(&item.id).cloned();
            match cached {
                Some(mut q) => {
                    if !self.wrapper_state.is_authenticated_online()
                        && q.preview_url.is_none()
                        && let Some(amp) = self.amp_client.as_ref()
                        && let Ok(full_song) = amp.fetch_catalog_song(&self.storefront, &q.id).await
                    {
                        q = QueueTrack::from_catalog_song(&full_song);
                        self.search_song_cache.insert(q.id.clone(), q.clone());
                    }
                    Some(q)
                }
                None => {
                    if let Some(amp) = self.amp_client.as_ref()
                        && let Ok(full_song) =
                            amp.fetch_catalog_song(&self.storefront, &item.id).await
                    {
                        let q = QueueTrack::from_catalog_song(&full_song);
                        self.search_song_cache.insert(q.id.clone(), q.clone());
                        Some(q)
                    } else {
                        None
                    }
                }
            }
        };
        #[cfg(not(feature = "online"))]
        let resolved_track = self.search_song_cache.get(&item.id).cloned();

        if let Some(track) = resolved_track {
            #[cfg(feature = "online")]
            {
                self.last_autoplay_empty_seed = None;
            }
            // 在资料库「Songs」视图点播时，将已加载的资料库曲目上下文自动入队
            #[cfg(feature = "online")]
            let lib_tracks: Vec<QueueTrack> = self.lib_cache.pages
                [library_tab_index(LibraryTab::Songs)]
            .items
            .iter()
            .filter_map(|it| self.search_song_cache.get(&it.id).cloned())
            .collect();
            #[cfg(not(feature = "online"))]
            let lib_tracks: Vec<QueueTrack> = Vec::new();
            if let Some(pos) = lib_tracks.iter().position(|t| t.id == track.id) {
                self.queue_engine.replace_queue_with_source(
                    lib_tracks,
                    Some(pos),
                    QueueSource::LibrarySongs,
                );
            } else {
                self.queue_engine
                    .replace_single_track(track.clone(), QueueSource::LibrarySongs);
            }
            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
            #[cfg(feature = "online")]
            {
                self.active_session_id = self.active_session_id.wrapping_add(1);
                start_track_session(
                    self.active_session_id,
                    track.clone(),
                    0,
                    false,
                    false,
                    self.strict,
                    self.volume,
                    Arc::clone(&self.engine),
                    &mut self.active_ctrl,
                    &mut self.current_online_plan,
                    &mut self.prefetch_task,
                    &self.storefront,
                    self.amp_client.as_ref(),
                    self.http_client.as_ref(),
                    &self.config.wrapper_url,
                    &mut self.wrapper_client,
                    self.prefetch_coord.as_ref(),
                    &mut self.wrapper_state,
                    &self.queue_engine,
                    self.cache_store.as_ref(),
                    &self.ui_tx,
                    &self.mpris_upd_tx,
                    &self.worker_done_tx,
                )
                .await;
                maybe_spawn_autoplay_prefill(
                    &self.queue_engine,
                    &mut self.autoplay_in_flight,
                    false,
                    &mut self.autoplay_play_when_ready,
                    &mut self.last_autoplay_empty_seed,
                    self.amp_client.as_ref(),
                    &self.storefront,
                    Some(&track),
                    &self.autoplay_tx,
                );
            }
        }
    }

    pub(super) async fn load_detail(
        &mut self,
        target: DetailTarget,
        request: Option<u64>,
    ) -> LoopStep {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let page = match &target {
                DetailTarget::Item { page, .. } => page.clone(),
                DetailTarget::Favorites => SidebarPage::PlaylistsFavorites,
                DetailTarget::TrackRelated { .. } => SidebarPage::Collection,
            };
            let key = self.lib_cache.detail_key(target);
            if matches!(key, DetailKey::Favorites) && !self.library_signed_in {
                if let Some(request) = request {
                    let _ = self.ui_tx.try_send(UiUpdate::FavoriteSongsEmpty(request));
                }
                return LoopStep::SelectAgain;
            }
            if let Some(request) = request {
                self.lib_cache.active_detail = Some((key.clone(), request, page));
                if let Some((cached, stale)) = self.lib_cache.get_detail_swr(&key) {
                    publish_detail(
                        &mut self.lib_cache,
                        &key,
                        &cached,
                        &self.storefront,
                        amp,
                        &self.queue_engine,
                        &mut self.search_song_cache,
                        &self.detail_fetch_tx,
                        &self.ui_tx,
                    )
                    .await;
                    if stale {
                        self.lib_cache.refresh_detail(
                            amp,
                            &self.storefront,
                            key.clone(),
                            &self.detail_fetch_tx,
                        );
                    }
                    return LoopStep::SelectAgain;
                }
            }
            self.lib_cache.fetch_detail(
                amp,
                &self.storefront,
                key,
                request.is_none(),
                &self.detail_fetch_tx,
            );
        } else if let Some(request) = request {
            let _ = self.ui_tx.try_send(UiUpdate::DetailFailed {
                request,
                message: "Music service unavailable".into(),
            });
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = target;
            if let Some(request) = request {
                let _ = self.ui_tx.try_send(UiUpdate::DetailFailed {
                    request,
                    message: "Online support is disabled".into(),
                });
            }
        }
        LoopStep::FinishIteration
    }

    pub(super) async fn refresh_sidebar_playlists(&mut self) {
        #[cfg(feature = "online")]
        if self.library_signed_in
            && let Some(amp) = self.amp_client.as_ref()
        {
            spawn_sidebar_playlists_fetch(
                amp,
                &mut self.lib_cache.sidebar_seq,
                &mut self.lib_cache.sidebar_in_flight,
                &self.sidebar_pl_tx,
            );
        }
    }

    pub(super) async fn load_library_artist(&mut self, id: String, request: u64) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            self.lib_cache.library_artist_request = request;
            self.lib_cache.pending_artist_prefetch = None;
            if let Some(task) = self.lib_cache.library_artist_load.take() {
                task.abort();
            }
            let (amp, storefront, ui, backend) = (
                Arc::clone(amp),
                self.storefront.clone(),
                self.ui_tx.clone(),
                self.backend_tx.clone(),
            );
            self.lib_cache.library_artist_load = Some(tokio::spawn(async move {
                tokio::join!(
                    async {
                        if let Ok((artist, favorite)) = amp.fetch_library_artist(&id).await {
                            let _ = backend
                                .send(BackendAction::LibraryArtistIdentityReady {
                                    id: id.clone(),
                                    request,
                                    catalog_id: artist.catalog_id,
                                    favorite,
                                })
                                .await;
                        }
                    },
                    async {
                        let albums = amp
                            .fetch_library_artist_albums(&storefront, &id, 100)
                            .await
                            .map(|albums| {
                                albums
                                    .iter()
                                    .map(|album| collection_summary_to_search_item(album, None))
                                    .collect()
                            })
                            .map_err(|error| error.user_toast_message());
                        let _ = ui.try_send(UiUpdate::LibraryArtistLoaded {
                            request,
                            identity: None,
                            albums: Some(albums),
                        });
                    }
                );
            }));
        } else {
            let _ = self.ui_tx.try_send(UiUpdate::LibraryArtistLoaded {
                request,
                identity: None,
                albums: Some(Err("Sign in to load saved albums".into())),
            });
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = id;
            let _ = self.ui_tx.try_send(UiUpdate::LibraryArtistLoaded {
                request,
                identity: None,
                albums: Some(Err("Online support is disabled".into())),
            });
        }
    }

    #[cfg(feature = "online")]
    pub(super) async fn library_artist_identity_ready(
        &mut self,
        id: String,
        request: u64,
        catalog_id: Option<String>,
        favorite: bool,
    ) {
        if self.library_signed_in
            && self.lib_cache.library_artist_request == request
            && let Some(amp) = self.amp_client.as_ref()
        {
            self.lib_cache
                .artist_catalog_ids
                .insert(id.clone(), catalog_id.clone());
            if let Some(catalog_id) = catalog_id.as_ref() {
                self.lib_cache
                    .artist_library_ids
                    .insert(catalog_id.clone(), id);
                self.lib_cache.pending_artist_prefetch = Some(catalog_id.clone());
                self.lib_cache.prefetch_selected_artist(
                    amp,
                    &self.storefront,
                    &self.detail_fetch_tx,
                );
            }
            let _ = self.ui_tx.try_send(UiUpdate::LibraryArtistLoaded {
                request,
                identity: Some((catalog_id, favorite)),
                albums: None,
            });
        }
    }

    pub(super) async fn play_library_artist(
        &mut self,
        name: String,
        albums: Vec<String>,
        shuffle: bool,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            if let Some(task) = self.lib_cache.library_artist_play.take() {
                task.abort();
            }
            self.lib_cache.library_artist_play_request =
                self.lib_cache.library_artist_play_request.wrapping_add(1);
            let request = self.lib_cache.library_artist_play_request;
            let session = self.active_session_id;
            let (amp, storefront, ui, backend) = (
                Arc::clone(amp),
                self.storefront.clone(),
                self.ui_tx.clone(),
                self.backend_tx.clone(),
            );
            let _ = ui.try_send(UiUpdate::Status(format!("Loading saved albums by {name}…")));
            self.lib_cache.library_artist_play = Some(tokio::spawn(async move {
                match amp
                    .fetch_library_artist_album_tracks(&storefront, &albums)
                    .await
                {
                    Ok(tracks) => {
                        let _ = backend.try_send(BackendAction::LibraryArtistPlaybackReady {
                            request,
                            session,
                            name,
                            shuffle,
                            tracks,
                            start_index: None,
                            saved_albums: true,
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

    pub(super) async fn load_artist_top_songs(
        &mut self,
        artist_id: String,
        artist_name: String,
        catalog_id: String,
        request: u64,
    ) -> LoopStep {
        #[cfg(feature = "online")]
        {
            if let Some(amp) = self.amp_client.as_ref() {
                let cursor = if let Some(page) = self
                    .lib_cache
                    .artist_top_songs
                    .as_ref()
                    .filter(|p| p.artist_id == artist_id && p.request == request)
                {
                    if self.lib_cache.artist_top_songs_load.is_some()
                        || (page.next.is_none() && !page.tracks.is_empty())
                    {
                        return LoopStep::SelectAgain;
                    }
                    page.next.clone()
                } else {
                    if let Some(task) = self.lib_cache.artist_top_songs_load.take() {
                        task.abort();
                    }
                    self.lib_cache.artist_top_songs = Some(ArtistTopSongsPage {
                        artist_id: artist_id.clone(),
                        request,
                        name: artist_name,
                        tracks: Vec::new(),
                        next: None,
                    });
                    None
                };
                let (amp, storefront, backend) = (
                    Arc::clone(amp),
                    self.storefront.clone(),
                    self.backend_tx.clone(),
                );
                self.lib_cache.artist_top_songs_load = Some(tokio::spawn(async move {
                    let result = amp
                        .fetch_artist_top_songs_page(
                            &storefront,
                            &catalog_id,
                            25,
                            cursor.as_deref(),
                        )
                        .await;
                    let _ = backend
                        .send(BackendAction::ArtistTopSongsReady {
                            artist_id,
                            request,
                            result,
                        })
                        .await;
                }));
                return LoopStep::SelectAgain;
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = (artist_name, catalog_id);
        let _ = self.ui_tx.try_send(UiUpdate::ArtistTopSongsLoaded {
            artist_id,
            request,
            start: 0,
            has_more: false,
            result: Err(None),
        });
        LoopStep::FinishIteration
    }

    #[cfg(feature = "online")]
    pub(super) async fn artist_top_songs_ready(
        &mut self,
        artist_id: String,
        request: u64,
        result: Result<am_api::amp::ArtistSongPage, AmpError>,
    ) -> LoopStep {
        let Some(page) = self
            .lib_cache
            .artist_top_songs
            .as_mut()
            .filter(|page| page.artist_id == artist_id && page.request == request)
        else {
            return LoopStep::SelectAgain;
        };
        self.lib_cache.artist_top_songs_load.take();
        let start = page.tracks.len();
        let result = match result {
            Ok(batch) => {
                let seen: std::collections::HashSet<_> =
                    page.tracks.iter().map(|t| &t.id).collect();
                let mut tracks = batch.tracks;
                tracks.retain(|t| !seen.contains(&t.id));
                page.next = batch.next.filter(|_| !tracks.is_empty());
                self.search_song_cache.extend(
                    tracks
                        .iter()
                        .map(|track| (track.id.clone(), QueueTrack::from_catalog_song(track))),
                );
                let current = self
                    .queue_engine
                    .current_track()
                    .map(|track| track.id.as_str());
                let rows = tracks
                    .iter()
                    .enumerate()
                    .map(|(idx, track)| {
                        catalog_song_to_track_list_item(start + idx, track, current)
                    })
                    .collect();
                page.tracks.extend(tracks);
                Ok(rows)
            }
            Err(error) => Err(error.is_auth_expired().then(|| error.user_toast_message())),
        };
        let _ = self
            .ui_tx
            .send(UiUpdate::ArtistTopSongsLoaded {
                artist_id,
                request,
                start,
                has_more: page.next.is_some() || result.is_err(),
                result,
            })
            .await;
        LoopStep::FinishIteration
    }

    pub(super) async fn play_artist_songs(
        &mut self,
        action: &BackendAction,
        artist_id: &String,
    ) -> LoopStep {
        #[cfg(feature = "online")]
        {
            let (request, is_shuffle, req_index) = match action {
                BackendAction::PlayArtistTopSongs { shuffle, .. } => (None, *shuffle, None),
                BackendAction::PlayArtistTrack { track_index, .. } => {
                    (None, false, Some(*track_index))
                }
                BackendAction::PlayArtistTopSongsPage {
                    request,
                    shuffle,
                    track_index,
                    ..
                } => (Some(*request), *shuffle, *track_index),
                _ => unreachable!(),
            };
            let source = if let Some(request) = request {
                self.lib_cache
                    .artist_top_songs
                    .as_ref()
                    .filter(|page| page.artist_id == *artist_id && page.request == request)
                    .map(|page| (&page.name, &page.tracks))
            } else {
                self.lib_cache
                    .artist(artist_id)
                    .map(|detail| (&detail.name, &detail.top_songs))
            };
            let Some((name, tracks)) = source.map(|(name, tracks)| (name.clone(), tracks.clone()))
            else {
                return LoopStep::SelectAgain;
            };
            if let Some(task) = self.lib_cache.library_artist_play.take() {
                task.abort();
            }
            self.lib_cache.library_artist_play_request =
                self.lib_cache.library_artist_play_request.wrapping_add(1);
            let _ = self
                .backend_tx
                .try_send(BackendAction::LibraryArtistPlaybackReady {
                    request: self.lib_cache.library_artist_play_request,
                    session: self.active_session_id,
                    name,
                    shuffle: is_shuffle,
                    tracks,
                    start_index: req_index,
                    saved_albums: false,
                });
        }
        #[cfg(not(feature = "online"))]
        let _ = (action, artist_id);
        LoopStep::FinishIteration
    }

    #[cfg(feature = "online")]
    pub(super) async fn library_artist_playback_ready(
        &mut self,
        (request, session): (u64, u64),
        name: String,
        is_shuffle: bool,
        tracks: Vec<am_api::amp::CatalogSong>,
        req_index: Option<usize>,
        saved_albums: bool,
    ) -> LoopStep {
        if request != self.lib_cache.library_artist_play_request
            || session != self.active_session_id
            || (saved_albums && !self.library_signed_in)
        {
            return LoopStep::SelectAgain;
        }
        if tracks.is_empty() {
            let _ = self
                .ui_tx
                .try_send(UiUpdate::Toast("No playable songs for this artist".into()));
        } else {
            self.last_autoplay_empty_seed = None;
            if is_shuffle && !self.queue_engine.controls().shuffle {
                self.queue_engine.set_shuffle(true);
                let next_controls = self.queue_engine.controls();
                self.config.set_playback_controls(next_controls);
                persist_config_async(&self.config, &self.config_path);
                let _ = self
                    .ui_tx
                    .send(UiUpdate::PlaybackControls(next_controls))
                    .await;
                let _ = self
                    .mpris_upd_tx
                    .send(MprisUpdate::PlaybackControls(next_controls))
                    .await;
            }
            let tracks: Vec<QueueTrack> =
                tracks.iter().map(QueueTrack::from_catalog_song).collect();
            let source = QueueSource::Artist(name);
            if let Some(idx) = req_index {
                let clamped = idx.min(tracks.len().saturating_sub(1));
                self.queue_engine
                    .replace_queue_with_source(tracks, Some(clamped), source);
            } else if is_shuffle {
                self.queue_engine
                    .replace_queue_with_source(tracks, None, source);
                let first_idx = self
                    .queue_engine
                    .ordered_display_indices()
                    .first()
                    .copied()
                    .unwrap_or(0);
                let _ = self.queue_engine.select_index(first_idx);
            } else {
                self.queue_engine
                    .replace_queue_with_source(tracks, Some(0), source);
            }
            if let Some(chosen) = self.queue_engine.current_track().cloned() {
                push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
                self.active_session_id = self.active_session_id.wrapping_add(1);
                start_track_session(
                    self.active_session_id,
                    chosen.clone(),
                    0,
                    false,
                    false,
                    self.strict,
                    self.volume,
                    Arc::clone(&self.engine),
                    &mut self.active_ctrl,
                    &mut self.current_online_plan,
                    &mut self.prefetch_task,
                    &self.storefront,
                    self.amp_client.as_ref(),
                    self.http_client.as_ref(),
                    &self.config.wrapper_url,
                    &mut self.wrapper_client,
                    self.prefetch_coord.as_ref(),
                    &mut self.wrapper_state,
                    &self.queue_engine,
                    self.cache_store.as_ref(),
                    &self.ui_tx,
                    &self.mpris_upd_tx,
                    &self.worker_done_tx,
                )
                .await;
                maybe_spawn_autoplay_prefill(
                    &self.queue_engine,
                    &mut self.autoplay_in_flight,
                    false,
                    &mut self.autoplay_play_when_ready,
                    &mut self.last_autoplay_empty_seed,
                    self.amp_client.as_ref(),
                    &self.storefront,
                    Some(&chosen),
                    &self.autoplay_tx,
                );
            }
        }
        LoopStep::FinishIteration
    }

    pub(super) async fn add_collection_to_playlist(
        &mut self,
        collection_id: String,
        is_playlist: bool,
        playlist_id: String,
        playlist_name: String,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            if let Some(col) = self.lib_cache.collection(&collection_id) {
                let song_ids: Vec<String> = col.tracks.iter().map(|t| t.id.clone()).collect();
                spawn_add_songs_to_playlist(
                    Arc::clone(amp),
                    playlist_id,
                    playlist_name,
                    song_ids,
                    self.ui_tx.clone(),
                    self.backend_tx.clone(),
                );
            } else {
                let kind = infer_collection_kind_from_id(&collection_id, Some(is_playlist));
                spawn_collection_context_fetch(
                    Arc::clone(amp),
                    self.storefront.clone(),
                    collection_id,
                    kind,
                    CollectionContextOp::AddToPlaylist {
                        playlist_id,
                        playlist_name,
                    },
                    self.backend_tx.clone(),
                    self.ui_tx.clone(),
                );
            }
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("Sign in to edit playlists".to_string()))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (collection_id, is_playlist, playlist_id, playlist_name);
    }

    pub(super) async fn create_playlist_and_add(
        &mut self,
        name: String,
        description: String,
        source_collection_id: String,
        is_playlist: bool,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            if let Some(collection) = self.lib_cache.collection(&source_collection_id) {
                let track_ids = collection_playlist_track_ids(collection);
                spawn_create_playlist(
                    Arc::clone(amp),
                    name,
                    description,
                    track_ids,
                    self.ui_tx.clone(),
                    self.backend_tx.clone(),
                );
            } else {
                let kind = infer_collection_kind_from_id(&source_collection_id, Some(is_playlist));
                spawn_collection_context_fetch(
                    Arc::clone(amp),
                    self.storefront.clone(),
                    source_collection_id,
                    kind,
                    CollectionContextOp::CreatePlaylist { name, description },
                    self.backend_tx.clone(),
                    self.ui_tx.clone(),
                );
            }
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    am_core::tr("Sign in to create playlists").to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (name, description, source_collection_id, is_playlist);
    }

    pub(super) async fn create_playlist_with_tracks(
        &mut self,
        name: String,
        description: String,
        track_ids: Vec<String>,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            spawn_create_playlist(
                Arc::clone(amp),
                name,
                description,
                track_ids,
                self.ui_tx.clone(),
                self.backend_tx.clone(),
            );
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    am_core::tr("Sign in to create playlists").to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (name, description, track_ids);
    }

    pub(super) async fn remove_track_from_playlist(
        &mut self,
        playlist_id: String,
        track_id: String,
        position: usize,
        auth_generation: u64,
    ) -> LoopStep {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            if !self
                .lib_cache
                .playlist_removals_pending
                .insert(playlist_id.clone())
            {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(
                        am_core::tr("Updating playlist…").to_owned(),
                    ))
                    .await;
                return LoopStep::SelectAgain;
            }
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let backend = self.backend_tx.clone();
            let id = playlist_id.clone();
            tokio::spawn(async move {
                if amp.auth_generation() != auth_generation {
                    return;
                }
                let result = amp
                    .remove_track_from_library_playlist_at(&id, position, &track_id)
                    .await;
                if amp.auth_generation() != auth_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        let _ = backend
                            .send(BackendAction::PlaylistTracksMutationCommitted {
                                playlist_id: id,
                                auth_generation,
                            })
                            .await;
                        let _ = ui
                            .send(UiUpdate::Toast(
                                am_core::tr("Removed track from playlist").to_string(),
                            ))
                            .await;
                    }
                    Err(err) => {
                        let _ = backend
                            .send(BackendAction::PlaylistRemovalFailed {
                                playlist_id: id,
                                auth_generation,
                            })
                            .await;
                        let _ = ui.send(UiUpdate::Toast(err.user_toast_message())).await;
                    }
                }
            });
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    am_core::tr("Sign in to edit playlists").to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (playlist_id, track_id, position, auth_generation);
        LoopStep::FinishIteration
    }

    #[cfg(feature = "online")]
    pub(super) async fn collection_context_action_ready(
        &mut self,
        collection: Arc<am_api::amp::CatalogCollection>,
        op: CollectionContextOp,
    ) {
        let collection_id = collection.id.clone();
        self.lib_cache
            .remember_visible_detail(&DetailData::Collection(Arc::clone(&collection)), true);
        match op {
            CollectionContextOp::Play => {
                let _ = self
                    .backend_tx
                    .try_send(BackendAction::PlayCollection { collection_id });
            }
            CollectionContextOp::Shuffle => {
                let _ = self
                    .backend_tx
                    .try_send(BackendAction::ShuffleCollection { collection_id });
            }
            CollectionContextOp::PlayTrack(track_index) => {
                let _ = self
                    .backend_tx
                    .try_send(BackendAction::PlayCollectionTrack {
                        collection_id,
                        track_index,
                    });
            }
            CollectionContextOp::EnqueueLast => {
                let _ = self
                    .backend_tx
                    .try_send(BackendAction::EnqueueCollection { collection_id });
            }
            CollectionContextOp::EnqueueNext => {
                let tracks: Vec<QueueTrack> = collection
                    .tracks
                    .iter()
                    .map(QueueTrack::from_catalog_song)
                    .collect();
                for track in tracks.into_iter().rev() {
                    self.queue_engine.push_next(track);
                }
                push_queue(
                    &self.ui_tx,
                    &self.mpris_upd_tx,
                    &self.queue_engine,
                    self.active_ctrl.is_some(),
                )
                .await;
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(
                        am_core::tr("Queued tracks to play next").to_string(),
                    ))
                    .await;
            }
            CollectionContextOp::AddToPlaylist {
                playlist_id,
                playlist_name,
            } => {
                if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
                    let song_ids: Vec<String> =
                        collection.tracks.iter().map(|t| t.id.clone()).collect();
                    spawn_add_songs_to_playlist(
                        Arc::clone(amp),
                        playlist_id,
                        playlist_name,
                        song_ids,
                        self.ui_tx.clone(),
                        self.backend_tx.clone(),
                    );
                }
            }
            CollectionContextOp::CreatePlaylist { name, description } => {
                if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
                    spawn_create_playlist(
                        Arc::clone(amp),
                        name,
                        description,
                        collection_playlist_track_ids(&collection),
                        self.ui_tx.clone(),
                        self.backend_tx.clone(),
                    );
                }
            }
        }
    }

    pub(super) async fn add_playlist_to_library(
        &mut self,
        playlist_id: String,
        auth_generation: u64,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let backend = self.backend_tx.clone();
            let ui = self.ui_tx.clone();
            tokio::spawn(async move {
                if amp.auth_generation() != auth_generation {
                    return;
                }
                let result = amp.add_playlist_to_library(&playlist_id).await;
                if amp.auth_generation() != auth_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        let _ = ui
                            .send(UiUpdate::CatalogItemAdded {
                                kind: SearchResultKind::Playlist,
                                id: playlist_id,
                                auth_generation,
                            })
                            .await;
                        let _ = backend
                            .send(BackendAction::PlaylistAddedToLibrary { auth_generation })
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
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    "Sign in to change your Library".to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (playlist_id, auth_generation);
    }

    pub(super) async fn remove_playlist_from_library(
        &mut self,
        playlist_id: String,
        auth_generation: u64,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let backend = self.backend_tx.clone();
            let id = playlist_id.clone();
            tokio::spawn(async move {
                if amp.auth_generation() != auth_generation {
                    return;
                }
                let result = amp.remove_playlist_from_library(&id).await;
                if amp.auth_generation() != auth_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        let _ = backend
                            .send(BackendAction::PlaylistDeleteCommitted {
                                playlist_id: id,
                                deleted: false,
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
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    "Sign in to change your Library".to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (playlist_id, auth_generation);
    }

    pub(super) async fn save_playlist_edits(
        &mut self,
        playlist_id: String,
        name: String,
        description: String,
        auth_generation: u64,
    ) -> LoopStep {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            if self
                .lib_cache
                .playlist_removals_pending
                .contains(&playlist_id)
            {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(
                        am_core::tr("Updating playlist…").to_owned(),
                    ))
                    .await;
                return LoopStep::SelectAgain;
            }
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let backend = self.backend_tx.clone();
            let id = playlist_id;
            tokio::spawn(async move {
                if amp.auth_generation() != auth_generation {
                    return;
                }
                let result = amp.edit_library_playlist(&id, &name, &description).await;
                if amp.auth_generation() != auth_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        let _ = backend
                            .send(BackendAction::PlaylistEditCommitted {
                                playlist_id: id,
                                name,
                                description,
                                auth_generation,
                            })
                            .await;
                        let _ = ui
                            .send(UiUpdate::Toast(am_core::tr("Playlist updated").to_string()))
                            .await;
                    }
                    Err(err) => {
                        let _ = ui.send(UiUpdate::Toast(err.user_toast_message())).await;
                    }
                }
            });
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("Sign in to edit playlists".to_string()))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (playlist_id, name, description, auth_generation);
        LoopStep::FinishIteration
    }

    pub(super) async fn playlist_edit_committed(
        &mut self,
        playlist_id: String,
        name: String,
        description: String,
    ) {
        #[cfg(feature = "online")]
        self.lib_cache
            .apply_playlist_edit(&playlist_id, &name, &description);
        let _ = self
            .ui_tx
            .send(UiUpdate::PlaylistEditCompleted {
                playlist_id,
                name,
                description,
            })
            .await;
    }

    pub(super) async fn delete_playlist(&mut self, playlist_id: String, auth_generation: u64) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let backend = self.backend_tx.clone();
            let id = playlist_id.clone();
            tokio::spawn(async move {
                if amp.auth_generation() != auth_generation {
                    return;
                }
                let result = amp.delete_library_playlist(&id).await;
                if amp.auth_generation() != auth_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        let _ = backend
                            .send(BackendAction::PlaylistDeleteCommitted {
                                playlist_id: id,
                                deleted: true,
                                auth_generation,
                            })
                            .await;
                    }
                    Err(err) => {
                        let _ = ui.send(UiUpdate::Toast(err.user_toast_message())).await;
                    }
                }
            });
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("Sign in to delete playlists".to_string()))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (playlist_id, auth_generation);
    }

    pub(super) async fn playlist_delete_committed(&mut self, playlist_id: String, deleted: bool) {
        #[cfg(feature = "online")]
        self.lib_cache
            .playlist_removals_pending
            .remove(&playlist_id);
        self.config
            .pinned_playlist_ids
            .retain(|id| id != &playlist_id);
        persist_config_async(&self.config, &self.config_path);
        #[cfg(feature = "online")]
        {
            self.lib_cache.cancel_detail(&DetailKey::Collection {
                kind: CatalogCollectionKind::Playlist,
                library: true,
                id: playlist_id.clone(),
            });
            self.lib_cache.visible_details.retain(|data| {
                !matches!(
                    data,
                    DetailData::Collection(collection) if collection.id == playlist_id
                )
            });
        }
        let _ = self
            .ui_tx
            .send(UiUpdate::PlaylistDeleteCompleted {
                playlist_id: playlist_id.clone(),
            })
            .await;
        let _ = self
            .ui_tx
            .send(UiUpdate::Toast(
                am_core::tr(if deleted {
                    "Playlist deleted"
                } else {
                    "Removed playlist from Library"
                })
                .to_string(),
            ))
            .await;
        let _ = self
            .backend_tx
            .send(BackendAction::RefreshSidebarPlaylists)
            .await;
        let _ = self
            .ui_tx
            .send(UiUpdate::PinnedPlaylists(
                self.config.pinned_playlist_ids.clone(),
            ))
            .await;
    }

    pub(super) async fn playlist_added_to_library(&mut self) {
        let _ = self
            .ui_tx
            .send(UiUpdate::Toast(
                am_core::tr("Added playlist to Library").to_string(),
            ))
            .await;
        let _ = self
            .backend_tx
            .send(BackendAction::RefreshSidebarPlaylists)
            .await;
    }

    pub(super) async fn playlist_library_mutation_failed(&mut self, message: String) {
        let _ = self.ui_tx.send(UiUpdate::Toast(message)).await;
    }

    pub(super) async fn playlist_removal_failed(&mut self, playlist_id: String) {
        #[cfg(feature = "online")]
        self.lib_cache
            .playlist_removals_pending
            .remove(&playlist_id);
        let _ = playlist_id;
    }

    pub(super) async fn playlist_tracks_mutation_committed(&mut self, playlist_id: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            for tab in [LibraryTab::Playlists, LibraryTab::RecentlyAdded] {
                self.lib_cache.pages[library_tab_index(tab)].invalidate();
            }
            self.lib_cache.refresh_playlist_detail(
                amp,
                &self.storefront,
                &playlist_id,
                &self.detail_fetch_tx,
            );
            spawn_sidebar_playlists_fetch(
                amp,
                &mut self.lib_cache.sidebar_seq,
                &mut self.lib_cache.sidebar_in_flight,
                &self.sidebar_pl_tx,
            );
        }
        let _ = playlist_id;
    }

    pub(super) async fn toggle_pin_playlist(&mut self, playlist_id: String, pinned: bool) {
        self.config
            .pinned_playlist_ids
            .retain(|id| id != &playlist_id);
        if pinned {
            self.config.pinned_playlist_ids.insert(0, playlist_id);
        }
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::PinnedPlaylists(
                self.config.pinned_playlist_ids.clone(),
            ))
            .await;
        let _ = self
            .ui_tx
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

    pub(super) async fn copy_collection_link(&mut self, collection_id: String, is_playlist: bool) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let amp = Arc::clone(amp);
            let sf = self.storefront.clone();
            let ui = self.ui_tx.clone();
            let kind = if is_playlist {
                CatalogCollectionKind::Playlist
            } else {
                CatalogCollectionKind::Album
            };
            let cached_catalog_id = if !is_playlist && collection_id.starts_with("l.") {
                self.lib_cache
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
                    amp.resolve_catalog_collection_id(&collection_id, kind)
                        .await
                };
                match resolved {
                    Ok(Some(cid)) => {
                        let seg = if is_playlist { "playlist" } else { "album" };
                        let url = format!("https://music.apple.com/{sf}/{seg}/{cid}");
                        let _ = ui
                            .send(UiUpdate::CopyTextToClipboard {
                                text: url,
                                toast: am_core::tr("Copied Apple Music link").to_string(),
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

    pub(super) async fn copy_collection_embed_code(
        &mut self,
        collection_id: String,
        is_playlist: bool,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let amp = Arc::clone(amp);
            let sf = self.storefront.clone();
            let ui = self.ui_tx.clone();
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
                        let url = format!("https://music.apple.com/{sf}/{segment}/{catalog_id}");
                        let code = apple_music_embed_iframe(&url, false);
                        let _ = ui
                            .send(UiUpdate::CopyTextToClipboard {
                                text: code,
                                toast: am_core::tr("Copied Apple Music embed code").to_string(),
                            })
                            .await;
                    }
                    Ok(None) => {
                        let _ = ui
                            .send(UiUpdate::Toast(
                                am_core::tr("No public Apple Music link available").to_string(),
                            ))
                            .await;
                    }
                    Err(error) => {
                        let _ = ui.send(UiUpdate::Toast(error.user_toast_message())).await;
                    }
                }
            });
        }
        #[cfg(not(feature = "online"))]
        let _ = (collection_id, is_playlist);
    }

    pub(super) async fn play_artist_context(
        &mut self,
        artist_id: String,
        name: String,
        shuffle: bool,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            if let Some(task) = self.lib_cache.library_artist_play.take() {
                task.abort();
            }
            self.lib_cache.library_artist_play_request =
                self.lib_cache.library_artist_play_request.wrapping_add(1);
            let request = self.lib_cache.library_artist_play_request;
            let session = self.active_session_id;
            let (amp, sf, ui, backend) = (
                Arc::clone(amp),
                self.storefront.clone(),
                self.ui_tx.clone(),
                self.backend_tx.clone(),
            );
            self.lib_cache.library_artist_play = Some(tokio::spawn(async move {
                let res = if artist_id.starts_with("r.") {
                    match amp.fetch_library_artist_albums(&sf, &artist_id, 100).await {
                        Ok(albums) => {
                            let ids: Vec<String> = albums.into_iter().map(|a| a.id).collect();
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
                        let _ = backend.try_send(BackendAction::LibraryArtistPlaybackReady {
                            request,
                            session,
                            name,
                            shuffle,
                            tracks,
                            start_index: None,
                            saved_albums,
                        });
                    }
                    Ok(_) => {
                        let _ = ui.try_send(UiUpdate::Toast(
                            am_core::tr("No playable tracks found for this artist").to_string(),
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

    pub(super) async fn load_artist_favorite(
        &mut self,
        artist_id: String,
        catalog_id: Option<String>,
        account_epoch: u64,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let catalog_id = catalog_id
                .or_else(|| {
                    if artist_id.starts_with("r.") {
                        self.lib_cache
                            .artist_catalog_ids
                            .get(&artist_id)
                            .cloned()
                            .flatten()
                    } else {
                        Some(artist_id.clone())
                    }
                })
                .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()));
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            tokio::spawn(async move {
                let requested_catalog_id = catalog_id.clone();
                let result = if let Some(catalog_id) = catalog_id {
                    amp.artist_is_favorite(&catalog_id)
                        .await
                        .map(|favorite| (Some(catalog_id), favorite))
                } else if artist_id.starts_with("r.") && !artist_id.contains(['/', '?', '#']) {
                    amp.fetch_library_artist(&artist_id)
                        .await
                        .map(|(artist, favorite)| (artist.catalog_id, favorite))
                } else {
                    Err(AmpError::NotFound(artist_id.clone()))
                };
                let (catalog_id, favorite) = match result {
                    Ok((catalog_id, favorite)) => (catalog_id, Some(favorite)),
                    Err(_) => (requested_catalog_id, None),
                };
                let _ = ui.try_send(UiUpdate::ArtistFavoriteLoaded {
                    artist_id,
                    catalog_id,
                    favorite,
                    account_epoch,
                });
            });
        } else {
            let _ = self.ui_tx.try_send(UiUpdate::ArtistFavoriteLoaded {
                artist_id,
                catalog_id,
                favorite: None,
                account_epoch,
            });
        }
        #[cfg(not(feature = "online"))]
        let _ = self.ui_tx.try_send(UiUpdate::ArtistFavoriteLoaded {
            artist_id,
            catalog_id,
            favorite: None,
            account_epoch,
        });
    }

    pub(super) async fn toggle_artist_favorite_context(
        &mut self,
        artist_id: String,
        favorite: bool,
        account_epoch: u64,
        auth_generation: u64,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let cached_catalog = if artist_id.starts_with("r.") {
                self.lib_cache
                    .artist_catalog_ids
                    .get(&artist_id)
                    .cloned()
                    .flatten()
            } else {
                Some(artist_id.clone())
            };
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            tokio::spawn(async move {
                if amp.auth_generation() != auth_generation {
                    return;
                }
                let resolved = if let Some(cid) = cached_catalog {
                    Ok(Some(cid))
                } else {
                    amp.fetch_library_artist(&artist_id)
                        .await
                        .map(|(a, _)| a.catalog_id)
                };
                if amp.auth_generation() != auth_generation {
                    return;
                }
                match resolved {
                    Ok(Some(cid)) => {
                        if amp.auth_generation() != auth_generation {
                            return;
                        }
                        let final_fav = match amp.set_artist_favorite(&cid, favorite).await {
                            Ok(()) => favorite,
                            Err(err) => {
                                if amp.auth_generation() != auth_generation {
                                    return;
                                }
                                let _ = ui.try_send(UiUpdate::Toast(err.user_toast_message()));
                                !favorite
                            }
                        };
                        if amp.auth_generation() != auth_generation {
                            return;
                        }
                        let _ = ui.try_send(UiUpdate::ArtistFavoriteChanged {
                            artist_id: cid,
                            favorite: final_fav,
                            account_epoch,
                        });
                    }
                    Ok(None) => {
                        let _ = ui.try_send(UiUpdate::Toast(
                            am_core::tr("Catalog artist unavailable for favorite").to_string(),
                        ));
                    }
                    Err(err) => {
                        let _ = ui.try_send(UiUpdate::Toast(err.user_toast_message()));
                    }
                }
            });
        } else {
            let _ = self.ui_tx.try_send(UiUpdate::Toast(
                am_core::tr("Sign in to favorite artists").to_string(),
            ));
        }
        #[cfg(not(feature = "online"))]
        let _ = (artist_id, favorite, account_epoch, auth_generation);
    }

    pub(super) async fn copy_artist_link(&mut self, artist_id: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let cached_catalog = if artist_id.starts_with("r.") {
                self.lib_cache
                    .artist_catalog_ids
                    .get(&artist_id)
                    .cloned()
                    .flatten()
            } else {
                Some(artist_id.clone())
            };
            let amp = Arc::clone(amp);
            let sf = self.storefront.clone();
            let ui = self.ui_tx.clone();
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
                        let url = format!("https://music.apple.com/{sf}/artist/{cid}");
                        let _ = ui
                            .send(UiUpdate::CopyTextToClipboard {
                                text: url,
                                toast: am_core::tr("Copied Apple Music link").to_string(),
                            })
                            .await;
                    }
                    Ok(None) => {
                        let _ = ui
                            .send(UiUpdate::Toast(
                                am_core::tr("No public Apple Music artist link available")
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
        let _ = artist_id;
    }

    pub(super) async fn toggle_pin_artist(&mut self, artist_id: String, pinned: bool) {
        self.config.pinned_artist_ids.retain(|id| id != &artist_id);
        if pinned {
            self.config.pinned_artist_ids.insert(0, artist_id);
        }
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::PinnedArtists(
                self.config.pinned_artist_ids.clone(),
            ))
            .await;
        let _ = self
            .ui_tx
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

    pub(super) async fn toggle_pin_album(&mut self, album_id: String, pinned: bool) {
        self.config.pinned_album_ids.retain(|id| id != &album_id);
        if pinned {
            self.config.pinned_album_ids.insert(0, album_id);
        }
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::PinnedAlbums(self.config.pinned_album_ids.clone()))
            .await;
        let _ = self
            .ui_tx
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

    pub(super) async fn toggle_pin_song(&mut self, song_id: String, pinned: bool) {
        self.config.pinned_song_ids.retain(|id| id != &song_id);
        if pinned {
            self.config.pinned_song_ids.insert(0, song_id);
        }
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::PinnedSongs(self.config.pinned_song_ids.clone()))
            .await;
        let _ = self
            .ui_tx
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

    pub(super) async fn set_entity_favorite(
        &mut self,
        kind: am_ui::EntityRatingKind,
        id: String,
        favorite: bool,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let resource_kind = match kind {
                EntityRatingKind::Album => RatingResourceKind::Album,
                EntityRatingKind::Playlist => RatingResourceKind::Playlist,
                EntityRatingKind::Artist => RatingResourceKind::Artist,
                EntityRatingKind::Station => RatingResourceKind::Station,
            };
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let _ = self
                .ui_tx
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
                        let _ = ui.send(UiUpdate::Toast(err.user_toast_message())).await;
                    }
                }
            });
        } else {
            let _ = (kind, id, favorite);
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    am_core::tr("Sign in to rate items").to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = (kind, id, favorite);
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    am_core::tr("Sign in to rate items").to_string(),
                ))
                .await;
        }
    }

    pub(super) async fn suggest_less_entity(&mut self, kind: am_ui::EntityRatingKind, id: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let resource_kind = match kind {
                EntityRatingKind::Album => RatingResourceKind::Album,
                EntityRatingKind::Playlist => RatingResourceKind::Playlist,
                EntityRatingKind::Artist => RatingResourceKind::Artist,
                EntityRatingKind::Station => RatingResourceKind::Station,
            };
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            tokio::spawn(async move {
                match amp
                    .set_entity_rating(resource_kind, &id, SongRating::Dislike)
                    .await
                {
                    Ok(()) => {
                        if matches!(kind, EntityRatingKind::Album | EntityRatingKind::Playlist) {
                            let _ = ui
                                .send(UiUpdate::CollectionFavoriteChanged {
                                    id,
                                    favorite: false,
                                })
                                .await;
                        }
                        let _ = ui
                            .send(UiUpdate::Toast(
                                am_core::tr("We’ll suggest less like this").to_string(),
                            ))
                            .await;
                    }
                    Err(err) => {
                        let _ = ui.send(UiUpdate::Toast(err.user_toast_message())).await;
                    }
                }
            });
        } else {
            let _ = (kind, id);
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    am_core::tr("Sign in to rate items").to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = (kind, id);
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    am_core::tr("Sign in to rate items").to_string(),
                ))
                .await;
        }
    }

    pub(super) async fn set_album_membership(&mut self, album_id: String, in_library: bool) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let mut_tx = self.lib_mutation_tx.clone();
            let mutation_id = if in_library && album_id.starts_with("l.") {
                self.lib_cache
                    .collection(&album_id)
                    .and_then(|collection| collection.album.as_ref())
                    .and_then(|album| album.catalog_id.clone())
                    .unwrap_or_else(|| album_id.clone())
            } else {
                album_id.clone()
            };
            tokio::spawn(async move {
                let result = if in_library {
                    amp.add_album_to_library(&mutation_id).await
                } else {
                    amp.remove_album_from_library(&mutation_id).await
                };
                match result {
                    Ok(()) => {
                        let _ = mut_tx
                            .send(LibraryMutationEvent::AlbumMembershipChanged {
                                album_id,
                                in_library,
                            })
                            .await;
                        let _ = ui.try_send(UiUpdate::Toast(
                            if in_library {
                                "Added album to Library"
                            } else {
                                "Removed album from Library"
                            }
                            .into(),
                        ));
                    }
                    Err(error) => {
                        let _ = ui.try_send(UiUpdate::Toast(error.user_toast_message()));
                    }
                }
            });
        } else {
            let _ = self
                .ui_tx
                .try_send(UiUpdate::Toast("Sign in to change your Library".into()));
        }
        #[cfg(not(feature = "online"))]
        let _ = (album_id, in_library);
    }

    pub(super) async fn toggle_artist_favorite(
        &mut self,
        artist_id: String,
        favorite: bool,
        account_epoch: u64,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            tokio::spawn(async move {
                let favorite = match amp.set_artist_favorite(&artist_id, favorite).await {
                    Ok(()) => favorite,
                    Err(error) => {
                        let _ = ui.try_send(UiUpdate::Toast(error.user_toast_message()));
                        !favorite
                    }
                };
                let _ = ui.try_send(UiUpdate::ArtistFavoriteChanged {
                    artist_id,
                    favorite,
                    account_epoch,
                });
            });
        } else {
            let _ = self
                .ui_tx
                .try_send(UiUpdate::Toast("Sign in to favorite artists".into()));
        }
        #[cfg(not(feature = "online"))]
        let _ = (artist_id, favorite, account_epoch);
    }

    pub(super) async fn remove_track_from_library(&mut self, track_id: String, library_id: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let mut_tx = self.lib_mutation_tx.clone();
            tokio::spawn(async move {
                match amp.remove_song_from_library(&library_id).await {
                    Ok(()) => {
                        let _ = ui
                            .send(UiUpdate::TrackLibraryChanged {
                                track_id,
                                library_id: None,
                            })
                            .await;
                        let _ = mut_tx
                            .send(LibraryMutationEvent::RemovedTrackFromLibrary { library_id })
                            .await;
                        let _ = ui
                            .send(UiUpdate::Toast("Removed song from Library".into()))
                            .await;
                    }
                    Err(error) => {
                        let _ = ui.send(UiUpdate::Toast(error.user_toast_message())).await;
                    }
                }
            });
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    "Sign in to remove songs from Library".into(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (track_id, library_id);
    }

    pub(super) async fn add_track_to_library(&mut self, track_id: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let mut_tx = self.lib_mutation_tx.clone();
            let auth_generation = amp.auth_generation();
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
                        let _ = ui
                            .send(UiUpdate::CatalogItemAdded {
                                kind: SearchResultKind::Song,
                                id: catalog_id.clone(),
                                auth_generation,
                            })
                            .await;
                        if let Ok(ids) = amp
                            .fetch_library_song_ids(std::slice::from_ref(&catalog_id))
                            .await
                            && amp.auth_generation() == auth_generation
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
                        let _ = mut_tx.send(LibraryMutationEvent::AddedTrackToLibrary).await;
                        let _ = ui.send(UiUpdate::Toast("已添加到资料库".to_string())).await;
                    }
                    Err(e) => {
                        let _ = ui.send(UiUpdate::Toast(e.user_toast_message())).await;
                    }
                }
            });
        } else {
            let _ = (track_id,);
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    "请先登录 Apple Music 账号后再添加到资料库".to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = track_id;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("离线构建不支持添加到资料库".to_string()))
                .await;
        }
    }

    pub(super) async fn request_add_track_to_playlist(&mut self, track_id: String) {
        let track_title = self
            .queue_engine
            .current_track()
            .filter(|t| t.id == track_id)
            .or_else(|| self.search_song_cache.get(&track_id))
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "当前曲目".to_string());
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let auth_generation = amp.auth_generation();
            let cached_playlists: Vec<(String, String)> = self
                .lib_cache
                .sidebar_playlists
                .iter()
                .filter(|p| p.can_edit == Some(true) && !p.is_favorite_songs)
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect();
            if !cached_playlists.is_empty() {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::ShowPlaylistPicker {
                        track_id,
                        track_title,
                        playlists: cached_playlists,
                        auth_generation,
                    })
                    .await;
            } else {
                let amp = Arc::clone(amp);
                let ui = self.ui_tx.clone();
                tokio::spawn(async move {
                    let result = amp.fetch_sidebar_playlists(50, 0).await;
                    if amp.auth_generation() != auth_generation {
                        return;
                    }
                    match result {
                        Ok(page) => {
                            let playlists: Vec<(String, String)> = page
                                .items
                                .into_iter()
                                .filter(|p| p.can_edit == Some(true) && !p.is_favorite_songs)
                                .map(|p| (p.id, p.name))
                                .collect();
                            if playlists.is_empty() {
                                let _ = ui
                                    .send(UiUpdate::Toast(
                                        am_core::tr("No playlists available").to_string(),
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
                            let _ = ui.send(UiUpdate::Toast(e.user_toast_message())).await;
                        }
                    }
                });
            }
        } else {
            let _ = (track_id, track_title);
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    "请先登录 Apple Music 账号后再添加到播放列表".to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = (track_id, track_title);
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("离线构建不支持添加到播放列表".to_string()))
                .await;
        }
    }

    pub(super) async fn confirm_add_track_to_playlist(
        &mut self,
        track_id: String,
        playlist_id: String,
        playlist_name: String,
        auth_generation: u64,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            spawn_add_songs_to_playlist(
                Arc::clone(amp),
                playlist_id,
                playlist_name,
                vec![track_id],
                self.ui_tx.clone(),
                self.backend_tx.clone(),
            );
        } else {
            let _ = (track_id, playlist_id, playlist_name, auth_generation);
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    "请先登录 Apple Music 账号后再添加到播放列表".to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = (track_id, playlist_id, playlist_name, auth_generation);
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("离线构建不支持添加到播放列表".to_string()))
                .await;
        }
    }
}
