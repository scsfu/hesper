//! 需真实互联网或本机账号/Wrapper 环境的集成测试（默认 `#[ignore]`，不进入常规离线 `cargo test`）。

use std::sync::Arc;

use am_api::amp::{AmpClient, default_http_client};
use am_api::auth::{AuthSessionManager, DeveloperTokenProvider, KeyringStore};
use am_api::wrapper::WrapperClient;
use am_core::HesperConfig;

#[tokio::test]
#[ignore = "需要访问 music.apple.com 与 amp-api.music.apple.com"]
async fn live_extracts_dev_token_and_queries_catalog_song() {
    let cfg = HesperConfig::default();
    let http = default_http_client().expect("http client");
    let dev = Arc::new(DeveloperTokenProvider::from_config(http.clone(), &cfg));
    let keyring = Arc::new(KeyringStore::new());
    let auth = Arc::new(AuthSessionManager::new(dev, keyring));
    let amp = AmpClient::new(http, auth);

    let tok = amp
        .auth()
        .developer_token(true)
        .await
        .expect("extract live developer-token");
    assert!(!tok.token.is_empty());

    let songs = amp
        .search_catalog_songs("us", "Taylor Swift", 1)
        .await
        .expect("search catalog");
    assert!(!songs.is_empty());
    assert!(!songs[0].previews.is_empty());
    println!(
        "[live] sample_song_id={} title=\"{}\" traits={:?}",
        songs[0].id, songs[0].name, songs[0].audio_traits
    );
}

#[tokio::test]
#[ignore = "需要本地回环运行并登录的 Wrapper v2 1.0.1 服务 (http://127.0.0.1:10021)"]
async fn live_wrapper_v2_health_info_and_playback_contract() {
    let cfg = HesperConfig::default();
    let http = default_http_client().expect("http client");
    let wrapper = WrapperClient::new(&cfg.wrapper_url, http).expect("loopback url");
    let health = wrapper.health().await.expect("wrapper health");
    assert_eq!(health.status, "ok");
    let info = wrapper.info().await.expect("wrapper info contract");
    assert_eq!(info.context_format, "temari");
    assert_eq!(info.decryption, "client_side");
}
