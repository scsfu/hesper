//! 需真实互联网或本机账号/Wrapper 环境的集成测试（默认 `#[ignore]`，不进入常规离线 `cargo test`）。

use std::sync::Arc;

use am_api::amp::AmpClient;
use am_api::auth::{AuthSessionManager, DeveloperTokenProvider, KeyringStore};
use am_core::HesperConfig;

#[tokio::test]
#[ignore = "需要访问 music.apple.com 与 amp-api.music.apple.com"]
async fn live_extracts_dev_token_and_queries_catalog_song() {
    let cfg = HesperConfig::default();
    let http = reqwest::Client::builder()
        .user_agent("Hesper/0.1")
        .build()
        .expect("http client");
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
