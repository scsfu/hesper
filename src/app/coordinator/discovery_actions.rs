use super::*;

impl BackendCoordinator {
    pub(super) async fn autoplay_fetched(&mut self, ap_outcome: AutoplayFetchOutcome) {
        self.autoplay_in_flight = false;
        let play_now = self.autoplay_play_when_ready;
        self.autoplay_play_when_ready = false;

        #[cfg(feature = "online")]
        if self
            .queue_engine
            .current_track()
            .is_some_and(|t| am_core::is_live_track_id(&t.id))
        {
            return;
        }
        #[cfg(feature = "online")]
        match ap_outcome.result {
            Ok(songs) => {
                let existing: HashSet<String> = self
                    .queue_engine
                    .queue()
                    .iter()
                    .map(|t| t.id.clone())
                    .collect();
                let mut new_tracks = Vec::new();
                for song in songs {
                    if !existing.contains(&song.id) {
                        let qt = QueueTrack::from_catalog_song(&song);
                        self.search_song_cache.insert(qt.id.clone(), qt.clone());
                        new_tracks.push(qt);
                    }
                }
                let first_new_idx = self.queue_engine.len();
                let added = self.queue_engine.extend_autoplay(new_tracks);
                if added > 0 {
                    self.last_autoplay_empty_seed = None;
                    if play_now
                        && let Some(track) = self.queue_engine.select_index(first_new_idx).cloned()
                    {
                        push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
                        self.active_session_id = self.active_session_id.wrapping_add(1);
                        start_track_session(
                            self.active_session_id,
                            track,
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
                    } else {
                        push_queue(
                            &self.ui_tx,
                            &self.mpris_upd_tx,
                            &self.queue_engine,
                            self.active_ctrl.is_some(),
                        )
                        .await;
                    }
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Status(format!(
                            "∞ Autoplay added {added} related tracks"
                        )))
                        .await;
                } else {
                    self.last_autoplay_empty_seed = Some(ap_outcome.seed_track_id);
                    if play_now {
                        let eng = Arc::clone(&self.engine);
                        let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                        push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, false)
                            .await;
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Status(
                                "∞ Autoplay found no more related tracks".to_string(),
                            ))
                            .await;
                    }
                }
            }
            Err(e) => {
                self.last_autoplay_empty_seed = Some(ap_outcome.seed_track_id);
                if play_now {
                    let eng = Arc::clone(&self.engine);
                    let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                    push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, false).await;
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(format!("∞ Autoplay failed: {e}")))
                        .await;
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = (ap_outcome, play_now);
    }

    pub(super) async fn station_fetched(&mut self, station_res: StationResult) {
        // A slow next-tracks response must not replace a newer live session.
        let (session, station_res) = station_res;
        if session != self.active_session_id {
            return;
        }
        #[cfg(feature = "online")]
        match station_res {
            Ok((station_id, station_name, tracks)) => {
                if tracks.is_empty() {
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast("未能获取到可播放电台曲目".to_string()))
                        .await;
                } else {
                    self.last_autoplay_empty_seed = None;
                    self.station_last_empty_id = None;
                    for t in &tracks {
                        self.search_song_cache.insert(t.id.clone(), t.clone());
                    }
                    let count = tracks.len();
                    self.queue_engine.replace_queue_with_source(
                        tracks,
                        Some(0),
                        QueueSource::Station {
                            id: station_id,
                            name: station_name.clone(),
                        },
                    );
                    let first = self
                        .queue_engine
                        .current_track()
                        .cloned()
                        .expect("non-empty station");
                    push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
                    self.active_session_id = self.active_session_id.wrapping_add(1);
                    start_track_session(
                        self.active_session_id,
                        first.clone(),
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
                    maybe_spawn_station_continuation(
                        &self.queue_engine,
                        &mut self.station_cont_in_flight,
                        false,
                        &mut self.station_cont_play_when_ready,
                        &mut self.station_last_empty_id,
                        self.amp_client.as_ref(),
                        self.library_signed_in,
                        &self.station_next_tx,
                    );
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(format!(
                            "已开启电台「{station_name}」（{count} 首）"
                        )))
                        .await;
                }
            }
            Err(msg) => {
                let _ = self.ui_tx.send(UiUpdate::Toast(msg)).await;
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = station_res;
    }

    pub(super) async fn home_fetched(&mut self, home_outcome: HomeFetchOutcome) {
        #[cfg(feature = "online")]
        {
            if home_outcome.request_seq == self.lib_cache.discovery.home_seq {
                self.lib_cache.discovery.home_in_flight = false;
                match home_outcome.result {
                    Ok(data) => {
                        let vm = home_data_to_ui(
                            &data,
                            true,
                            &self.storefront,
                            &mut self.search_song_cache,
                            &mut self.search_kind_cache,
                            &mut self.lib_cache.collection_kinds,
                        );
                        self.lib_cache.discovery.home_cache = Some(CachedEntry {
                            value: vm.clone(),
                            fetched_at: Instant::now(),
                            signed_in: true,
                            genre_id: None,
                        });
                        let _ = self.ui_tx.send(UiUpdate::HomeLoaded(vm)).await;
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
                            let _ = self
                                .ui_tx
                                .send(UiUpdate::HomeLoaded(HomePageViewModel {
                                    signed_in: self.library_signed_in,
                                    shelves: Vec::new(),
                                    status_message: format!("Home load failed: {e}"),
                                }))
                                .await;
                            let _ = self
                                .ui_tx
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

    pub(super) async fn new_fetched(&mut self, new_outcome: NewFetchOutcome) {
        #[cfg(feature = "online")]
        {
            if new_outcome.request_seq == self.lib_cache.discovery.new_seq {
                self.lib_cache.discovery.new_in_flight = false;
                match new_outcome.result {
                    Ok(data) => {
                        let (vm, queue_tracks) = new_data_to_ui(
                            &data,
                            new_outcome.genre_id.clone(),
                            &self.storefront,
                            self.queue_engine.current_track().map(|t| t.id.as_str()),
                            &mut self.search_song_cache,
                            &mut self.search_kind_cache,
                            &mut self.lib_cache.collection_kinds,
                        );
                        self.lib_cache.discovery.new_top_songs = queue_tracks;
                        self.lib_cache.discovery.new_cache = Some(CachedEntry {
                            value: vm.clone(),
                            fetched_at: Instant::now(),
                            signed_in: new_outcome.signed_in,
                            genre_id: new_outcome.genre_id,
                        });
                        let _ = self.ui_tx.send(UiUpdate::NewLoaded(vm)).await;
                    }
                    Err(e) => {
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::NewLoaded(NewPageViewModel {
                                selected_genre_id: new_outcome.genre_id,
                                status_message: format!("Failed to load New: {e}"),
                                ..Default::default()
                            }))
                            .await;
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(format!("Failed to load New: {e}")))
                            .await;
                    }
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = new_outcome;
    }

    pub(super) async fn radio_fetched(&mut self, radio_outcome: RadioFetchOutcome) {
        #[cfg(feature = "online")]
        {
            if radio_outcome.request_seq == self.lib_cache.discovery.radio_seq {
                self.lib_cache.discovery.radio_in_flight = false;
                match radio_outcome.result {
                    Ok(data) => {
                        let vm = radio_data_to_ui(
                            &data,
                            radio_outcome.signed_in,
                            &self.storefront,
                            &mut self.search_song_cache,
                            &mut self.search_kind_cache,
                            &mut self.lib_cache.collection_kinds,
                        );
                        self.lib_cache.discovery.radio_cache = Some(CachedEntry {
                            value: vm.clone(),
                            fetched_at: Instant::now(),
                            signed_in: radio_outcome.signed_in,
                            genre_id: None,
                        });
                        let _ = self.ui_tx.send(UiUpdate::RadioLoaded(vm)).await;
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
                            let _ = self
                                .ui_tx
                                .send(UiUpdate::RadioLoaded(RadioPageViewModel {
                                    signed_in: self.library_signed_in,
                                    status_message: format!("Failed to load Radio: {e}"),
                                    ..Default::default()
                                }))
                                .await;
                            let _ = self
                                .ui_tx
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

    pub(super) async fn search_completed(&mut self, outcome: SearchOutcome) {
        self.search_job = Box::pin(std::future::pending());
        #[cfg(feature = "online")]
        {
            let result = outcome
                .result
                .map(|data| {
                    Box::new(search_results_to_ui(
                        data,
                        !self.wrapper_state.is_authenticated_online(),
                        &mut self.search_song_cache,
                        &mut self.search_kind_cache,
                    ))
                })
                .map_err(|err| format!("{}: {err}", am_core::tr("Search failed")));
            let _ = self
                .ui_tx
                .send(UiUpdate::SearchResults {
                    request_id: outcome.request_id,
                    result,
                })
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = outcome;
    }

    pub(super) async fn search_landing_fetched(&mut self, sl_outcome: SearchLandingOutcome) {
        #[cfg(feature = "online")]
        {
            if sl_outcome.request_seq == self.lib_cache.discovery.search_landing_seq {
                self.lib_cache.discovery.search_landing_in_flight = false;
                match sl_outcome.result {
                    Ok(data) => {
                        let vm = search_landing_to_ui(&data);
                        self.lib_cache.discovery.search_landing_cache = Some(CachedEntry {
                            value: vm.clone(),
                            fetched_at: Instant::now(),
                            signed_in: false,
                            genre_id: None,
                        });
                        let _ = self.ui_tx.send(UiUpdate::SearchLandingLoaded(vm)).await;
                    }
                    Err(e) => {
                        let _ = self
                            .ui_tx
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

    pub(super) async fn drilldown_fetched(&mut self, dd_outcome: BrowseDrilldownOutcome) {
        #[cfg(feature = "online")]
        {
            if dd_outcome.request_seq == self.lib_cache.discovery.drilldown_seq {
                match dd_outcome.result {
                    Ok((page, songs, subtitle)) => {
                        let current_id = self.queue_engine.current_track().map(|t| t.id.as_str());
                        let ui_shelves = page
                            .shelves
                            .iter()
                            .map(|s| {
                                discovery_shelf_to_ui(
                                    s,
                                    &self.storefront,
                                    &mut self.search_song_cache,
                                    &mut self.search_kind_cache,
                                    &mut self.lib_cache.collection_kinds,
                                )
                            })
                            .collect();
                        let mut queue_tracks = Vec::with_capacity(songs.len());
                        let mut ui_songs = Vec::with_capacity(songs.len());
                        for (idx, s) in songs.iter().enumerate() {
                            let qt = QueueTrack::from_catalog_song(s);
                            self.search_song_cache.insert(qt.id.clone(), qt.clone());
                            queue_tracks.push(qt);
                            ui_songs.push(catalog_song_to_track_list_item(idx, s, current_id));
                        }
                        self.lib_cache.discovery.drilldown_title = dd_outcome.title.clone();
                        self.lib_cache.discovery.drilldown_top_songs = queue_tracks;
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::BrowseDrilldownLoaded(BrowseDrilldownViewModel {
                                title: dd_outcome.title,
                                subtitle,
                                hero_artwork_url: page.hero_artwork_url,
                                hero_artwork_size: page.hero_artwork_size,
                                description: page.description,
                                shelves: ui_shelves,
                                songs: ui_songs,
                            }))
                            .await;
                    }
                    Err(e) => {
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(format!("Failed to load category: {e}")))
                            .await;
                    }
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = dd_outcome;
    }

    pub(super) async fn station_continuation_fetched(
        &mut self,
        sc_outcome: StationContinuationOutcome,
    ) -> LoopStep {
        self.station_cont_in_flight = false;
        let play_now = self.station_cont_play_when_ready;
        self.station_cont_play_when_ready = false;

        #[cfg(feature = "online")]
        {
            let matches_active_station = matches!(
                self.queue_engine.source(),
                QueueSource::Station { id, .. } if id == &sc_outcome.station_id
            );
            if !matches_active_station {
                return LoopStep::SelectAgain;
            }
            match sc_outcome.result {
                Ok(songs) => {
                    let mut existing: HashSet<String> = self
                        .queue_engine
                        .queue()
                        .iter()
                        .map(|t| t.id.clone())
                        .collect();
                    for h in self.queue_engine.history().iter().take(10) {
                        existing.insert(h.id.clone());
                    }
                    let mut new_tracks = Vec::new();
                    for song in songs {
                        if !existing.contains(&song.id) {
                            existing.insert(song.id.clone());
                            let qt = QueueTrack::from_catalog_song(&song);
                            self.search_song_cache.insert(qt.id.clone(), qt.clone());
                            new_tracks.push(qt);
                        }
                    }
                    let first_new_idx = self.queue_engine.len();
                    let added = self.queue_engine.extend(new_tracks);
                    if added > 0 {
                        self.station_last_empty_id = None;
                        if play_now
                            && let Some(track) =
                                self.queue_engine.select_index(first_new_idx).cloned()
                        {
                            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true)
                                .await;
                            self.active_session_id = self.active_session_id.wrapping_add(1);
                            start_track_session(
                                self.active_session_id,
                                track,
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
                        } else {
                            push_queue(
                                &self.ui_tx,
                                &self.mpris_upd_tx,
                                &self.queue_engine,
                                self.active_ctrl.is_some(),
                            )
                            .await;
                        }
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Status(format!(
                                "Radio station queued {added} more tracks"
                            )))
                            .await;
                    } else {
                        self.station_last_empty_id = Some(sc_outcome.station_id);
                        if play_now {
                            let eng = Arc::clone(&self.engine);
                            let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, false)
                                .await;
                            let _ = self
                                .ui_tx
                                .send(UiUpdate::Toast(
                                    "No more playable tracks available for this station"
                                        .to_string(),
                                ))
                                .await;
                        }
                    }
                }
                Err(e) => {
                    self.station_last_empty_id = Some(sc_outcome.station_id);
                    if play_now {
                        let eng = Arc::clone(&self.engine);
                        let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                        push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, false)
                            .await;
                        let _ = self
                            .ui_tx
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
        LoopStep::FinishIteration
    }

    pub(super) async fn search_submitted(&mut self, request: am_ui::SearchRequest) -> LoopStep {
        let request_id = request.request_id.into_bytes();
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.clone() {
            let sf = self.storefront.clone();
            self.search_job = Box::pin(async move {
                let section = request.section.and_then(api_search_section);
                let result = amp
                    .search_page(
                        &sf,
                        &request.query,
                        request.library,
                        section,
                        request.offset,
                        20,
                    )
                    .await;
                SearchOutcome { request_id, result }
            });
            return LoopStep::SelectAgain;
        }
        let _ = self
            .ui_tx
            .send(UiUpdate::SearchResults {
                request_id,
                result: Err("Online search unavailable".to_owned()),
            })
            .await;
        LoopStep::FinishIteration
    }

    pub(super) async fn open_search_result(&mut self, item: am_ui::SearchResultItem) {
        if let Some(track) = self.search_song_cache.get(&item.id).cloned() {
            #[cfg(feature = "online")]
            {
                self.last_autoplay_empty_seed = None;
            }
            // 搜索结果内点播单曲：仅将该单曲入队
            self.queue_engine
                .replace_single_track(track.clone(), QueueSource::SearchSingle);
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
                // 搜索单曲开播时若开启了 ∞ 自动播放，立即在后台预填类似歌曲进「继续播放」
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

    pub(super) async fn load_home(&mut self, force: bool) {
        #[cfg(feature = "online")]
        {
            self.active_sidebar_page = SidebarPage::Home;
        }
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            spawn_discovery_for_page_if_needed(
                &SidebarPage::Home,
                force,
                amp,
                &self.storefront,
                self.library_signed_in,
                !self.wrapper_state.is_authenticated_online(),
                &mut self.lib_cache.discovery,
                &self.disc_txs,
                &self.ui_tx,
            )
            .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = force;
            let _ = self
                .ui_tx
                .send(UiUpdate::HomeLoaded(HomePageViewModel::default()))
                .await;
        }
    }

    pub(super) async fn load_new(&mut self, force: bool, genre_id: Option<String>) {
        #[cfg(feature = "online")]
        {
            self.active_sidebar_page = SidebarPage::New;
        }
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let ttl = LIBRARY_CACHE_TTL;
            if !force
                && let Some(entry) = self.lib_cache.discovery.new_cache.as_ref()
                && entry.fetched_at.elapsed() < ttl
                && entry.signed_in == self.library_signed_in
                && entry.genre_id == genre_id
            {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::NewLoaded(entry.value.clone()))
                    .await;
            } else {
                spawn_new_fetch(
                    amp,
                    &self.storefront,
                    self.library_signed_in,
                    genre_id,
                    &mut self.lib_cache.discovery,
                    &self.disc_txs.new,
                );
            }
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = (force, genre_id);
            let _ = self
                .ui_tx
                .send(UiUpdate::NewLoaded(NewPageViewModel::default()))
                .await;
        }
    }

    pub(super) async fn load_radio(&mut self, force: bool) {
        #[cfg(feature = "online")]
        {
            self.active_sidebar_page = SidebarPage::Radio;
        }
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            spawn_discovery_for_page_if_needed(
                &SidebarPage::Radio,
                force,
                amp,
                &self.storefront,
                self.library_signed_in,
                !self.wrapper_state.is_authenticated_online(),
                &mut self.lib_cache.discovery,
                &self.disc_txs,
                &self.ui_tx,
            )
            .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = force;
            let _ = self
                .ui_tx
                .send(UiUpdate::RadioLoaded(RadioPageViewModel::default()))
                .await;
        }
    }

    pub(super) async fn load_search_landing(&mut self, force: bool) {
        #[cfg(feature = "online")]
        {
            self.active_sidebar_page = SidebarPage::Search;
        }
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            spawn_discovery_for_page_if_needed(
                &SidebarPage::Search,
                force,
                amp,
                &self.storefront,
                self.library_signed_in,
                !self.wrapper_state.is_authenticated_online(),
                &mut self.lib_cache.discovery,
                &self.disc_txs,
                &self.ui_tx,
            )
            .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = force;
            let _ = self
                .ui_tx
                .send(UiUpdate::SearchLandingLoaded(
                    SearchLandingViewModel::default(),
                ))
                .await;
        }
    }

    pub(super) async fn open_discovery_item(&mut self, item: am_ui::DiscoveryCardItem) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            match item.kind {
                DiscoveryCardKind::Song => {
                    let resolved =
                        if let Some(cached) = self.search_song_cache.get(&item.id).cloned() {
                            Some(cached)
                        } else if let Ok(song) =
                            amp.fetch_catalog_song(&self.storefront, &item.id).await
                        {
                            let qt = QueueTrack::from_catalog_song(&song);
                            self.search_song_cache.insert(qt.id.clone(), qt.clone());
                            Some(qt)
                        } else {
                            None
                        };
                    if let Some(track) = resolved {
                        self.last_autoplay_empty_seed = None;
                        self.queue_engine.enqueue_or_focus(track.clone());
                        push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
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
                        if matches!(self.queue_engine.source(), QueueSource::Station { .. }) {
                            maybe_spawn_station_continuation(
                                &self.queue_engine,
                                &mut self.station_cont_in_flight,
                                false,
                                &mut self.station_cont_play_when_ready,
                                &mut self.station_last_empty_id,
                                self.amp_client.as_ref(),
                                self.library_signed_in,
                                &self.station_next_tx,
                            );
                        } else {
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
                    } else {
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(format!(
                                "Track \"{}\" unavailable",
                                item.title
                            )))
                            .await;
                    }
                }
                DiscoveryCardKind::Album
                | DiscoveryCardKind::Playlist
                | DiscoveryCardKind::Artist
                | DiscoveryCardKind::Browse(_)
                | DiscoveryCardKind::RadioEpisode(_)
                | DiscoveryCardKind::AppleMusic(_) => {}
                DiscoveryCardKind::Station
                    if self.library_signed_in && am_core::is_live_track_id(&item.id) =>
                {
                    let track = QueueTrack::live(item.id, item.title, item.artwork_url);
                    self.queue_engine
                        .replace_single_track(track, QueueSource::SearchSingle);
                    self.play_queue_index(0).await;
                }
                DiscoveryCardKind::Station => {
                    if !self.library_signed_in {
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(
                                "Sign in via Account & Wrapper to listen to radio stations."
                                    .to_string(),
                            ))
                            .await;
                    } else {
                        self.station_last_empty_id = None;
                        let amp_bg = Arc::clone(amp);
                        let sid = item.id.clone();
                        let sname = item.title.clone();
                        let tx = self.station_tx.clone();
                        let session = self.active_session_id;
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Status(format!(
                                "Starting station \"{}\"…",
                                item.title
                            )))
                            .await;
                        tokio::spawn(async move {
                            let res = match amp_bg.fetch_station_next_tracks(&sid, 10).await {
                                Ok(songs) => {
                                    let tracks =
                                        songs.iter().map(QueueTrack::from_catalog_song).collect();
                                    Ok((sid, sname, tracks))
                                }
                                Err(e) => Err(e.user_toast_message()),
                            };
                            let _ = tx.send((session, res)).await;
                        });
                    }
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = item;
    }

    pub(super) async fn open_browse_category(
        &mut self,
        title: String,
        target: am_ui::BrowseCategoryTargetUi,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            self.lib_cache.discovery.drilldown_seq =
                self.lib_cache.discovery.drilldown_seq.wrapping_add(1);
            let request_seq = self.lib_cache.discovery.drilldown_seq;
            let amp_bg = Arc::clone(amp);
            let sf = self.storefront.clone();
            let signed_in = self.library_signed_in;
            let tx = self.drilldown_tx.clone();
            let _ = self
                .ui_tx
                .send(UiUpdate::Status(format!("Loading \"{title}\"…")))
                .await;
            tokio::spawn(async move {
                use am_api::amp::RadioPageData;
                let res = match target {
                    BrowseCategoryTargetUi::Room(id) => amp_bg
                        .fetch_radio_room(&sf, &id)
                        .await
                        .map(|page| (page, Vec::new(), String::new())),
                    BrowseCategoryTargetUi::RadioShow(id) => amp_bg
                        .fetch_radio_show(&sf, &id)
                        .await
                        .map(|page| (page, Vec::new(), am_core::tr("Radio Shows").to_owned())),
                    BrowseCategoryTargetUi::Curator(cid) => amp_bg
                        .fetch_curator_drilldown(&sf, &cid)
                        .await
                        .map(|page| (page, Vec::new(), "Apple Music Curator".to_string())),
                    BrowseCategoryTargetUi::Grouping(gid) => amp_bg
                        .fetch_editorial_grouping(&sf, &gid, signed_in)
                        .await
                        .map(|shelves| {
                            (
                                RadioPageData {
                                    shelves,
                                    ..Default::default()
                                },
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
                                            badge: None,
                                            station_url: None,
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
                                            badge: None,
                                            station_url: None,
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
                                RadioPageData {
                                    shelves,
                                    ..Default::default()
                                },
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

    pub(super) async fn play_chart_songs(&mut self, action: BackendAction, start_index: usize) {
        #[cfg(feature = "online")]
        {
            let (tracks, chart_name) = match &action {
                BackendAction::PlayNewChartSongs { .. } => (
                    self.lib_cache.discovery.new_top_songs.clone(),
                    "Top Songs Chart".to_string(),
                ),
                BackendAction::PlayDrilldownSongs { .. } => (
                    self.lib_cache.discovery.drilldown_top_songs.clone(),
                    self.lib_cache.discovery.drilldown_title.clone(),
                ),
                _ => unreachable!(),
            };
            if !tracks.is_empty() {
                self.last_autoplay_empty_seed = None;
                let clamped = start_index.min(tracks.len().saturating_sub(1));
                self.queue_engine.replace_queue_with_source(
                    tracks,
                    Some(clamped),
                    QueueSource::Chart(chart_name),
                );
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
        }
        #[cfg(not(feature = "online"))]
        let _ = (action, start_index);
    }

    pub(super) async fn copy_station_link(&mut self, station_id: String, url: Option<String>) {
        #[cfg(feature = "online")]
        {
            let update =
                match am_api::amp::station_link(&self.storefront, &station_id, url.as_deref()) {
                    Some(text) => UiUpdate::CopyTextToClipboard {
                        text,
                        toast: am_core::tr("Copied Apple Music link").to_string(),
                    },
                    None => UiUpdate::Toast(
                        am_core::tr("No public Apple Music station link available").to_string(),
                    ),
                };
            let _ = self.ui_tx.send(update).await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (station_id, url);
    }

    pub(super) async fn create_artist_station(&mut self, artist_id: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let sf = self.storefront.clone();
            let tx = self.station_tx.clone();
            let session = self.active_session_id;
            let cached_catalog = if artist_id.starts_with("r.") {
                self.lib_cache
                    .artist_catalog_ids
                    .get(&artist_id)
                    .cloned()
                    .flatten()
            } else {
                Some(artist_id.clone())
            };
            let _ = self
                .ui_tx
                .send(UiUpdate::Status(
                    am_core::tr("Creating artist station…").to_string(),
                ))
                .await;
            tokio::spawn(async move {
                let target_id = cached_catalog.unwrap_or(artist_id);
                let res = match amp.create_artist_station(&sf, &target_id, 20).await {
                    Ok(station) => {
                        let name = station
                            .station_name
                            .unwrap_or_else(|| am_core::tr("Artist Station").to_string());
                        let tracks = station
                            .tracks
                            .iter()
                            .map(QueueTrack::from_catalog_song)
                            .collect();
                        Ok((station.station_id, name, tracks))
                    }
                    Err(e) => Err(e.user_toast_message()),
                };
                let _ = tx.send((session, res)).await;
            });
        } else {
            let _ = artist_id;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    am_core::tr("Sign in to create stations").to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = artist_id;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("离线构建不支持创建相似电台".to_string()))
                .await;
        }
    }

    pub(super) async fn set_autoplay(&mut self, enabled: bool) {
        #[cfg(feature = "online")]
        {
            self.last_autoplay_empty_seed = None;
        }
        let trimmed = self.queue_engine.set_autoplay(enabled);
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
        push_queue(
            &self.ui_tx,
            &self.mpris_upd_tx,
            &self.queue_engine,
            self.active_ctrl.is_some(),
        )
        .await;
        let _ = self
            .ui_tx
            .send(UiUpdate::Status(if enabled {
                "∞ Autoplay: On".to_string()
            } else if trimmed > 0 {
                format!("∞ Autoplay: Off (removed {trimmed} queued suggestions)")
            } else {
                "∞ Autoplay: Off".to_string()
            }))
            .await;
        #[cfg(feature = "online")]
        if enabled && let Some(cur) = self.queue_engine.current_track().cloned() {
            maybe_spawn_autoplay_prefill(
                &self.queue_engine,
                &mut self.autoplay_in_flight,
                false,
                &mut self.autoplay_play_when_ready,
                &mut self.last_autoplay_empty_seed,
                self.amp_client.as_ref(),
                &self.storefront,
                Some(&cur),
                &self.autoplay_tx,
            );
        }
    }

    pub(super) async fn create_track_station(&mut self, track_id: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let sf = self.storefront.clone();
            let tx = self.station_tx.clone();
            let session = self.active_session_id;
            let _ = self
                .ui_tx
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
                let res = match amp.create_song_station(&sf, &catalog_id, 20).await {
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
                let _ = tx.send((session, res)).await;
            });
        } else {
            let _ = track_id;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    "请先登录 Apple Music 账号后再创建电台".to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = track_id;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("离线构建不支持创建相似电台".to_string()))
                .await;
        }
    }
}
