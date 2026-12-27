use super::*;
use tokio::sync::mpsc;

mod auth_settings_actions;
mod discovery_actions;
mod library_detail_actions;
mod playback_actions;

type StationResult = (u64, Result<(String, String, Vec<QueueTrack>), String>);

// A few handlers discard stale results or defer work. Those paths must skip
// both session persistence and discovery refresh at the end of this iteration.
enum LoopStep {
    FinishIteration,
    SelectAgain,
    Shutdown,
}

// Fields drop in declaration order, mirroring the former locals' reverse
// declaration order so receivers close before their associated senders.
pub(super) struct BackendCoordinator {
    last_seen_topology: u64,
    hotplug_tick: tokio::time::Interval,
    last_saved_session_id: u64,
    save_session_now: bool,
    last_session_save: Instant,
    session_clock: Arc<dyn AudioClockReader>,
    event_rx: tokio::sync::broadcast::Receiver<PlaybackEvent>,
    snap_watch: tokio::sync::watch::Receiver<am_core::PlaybackSnapshot>,
    active_ctrl: Option<Arc<InteractiveTrackControl>>,
    active_session_id: u64,
    sleep_after_current_track: bool,
    sleep_timer_task: Option<tokio::task::JoinHandle<()>>,
    sleep_fire_rx: mpsc::Receiver<()>,
    sleep_fire_tx: mpsc::Sender<()>,
    #[cfg(feature = "online")]
    disc_txs: DiscoverySenders,
    station_next_rx: mpsc::Receiver<StationContinuationOutcome>,
    #[cfg(feature = "online")]
    station_next_tx: mpsc::Sender<StationContinuationOutcome>,
    drilldown_rx: mpsc::Receiver<BrowseDrilldownOutcome>,
    #[cfg(feature = "online")]
    drilldown_tx: mpsc::Sender<BrowseDrilldownOutcome>,
    // DiscoverySenders holds clones. Retain the original senders for the
    // lifetime of the loop, including when online support is disabled.
    search_landing_rx: mpsc::Receiver<SearchLandingOutcome>,
    _search_landing_tx: mpsc::Sender<SearchLandingOutcome>,
    radio_rx: mpsc::Receiver<RadioFetchOutcome>,
    _radio_tx: mpsc::Sender<RadioFetchOutcome>,
    new_rx: mpsc::Receiver<NewFetchOutcome>,
    _new_tx: mpsc::Sender<NewFetchOutcome>,
    home_rx: mpsc::Receiver<HomeFetchOutcome>,
    _home_tx: mpsc::Sender<HomeFetchOutcome>,
    station_rx: mpsc::Receiver<StationResult>,
    #[cfg(feature = "online")]
    station_tx: mpsc::Sender<StationResult>,
    autoplay_rx: mpsc::Receiver<AutoplayFetchOutcome>,
    #[cfg(feature = "online")]
    autoplay_tx: mpsc::Sender<AutoplayFetchOutcome>,
    lib_mutation_rx: mpsc::Receiver<LibraryMutationEvent>,
    #[cfg(feature = "online")]
    lib_mutation_tx: mpsc::Sender<LibraryMutationEvent>,
    detail_fetch_rx: mpsc::Receiver<DetailFetchOutcome>,
    #[cfg(feature = "online")]
    detail_fetch_tx: mpsc::Sender<DetailFetchOutcome>,
    sidebar_pl_rx: mpsc::Receiver<SidebarPlaylistsOutcome>,
    #[cfg(feature = "online")]
    sidebar_pl_tx: mpsc::Sender<SidebarPlaylistsOutcome>,
    lib_fetch_rx: mpsc::Receiver<LibraryFetchOutcome>,
    #[cfg(feature = "online")]
    lib_fetch_tx: mpsc::Sender<LibraryFetchOutcome>,
    worker_done_rx: mpsc::Receiver<PlaybackWorkerOutcome>,
    worker_done_tx: mpsc::Sender<PlaybackWorkerOutcome>,
    #[cfg(feature = "online")]
    wrapper_state: WrapperHealthState,
    #[cfg(feature = "online")]
    wrapper_client: Option<WrapperClient>,
    #[cfg(feature = "online")]
    prefetch_task: Option<tokio::task::JoinHandle<()>>,
    #[cfg(feature = "online")]
    current_online_plan: Option<(String, Arc<ResolvedOnlineTrackPlan>)>,
    #[cfg(feature = "online")]
    active_2fa_handle: Option<TwoFactorChallengeHandle>,
    #[cfg(feature = "online")]
    active_challenge_id: Option<String>,
    #[cfg(feature = "online")]
    lib_cache: OnlineLibraryCache,
    #[cfg(feature = "online")]
    storefront: String,
    #[cfg(feature = "online")]
    artwork_sources: Arc<ArtworkSources>,
    #[cfg(feature = "online")]
    station_last_empty_id: Option<String>,
    station_cont_play_when_ready: bool,
    station_cont_in_flight: bool,
    #[cfg(feature = "online")]
    last_autoplay_empty_seed: Option<String>,
    autoplay_play_when_ready: bool,
    autoplay_in_flight: bool,
    #[cfg(feature = "online")]
    active_sidebar_page: SidebarPage,
    #[cfg(feature = "online")]
    active_library_tab: LibraryTab,
    #[cfg(feature = "online")]
    library_signed_in: bool,
    #[cfg(feature = "online")]
    search_kind_cache: HashMap<String, SearchResultKind>,
    search_job: std::pin::Pin<Box<dyn Future<Output = SearchOutcome> + Send>>,
    search_song_cache: HashMap<String, QueueTrack>,
    #[cfg(feature = "online")]
    prefetch_coord: Option<Arc<PrefetchCoordinator>>,
    #[cfg(feature = "online")]
    amp_client: Option<Arc<AmpClient<KeyringStore>>>,
    #[cfg(feature = "online")]
    http_client: Option<am_api::amp::HttpClient>,
    cache_store: Option<Arc<XdgCacheStore>>,
    active_route_mode: OutputRouteMode,
    active_hdmi_supported: bool,
    active_sink_name: String,
    volume: f32,
    strict: bool,
    saved_session: PlaybackSession,
    playback_session_path: PathBuf,
    queue_engine: PlaybackQueueEngine<QueueTrack>,
    config_path: PathBuf,
    config: HesperConfig,
    mpris_upd_tx: async_channel::Sender<MprisUpdate>,
    ui_tx: async_channel::Sender<UiUpdate>,
    backend_tx: async_channel::Sender<BackendAction>,
    backend_rx: async_channel::Receiver<BackendAction>,
    cmd_rx: mpsc::Receiver<PlaybackCommand>,
    engine: Arc<LocalPlaybackEngine>,
}

pub(super) async fn run_backend_coordinator(
    engine: Arc<LocalPlaybackEngine>,
    cmd_rx: mpsc::Receiver<PlaybackCommand>,
    backend_rx: async_channel::Receiver<BackendAction>,
    backend_tx: async_channel::Sender<BackendAction>,
    ui_tx: async_channel::Sender<UiUpdate>,
    mpris_upd_tx: async_channel::Sender<MprisUpdate>,
) {
    let (mut config, config_path) =
        match tokio::task::spawn_blocking(HesperConfig::load_or_init).await {
            Ok(Ok(res)) => res,
            Ok(Err(e)) => {
                warn!(target: "hesper::app", "加载 config.toml 失败，使用内存默认配置: {e}");
                let fallback_path = HesperConfig::default_config_path()
                    .unwrap_or_else(|_| PathBuf::from("config.toml"));
                (HesperConfig::default(), fallback_path)
            }
            Err(e) => {
                warn!(target: "hesper::app", "加载配置任务异常: {e}");
                (HesperConfig::default(), PathBuf::from("config.toml"))
            }
        };

    let controls = config.playback_controls();
    let mut queue_engine: PlaybackQueueEngine<QueueTrack> = PlaybackQueueEngine::new(controls);
    let playback_session_path = config_path.with_file_name(PlaybackSession::FILE_NAME);
    let saved_session = match tokio::task::spawn_blocking({
        let path = playback_session_path.clone();
        move || PlaybackSession::load_at(&path)
    })
    .await
    {
        Ok(Ok(session)) => session,
        Ok(Err(err)) => {
            warn!(target: "hesper::app", "Could not load playback session: {err}");
            PlaybackSession::default()
        }
        Err(err) => {
            warn!(target: "hesper::app", "Playback session load task failed: {err}");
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

    let strict = config.strict_bit_perfect;
    let volume = if strict {
        1.0
    } else {
        config.volume.clamp(0.0, 1.0)
    };
    let active_sink_name = initial_sink;
    let active_hdmi_supported = initial_hdmi_supported;
    let active_route_mode = if strict {
        OutputRouteMode::PcmBitPerfect
    } else {
        OutputRouteMode::PcmStandard
    };

    let cache_store: Option<Arc<XdgCacheStore>> =
        match tokio::task::spawn_blocking(XdgCacheStore::default_xdg).await {
            Ok(Ok(store)) => Some(Arc::new(store)),
            Ok(Err(e)) => {
                warn!(target: "hesper::app", "初始化 XDG 媒体缓存目录失败: {e}");
                None
            }
            Err(e) => {
                warn!(target: "hesper::app", "初始化 XDG 缓存任务异常: {e}");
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
            warn!(target: "hesper::app", "初始化在线 HTTP 客户端失败: {e}");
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
            motion_artwork: config.motion_artwork,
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
    let search_song_cache: HashMap<String, QueueTrack> = HashMap::new();
    // A new search drops the previous HTTP future. Poll it alongside playback,
    // so a slow storefront never blocks the coordinator's transport commands.
    let search_job: std::pin::Pin<Box<dyn Future<Output = SearchOutcome> + Send>> =
        Box::pin(std::future::pending());
    #[cfg(feature = "online")]
    let search_kind_cache: HashMap<String, SearchResultKind> = HashMap::new();
    #[cfg(feature = "online")]
    let mut library_signed_in = initial_signed_in;
    #[cfg(feature = "online")]
    let active_library_tab = SidebarPage::from_persist_key(&startup_page_key)
        .library_tab()
        .unwrap_or_default();
    #[cfg(feature = "online")]
    let active_sidebar_page = SidebarPage::from_persist_key(&startup_page_key);
    let autoplay_in_flight = false;
    let autoplay_play_when_ready = false;
    #[cfg(feature = "online")]
    let last_autoplay_empty_seed: Option<String> = None;
    let station_cont_in_flight = false;
    let station_cont_play_when_ready = false;
    #[cfg(feature = "online")]
    let station_last_empty_id: Option<String> = None;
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
    let active_challenge_id: Option<String>;
    #[cfg(feature = "online")]
    let active_2fa_handle: Option<TwoFactorChallengeHandle> = None;
    #[cfg(feature = "online")]
    let current_online_plan: Option<(String, Arc<ResolvedOnlineTrackPlan>)> = None;
    #[cfg(feature = "online")]
    let prefetch_task: Option<tokio::task::JoinHandle<()>> = None;

    #[cfg(feature = "online")]
    let mut wrapper_client: Option<WrapperClient> = http_client
        .as_ref()
        .and_then(|http| WrapperClient::new(&config.wrapper_url, http.clone()).ok());
    #[cfg(feature = "online")]
    let wrapper_state: WrapperHealthState;

    let (worker_done_tx, worker_done_rx) = mpsc::channel::<PlaybackWorkerOutcome>(8);
    #[cfg_attr(not(feature = "online"), allow(unused_variables))]
    let (lib_fetch_tx, lib_fetch_rx) = mpsc::channel::<LibraryFetchOutcome>(16);
    #[cfg_attr(not(feature = "online"), allow(unused_variables))]
    let (sidebar_pl_tx, sidebar_pl_rx) = mpsc::channel::<SidebarPlaylistsOutcome>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables))]
    let (detail_fetch_tx, detail_fetch_rx) = mpsc::channel::<DetailFetchOutcome>(8);
    #[cfg_attr(not(feature = "online"), allow(unused_variables))]
    let (lib_mutation_tx, lib_mutation_rx) = mpsc::channel::<LibraryMutationEvent>(8);
    #[cfg_attr(not(feature = "online"), allow(unused_variables))]
    let (autoplay_tx, autoplay_rx) = mpsc::channel::<AutoplayFetchOutcome>(8);
    #[cfg_attr(not(feature = "online"), allow(unused_variables))]
    let (station_tx, station_rx) = mpsc::channel::<StationResult>(4);
    let (home_tx, home_rx) = mpsc::channel::<HomeFetchOutcome>(4);
    let (new_tx, new_rx) = mpsc::channel::<NewFetchOutcome>(4);
    let (radio_tx, radio_rx) = mpsc::channel::<RadioFetchOutcome>(4);
    let (search_landing_tx, search_landing_rx) = mpsc::channel::<SearchLandingOutcome>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables))]
    let (drilldown_tx, drilldown_rx) = mpsc::channel::<BrowseDrilldownOutcome>(4);
    #[cfg_attr(not(feature = "online"), allow(unused_variables))]
    let (station_next_tx, station_next_rx) = mpsc::channel::<StationContinuationOutcome>(4);
    #[cfg(feature = "online")]
    let disc_txs = DiscoverySenders {
        home: home_tx.clone(),
        new: new_tx.clone(),
        radio: radio_tx.clone(),
        search_landing: search_landing_tx.clone(),
    };
    let (sleep_fire_tx, sleep_fire_rx) = mpsc::channel::<()>(2);
    let sleep_timer_task: Option<tokio::task::JoinHandle<()>> = None;
    let sleep_after_current_track = false;
    let mut active_session_id: u64 = 0;
    let active_ctrl: Option<Arc<InteractiveTrackControl>> = None;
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
                    queue_engine
                        .current_track()
                        .filter(|t| !am_core::is_live_track_id(&t.id)),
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
            if let Some(track) = queue_engine
                .current_track()
                .filter(|t| !am_core::is_live_track_id(&t.id))
            {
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

    let snap_watch = engine.controller().subscribe_snapshots();
    let event_rx = engine.controller().subscribe_events();
    let session_clock = engine.clock_reader();
    let last_session_save = Instant::now();
    let save_session_now = false;
    let last_saved_session_id = active_session_id;
    let mut hotplug_tick = tokio::time::interval(Duration::from_secs(1));
    hotplug_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let last_seen_topology = engine.topology_version();

    let mut coordinator = BackendCoordinator {
        last_seen_topology,
        hotplug_tick,
        last_saved_session_id,
        save_session_now,
        last_session_save,
        session_clock,
        event_rx,
        snap_watch,
        active_ctrl,
        active_session_id,
        sleep_after_current_track,
        sleep_timer_task,
        sleep_fire_rx,
        sleep_fire_tx,
        #[cfg(feature = "online")]
        disc_txs,
        station_next_rx,
        #[cfg(feature = "online")]
        station_next_tx,
        drilldown_rx,
        #[cfg(feature = "online")]
        drilldown_tx,
        search_landing_rx,
        _search_landing_tx: search_landing_tx,
        radio_rx,
        _radio_tx: radio_tx,
        new_rx,
        _new_tx: new_tx,
        home_rx,
        _home_tx: home_tx,
        station_rx,
        #[cfg(feature = "online")]
        station_tx,
        autoplay_rx,
        #[cfg(feature = "online")]
        autoplay_tx,
        lib_mutation_rx,
        #[cfg(feature = "online")]
        lib_mutation_tx,
        detail_fetch_rx,
        #[cfg(feature = "online")]
        detail_fetch_tx,
        sidebar_pl_rx,
        #[cfg(feature = "online")]
        sidebar_pl_tx,
        lib_fetch_rx,
        #[cfg(feature = "online")]
        lib_fetch_tx,
        worker_done_rx,
        worker_done_tx,
        #[cfg(feature = "online")]
        wrapper_state,
        #[cfg(feature = "online")]
        wrapper_client,
        #[cfg(feature = "online")]
        prefetch_task,
        #[cfg(feature = "online")]
        current_online_plan,
        #[cfg(feature = "online")]
        active_2fa_handle,
        #[cfg(feature = "online")]
        active_challenge_id,
        #[cfg(feature = "online")]
        lib_cache,
        #[cfg(feature = "online")]
        storefront,
        #[cfg(feature = "online")]
        artwork_sources,
        #[cfg(feature = "online")]
        station_last_empty_id,
        station_cont_play_when_ready,
        station_cont_in_flight,
        #[cfg(feature = "online")]
        last_autoplay_empty_seed,
        autoplay_play_when_ready,
        autoplay_in_flight,
        #[cfg(feature = "online")]
        active_sidebar_page,
        #[cfg(feature = "online")]
        active_library_tab,
        #[cfg(feature = "online")]
        library_signed_in,
        #[cfg(feature = "online")]
        search_kind_cache,
        search_job,
        search_song_cache,
        #[cfg(feature = "online")]
        prefetch_coord,
        #[cfg(feature = "online")]
        amp_client,
        #[cfg(feature = "online")]
        http_client,
        cache_store,
        active_route_mode,
        active_hdmi_supported,
        active_sink_name,
        volume,
        strict,
        saved_session,
        playback_session_path,
        queue_engine,
        config_path,
        config,
        mpris_upd_tx,
        ui_tx,
        backend_tx,
        backend_rx,
        cmd_rx,
        engine,
    };
    coordinator.run().await;
}

impl BackendCoordinator {
    async fn run(&mut self) {
        loop {
            tokio::select! {
                _ = self.hotplug_tick.tick() => {
                    self.check_hotplug().await;
                }
                ev = self.event_rx.recv() => {
                    self.playback_event(ev).await;
                }
                changed = self.snap_watch.changed() => {
                    self.snapshot_changed(changed).await;
                }
                Some(lib_outcome) = self.lib_fetch_rx.recv() => {
                    if let LoopStep::SelectAgain = self.library_fetched(lib_outcome).await {
                        continue;
                    }
                }
                Some(sp_outcome) = self.sidebar_pl_rx.recv() => {
                    if let LoopStep::SelectAgain = self.sidebar_playlists_fetched(sp_outcome).await {
                        continue;
                    }
                }
                Some(outcome) = self.detail_fetch_rx.recv() => {
                    if let LoopStep::SelectAgain = self.detail_fetched(outcome).await {
                        continue;
                    }
                }
                Some(mut_ev) = self.lib_mutation_rx.recv() => {
                    self.library_mutated(mut_ev).await;
                }
                Some(ap_outcome) = self.autoplay_rx.recv() => {
                    self.autoplay_fetched(ap_outcome).await;
                }
                Some(cmd) = self.cmd_rx.recv() => {
                    if let LoopStep::SelectAgain = self.playback_command(cmd).await {
                        continue;
                    }
                }
                Some(()) = self.sleep_fire_rx.recv() => {
                    self.sleep_timer_fired().await;
                }
                Some(station_res) = self.station_rx.recv() => {
                    self.station_fetched(station_res).await;
                }
                Some(home_outcome) = self.home_rx.recv() => {
                    self.home_fetched(home_outcome).await;
                }
                Some(new_outcome) = self.new_rx.recv() => {
                    self.new_fetched(new_outcome).await;
                }
                Some(radio_outcome) = self.radio_rx.recv() => {
                    self.radio_fetched(radio_outcome).await;
                }
                outcome = &mut self.search_job => {
                    self.search_completed(outcome).await;
                }
                Some(sl_outcome) = self.search_landing_rx.recv() => {
                    self.search_landing_fetched(sl_outcome).await;
                }
                Some(dd_outcome) = self.drilldown_rx.recv() => {
                    self.drilldown_fetched(dd_outcome).await;
                }
                Some(sc_outcome) = self.station_next_rx.recv() => {
                    if let LoopStep::SelectAgain = self.station_continuation_fetched(sc_outcome).await {
                        continue;
                    }
                }
                Some(outcome) = self.worker_done_rx.recv() => {
                    if let LoopStep::SelectAgain = self.playback_worker_outcome(outcome).await {
                        continue;
                    }
                }
                act = self.backend_rx.recv() => {
                    let Ok(action) = act else { break; };
                    match self.handle_action(action).await {
                        LoopStep::FinishIteration => {}
                        LoopStep::SelectAgain => continue,
                        LoopStep::Shutdown => break,
                    }
                }
            }
            if self.save_session_now
                || self.last_saved_session_id != self.active_session_id
                || self.saved_session.current_index != self.queue_engine.current_index()
            {
                self.save_session_now = false;
                self.last_saved_session_id = self.active_session_id;
                self.last_session_save = Instant::now();
                let session = capture_playback_session(
                    &self.queue_engine,
                    self.session_clock.as_ref(),
                    &self.engine.controller().snapshot(),
                );
                if session != self.saved_session
                    && save_playback_session(&self.playback_session_path, session.clone()).await
                {
                    self.saved_session = session;
                }
            }
            #[cfg(feature = "online")]
            if self.lib_cache.discovery.take_pending_auth_refresh()
                && let Some(amp) = self.amp_client.as_ref()
            {
                spawn_discovery_for_page_if_needed(
                    &self.active_sidebar_page,
                    true,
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
        }
    }

    async fn handle_action(&mut self, action: BackendAction) -> LoopStep {
        #[cfg(feature = "online")]
        {
            let generation = match &action {
                BackendAction::PlaylistEditCommitted {
                    auth_generation, ..
                } => Some(*auth_generation),
                BackendAction::PlaylistDeleteCommitted {
                    auth_generation, ..
                } => Some(*auth_generation),
                BackendAction::PlaylistAddedToLibrary { auth_generation }
                | BackendAction::PlaylistLibraryMutationFailed {
                    auth_generation, ..
                } => Some(*auth_generation),
                BackendAction::PlaylistTracksMutationCommitted {
                    auth_generation, ..
                } => Some(*auth_generation),
                BackendAction::PlaylistRemovalFailed {
                    auth_generation, ..
                } => Some(*auth_generation),
                BackendAction::CollectionContextActionReady {
                    auth_generation, ..
                } => Some(*auth_generation),
                BackendAction::AddCollectionToPlaylist {
                    auth_generation, ..
                }
                | BackendAction::CreatePlaylistAndAdd {
                    auth_generation, ..
                }
                | BackendAction::CreatePlaylistWithTracks {
                    auth_generation, ..
                }
                | BackendAction::RemoveTrackFromPlaylist {
                    auth_generation, ..
                }
                | BackendAction::AddPlaylistToLibrary {
                    auth_generation, ..
                }
                | BackendAction::RemovePlaylistFromLibrary {
                    auth_generation, ..
                }
                | BackendAction::SavePlaylistEdits {
                    auth_generation, ..
                }
                | BackendAction::DeletePlaylist {
                    auth_generation, ..
                }
                | BackendAction::ToggleArtistFavoriteContext {
                    auth_generation, ..
                }
                | BackendAction::ConfirmAddTrackToPlaylist {
                    auth_generation, ..
                } => Some(*auth_generation),
                _ => None,
            };
            if let Some(generation) = generation
                && self
                    .amp_client
                    .as_ref()
                    .is_none_or(|amp| amp.auth_generation() != generation)
            {
                return LoopStep::SelectAgain;
            }
        }
        match action {
            BackendAction::Shutdown(page) => {
                self.shutdown(page).await;
                return LoopStep::Shutdown;
            }
            BackendAction::SearchSubmitted(request) => return self.search_submitted(request).await,
            BackendAction::OpenSearchResult(item) => self.open_search_result(item).await,
            BackendAction::PrefetchLibrary => self.prefetch_library().await,
            BackendAction::LoadLibrary { tab, reset } => self.load_library(tab, reset).await,
            BackendAction::LoadLibraryMore { tab } => return self.load_library_more(tab).await,
            BackendAction::OpenLibraryItem(item) => self.open_library_item(item).await,
            BackendAction::LoadHome { force } => self.load_home(force).await,
            BackendAction::LoadNew { force, genre_id } => self.load_new(force, genre_id).await,
            BackendAction::LoadRadio { force } => self.load_radio(force).await,
            BackendAction::LoadSearchLanding { force } => self.load_search_landing(force).await,
            BackendAction::OpenDiscoveryItem(item) => self.open_discovery_item(item).await,
            BackendAction::OpenBrowseCategory { title, target } => {
                self.open_browse_category(title, target).await
            }
            BackendAction::PlayNewChartSongs { start_index }
            | BackendAction::PlayDrilldownSongs { start_index } => {
                self.play_chart_songs(action, start_index).await
            }
            BackendAction::LoadDetail { target, request } => {
                return self.load_detail(target, request).await;
            }
            BackendAction::RefreshSidebarPlaylists => self.refresh_sidebar_playlists().await,
            BackendAction::LoadLibraryArtist { id, request } => {
                self.load_library_artist(id, request).await
            }
            #[cfg(feature = "online")]
            BackendAction::LibraryArtistIdentityReady {
                id,
                request,
                catalog_id,
                favorite,
            } => {
                self.library_artist_identity_ready(id, request, catalog_id, favorite)
                    .await
            }
            BackendAction::PlayLibraryArtist {
                name,
                albums,
                shuffle,
            } => self.play_library_artist(name, albums, shuffle).await,
            BackendAction::LoadArtistTopSongs {
                artist_id,
                artist_name,
                catalog_id,
                request,
            } => {
                return self
                    .load_artist_top_songs(artist_id, artist_name, catalog_id, request)
                    .await;
            }
            #[cfg(feature = "online")]
            BackendAction::ArtistTopSongsReady {
                artist_id,
                request,
                result,
            } => {
                return self
                    .artist_top_songs_ready(artist_id, request, result)
                    .await;
            }
            BackendAction::PlayArtistTopSongs { ref artist_id, .. }
            | BackendAction::PlayArtistTrack { ref artist_id, .. }
            | BackendAction::PlayArtistTopSongsPage { ref artist_id, .. } => {
                return self.play_artist_songs(&action, artist_id).await;
            }
            #[cfg(feature = "online")]
            BackendAction::LibraryArtistPlaybackReady {
                request,
                session,
                name,
                shuffle: is_shuffle,
                tracks,
                start_index: req_index,
                saved_albums,
            } => {
                return self
                    .library_artist_playback_ready(
                        (request, session),
                        name,
                        is_shuffle,
                        tracks,
                        req_index,
                        saved_albums,
                    )
                    .await;
            }
            BackendAction::PlayTrack { track_id } => self.play_track(track_id).await,
            BackendAction::EnqueueTrack { track_id, next } => {
                self.enqueue_track(track_id, next).await
            }
            BackendAction::PlayCollection { ref collection_id }
            | BackendAction::ShuffleCollection { ref collection_id }
            | BackendAction::PlayCollectionTrack {
                ref collection_id, ..
            } => self.play_collection(&action, collection_id).await,
            BackendAction::EnqueueCollection { collection_id } => {
                self.enqueue_collection(collection_id).await
            }
            BackendAction::EnqueueCollectionNext {
                collection_id,
                is_playlist,
            } => {
                self.enqueue_collection_next(collection_id, is_playlist)
                    .await
            }
            BackendAction::AddCollectionToPlaylist {
                collection_id,
                is_playlist,
                playlist_id,
                playlist_name,
                ..
            } => {
                self.add_collection_to_playlist(
                    collection_id,
                    is_playlist,
                    playlist_id,
                    playlist_name,
                )
                .await
            }
            BackendAction::CreatePlaylistAndAdd {
                name,
                description,
                source_collection_id,
                is_playlist,
                ..
            } => {
                self.create_playlist_and_add(name, description, source_collection_id, is_playlist)
                    .await
            }
            BackendAction::CreatePlaylistWithTracks {
                name,
                description,
                track_ids,
                ..
            } => {
                self.create_playlist_with_tracks(name, description, track_ids)
                    .await
            }
            BackendAction::RemoveTrackFromPlaylist {
                playlist_id,
                track_id,
                position,
                auth_generation,
            } => {
                return self
                    .remove_track_from_playlist(playlist_id, track_id, position, auth_generation)
                    .await;
            }
            #[cfg(feature = "online")]
            BackendAction::CollectionContextActionReady { collection, op, .. } => {
                self.collection_context_action_ready(collection, op).await
            }
            BackendAction::AddPlaylistToLibrary {
                playlist_id,
                auth_generation,
            } => {
                self.add_playlist_to_library(playlist_id, auth_generation)
                    .await
            }
            BackendAction::RemovePlaylistFromLibrary {
                playlist_id,
                auth_generation,
            } => {
                self.remove_playlist_from_library(playlist_id, auth_generation)
                    .await
            }
            BackendAction::SavePlaylistEdits {
                playlist_id,
                name,
                description,
                auth_generation,
            } => {
                return self
                    .save_playlist_edits(playlist_id, name, description, auth_generation)
                    .await;
            }
            BackendAction::PlaylistEditCommitted {
                playlist_id,
                name,
                description,
                ..
            } => {
                self.playlist_edit_committed(playlist_id, name, description)
                    .await
            }
            BackendAction::DeletePlaylist {
                playlist_id,
                auth_generation,
            } => self.delete_playlist(playlist_id, auth_generation).await,
            BackendAction::PlaylistDeleteCommitted {
                playlist_id,
                deleted,
                ..
            } => self.playlist_delete_committed(playlist_id, deleted).await,
            BackendAction::PlaylistAddedToLibrary { .. } => self.playlist_added_to_library().await,
            BackendAction::PlaylistLibraryMutationFailed { message, .. } => {
                self.playlist_library_mutation_failed(message).await
            }
            BackendAction::PlaylistRemovalFailed { playlist_id, .. } => {
                self.playlist_removal_failed(playlist_id).await
            }
            BackendAction::PlaylistTracksMutationCommitted { playlist_id, .. } => {
                self.playlist_tracks_mutation_committed(playlist_id).await
            }
            BackendAction::TogglePinPlaylist {
                playlist_id,
                pinned,
            } => self.toggle_pin_playlist(playlist_id, pinned).await,
            BackendAction::CopyCollectionLink {
                collection_id,
                is_playlist,
            } => self.copy_collection_link(collection_id, is_playlist).await,
            BackendAction::CopyCollectionEmbedCode {
                collection_id,
                is_playlist,
            } => {
                self.copy_collection_embed_code(collection_id, is_playlist)
                    .await
            }
            BackendAction::PlayArtistContext {
                artist_id,
                name,
                shuffle,
            } => self.play_artist_context(artist_id, name, shuffle).await,
            BackendAction::LoadArtistFavorite {
                artist_id,
                catalog_id,
                account_epoch,
            } => {
                self.load_artist_favorite(artist_id, catalog_id, account_epoch)
                    .await
            }
            BackendAction::ToggleArtistFavoriteContext {
                artist_id,
                favorite,
                account_epoch,
                auth_generation,
            } => {
                self.toggle_artist_favorite_context(
                    artist_id,
                    favorite,
                    account_epoch,
                    auth_generation,
                )
                .await
            }
            BackendAction::CopyArtistLink { artist_id } => self.copy_artist_link(artist_id).await,
            BackendAction::CopyStationLink { station_id } => {
                self.copy_station_link(station_id).await
            }
            BackendAction::CreateArtistStation { artist_id } => {
                self.create_artist_station(artist_id).await
            }
            BackendAction::TogglePinArtist { artist_id, pinned } => {
                self.toggle_pin_artist(artist_id, pinned).await
            }
            BackendAction::TogglePinAlbum { album_id, pinned } => {
                self.toggle_pin_album(album_id, pinned).await
            }
            BackendAction::TogglePinSong { song_id, pinned } => {
                self.toggle_pin_song(song_id, pinned).await
            }
            BackendAction::SetEntityFavorite { kind, id, favorite } => {
                self.set_entity_favorite(kind, id, favorite).await
            }
            BackendAction::SuggestLessEntity { kind, id } => {
                self.suggest_less_entity(kind, id).await
            }
            BackendAction::ClearQueue => self.clear_queue().await,
            BackendAction::SetShuffle(enabled) => self.set_shuffle(enabled).await,
            BackendAction::CycleRepeatMode | BackendAction::SetRepeatMode(_) => {
                self.change_repeat_mode(action).await
            }
            BackendAction::SetAutoplay(enabled) => self.set_autoplay(enabled).await,
            BackendAction::PlayQueueIndex(idx) => self.play_queue_index(idx).await,
            BackendAction::RemoveQueueIndex(idx) => self.remove_queue_index(idx).await,
            BackendAction::MoveQueueIndex {
                from,
                to,
                promote_to_manual,
                expected,
            } => {
                self.move_queue_index(from, to, promote_to_manual, expected)
                    .await
            }
            BackendAction::ReplayHistoryTrack { track_id } => {
                self.replay_history_track(track_id).await
            }
            BackendAction::RemoveHistoryIndex(idx) => self.remove_history_index(idx).await,
            BackendAction::ClearHistory => self.clear_history().await,
            BackendAction::ResumeOrStartQueue => return self.resume_or_start_queue().await,
            BackendAction::ImportCookieFile(path) => self.import_cookie_file(path).await,
            BackendAction::ImportCookieText(text) => self.import_cookie_text(text).await,
            BackendAction::ImportManualToken(token_raw) => {
                self.import_manual_token(token_raw).await
            }
            BackendAction::SaveWrapperUrl(url) => self.save_wrapper_url(url).await,
            BackendAction::CheckWrapperHealth(url) => self.check_wrapper_health(url).await,
            BackendAction::RestoreWrapperSession(url) => self.restore_wrapper_session(url).await,
            BackendAction::WrapperLogin {
                url,
                apple_id,
                password,
            } => self.wrapper_login(url, apple_id, password).await,
            BackendAction::SubmitTwoFactorCode(code) => self.submit_two_factor_code(code).await,
            BackendAction::CancelTwoFactor => self.cancel_two_factor().await,
            BackendAction::RefreshAccountStatus => self.refresh_account_status().await,
            BackendAction::SetIdleInhibitEnabled(enabled) => {
                self.set_idle_inhibit_enabled(enabled).await
            }
            BackendAction::SetAudioQualityPriority(priority) => {
                self.set_audio_quality_priority(priority).await
            }
            BackendAction::SwitchCurrentTrackQuality(tier) => {
                self.switch_current_track_quality(tier).await
            }
            BackendAction::SetAtmosOutputMode(mode) => self.set_atmos_output_mode(mode).await,
            BackendAction::ImportCustomHrtf(src_path) => self.import_custom_hrtf(src_path).await,
            BackendAction::ResetCustomHrtf => self.reset_custom_hrtf().await,
            BackendAction::ImportCustomSpeakerLayout(src_path) => {
                self.import_custom_speaker_layout(src_path).await
            }
            BackendAction::ResetCustomSpeakerLayout => self.reset_custom_speaker_layout().await,
            BackendAction::SetHdmiPassthroughEnabled(enabled) => {
                self.set_hdmi_passthrough_enabled(enabled).await
            }
            BackendAction::SetLanguage(lang) => self.set_language(lang).await,
            BackendAction::RefreshCacheStats => self.refresh_cache_stats().await,
            BackendAction::ClearDiskCache => self.clear_disk_cache().await,
            BackendAction::PersistLastPage(page) => self.persist_last_page(page).await,
            BackendAction::SetFluidSettings(settings) => self.set_fluid_settings(settings).await,
            BackendAction::SetMotionArtwork(enabled) => {
                self.config.motion_artwork = enabled;
                persist_config_async(&self.config, &self.config_path);
            }
            BackendAction::SetLongTitleScroll(enabled) => self.set_long_title_scroll(enabled).await,
            BackendAction::SetLyricsBlendPlusLighter(enabled) => {
                self.set_lyrics_blend_plus_lighter(enabled).await
            }
            BackendAction::SetLyricsShowTranslations(show) => {
                self.set_lyrics_show_translations(show).await
            }
            #[cfg(feature = "online")]
            BackendAction::LoadMotion(request) => {
                let album_id = match &request.source {
                    am_ui::window::MotionSource::Lyrics { track_id } => self
                        .queue_engine
                        .current_track()
                        .filter(|track| track.id == *track_id)
                        .and_then(|track| track.album_id.clone()),
                    _ => None,
                };
                let cached_url = album_id
                    .as_deref()
                    .and_then(|id| self.lib_cache.collection(id))
                    .and_then(|collection| collection.album.as_ref())
                    .and_then(|album| album.motion_artwork_url.clone());
                artwork::spawn_motion_task(
                    request,
                    self.amp_client.clone(),
                    self.storefront.clone(),
                    album_id,
                    cached_url,
                    self.cache_store.clone(),
                    self.ui_tx.clone(),
                );
            }
            BackendAction::RequestArtworkThumbnail { url, target_px } => {
                return self.request_artwork_thumbnail(url, target_px).await;
            }
            BackendAction::SetLyricsOffset {
                sink_node_name,
                mode,
                offset_ms,
            } => {
                self.set_lyrics_offset(sink_node_name, mode, offset_ms)
                    .await
            }
            BackendAction::RotateDeviceId => self.rotate_device_id().await,
            BackendAction::SetTrackFavorite {
                track_id,
                favorite,
                rating_op_seq,
                prev_favorite,
                prev_disliked,
            } => {
                self.set_track_favorite(
                    track_id,
                    favorite,
                    rating_op_seq,
                    prev_favorite,
                    prev_disliked,
                )
                .await
            }
            BackendAction::SetTrackDisliked {
                track_id,
                disliked,
                rating_op_seq,
                prev_favorite,
                prev_disliked,
            } => {
                self.set_track_disliked(
                    track_id,
                    disliked,
                    rating_op_seq,
                    prev_favorite,
                    prev_disliked,
                )
                .await
            }
            BackendAction::SyncTrackRows {
                ids,
                sync_favorites,
                revision,
                account_epoch,
            } => {
                self.sync_track_rows(ids, sync_favorites, revision, account_epoch)
                    .await
            }
            BackendAction::SetTrackFavoriteFromList {
                track_id,
                favorite,
                revision,
                session,
            } => {
                self.set_track_favorite_from_list(track_id, favorite, revision, session)
                    .await
            }
            BackendAction::SetAlbumMembership {
                album_id,
                in_library,
            } => self.set_album_membership(album_id, in_library).await,
            BackendAction::ToggleArtistFavorite {
                artist_id,
                favorite,
                account_epoch,
            } => {
                self.toggle_artist_favorite(artist_id, favorite, account_epoch)
                    .await
            }
            BackendAction::RemoveTrackFromLibrary {
                track_id,
                library_id,
            } => self.remove_track_from_library(track_id, library_id).await,
            BackendAction::AddTrackToLibrary { track_id } => {
                self.add_track_to_library(track_id).await
            }
            BackendAction::RequestAddTrackToPlaylist { track_id } => {
                self.request_add_track_to_playlist(track_id).await
            }
            BackendAction::ConfirmAddTrackToPlaylist {
                track_id,
                playlist_id,
                playlist_name,
                auth_generation,
            } => {
                self.confirm_add_track_to_playlist(
                    track_id,
                    playlist_id,
                    playlist_name,
                    auth_generation,
                )
                .await
            }
            BackendAction::CopyTrackLink { track_id } => self.copy_track_link(track_id).await,
            BackendAction::CopyTrackEmbedCode { track_id } => {
                self.copy_track_embed_code(track_id).await
            }
            BackendAction::ViewTrackCredits { track_id } => self.view_track_credits(track_id).await,
            BackendAction::CreateTrackStation { track_id } => {
                self.create_track_station(track_id).await
            }
            BackendAction::SetSleepTimer(mode) => self.set_sleep_timer(mode).await,
        }
        LoopStep::FinishIteration
    }
}
