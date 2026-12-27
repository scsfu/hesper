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
mod coordinator;
#[cfg(feature = "online")]
mod discovery_ui;
#[cfg(feature = "online")]
mod live_radio;
#[cfg(feature = "online")]
mod motion_output;
mod playback;
mod types;
mod ui_bridge;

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
use coordinator::run_backend_coordinator;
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
use ui_bridge::wire_glib_event_loops;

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

#[cfg(test)]
mod tests;
