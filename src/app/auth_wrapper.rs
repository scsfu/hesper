use std::sync::Arc;
use std::time::Duration;

use am_api::amp::{AmpClient, HttpClient};
use am_api::auth::{AuthSessionState, KeyringStore};
use am_api::wrapper::{WrapperClient, WrapperPriority};
use am_core::HesperConfig;
use am_ui::{
    AuthStatus, AuthTokenState, LibraryTab, WrapperHealth, WrapperHealthState,
    validate_wrapper_loopback_url,
};
use tracing::{info, warn};

use super::cache::{
    LIBRARY_CACHE_TTL, OnlineLibraryCache, library_tab_index, spawn_library_prefetch_all,
    spawn_library_tab_fetch, spawn_sidebar_playlists_fetch,
};
use super::types::{LibraryFetchOutcome, SidebarPlaylistsOutcome, UiUpdate};

#[cfg(feature = "online")]
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_auth_state_update(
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
pub(super) async fn sync_wrapper_credentials_if_needed(
    amp: &AmpClient<KeyringStore>,
    wrapper: Option<&WrapperClient>,
    wrapper_online: bool,
    force_refresh_from_wrapper: bool,
) {
    sync_wrapper_credentials_with_store(amp, wrapper, wrapper_online, force_refresh_from_wrapper)
        .await;
}

#[cfg(feature = "online")]
pub(super) async fn sync_wrapper_credentials_with_store<S: am_api::auth::SecretStorage>(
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
pub(super) async fn probe_auth_status(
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
pub(super) fn classify_wrapper_session(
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
pub(super) const WRAPPER_SESSION_PROBE_MAX_ATTEMPTS: usize = 2;
#[cfg(feature = "online")]
pub(super) const WRAPPER_SESSION_PROBE_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(feature = "online")]
const WRAPPER_SESSION_RESTORE_TIMEOUT: Duration = Duration::from_secs(20);
#[cfg(feature = "online")]
const WRAPPER_SESSION_PROBE_RETRY_DELAY: Duration = Duration::from_millis(250);

#[cfg(feature = "online")]
pub(super) fn is_transient_wrapper_session_error(err: &am_api::wrapper::WrapperError) -> bool {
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
pub(super) async fn probe_wrapper_health(
    http: Option<&HttpClient>,
    raw_url: &str,
    client_slot: &mut Option<WrapperClient>,
) -> WrapperHealth {
    probe_wrapper_health_with_restore(http, raw_url, client_slot, true)
        .await
        .0
}

#[cfg(feature = "online")]
pub(super) async fn probe_wrapper_health_with_restore(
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
pub(super) async fn probe_wrapper_health_with_timeouts(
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

/// Bind the active plan and speculative cache to one client and login.
pub(super) struct PlaybackAccess {
    pub state: WrapperHealthState,
    pub client: Option<WrapperClient>,
    pub current: Option<(String, Arc<am_core::backend::PlaybackPlan>)>,
    bound: Option<Arc<am_api::backend::WrapperBackend<KeyringStore>>>,
}

impl PlaybackAccess {
    pub fn new(state: WrapperHealthState, client: Option<WrapperClient>) -> Self {
        Self {
            state,
            client,
            current: None,
            bound: None,
        }
    }

    pub fn available(&self) -> bool {
        self.state.is_authenticated_online()
    }

    pub fn backend(
        &mut self,
        http: Option<&HttpClient>,
        amp: Option<&Arc<AmpClient<KeyringStore>>>,
    ) -> Option<Arc<dyn am_core::PlaybackBackend>> {
        if !self.available() {
            self.current = None;
            self.bound = None;
            return None;
        }
        let client = self.client.as_ref()?;
        let amp = amp?;
        if let Some(backend) = &self.bound
            && backend.matches_session(client, amp)
        {
            return Some(backend.clone());
        }
        self.current = None;
        let backend = Arc::new(am_api::backend::WrapperBackend::new(
            http?.clone(),
            amp.clone(),
            client.clone(),
        ));
        self.bound = Some(backend.clone());
        Some(backend)
    }

    pub async fn invalidate_current(&mut self, track_id: &str) {
        if let Some((id, plan)) = &self.current
            && id == track_id
        {
            if let Some(backend) = &self.bound {
                am_core::PlaybackBackend::invalidate(backend.as_ref(), &plan.id).await;
            }
            self.current = None;
        }
    }

    pub async fn reconnect(
        &mut self,
        http: Option<&HttpClient>,
        amp: Option<&Arc<AmpClient<KeyringStore>>>,
        config: &HesperConfig,
        ui: &async_channel::Sender<UiUpdate>,
    ) {
        if !matches!(
            self.state,
            WrapperHealthState::Error | WrapperHealthState::Offline
        ) {
            return;
        }
        let (health, restored) =
            probe_wrapper_health_with_restore(http, &config.wrapper_url, &mut self.client, true)
                .await;
        self.state = health.state;
        let _ = ui.send(UiUpdate::WrapperHealth(health)).await;
        if self.available()
            && let Some(amp) = amp
        {
            sync_wrapper_credentials_if_needed(amp, self.client.as_ref(), true, restored).await;
        }
    }

    pub async fn session_error(
        &mut self,
        err: &am_core::backend::BackendError,
        config: &HesperConfig,
        ui: &async_channel::Sender<UiUpdate>,
    ) -> Option<&'static str> {
        use am_core::backend::BackendError;
        let (state, detail, message) = match err {
            BackendError::SignedOut => (
                WrapperHealthState::Unauthenticated,
                "Online — Not signed in",
                "Wrapper v2 not signed in — please sign in under Account & Wrapper",
            ),
            BackendError::SessionExpired => (
                WrapperHealthState::SessionExpired,
                "Online — Session expired",
                "Wrapper v2 session expired — please sign in again under Account & Wrapper",
            ),
            BackendError::Playback(_) => return None,
        };
        self.state = state;
        self.current = None;
        self.bound = None;
        let _ = ui
            .send(UiUpdate::WrapperHealth(WrapperHealth {
                url: config.wrapper_url.clone(),
                state,
                session_authenticated: false,
                detail: detail.to_owned(),
                ..Default::default()
            }))
            .await;
        Some(message)
    }

    pub fn missing_preview(&self) -> String {
        self.state.no_preview_url_toast().to_owned()
    }

    pub async fn announce_preview(&self, title: &str, ui: &async_channel::Sender<UiUpdate>) {
        let hint = if self.state.is_reachable_unauthenticated() {
            "sign in to Wrapper v2 under Account & Wrapper for full lossless"
        } else {
            "start Wrapper v2 on 127.0.0.1 for full lossless"
        };
        let _ = ui
            .send(UiUpdate::Status(format!(
                "Preview mode: \"{title}\" ({hint})"
            )))
            .await;
        if !self.available() {
            let _ = ui
                .send(UiUpdate::Toast(
                    self.state.preview_playback_toast().to_string(),
                ))
                .await;
        }
    }
}
