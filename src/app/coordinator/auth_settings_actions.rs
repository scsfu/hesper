use super::*;

impl BackendCoordinator {
    pub(super) async fn import_cookie_file(&mut self, path: PathBuf) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            match tokio::fs::read_to_string(&path).await {
                Ok(raw) => {
                    let now = am_api::auth::current_unix_secs();
                    match parse_media_user_token_from_netscape_cookies(&raw, now) {
                        Ok(tok) => {
                            if let Err(e) = amp.auth().import_media_user_token(tok).await {
                                let _ = self
                                    .ui_tx
                                    .send(UiUpdate::Toast(format!("Keyring error: {e}")))
                                    .await;
                            } else {
                                let (st, sf) = probe_auth_status(
                                    amp,
                                    &self.config.device_id,
                                    self.wrapper_state.is_authenticated_online(),
                                )
                                .await;
                                if let Some(s) = sf {
                                    self.storefront = s;
                                }
                                let next_signed_in = st.has_media_user_token;
                                let _ = self.ui_tx.send(UiUpdate::AuthStatus(st)).await;
                                handle_auth_state_update(
                                    next_signed_in,
                                    true,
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
                                let _ = self
                                    .ui_tx
                                    .send(UiUpdate::Toast(
                                        "Imported Netscape cookie into system keyring".to_string(),
                                    ))
                                    .await;
                            }
                        }
                        Err(e) => {
                            let _ = self
                                .ui_tx
                                .send(UiUpdate::Toast(format!("Cookie import failed: {e}")))
                                .await;
                        }
                    }
                }
                Err(e) => {
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(format!("Failed to read cookie file: {e}")))
                        .await;
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = path;
    }

    pub(super) async fn import_cookie_text(&mut self, text: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let now = am_api::auth::current_unix_secs();
            match parse_media_user_token_from_netscape_cookies(&text, now) {
                Ok(tok) => {
                    if let Err(e) = amp.auth().import_media_user_token(tok).await {
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(format!("Keyring error: {e}")))
                            .await;
                    } else {
                        let (st, sf) = probe_auth_status(
                            amp,
                            &self.config.device_id,
                            self.wrapper_state.is_authenticated_online(),
                        )
                        .await;
                        if let Some(s) = sf {
                            self.storefront = s;
                        }
                        let next_signed_in = st.has_media_user_token;
                        let _ = self.ui_tx.send(UiUpdate::AuthStatus(st)).await;
                        handle_auth_state_update(
                            next_signed_in,
                            true,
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
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(
                                "Imported cookies into system keyring".to_string(),
                            ))
                            .await;
                    }
                }
                Err(e) => {
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(format!("Cookie text invalid: {e}")))
                        .await;
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = text;
    }

    pub(super) async fn import_manual_token(&mut self, token_raw: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            match validate_media_user_token(&token_raw) {
                Ok(tok) => {
                    if let Err(e) = amp.auth().import_media_user_token(tok).await {
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(format!("Keyring error: {e}")))
                            .await;
                    } else {
                        let (st, sf) = probe_auth_status(
                            amp,
                            &self.config.device_id,
                            self.wrapper_state.is_authenticated_online(),
                        )
                        .await;
                        if let Some(s) = sf {
                            self.storefront = s;
                        }
                        let next_signed_in = st.has_media_user_token;
                        let _ = self.ui_tx.send(UiUpdate::AuthStatus(st)).await;
                        handle_auth_state_update(
                            next_signed_in,
                            true,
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
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(
                                "Saved media-user-token to keyring".to_string(),
                            ))
                            .await;
                    }
                }
                Err(e) => {
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(format!("Invalid token: {e}")))
                        .await;
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = token_raw;
    }

    pub(super) async fn save_wrapper_url(&mut self, url: String) {
        if let Ok(validated) = validate_wrapper_loopback_url(&url) {
            self.config.wrapper_url = validated.as_str().trim_end_matches('/').to_string();
            persist_config_async(&self.config, &self.config_path);
        }
    }

    pub(super) async fn check_wrapper_health(&mut self, url: String) {
        #[cfg(feature = "online")]
        {
            let (health, session_restored) = probe_wrapper_health_with_restore(
                self.http_client.as_ref(),
                &url,
                &mut self.wrapper_client,
                true,
            )
            .await;
            self.wrapper_state = health.state;
            self.active_challenge_id = health.challenge_id.clone();
            let _ = self.ui_tx.send(UiUpdate::WrapperHealth(health)).await;
            if let Some(amp) = self.amp_client.as_ref() {
                sync_wrapper_credentials_if_needed(
                    amp,
                    self.wrapper_client.as_ref(),
                    self.wrapper_state.is_authenticated_online(),
                    session_restored,
                )
                .await;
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
        }
        #[cfg(not(feature = "online"))]
        let _ = url;
    }

    pub(super) async fn restore_wrapper_session(&mut self, url: String) {
        #[cfg(feature = "online")]
        {
            let _ = self
                .ui_tx
                .send(UiUpdate::Status(
                    "Restoring cached Wrapper v2 session…".to_string(),
                ))
                .await;
            let (health, session_restored) = probe_wrapper_health_with_restore(
                self.http_client.as_ref(),
                &url,
                &mut self.wrapper_client,
                true,
            )
            .await;
            let restored_state = health.state;
            let restored_detail = health.detail.clone();
            self.wrapper_state = restored_state;
            self.active_challenge_id = health.challenge_id.clone();
            let _ = self.ui_tx.send(UiUpdate::WrapperHealth(health)).await;
            if let Some(amp) = self.amp_client.as_ref() {
                sync_wrapper_credentials_if_needed(
                    amp,
                    self.wrapper_client.as_ref(),
                    self.wrapper_state.is_authenticated_online(),
                    session_restored || self.wrapper_state.is_authenticated_online(),
                )
                .await;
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
                    true,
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
            let toast = match restored_state {
                WrapperHealthState::Online => "Wrapper v2 session restored".to_string(),
                WrapperHealthState::Unauthenticated => {
                    "No cached Wrapper v2 session — please sign in".to_string()
                }
                WrapperHealthState::SessionExpired => {
                    "Cached Wrapper v2 session expired — please sign in again".to_string()
                }
                WrapperHealthState::Offline => {
                    "Wrapper v2 offline — start loopback service first".to_string()
                }
                _ => format!("Wrapper v2 session restore failed: {restored_detail}"),
            };
            let _ = self.ui_tx.send(UiUpdate::Toast(toast)).await;
        }
        #[cfg(not(feature = "online"))]
        let _ = url;
    }

    pub(super) async fn wrapper_login(&mut self, url: String, apple_id: String, password: String) {
        #[cfg(feature = "online")]
        {
            if let Ok(validated) = validate_wrapper_loopback_url(&url) {
                let canonical = validated.as_str().trim_end_matches('/').to_string();
                if self.config.wrapper_url != canonical {
                    self.config.wrapper_url = canonical.clone();
                    persist_config_async(&self.config, &self.config_path);
                }
                if let Some(http) = self.http_client.as_ref()
                    && let Ok(c) = WrapperClient::new(&canonical, http.clone())
                {
                    self.wrapper_client = Some(c);
                }
            }
            if let Some(client) = self.wrapper_client.as_ref() {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Status("Signing in to Wrapper v2…".to_string()))
                    .await;
                match client.login(&apple_id, &password).await {
                    Ok(LoginOutcome::Authenticated) => {
                        self.active_2fa_handle = None;
                        self.active_challenge_id = None;
                        let (health, _) = probe_wrapper_health_with_restore(
                            self.http_client.as_ref(),
                            &self.config.wrapper_url,
                            &mut self.wrapper_client,
                            false,
                        )
                        .await;
                        self.wrapper_state = health.state;
                        let _ = self.ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                        if let Some(amp) = self.amp_client.as_ref() {
                            sync_wrapper_credentials_if_needed(
                                amp,
                                self.wrapper_client.as_ref(),
                                self.wrapper_state.is_authenticated_online(),
                                true,
                            )
                            .await;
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
                                true,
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
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast("Signed in to Wrapper v2".to_string()))
                            .await;
                    }
                    Ok(LoginOutcome::TwoFactorRequired(handle)) => {
                        self.active_challenge_id = Some(handle.challenge_id.clone());
                        self.active_2fa_handle = Some(handle);
                        self.wrapper_state = WrapperHealthState::Unauthenticated;
                        let health = WrapperHealth {
                            url: self.config.wrapper_url.clone(),
                            state: WrapperHealthState::Unauthenticated,
                            session_authenticated: false,
                            detail: "Online — 2FA verification required".to_string(),
                            two_factor_active: true,
                            challenge_id: self.active_challenge_id.clone(),
                            ..WrapperHealth::default()
                        };
                        let _ = self.ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(
                                "2FA verification required — enter the 6-digit code".to_string(),
                            ))
                            .await;
                    }
                    Err(e) => {
                        let (health, _) = probe_wrapper_health_with_restore(
                            self.http_client.as_ref(),
                            &self.config.wrapper_url,
                            &mut self.wrapper_client,
                            false,
                        )
                        .await;
                        self.wrapper_state = health.state;
                        let _ = self.ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(format!("Wrapper login failed: {e}")))
                            .await;
                    }
                }
            } else {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(
                        "Wrapper v2 client unavailable (check loopback URL)".to_string(),
                    ))
                    .await;
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = (url, apple_id, password);
    }

    pub(super) async fn submit_two_factor_code(&mut self, code: String) {
        #[cfg(feature = "online")]
        {
            let submit_res = if let Some(handle) = self.active_2fa_handle.take() {
                handle.submit_code(&code).await
            } else if let Some(client) = self.wrapper_client.as_ref() {
                let ch_id = self.active_challenge_id.clone().unwrap_or_default();
                client.submit_challenge(&ch_id, &code).await
            } else {
                Ok(())
            };
            match submit_res {
                Ok(()) => {
                    let (health, _) = probe_wrapper_health_with_restore(
                        self.http_client.as_ref(),
                        &self.config.wrapper_url,
                        &mut self.wrapper_client,
                        false,
                    )
                    .await;
                    self.wrapper_state = health.state;
                    self.active_challenge_id = health.challenge_id.clone();
                    let _ = self.ui_tx.send(UiUpdate::WrapperHealth(health)).await;
                    if let Some(amp) = self.amp_client.as_ref() {
                        sync_wrapper_credentials_if_needed(
                            amp,
                            self.wrapper_client.as_ref(),
                            self.wrapper_state.is_authenticated_online(),
                            true,
                        )
                        .await;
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
                            true,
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
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(
                            "Submitted 2FA verification code".to_string(),
                        ))
                        .await;
                }
                Err(e) => {
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(format!("2FA submission failed: {e}")))
                        .await;
                }
            }
        }
        #[cfg(not(feature = "online"))]
        let _ = code;
    }

    pub(super) async fn cancel_two_factor(&mut self) {
        #[cfg(feature = "online")]
        {
            if let Some(handle) = self.active_2fa_handle.take() {
                let _ = handle.cancel().await;
            } else if let Some(client) = self.wrapper_client.as_ref() {
                let ch_id = self.active_challenge_id.take().unwrap_or_default();
                let _ = client.submit_challenge(&ch_id, "").await;
            }
            let (health, _) = probe_wrapper_health_with_restore(
                self.http_client.as_ref(),
                &self.config.wrapper_url,
                &mut self.wrapper_client,
                false,
            )
            .await;
            self.wrapper_state = health.state;
            self.active_challenge_id = health.challenge_id.clone();
            let _ = self.ui_tx.send(UiUpdate::WrapperHealth(health)).await;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("Cancelled 2FA challenge".to_string()))
                .await;
        }
    }

    pub(super) async fn refresh_account_status(&mut self) {
        #[cfg(feature = "online")]
        {
            let (health, session_restored) = probe_wrapper_health_with_restore(
                self.http_client.as_ref(),
                &self.config.wrapper_url,
                &mut self.wrapper_client,
                true,
            )
            .await;
            self.wrapper_state = health.state;
            self.active_challenge_id = health.challenge_id.clone();
            let _ = self.ui_tx.send(UiUpdate::WrapperHealth(health)).await;
            if let Some(amp) = self.amp_client.as_ref() {
                sync_wrapper_credentials_if_needed(
                    amp,
                    self.wrapper_client.as_ref(),
                    self.wrapper_state.is_authenticated_online(),
                    session_restored,
                )
                .await;
                let (st, sf) = probe_auth_status(
                    amp,
                    &self.config.device_id,
                    self.wrapper_state.is_authenticated_online(),
                )
                .await;
                if let Some(s) = sf {
                    self.storefront = s;
                }
                let next_signed_in = st.has_media_user_token;
                let _ = self.ui_tx.send(UiUpdate::AuthStatus(st)).await;
                handle_auth_state_update(
                    next_signed_in,
                    true,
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

    pub(super) async fn set_idle_inhibit_enabled(&mut self, enabled: bool) {
        self.config.idle_inhibit_enabled = enabled;
        persist_config_async(&self.config, &self.config_path);
        let _ = self.ui_tx.send(UiUpdate::IdleInhibitEnabled(enabled)).await;
    }

    pub(super) async fn set_language(&mut self, lang: am_core::AppLanguage) {
        self.config.language = lang;
        am_core::set_active_language(lang);
        persist_config_async(&self.config, &self.config_path);
        let _ = self.ui_tx.send(UiUpdate::Language(lang)).await;
    }

    pub(super) async fn refresh_cache_stats(&mut self) {
        push_cache_summary(self.cache_store.as_ref(), &self.ui_tx).await;
    }

    pub(super) async fn clear_disk_cache(&mut self) {
        if let Some(store) = self.cache_store.as_ref() {
            let s = Arc::clone(store);
            match tokio::task::spawn_blocking(move || s.clear_media_cache()).await {
                Ok(Ok(cleared)) => {
                    let _ = self.ui_tx.send(UiUpdate::CacheCleared).await;
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(format!(
                            "Cleared {} ({} cached files)",
                            format_human_size(cleared.total_bytes()),
                            cleared.total_files()
                        )))
                        .await;
                }
                Ok(Err(e)) => {
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(format!("Failed to clear cache: {e}")))
                        .await;
                }
                Err(e) => {
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Toast(format!("Cache clear task failed: {e}")))
                        .await;
                }
            }
        }
        push_cache_summary(self.cache_store.as_ref(), &self.ui_tx).await;
    }

    pub(super) async fn persist_last_page(&mut self, page: String) {
        #[cfg(feature = "online")]
        if let Some(active) = am_core::normalize_persisted_page_key(&page) {
            self.active_sidebar_page = SidebarPage::from_persist_key(active);
        }
        if let Some(norm) = am_core::normalize_last_page_key(&page)
            && self.config.last_page.as_deref() != Some(norm)
        {
            self.config.last_page = Some(norm.to_string());
            persist_config_async(&self.config, &self.config_path);
        }
    }

    pub(super) async fn set_fluid_settings(&mut self, settings: am_core::FluidSettings) {
        self.config.fluid = settings;
        persist_config_async(&self.config, &self.config_path);
    }

    pub(super) async fn set_long_title_scroll(&mut self, enabled: bool) {
        self.config.long_title_scroll = enabled;
        persist_config_async(&self.config, &self.config_path);
        let _ = self.ui_tx.send(UiUpdate::LongTitleScroll(enabled)).await;
    }

    pub(super) async fn request_artwork_thumbnail(
        &mut self,
        url: String,
        target_px: u32,
    ) -> LoopStep {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            spawn_artwork_thumbnail_task(
                Arc::clone(amp),
                Arc::clone(&self.artwork_sources),
                url,
                target_px,
                self.ui_tx.clone(),
            );
            return LoopStep::SelectAgain;
        }
        let _ = self
            .ui_tx
            .send(UiUpdate::ThumbnailFailed { url, target_px })
            .await;
        LoopStep::FinishIteration
    }

    pub(super) async fn rotate_device_id(&mut self) {
        let next_id = self.config.rotate_device_id().to_string();
        persist_config_async(&self.config, &self.config_path);
        let _ = self.ui_tx.send(UiUpdate::DeviceId(next_id)).await;
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let (st, _) = probe_auth_status(
                amp,
                &self.config.device_id,
                self.wrapper_state.is_authenticated_online(),
            )
            .await;
            let _ = self.ui_tx.send(UiUpdate::AuthStatus(st)).await;
        }
    }
}
