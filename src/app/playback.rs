#[cfg(feature = "online")]
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
#[cfg(feature = "online")]
use std::time::{Duration, Instant};

#[cfg(feature = "online")]
use am_api::amp::{AmpClient, AmpError, HttpClient, SongRating};
#[cfg(feature = "online")]
use am_api::auth::KeyringStore;
#[cfg(feature = "online")]
use am_api::stream::{
    OnlineFragmentReader, OnlineQualityTier, PrefetchCoordinator, ResolvedOnlineTrackPlan,
    locate_segment_for_ms, resolve_online_track_plan_with_priority,
};
#[cfg(feature = "online")]
use am_api::wrapper::{WrapperClient, WrapperPriority};
#[cfg(feature = "online")]
use am_audio::{AudioDecoder, FfmpegDecoder};
use am_audio::{DecoderTrackSource, InteractiveTrackControl, LocalPlaybackEngine};
use am_core::{
    AudioClockReader, HesperConfig, PlaybackQueueEngine, PlaybackSession, PlaybackSnapshot,
    PlaybackState, QueueEntryOrigin,
};
#[cfg(feature = "online")]
use am_core::{PlaybackError, XdgCacheStore};
#[cfg(feature = "online")]
use am_lyrics::ParsedLyrics;
#[cfg(feature = "online")]
use am_ui::window::TrackCreditsUpdate;
#[cfg(feature = "online")]
use am_ui::{SearchResultKind, TrackQualityState, WrapperHealth, WrapperHealthState};
use am_ui::{TrackCredits, TrackListItem};
use gtk4::glib;
use tracing::warn;

use crate::mpris::MprisUpdate;

#[cfg(feature = "online")]
use super::artwork::spawn_artwork_task;
#[cfg(feature = "online")]
use super::auth_wrapper::{probe_wrapper_health_with_restore, sync_wrapper_credentials_if_needed};
#[cfg(feature = "online")]
use super::cache::push_cache_summary;
use super::types::{PlaybackWorkerOutcome, QueueTrack, UiUpdate};

static CONFIG_SAVE_LOCK: std::sync::OnceLock<Arc<std::sync::Mutex<()>>> =
    std::sync::OnceLock::new();
static CONFIG_SAVE_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn config_save_lock() -> &'static Arc<std::sync::Mutex<()>> {
    CONFIG_SAVE_LOCK.get_or_init(|| Arc::new(std::sync::Mutex::new(())))
}

pub(super) fn persist_config_async(config: &HesperConfig, path: &Path) {
    drop(schedule_config_save(config, path));
}

pub(super) async fn persist_config_flush(config: &HesperConfig, path: &Path) {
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

pub(super) fn clock_position_ms(clock: &dyn AudioClockReader) -> u64 {
    let now_ns = (glib::monotonic_time().max(0) as u64).saturating_mul(1_000);
    clock
        .extrapolated_position_ms(now_ns, 0)
        .map_or(0, |reading| reading.position_ms)
}

pub(super) fn seekable_position(position_ms: u64, duration_ms: u64) -> u64 {
    if duration_ms == 0 {
        position_ms
    } else {
        position_ms.min(duration_ms - 1)
    }
}

#[cfg(feature = "online")]
pub(super) fn paused_resume_position(engine: &LocalPlaybackEngine, track: &QueueTrack) -> u64 {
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

pub(super) fn capture_playback_session(
    queue: &PlaybackQueueEngine<QueueTrack>,
    clock: &dyn AudioClockReader,
    snapshot: &PlaybackSnapshot,
) -> PlaybackSession {
    let position_ms = queue.current_track().map_or(0, |track| {
        if am_core::is_live_track_id(&track.id)
            || matches!(snapshot.state, PlaybackState::Idle)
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

pub(super) async fn save_playback_session(path: &Path, session: PlaybackSession) -> bool {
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

pub(super) fn queue_reorder_snapshot_matches<'a>(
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

pub(super) fn apply_queue_move(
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

pub(super) async fn push_queue(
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
            can_seek: queue_engine
                .current_track()
                .is_some_and(|t| !am_core::is_live_track_id(&t.id)),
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

pub(super) async fn push_playback_history(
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

pub(super) fn spawn_interactive_worker(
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

pub(super) fn basic_track_credits(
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
pub(super) async fn load_credits(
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
pub(super) fn spawn_track_rating_task(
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
pub(super) fn build_track_quality_state(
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
pub(super) async fn start_track_session(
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
pub(super) async fn start_track_session_with_quality(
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
    let live_station = am_core::live_station_id(&track.id);
    let seek_ms = if live_station.is_some() { 0 } else { seek_ms };
    let t0_start = Instant::now();
    let next_track = queue_engine
        .peek_next_index()
        .and_then(|i| queue_engine.queue().get(i))
        .filter(|t| !am_core::is_live_track_id(&t.id))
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

    if live_station.is_some()
        || snapshot
            .current_track
            .as_ref()
            .is_some_and(am_core::TrackMetadata::is_live)
    {
        engine.snapshot_sender().send_modify(|s| {
            s.current_track = Some(track.to_metadata());
            s.badge = am_core::BitPerfectBadge::Inactive;
            s.state = if live_station.is_some() {
                PlaybackState::PreBuffering {
                    track_id: track.id.clone(),
                    buffered_bytes: 0,
                    target_bytes: 0,
                }
            } else {
                PlaybackState::Idle
            };
        });
    }
    if !reuse_visuals && let Some(amp) = amp_client {
        if live_station.is_none() {
            spawn_lyrics_task(
                session_id,
                Arc::clone(amp),
                storefront.to_string(),
                track.id.clone(),
                cache_store.cloned(),
                ui_tx.clone(),
            );
        }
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
    if live_station.is_none()
        && !is_same_track_seek
        && let Some(amp) = amp_client
    {
        spawn_track_rating_task(session_id, Arc::clone(amp), track.id.clone(), ui_tx.clone());
    }

    let ctrl = Arc::new(InteractiveTrackControl::new(strict, volume));
    if initial_paused {
        ctrl.set_paused(true);
    }
    *active_ctrl = Some(Arc::clone(&ctrl));

    if let Some(station) = live_station {
        *current_online_plan = None;
        let _ = ui_tx.send(UiUpdate::TrackQualityState(None)).await;
        let (Some(amp), Some(http)) = (amp_client, http_client) else {
            *active_ctrl = None;
            engine.snapshot_sender().send_modify(|s| {
                s.state =
                    PlaybackState::Error(PlaybackError::AudioFailure("直播服务不可用".into()));
            });
            return;
        };
        let source = super::live_radio::live_source(
            &track,
            station,
            amp.clone(),
            http.clone(),
            storefront.to_owned(),
            engine.snapshot_sender(),
        );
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
pub(super) fn playable_lyrics(xml: &str) -> Option<ParsedLyrics> {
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
pub(super) fn spawn_lyrics_task(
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
pub(super) async fn resolve_track_related(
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
