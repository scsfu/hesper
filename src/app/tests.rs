#[cfg(feature = "online")]
use std::sync::Arc;
#[cfg(feature = "online")]
use std::time::Duration;

#[cfg(feature = "online")]
use am_api::amp::{AmpClient, default_http_client};
#[cfg(feature = "online")]
use am_api::auth::{AuthSessionManager, AuthSessionState, DeveloperTokenProvider, KeyringStore};
#[cfg(feature = "online")]
use am_api::wrapper::WrapperClient;
#[cfg(feature = "online")]
use am_core::HesperConfig;
use am_core::{
    PlaybackQueueEngine, PlaybackSnapshot, QueueEntryOrigin, SessionTrack, TrackMetadata,
};
#[cfg(feature = "online")]
use am_ui::WrapperHealthState;
#[cfg(feature = "online")]
use gtk4::{gdk, glib, prelude::*};

#[cfg(feature = "online")]
use super::auth_wrapper::{
    WRAPPER_SESSION_PROBE_ATTEMPT_TIMEOUT, WRAPPER_SESSION_PROBE_MAX_ATTEMPTS,
    classify_wrapper_session, is_transient_wrapper_session_error, probe_wrapper_health,
    probe_wrapper_health_with_restore, probe_wrapper_health_with_timeouts,
    sync_wrapper_credentials_if_needed, sync_wrapper_credentials_with_store,
};
#[cfg(feature = "online")]
use super::playback::playable_lyrics;
use super::playback::{apply_queue_move, basic_track_credits, queue_reorder_snapshot_matches};
use super::types::{QueueTrack, UiBridgeState};

#[cfg(all(test, feature = "online"))]
mod wrapper_state_tests {
    use super::*;
    use am_api::wrapper::WrapperSessionStatus;

    #[test]
    fn classifies_wrapper_sessions_into_distinct_health_states() {
        let logged_out = WrapperSessionStatus {
            authenticated: false,
            state: Some("logged_out".to_string()),
            challenge_id: None,
        };
        let (state, authed, two_fa, ch, detail) = classify_wrapper_session(Some(&logged_out));
        assert_eq!(state, WrapperHealthState::Unauthenticated);
        assert!(!authed);
        assert!(!two_fa);
        assert!(ch.is_none());
        assert_eq!(detail, "Online — Not signed in");
        assert!(state.preview_playback_toast().contains("not signed in"));
        assert!(
            state
                .no_preview_url_toast()
                .contains("sign in to Wrapper v2")
        );

        let expired = WrapperSessionStatus {
            authenticated: false,
            state: Some("expired".to_string()),
            challenge_id: None,
        };
        let (state, authed, _, _, detail) = classify_wrapper_session(Some(&expired));
        assert_eq!(state, WrapperHealthState::SessionExpired);
        assert!(!authed);
        assert_eq!(detail, "Online — Session expired");
        assert!(state.preview_playback_toast().contains("not signed in"));

        let two_factor = WrapperSessionStatus {
            authenticated: false,
            state: Some("two_factor".to_string()),
            challenge_id: Some("ch-42".to_string()),
        };
        let (state, authed, two_fa, ch, detail) = classify_wrapper_session(Some(&two_factor));
        assert_eq!(state, WrapperHealthState::Unauthenticated);
        assert!(!authed);
        assert!(two_fa);
        assert_eq!(ch.as_deref(), Some("ch-42"));
        assert_eq!(detail, "Online — 2FA verification required");

        let authenticated = WrapperSessionStatus {
            authenticated: true,
            state: Some("authenticated".to_string()),
            challenge_id: None,
        };
        let (state, authed, two_fa, _, detail) = classify_wrapper_session(Some(&authenticated));
        assert_eq!(state, WrapperHealthState::Online);
        assert!(authed);
        assert!(!two_fa);
        assert_eq!(detail, "Online — Authenticated");

        let (state, authed, _, _, detail) = classify_wrapper_session(None);
        assert_eq!(state, WrapperHealthState::Unauthenticated);
        assert!(!authed);
        assert_eq!(detail, "Online — Not signed in");
    }

    #[test]
    fn transient_wrapper_session_probe_retry_classification_is_bounded() {
        use am_api::wrapper::WrapperError;

        assert_eq!(WRAPPER_SESSION_PROBE_MAX_ATTEMPTS, 2);
        assert!(is_transient_wrapper_session_error(
            &WrapperError::WorkerBusy
        ));
        assert!(is_transient_wrapper_session_error(
            &WrapperError::ApiStatus {
                status: 503,
                body: "busy".to_string(),
            }
        ));
        assert!(!is_transient_wrapper_session_error(
            &WrapperError::ApiStatus {
                status: 401,
                body: "unauthorized".to_string(),
            }
        ));
        assert!(!is_transient_wrapper_session_error(&WrapperError::Parse(
            "bad json".to_string()
        )));
        assert!(!is_transient_wrapper_session_error(
            &WrapperError::NonLoopbackUrl("http://example.com".to_string())
        ));
        assert!(WRAPPER_SESSION_PROBE_ATTEMPT_TIMEOUT >= Duration::from_secs(15));
    }

    async fn spawn_mock_wrapper_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, String) -> (u16, String, Duration) + Send + Sync + 'static,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock wrapper");
        let addr = listener.local_addr().expect("mock wrapper addr");
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_string();
                    let path = parts.next().unwrap_or("/").to_string();
                    let (status, body, delay) = handler(method, path);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let reason = match status {
                        200 => "OK",
                        403 => "Forbidden",
                        404 => "Not Found",
                        502 => "Bad Gateway",
                        503 => "Service Unavailable",
                        _ => "Error",
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), task)
    }

    const MOCK_INFO_JSON: &str = r#"{"version":"1.0.1","protocol_version":1,"context_format":"temari","decryption":"client_side","profile":"apple-music-1109-x86_64","architecture":"x86_64"}"#;

    #[tokio::test]
    async fn probe_wrapper_health_auto_restores_logged_out_and_expired_sessions() {
        for initial_state in ["logged_out", "expired"] {
            let restore_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let restore_calls_c = Arc::clone(&restore_calls);
            let initial_state = initial_state.to_string();
            let (base_url, server) = spawn_mock_wrapper_server(move |method, path| {
                match (method.as_str(), path.as_str()) {
                    ("GET", "/health") => (
                        200,
                        r#"{"status":"ok","version":"1.0.1"}"#.to_string(),
                        Duration::ZERO,
                    ),
                    ("GET", "/info") => (200, MOCK_INFO_JSON.to_string(), Duration::ZERO),
                    ("GET", "/session") => (
                        200,
                        format!(r#"{{"operations":0,"state":"{initial_state}","storefront":""}}"#),
                        Duration::ZERO,
                    ),
                    ("POST", "/session/restore") => {
                        restore_calls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        (
                            200,
                            r#"{"operations":0,"state":"authenticated","storefront":"us"}"#
                                .to_string(),
                            Duration::ZERO,
                        )
                    }
                    _ => (
                        404,
                        r#"{"error":{"code":"not_found"}}"#.to_string(),
                        Duration::ZERO,
                    ),
                }
            })
            .await;

            let http = default_http_client().expect("http");
            let mut slot = None;
            let (health, restored) =
                probe_wrapper_health_with_restore(Some(&http), &base_url, &mut slot, true).await;
            server.abort();

            assert!(restored);
            assert_eq!(health.state, WrapperHealthState::Online);
            assert!(health.session_authenticated);
            assert_eq!(health.detail, "Online — Authenticated");
            assert_eq!(
                restore_calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "must invoke POST /session/restore exactly once"
            );
        }
    }

    #[tokio::test]
    async fn probe_wrapper_health_classifies_restore_404_403_502_503_and_timeout() {
        let cases: &[(&str, u16, &str, Duration, Duration, WrapperHealthState)] = &[
            (
                "404 no_cached_session",
                404,
                r#"{"error":{"code":"no_cached_session","retryable":false,"restart_required":false}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::Unauthenticated,
            ),
            (
                "403 session_expired",
                403,
                r#"{"error":{"code":"session_expired","retryable":false,"restart_required":false}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::SessionExpired,
            ),
            (
                "403 authentication_required",
                403,
                r#"{"error":{"code":"authentication_required","retryable":false,"restart_required":false}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::SessionExpired,
            ),
            (
                "502 session_validation_failed",
                502,
                r#"{"error":{"code":"session_validation_failed","retryable":false,"restart_required":true}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::Error,
            ),
            (
                "503 worker_busy",
                503,
                r#"{"error":{"code":"worker_busy","retryable":true,"restart_required":false}}"#,
                Duration::ZERO,
                Duration::from_secs(5),
                WrapperHealthState::Error,
            ),
            (
                "restore timeout",
                200,
                r#"{"state":"authenticated"}"#,
                Duration::from_millis(600),
                Duration::from_millis(120),
                WrapperHealthState::Error,
            ),
        ];

        let http = default_http_client().expect("http");
        for &(label, status, body, delay, restore_timeout, expected_state) in cases {
            let body_owned = body.to_string();
            let (base_url, server) = spawn_mock_wrapper_server(move |method, path| {
                match (method.as_str(), path.as_str()) {
                    ("GET", "/health") => (
                        200,
                        r#"{"status":"ok","version":"1.0.1"}"#.to_string(),
                        Duration::ZERO,
                    ),
                    ("GET", "/info") => (200, MOCK_INFO_JSON.to_string(), Duration::ZERO),
                    ("GET", "/session") => (
                        200,
                        r#"{"operations":0,"state":"logged_out","storefront":""}"#.to_string(),
                        Duration::ZERO,
                    ),
                    ("POST", "/session/restore") => (status, body_owned.clone(), delay),
                    _ => (
                        404,
                        r#"{"error":{"code":"not_found"}}"#.to_string(),
                        Duration::ZERO,
                    ),
                }
            })
            .await;

            let mut slot = None;
            let (health, restored) = probe_wrapper_health_with_timeouts(
                Some(&http),
                &base_url,
                &mut slot,
                true,
                WRAPPER_SESSION_PROBE_ATTEMPT_TIMEOUT,
                restore_timeout,
            )
            .await;
            server.abort();

            assert!(!restored, "case `{label}` must not report restored=true");
            assert_eq!(
                health.state, expected_state,
                "case `{label}` expected {expected_state:?}, got {:?} ({})",
                health.state, health.detail
            );
            assert!(!health.session_authenticated, "case `{label}`");
        }
    }

    #[tokio::test]
    async fn probe_wrapper_health_tolerates_slow_cold_session_recovery_over_4s() {
        let session_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let session_calls_c = Arc::clone(&session_calls);
        let (base_url, server) = spawn_mock_wrapper_server(move |method, path| {
            match (method.as_str(), path.as_str()) {
                ("GET", "/health") => (
                    200,
                    r#"{"status":"ok","version":"1.0.1"}"#.to_string(),
                    Duration::ZERO,
                ),
                ("GET", "/info") => (200, MOCK_INFO_JSON.to_string(), Duration::ZERO),
                ("GET", "/session") => {
                    session_calls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    // 模拟冷 worker session.recovered 超过旧 4s 阈值（4.3s）
                    (
                        200,
                        r#"{"operations":0,"state":"authenticated","storefront":"us"}"#.to_string(),
                        Duration::from_millis(4_300),
                    )
                }
                _ => (
                    404,
                    r#"{"error":{"code":"not_found"}}"#.to_string(),
                    Duration::ZERO,
                ),
            }
        })
        .await;

        let http = default_http_client().expect("http");
        let mut slot = None;
        let health = probe_wrapper_health(Some(&http), &base_url, &mut slot).await;
        server.abort();

        assert_eq!(health.state, WrapperHealthState::Online);
        assert!(health.session_authenticated);
        assert_eq!(
            session_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "slow >4s cold recovery must succeed on first attempt without premature retry"
        );
    }

    #[tokio::test]
    async fn sync_wrapper_credentials_refreshes_on_reauth_required_and_force_refresh() {
        use am_api::auth::{AuthCallError, AuthError, SecretStorage, SecretString};
        use tokio::sync::Mutex;

        struct MemStore {
            slot: Mutex<Option<SecretString>>,
        }
        impl SecretStorage for MemStore {
            async fn save_media_user_token(&self, token: &SecretString) -> Result<(), AuthError> {
                *self.slot.lock().await = Some(token.clone());
                Ok(())
            }
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(self.slot.lock().await.clone())
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                *self.slot.lock().await = None;
                Ok(())
            }
        }

        let (base_url, server) =
            spawn_mock_wrapper_server(|method, path| match (method.as_str(), path.as_str()) {
                ("GET", "/session/credentials") => (
                    200,
                    r#"{"dev_token":"dev_fresh","music_user_token":"mut_fresh_from_wrapper"}"#
                        .to_string(),
                    Duration::ZERO,
                ),
                _ => (404, "{}".to_string(), Duration::ZERO),
            })
            .await;

        let http = default_http_client().expect("http");
        let wrapper = WrapperClient::new(&base_url, http.clone()).expect("wrapper");
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            "http://127.0.0.1:1/",
            Some("override_dev_tok".to_string()),
            None,
        ));
        let store = Arc::new(MemStore {
            slot: Mutex::new(Some(SecretString::new("stale_mut_tok".to_string()))),
        });
        let auth = Arc::new(AuthSessionManager::new(dev, Arc::clone(&store)));
        let amp = AmpClient::new(http, Arc::clone(&auth));

        // 1. 触发 ReauthRequired 状态
        let _ = auth
            .execute_with_auth_recovery::<(), &str, _, _>(false, true, |_dev, _mut_tok| async {
                Err(AuthCallError::Unauthorized {
                    status: 401,
                    detail: "expired".to_string(),
                })
            })
            .await;
        assert!(matches!(
            auth.session_state().await,
            AuthSessionState::ReauthRequired { .. }
        ));

        // 2. AMP 处于 ReauthRequired 时，即使 force_refresh=false 也必须同步覆盖并恢复 Ready
        sync_wrapper_credentials_with_store(&amp, Some(&wrapper), true, false).await;
        assert_eq!(auth.session_state().await, AuthSessionState::Ready);
        assert_eq!(
            store
                .slot
                .lock()
                .await
                .as_ref()
                .map(|s| s.expose().to_string())
                .as_deref(),
            Some("mut_fresh_from_wrapper")
        );

        // 3. 当 store 内已有旧 token，force_refresh=true（刚完成登录/恢复）也必须覆盖为最新 token
        *store.slot.lock().await = Some(SecretString::new("older_token".to_string()));
        sync_wrapper_credentials_with_store(&amp, Some(&wrapper), true, true).await;
        assert_eq!(
            store
                .slot
                .lock()
                .await
                .as_ref()
                .map(|s| s.expose().to_string())
                .as_deref(),
            Some("mut_fresh_from_wrapper")
        );

        server.abort();
    }
}

#[cfg(all(test, feature = "online"))]
mod live_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "需要本地回环已登录的 Wrapper v2 1.0.1 服务与实时网络"]
    async fn live_fetches_track_artwork_palette_and_word_lyrics() {
        let cfg = HesperConfig::default();
        let http = default_http_client().expect("http client");
        let wrapper = WrapperClient::new(&cfg.wrapper_url, http.clone()).expect("wrapper url");
        let health = wrapper.health().await.expect("wrapper health");
        assert_eq!(health.status, "ok");

        let dev = Arc::new(DeveloperTokenProvider::from_config(http.clone(), &cfg));
        let keyring = Arc::new(KeyringStore::new());
        let auth = Arc::new(AuthSessionManager::new(dev, keyring));
        let amp = AmpClient::new(http, auth);

        sync_wrapper_credentials_if_needed(&amp, Some(&wrapper), true, false).await;
        let acc = amp.fetch_account_status().await.expect("account status");
        assert!(!acc.storefront.is_empty());

        let track_id = "1800580288";
        let song = amp
            .fetch_catalog_song(&acc.storefront, track_id)
            .await
            .expect("catalog song");
        let artwork_url = song.artwork_url.expect("song artwork_url");
        let artwork_bytes = amp
            .download_bytes(&artwork_url)
            .await
            .expect("artwork bytes");
        assert!(!artwork_bytes.is_empty());

        let pair = am_ui::extract_palette_pair_from_image_bytes(&artwork_bytes)
            .expect("palette extraction from artwork");
        assert!(pair.dark.is_dark && !pair.light.is_dark);
        assert_ne!(pair.dark.surface_tint, pair.light.surface_tint);

        let gbytes = glib::Bytes::from_owned(artwork_bytes.clone());
        let tex = gdk::Texture::from_bytes(&gbytes).expect("gdk::Texture::from_bytes");
        assert!(tex.width() > 0 && tex.height() > 0);

        let ttml = amp
            .fetch_song_lyrics_ttml(&acc.storefront, track_id)
            .await
            .expect("lyrics request")
            .expect("syllable-lyrics TTML");
        let parsed = am_lyrics::parse_ttml(&ttml).expect("parse word-level TTML");
        assert_eq!(parsed.timing_mode, am_lyrics::LyricsTimingMode::Word);
        assert!(!parsed.lines.is_empty());
        assert!(parsed.lines.iter().any(|l| !l.syllables.is_empty()));

        println!(
            "[live artwork+lyrics] track_id={} storefront={} artwork_bytes={} texture={}x{} timing={:?} lines={}",
            track_id,
            acc.storefront,
            artwork_bytes.len(),
            tex.width(),
            tex.height(),
            parsed.timing_mode,
            parsed.lines.len()
        );
    }
}

#[cfg(test)]
mod lyric_loading_tests {
    use super::*;

    #[test]
    fn pending_artwork_and_lyrics_survive_resume_and_seek_but_not_reselection() {
        let mut ui = UiBridgeState::default();
        ui.select_track(1, "i.song", false);
        ui.select_track(2, "i.song", true);
        ui.select_track(3, "i.song", true);
        assert!(ui.accepts_visuals(1, "i.song"));
        assert!(!ui.accepts_visuals(1, "i.other"));
        ui.select_track(4, "i.other", false);
        assert!(!ui.accepts_visuals(1, "i.song"));
        ui.select_track(5, "i.song", false);
        assert!(!ui.accepts_visuals(1, "i.song"));
        assert!(ui.accepts_visuals(5, "i.song"));
    }

    #[cfg(feature = "online")]
    #[test]
    fn unusable_documents_cannot_mask_line_lyrics() {
        for xml in ["<tt>", "<tt/>", "<tt><body><p> </p></body></tt>"] {
            assert!(playable_lyrics(xml).is_none());
        }
        assert!(playable_lyrics("<tt><body><p>line</p></body></tt>").is_some());
    }
}

#[cfg(test)]
mod track_credit_tests {
    use super::*;

    #[test]
    fn fallback_never_substitutes_an_unrelated_playing_track() {
        let snapshot = PlaybackSnapshot {
            current_track: Some(TrackMetadata {
                track_id: "123".into(),
                title: "Playing song".into(),
                artist: "Playing artist".into(),
                album: "Playing album".into(),
                codec: "FLAC".into(),
                sample_rate_hz: 44_100,
                bit_depth: 16,
                channels: 2,
                duration_ms: 90_000,
            }),
            ..Default::default()
        };
        let other = basic_track_credits("456", None, &snapshot);
        assert_eq!(other.title, "456");
        assert!(other.artist.is_empty() && other.album.is_empty());
        let playing = basic_track_credits("123", None, &snapshot);
        assert_eq!(playing.title, "Playing song");
        assert_eq!(playing.artist, "Playing artist");
        assert!(playing.groups.is_empty());
    }
}

#[cfg(test)]
mod queue_reorder_snapshot_tests {
    use super::{
        PlaybackQueueEngine, QueueEntryOrigin, QueueTrack, SessionTrack, apply_queue_move,
        queue_reorder_snapshot_matches,
    };

    fn track(id: &str) -> QueueTrack {
        QueueTrack::from_session(SessionTrack {
            id: id.into(),
            title: id.into(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            artwork_url: None,
            audio_traits: vec![],
            origin: QueueEntryOrigin::Manual,
        })
    }

    #[test]
    fn stale_drop_cannot_reorder_or_promote_an_autoplay_entry() {
        let mut queue = PlaybackQueueEngine::default();
        queue.replace_queue(vec![track("playing"), track("one"), track("two")], Some(0));
        queue.extend_autoplay([track("auto")]);
        let mut expected = vec![
            (0, "playing".into()),
            (1, "one".into()),
            (2, "two".into()),
            (3, "auto".into()),
        ];
        // Autoplay can append a recommendation while all drag indices remain valid.
        queue.extend_autoplay([track("new")]);

        assert!(!apply_queue_move(&mut queue, &expected, 2, 1, false));
        assert_eq!(queue.queue()[1].id, "one");
        assert_eq!(queue.queue()[2].id, "two");
        assert!(!apply_queue_move(&mut queue, &expected, 3, 3, true));
        assert_eq!(queue.origin_at(3), QueueEntryOrigin::Autoplay);

        expected.push((4, "new".into()));
        assert!(!apply_queue_move(&mut queue, &expected, 0, 1, false));
        assert!(apply_queue_move(&mut queue, &expected, 3, 3, true));
        assert_eq!(queue.origin_at(3), QueueEntryOrigin::Manual);
        assert!(apply_queue_move(&mut queue, &expected, 2, 1, false));
        assert_eq!(queue.queue()[1].id, "two");
        assert_eq!(queue.queue()[2].id, "one");
    }

    #[test]
    fn accepts_the_unchanged_queue_including_duplicate_tracks() {
        let snapshot = vec![(1, "one".into()), (2, "one".into()), (3, "two".into())];
        assert!(queue_reorder_snapshot_matches(
            &snapshot,
            [(1, "one"), (2, "one"), (3, "two")]
        ));
    }

    #[test]
    fn rejects_queue_changes_before_the_ui_consumes_a_refresh() {
        let snapshot = vec![(1, "one".into()), (2, "two".into())];
        for actual in [
            vec![(1, "two"), (2, "one")],
            vec![(1, "one")],
            vec![(1, "one"), (2, "two"), (3, "three")],
            vec![(2, "one"), (3, "two")],
        ] {
            assert!(!queue_reorder_snapshot_matches(&snapshot, actual));
        }
    }
}
