//! Apple Music AMP API 客户端、Enhanced HLS Master 解析与 `previews` 引导（M1b CP1）。

use std::sync::Arc;
use std::time::Duration;

use am_core::OutputRouteMode;
use regex::Regex;
use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderValue, ORIGIN, REFERER};
use reqwest::{Client, StatusCode};
use serde_json::Value;

use crate::auth::{AuthCallError, AuthError, AuthRecoveryError, AuthSessionManager, SecretStorage};

pub type HttpClient = Client;

pub const AMP_API_BASE_URL: &str = "https://amp-api.music.apple.com";

/// 构建带统一 User-Agent 与合理超时的共享 `reqwest::Client`。
pub fn default_http_client() -> Result<Client, AmpError> {
    Ok(Client::builder()
        .user_agent("Hesper/0.1 (Linux GTK4 Apple Music Client)")
        .timeout(Duration::from_secs(30))
        .build()?)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountStatus {
    pub storefront: String,
    pub subscription_active: bool,
    pub restrictions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewAsset {
    pub url: String,
    pub hls_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSong {
    pub id: String,
    pub name: String,
    pub artist_name: String,
    pub album_name: String,
    pub duration_ms: u64,
    pub artwork_url: Option<String>,
    pub audio_traits: Vec<String>,
    pub enhanced_hls_url: Option<String>,
    pub previews: Vec<PreviewAsset>,
}

/// 专辑或歌单类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogCollectionKind {
    Album,
    Playlist,
}

/// 个人资料库分栏枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibrarySection {
    Songs,
    Albums,
    Playlists,
}

/// 个人资料库分页结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryPage<T> {
    pub items: Vec<T>,
    pub offset: u32,
    pub limit: u32,
    pub total: Option<u64>,
    pub has_more: bool,
}

/// 搜索结果中的专辑/歌单摘要条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogCollectionSummary {
    pub id: String,
    pub kind: CatalogCollectionKind,
    pub name: String,
    pub subtitle: String,
    pub artwork_url: Option<String>,
}

/// 专辑或歌单完整详情（含曲目列表）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogCollection {
    pub id: String,
    pub kind: CatalogCollectionKind,
    pub name: String,
    pub subtitle: String,
    pub description: Option<String>,
    pub artwork_url: Option<String>,
    pub tracks: Vec<CatalogSong>,
}

/// Apple Music 目录多类型搜索结果（曲目 / 专辑 / 歌单）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CatalogSearchResults {
    pub songs: Vec<CatalogSong>,
    pub albums: Vec<CatalogCollectionSummary>,
    pub playlists: Vec<CatalogCollectionSummary>,
}

/// 将 Apple Music `artwork.url` 模板 (`{w}x{h}`) 展开为目标尺寸。
pub fn format_artwork_url(template: &str, size_px: u32) -> Option<String> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return None;
    }
    let size = size_px.clamp(64, 2048).to_string();
    Some(trimmed.replace("{w}", &size).replace("{h}", &size))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodecKind {
    Alac,
    Aac256,
    AtmosEac3,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsAudioVariant {
    pub group_id: String,
    pub name: String,
    pub codec_kind: AudioCodecKind,
    pub sample_rate_hz: u32,
    pub bit_depth: u8,
    pub channels: u16,
    pub uri: String,
}

#[derive(Debug, thiserror::Error)]
pub enum AmpError {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error("HTTP 请求失败: {0}")]
    Http(#[from] reqwest::Error),
    #[error("API 返回异常状态 HTTP {status}: {body}")]
    ApiStatus { status: u16, body: String },
    #[error("响应体解析失败: {0}")]
    Parse(String),
    #[error("未找到目标曲目：{0}")]
    NotFound(String),
}

impl From<AuthRecoveryError<AmpError>> for AmpError {
    fn from(value: AuthRecoveryError<AmpError>) -> Self {
        match value {
            AuthRecoveryError::Auth(e) => AmpError::Auth(e),
            AuthRecoveryError::Call(e) => e,
        }
    }
}

pub struct AmpClient<S: SecretStorage> {
    http: Client,
    auth: Arc<AuthSessionManager<S>>,
    base_url: String,
}

impl<S: SecretStorage> AmpClient<S> {
    pub fn new(http: Client, auth: Arc<AuthSessionManager<S>>) -> Self {
        Self::with_base_url(http, auth, AMP_API_BASE_URL)
    }

    pub fn with_base_url(
        http: Client,
        auth: Arc<AuthSessionManager<S>>,
        base_url: impl Into<String>,
    ) -> Self {
        Self {
            http,
            auth,
            base_url: base_url.into().trim_end_matches('/').to_string(),
        }
    }

    pub fn auth(&self) -> &Arc<AuthSessionManager<S>> {
        &self.auth
    }

    /// 探测当前登录账号的 `storefront`、订阅激活状态与限制标记。
    pub async fn fetch_account_status(&self) -> Result<AccountStatus, AmpError> {
        let url = format!("{}/v1/me/account?meta=subscription", self.base_url);
        let json = self.get_json_with_auth(&url, true).await?;
        parse_account_status_json(&json)
    }

    /// 查询曲目详情（含 `audioTraits`、`extendedAssetUrls.enhancedHls` 与 `previews`）。
    /// 不强制要求已登录 `media-user-token`（未登录时仍可用公开 `developer-token` 拉取试听）。
    pub async fn fetch_catalog_song(
        &self,
        storefront: &str,
        song_id: &str,
    ) -> Result<CatalogSong, AmpError> {
        let sf = if storefront.trim().is_empty() {
            "us"
        } else {
            storefront.trim()
        };
        let url = format!(
            "{}/v1/catalog/{sf}/songs/{song_id}?extend=extendedAssetUrls",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, false).await?;
        parse_catalog_song_json(&json, song_id)
    }

    /// 搜索 Apple Music 目录曲目。
    pub async fn search_catalog_songs(
        &self,
        storefront: &str,
        term: &str,
        limit: u32,
    ) -> Result<Vec<CatalogSong>, AmpError> {
        let sf = normalize_storefront(storefront);
        let mut url = url::Url::parse(&format!("{}/v1/catalog/{sf}/search", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("types", "songs")
            .append_pair("term", term)
            .append_pair("limit", &limit.clamp(1, 25).to_string())
            .append_pair("extend", "extendedAssetUrls");

        let json = self.get_json_with_auth(url.as_str(), false).await?;
        parse_search_songs_json(&json)
    }

    /// 搜索 Apple Music 目录（同时返回歌曲、专辑与歌单）。
    pub async fn search_catalog(
        &self,
        storefront: &str,
        term: &str,
        limit: u32,
    ) -> Result<CatalogSearchResults, AmpError> {
        let sf = normalize_storefront(storefront);
        let mut url = url::Url::parse(&format!("{}/v1/catalog/{sf}/search", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("types", "songs,albums,playlists")
            .append_pair("term", term)
            .append_pair("limit", &limit.clamp(1, 25).to_string())
            .append_pair("extend", "extendedAssetUrls");

        let json = self.get_json_with_auth(url.as_str(), false).await?;
        parse_search_results_json(&json)
    }

    /// 获取专辑或歌单详情及其曲目列表。
    pub async fn fetch_catalog_collection(
        &self,
        storefront: &str,
        kind: CatalogCollectionKind,
        collection_id: &str,
    ) -> Result<CatalogCollection, AmpError> {
        let sf = normalize_storefront(storefront);
        let resource = match kind {
            CatalogCollectionKind::Album => "albums",
            CatalogCollectionKind::Playlist => "playlists",
        };
        let url = format!(
            "{}/v1/catalog/{sf}/{resource}/{collection_id}?include=tracks&extend=extendedAssetUrls",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, false).await?;
        parse_catalog_collection_json(&json, kind, collection_id)
    }

    /// 分页获取用户个人资料库歌曲（含可选 catalog 关系以便解析可播放 Catalog ID 与音质标签）。
    pub async fn fetch_library_songs(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage<CatalogSong>, AmpError> {
        let clamped_limit = limit.clamp(1, 100);
        let url = format!(
            "{}/v1/me/library/songs?limit={clamped_limit}&offset={offset}&include=catalog&extend=extendedAssetUrls",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, true).await?;
        parse_library_songs_page_json(&json, offset, clamped_limit)
    }

    /// 分页获取用户个人资料库专辑。
    pub async fn fetch_library_albums(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage<CatalogCollectionSummary>, AmpError> {
        let clamped_limit = limit.clamp(1, 100);
        let url = format!(
            "{}/v1/me/library/albums?limit={clamped_limit}&offset={offset}",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, true).await?;
        parse_library_collections_page_json(
            &json,
            CatalogCollectionKind::Album,
            offset,
            clamped_limit,
        )
    }

    /// 分页获取用户个人资料库歌单。
    pub async fn fetch_library_playlists(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage<CatalogCollectionSummary>, AmpError> {
        let clamped_limit = limit.clamp(1, 100);
        let url = format!(
            "{}/v1/me/library/playlists?limit={clamped_limit}&offset={offset}",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, true).await?;
        parse_library_collections_page_json(
            &json,
            CatalogCollectionKind::Playlist,
            offset,
            clamped_limit,
        )
    }

    /// 获取个人资料库专辑或歌单详情及曲目列表。
    pub async fn fetch_library_collection(
        &self,
        kind: CatalogCollectionKind,
        collection_id: &str,
    ) -> Result<CatalogCollection, AmpError> {
        let resource = match kind {
            CatalogCollectionKind::Album => "albums",
            CatalogCollectionKind::Playlist => "playlists",
        };
        let url = format!(
            "{}/v1/me/library/{resource}/{collection_id}?include=tracks&extend=extendedAssetUrls",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, true).await?;
        parse_library_collection_json(&json, kind, collection_id)
    }

    /// 拉取曲目 Apple Music TTML 歌词（优先逐字 `syllable-lyrics`，不存在时回退逐行 `lyrics`）。
    pub async fn fetch_song_lyrics_ttml(
        &self,
        storefront: &str,
        song_id: &str,
    ) -> Result<Option<String>, AmpError> {
        let sf = normalize_storefront(storefront);
        let syllable_url = format!(
            "{}/v1/catalog/{sf}/songs/{song_id}/syllable-lyrics",
            self.base_url
        );
        match self.get_json_with_auth(&syllable_url, true).await {
            Ok(json) => {
                if let Some(ttml) = parse_lyrics_ttml_json(&json) {
                    return Ok(Some(ttml));
                }
            }
            Err(AmpError::NotFound(_)) | Err(AmpError::ApiStatus { status: 404, .. }) => {}
            Err(e) => return Err(e),
        }

        let line_url = format!("{}/v1/catalog/{sf}/songs/{song_id}/lyrics", self.base_url);
        match self.get_json_with_auth(&line_url, true).await {
            Ok(json) => Ok(parse_lyrics_ttml_json(&json)),
            Err(AmpError::NotFound(_)) | Err(AmpError::ApiStatus { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// 下载任意公开静态资源字节（如专辑封面图）。
    pub async fn download_bytes(&self, url: &str) -> Result<Vec<u8>, AmpError> {
        let resp = self.http.get(url).send().await?.error_for_status()?;
        Ok(resp.bytes().await?.to_vec())
    }

    /// 下载未加密 `previews` 音频字节流（支持在无 Wrapper v2 / 无登录时直接喂给 `FfmpegDecoder`）。
    pub async fn download_preview_bytes(&self, preview_url: &str) -> Result<Vec<u8>, AmpError> {
        let resp = self
            .http
            .get(preview_url)
            .send()
            .await?
            .error_for_status()?;
        Ok(resp.bytes().await?.to_vec())
    }

    async fn get_json_with_auth(
        &self,
        url: &str,
        require_user_token: bool,
    ) -> Result<Value, AmpError> {
        let url_owned = url.to_string();
        self.auth
            .execute_with_auth_recovery(true, require_user_token, |dev_tok, user_tok| {
                let client = self.http.clone();
                let u = url_owned.clone();
                async move {
                    let mut headers = HeaderMap::new();
                    let bearer = format!("Bearer {}", dev_tok.expose());
                    let auth_val = HeaderValue::from_str(&bearer).map_err(|e| {
                        AuthCallError::Other(AmpError::Parse(format!("无效 Bearer 头: {e}")))
                    })?;
                    headers.insert(AUTHORIZATION, auth_val);
                    headers.insert(ORIGIN, HeaderValue::from_static("https://music.apple.com"));
                    headers.insert(
                        REFERER,
                        HeaderValue::from_static("https://music.apple.com/"),
                    );

                    if let Some(ref mut_tok) = user_tok {
                        let mut_str = mut_tok.expose();
                        if let Ok(hv) = HeaderValue::from_str(mut_str) {
                            headers.insert("media-user-token", hv);
                        }
                        if let Ok(ck) =
                            HeaderValue::from_str(&format!("media-user-token={mut_str}"))
                        {
                            headers.insert(COOKIE, ck);
                        }
                    }

                    send_get_json_with_backoff(&client, &u, headers).await
                }
            })
            .await
            .map_err(AmpError::from)
    }
}

async fn send_get_json_with_backoff(
    client: &Client,
    url: &str,
    headers: HeaderMap,
) -> Result<Value, AuthCallError<AmpError>> {
    const BACKOFFS_MS: [u64; 3] = [0, 200, 500];
    let mut last_err = None;

    for (attempt, delay_ms) in BACKOFFS_MS.iter().enumerate() {
        if *delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
        }
        let resp = match client.get(url).headers(headers.clone()).send().await {
            Ok(r) => r,
            Err(e) => {
                if attempt + 1 < BACKOFFS_MS.len() {
                    last_err = Some(AmpError::Http(e));
                    continue;
                }
                return Err(AuthCallError::Other(AmpError::Http(e)));
            }
        };

        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let body = resp.text().await.unwrap_or_default();
            return Err(AuthCallError::Unauthorized {
                status: status.as_u16(),
                detail: truncate_detail(&body),
            });
        }
        if status == StatusCode::NOT_FOUND {
            let body = resp.text().await.unwrap_or_default();
            return Err(AuthCallError::Other(AmpError::NotFound(truncate_detail(
                &body,
            ))));
        }
        if (status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error())
            && attempt + 1 < BACKOFFS_MS.len()
        {
            let body = resp.text().await.unwrap_or_default();
            last_err = Some(AmpError::ApiStatus {
                status: status.as_u16(),
                body: truncate_detail(&body),
            });
            continue;
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AuthCallError::Other(AmpError::ApiStatus {
                status: status.as_u16(),
                body: truncate_detail(&body),
            }));
        }

        let json: Value = resp
            .json()
            .await
            .map_err(|e| AuthCallError::Other(AmpError::Http(e)))?;
        return Ok(json);
    }

    Err(AuthCallError::Other(last_err.unwrap_or_else(|| {
        AmpError::Parse("未知 AMP 重试错误".to_string())
    })))
}

fn truncate_detail(s: &str) -> String {
    const LIMIT: usize = 200;
    if s.len() <= LIMIT {
        s.trim().to_string()
    } else {
        format!("{}...", s[..LIMIT].trim())
    }
}

pub fn parse_account_status_json(v: &Value) -> Result<AccountStatus, AmpError> {
    let sub = v.pointer("/meta/subscription");
    let subscription_active = sub
        .and_then(|s| s.get("active"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let storefront = sub
        .and_then(|s| s.get("storefront"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("us")
        .to_ascii_lowercase();

    let restrictions = v
        .pointer("/data/0/attributes/restrictions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    Ok(AccountStatus {
        storefront,
        subscription_active,
        restrictions,
    })
}

pub fn parse_catalog_song_json(v: &Value, fallback_id: &str) -> Result<CatalogSong, AmpError> {
    let item = v
        .pointer("/data/0")
        .ok_or_else(|| AmpError::NotFound(fallback_id.to_string()))?;
    parse_song_node(item)
}

fn normalize_storefront(storefront: &str) -> &str {
    let trimmed = storefront.trim();
    if trimmed.is_empty() { "us" } else { trimmed }
}

pub fn parse_lyrics_ttml_json(v: &Value) -> Option<String> {
    v.pointer("/data/0/attributes/ttml")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_search_results_json(v: &Value) -> Result<CatalogSearchResults, AmpError> {
    let songs = parse_search_songs_json(v)?;
    let albums = v
        .pointer("/results/albums/data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| parse_collection_summary(item, CatalogCollectionKind::Album))
                .collect()
        })
        .unwrap_or_default();
    let playlists = v
        .pointer("/results/playlists/data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| parse_collection_summary(item, CatalogCollectionKind::Playlist))
                .collect()
        })
        .unwrap_or_default();
    Ok(CatalogSearchResults {
        songs,
        albums,
        playlists,
    })
}

fn parse_collection_summary(
    item: &Value,
    kind: CatalogCollectionKind,
) -> Option<CatalogCollectionSummary> {
    let id = item.get("id").and_then(Value::as_str)?.to_string();
    let attrs = item.get("attributes")?;
    let name = attrs
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Untitled")
        .to_string();
    let subtitle = match kind {
        CatalogCollectionKind::Album => attrs
            .get("artistName")
            .and_then(Value::as_str)
            .unwrap_or("Apple Music Album")
            .to_string(),
        CatalogCollectionKind::Playlist => attrs
            .get("curatorName")
            .and_then(Value::as_str)
            .unwrap_or("Apple Music Playlist")
            .to_string(),
    };
    let artwork_url = attrs
        .pointer("/artwork/url")
        .and_then(Value::as_str)
        .and_then(|u| format_artwork_url(u, 512));

    Some(CatalogCollectionSummary {
        id,
        kind,
        name,
        subtitle,
        artwork_url,
    })
}

pub fn parse_catalog_collection_json(
    v: &Value,
    kind: CatalogCollectionKind,
    fallback_id: &str,
) -> Result<CatalogCollection, AmpError> {
    let item = v
        .pointer("/data/0")
        .ok_or_else(|| AmpError::NotFound(fallback_id.to_string()))?;
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(fallback_id)
        .to_string();
    let attrs = item
        .get("attributes")
        .ok_or_else(|| AmpError::Parse("合集节点缺少 attributes".to_string()))?;
    let name = attrs
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Untitled")
        .to_string();
    let subtitle = match kind {
        CatalogCollectionKind::Album => attrs
            .get("artistName")
            .and_then(Value::as_str)
            .unwrap_or("Apple Music Album")
            .to_string(),
        CatalogCollectionKind::Playlist => attrs
            .get("curatorName")
            .and_then(Value::as_str)
            .unwrap_or("Apple Music Playlist")
            .to_string(),
    };
    let description = attrs
        .pointer("/description/standard")
        .or_else(|| attrs.pointer("/editorialNotes/short"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let artwork_url = attrs
        .pointer("/artwork/url")
        .and_then(Value::as_str)
        .and_then(|u| format_artwork_url(u, 512));

    let tracks = item
        .pointer("/relationships/tracks/data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|node| parse_song_node(node).ok())
                .collect()
        })
        .unwrap_or_default();

    Ok(CatalogCollection {
        id,
        kind,
        name,
        subtitle,
        description,
        artwork_url,
        tracks,
    })
}

fn parse_search_songs_json(v: &Value) -> Result<Vec<CatalogSong>, AmpError> {
    let Some(arr) = v.pointer("/results/songs/data").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    arr.iter().map(parse_song_node).collect()
}

fn parse_song_node(item: &Value) -> Result<CatalogSong, AmpError> {
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let attrs = item
        .get("attributes")
        .ok_or_else(|| AmpError::Parse("曲目节点缺少 attributes".to_string()))?;

    let name = attrs
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_string();
    let artist_name = attrs
        .get("artistName")
        .and_then(Value::as_str)
        .unwrap_or("Unknown Artist")
        .to_string();
    let album_name = attrs
        .get("albumName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let duration_ms = attrs
        .get("durationInMillis")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let artwork_url = attrs
        .pointer("/artwork/url")
        .and_then(Value::as_str)
        .and_then(|u| format_artwork_url(u, 512));
    let audio_traits = attrs
        .get("audioTraits")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let enhanced_hls_url = attrs
        .pointer("/extendedAssetUrls/enhancedHls")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let previews = attrs
        .get("previews")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    let url = p.get("url").and_then(Value::as_str)?.to_string();
                    let hls_url = p
                        .get("hlsUrl")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    Some(PreviewAsset { url, hls_url })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(CatalogSong {
        id,
        name,
        artist_name,
        album_name,
        duration_ms,
        artwork_url,
        audio_traits,
        enhanced_hls_url,
        previews,
    })
}

/// 解析个人资料库单曲节点，优先将 `playParams.catalogId` / `relationships.catalog` 归一化为可播放 Catalog ID。
fn parse_library_song_node(item: &Value) -> Result<CatalogSong, AmpError> {
    let attrs = item
        .get("attributes")
        .ok_or_else(|| AmpError::Parse("资料库曲目节点缺少 attributes".to_string()))?;
    let catalog_node = item.pointer("/relationships/catalog/data/0");

    let playable_id = attrs
        .pointer("/playParams/catalogId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            catalog_node
                .and_then(|c| c.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| item.get("id").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();

    let catalog_attrs = catalog_node.and_then(|c| c.get("attributes"));

    let name = attrs
        .get("name")
        .or_else(|| catalog_attrs.and_then(|a| a.get("name")))
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_string();
    let artist_name = attrs
        .get("artistName")
        .or_else(|| catalog_attrs.and_then(|a| a.get("artistName")))
        .and_then(Value::as_str)
        .unwrap_or("Unknown Artist")
        .to_string();
    let album_name = attrs
        .get("albumName")
        .or_else(|| catalog_attrs.and_then(|a| a.get("albumName")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let duration_ms = attrs
        .get("durationInMillis")
        .or_else(|| catalog_attrs.and_then(|a| a.get("durationInMillis")))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let artwork_url = attrs
        .pointer("/artwork/url")
        .or_else(|| catalog_attrs.and_then(|a| a.pointer("/artwork/url")))
        .and_then(Value::as_str)
        .and_then(|u| format_artwork_url(u, 512));

    let audio_traits = catalog_attrs
        .and_then(|a| a.get("audioTraits"))
        .or_else(|| attrs.get("audioTraits"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let enhanced_hls_url = catalog_attrs
        .and_then(|a| a.pointer("/extendedAssetUrls/enhancedHls"))
        .or_else(|| attrs.pointer("/extendedAssetUrls/enhancedHls"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let previews = catalog_attrs
        .and_then(|a| a.get("previews"))
        .or_else(|| attrs.get("previews"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    let url = p.get("url").and_then(Value::as_str)?.to_string();
                    let hls_url = p
                        .get("hlsUrl")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    Some(PreviewAsset { url, hls_url })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(CatalogSong {
        id: playable_id,
        name,
        artist_name,
        album_name,
        duration_ms,
        artwork_url,
        audio_traits,
        enhanced_hls_url,
        previews,
    })
}

fn compute_pagination_flags(v: &Value, offset: u32, count: usize) -> (Option<u64>, bool) {
    let total = v.pointer("/meta/total").and_then(Value::as_u64);
    let next_present = v
        .get("next")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_more =
        next_present || total.is_some_and(|t| (u64::from(offset).saturating_add(count as u64)) < t);
    (total, has_more)
}

pub fn parse_library_songs_page_json(
    v: &Value,
    offset: u32,
    limit: u32,
) -> Result<LibraryPage<CatalogSong>, AmpError> {
    let items: Vec<CatalogSong> = v
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|node| parse_library_song_node(node).ok())
                .collect()
        })
        .unwrap_or_default();
    let (total, has_more) = compute_pagination_flags(v, offset, items.len());
    Ok(LibraryPage {
        items,
        offset,
        limit,
        total,
        has_more,
    })
}

pub fn parse_library_collections_page_json(
    v: &Value,
    kind: CatalogCollectionKind,
    offset: u32,
    limit: u32,
) -> Result<LibraryPage<CatalogCollectionSummary>, AmpError> {
    let default_sub = match kind {
        CatalogCollectionKind::Album => "Library Album",
        CatalogCollectionKind::Playlist => "Library Playlist",
    };
    let items: Vec<CatalogCollectionSummary> = v
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(Value::as_str)?.to_string();
                    let attrs = item.get("attributes")?;
                    let name = attrs
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Untitled")
                        .to_string();
                    let subtitle = match kind {
                        CatalogCollectionKind::Album => attrs
                            .get("artistName")
                            .and_then(Value::as_str)
                            .unwrap_or(default_sub)
                            .to_string(),
                        CatalogCollectionKind::Playlist => attrs
                            .get("curatorName")
                            .and_then(Value::as_str)
                            .or_else(|| {
                                attrs
                                    .pointer("/description/standard")
                                    .and_then(Value::as_str)
                            })
                            .unwrap_or(default_sub)
                            .to_string(),
                    };
                    let artwork_url = attrs
                        .pointer("/artwork/url")
                        .and_then(Value::as_str)
                        .and_then(|u| format_artwork_url(u, 512));
                    Some(CatalogCollectionSummary {
                        id,
                        kind,
                        name,
                        subtitle,
                        artwork_url,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let (total, has_more) = compute_pagination_flags(v, offset, items.len());
    Ok(LibraryPage {
        items,
        offset,
        limit,
        total,
        has_more,
    })
}

pub fn parse_library_collection_json(
    v: &Value,
    kind: CatalogCollectionKind,
    fallback_id: &str,
) -> Result<CatalogCollection, AmpError> {
    let item = v
        .pointer("/data/0")
        .ok_or_else(|| AmpError::NotFound(fallback_id.to_string()))?;
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(fallback_id)
        .to_string();
    let attrs = item
        .get("attributes")
        .ok_or_else(|| AmpError::Parse("资料库合集节点缺少 attributes".to_string()))?;
    let name = attrs
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Untitled")
        .to_string();
    let subtitle = match kind {
        CatalogCollectionKind::Album => attrs
            .get("artistName")
            .and_then(Value::as_str)
            .unwrap_or("Library Album")
            .to_string(),
        CatalogCollectionKind::Playlist => attrs
            .get("curatorName")
            .and_then(Value::as_str)
            .unwrap_or("Library Playlist")
            .to_string(),
    };
    let description = attrs
        .pointer("/description/standard")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let artwork_url = attrs
        .pointer("/artwork/url")
        .and_then(Value::as_str)
        .and_then(|u| format_artwork_url(u, 512));

    let tracks = item
        .pointer("/relationships/tracks/data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|node| parse_library_song_node(node).ok())
                .collect()
        })
        .unwrap_or_default();

    Ok(CatalogCollection {
        id,
        kind,
        name,
        subtitle,
        description,
        artwork_url,
        tracks,
    })
}

/// 解析 Apple Music Enhanced HLS Master Playlist 中的 `AUDIO` 变体列表。
pub fn parse_enhanced_hls_master(m3u8: &str, base_url: &str) -> Vec<HlsAudioVariant> {
    let base = url::Url::parse(base_url).ok();
    let alac_re =
        Regex::new(r"audio-alac-(?:stereo-)?(\d+(?:\.\d+)?)-(16|20|24|32)").expect("valid regex");
    let mut variants = Vec::new();

    for line in m3u8.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("#EXT-X-MEDIA:") {
            continue;
        }
        let attrs_str = &trimmed["#EXT-X-MEDIA:".len()..];
        let attrs = parse_m3u8_attr_list(attrs_str);
        if attr_value(&attrs, "TYPE") != Some("AUDIO") {
            continue;
        }
        let Some(raw_uri) = attr_value(&attrs, "URI") else {
            continue;
        };
        let uri = match &base {
            Some(b) => b
                .join(raw_uri)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| raw_uri.to_string()),
            None => raw_uri.to_string(),
        };

        let group_id = attr_value(&attrs, "GROUP-ID").unwrap_or("").to_string();
        let name = attr_value(&attrs, "NAME").unwrap_or("").to_string();
        let channels = attr_value(&attrs, "CHANNELS")
            .and_then(|c| c.split('/').next())
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(2);

        let group_lower = group_id.to_ascii_lowercase();
        let (codec_kind, sample_rate_hz, bit_depth) =
            if let Some(caps) = alac_re.captures(&group_lower) {
                let khz_tok = caps.get(1).map(|m| m.as_str()).unwrap_or("44");
                let depth = caps
                    .get(2)
                    .and_then(|m| m.as_str().parse::<u8>().ok())
                    .unwrap_or(16);
                (AudioCodecKind::Alac, map_apple_khz_token(khz_tok), depth)
            } else if group_lower.contains("atmos") || group_lower.contains("ec-3") {
                (AudioCodecKind::AtmosEac3, 48_000, 24)
            } else if group_lower.contains("aac") || group_lower.contains("audio-stereo-256") {
                (AudioCodecKind::Aac256, 44_100, 16)
            } else {
                (AudioCodecKind::Unknown, 44_100, 16)
            };

        variants.push(HlsAudioVariant {
            group_id,
            name,
            codec_kind,
            sample_rate_hz,
            bit_depth,
            channels,
            uri,
        });
    }

    variants
}

/// 选择最佳立体声 PCM 目标音轨：
/// - 优先 ALAC（`prefer_hires == false` 时上限 48kHz；`true` 时取最高原生采样率/位深）；
/// - 无 ALAC 的旧曲目显式回退 Enhanced HLS **AAC 256 kbps**；
/// - 严格隔离 `AtmosEac3`（M1b 绝不让 Atmos 进入 ALAC PCM 管线）。
pub fn select_best_pcm_variant(
    variants: &[HlsAudioVariant],
    prefer_hires: bool,
) -> Option<&HlsAudioVariant> {
    let alac_best = variants
        .iter()
        .filter(|v| v.codec_kind == AudioCodecKind::Alac)
        .filter(|v| prefer_hires || v.sample_rate_hz <= 48_000)
        .max_by_key(|v| (v.sample_rate_hz, v.bit_depth));

    if alac_best.is_some() {
        return alac_best;
    }

    // 若关闭 prefer_hires 但只有 >48kHz ALAC，仍保底选 ALAC，而非丢给 Atmos
    if !prefer_hires
        && let Some(any_alac) = variants
            .iter()
            .filter(|v| v.codec_kind == AudioCodecKind::Alac)
            .max_by_key(|v| (v.sample_rate_hz, v.bit_depth))
    {
        return Some(any_alac);
    }

    variants
        .iter()
        .find(|v| v.codec_kind == AudioCodecKind::Aac256)
}

/// 生成未配置/未启动 `Wrapper v2` 时的用户引导说明（禁止绕过 DRM 或引入 Widevine L3）。
pub fn wrapper_v2_onboarding_guide(wrapper_url: &str, song: Option<&CatalogSong>) -> String {
    let traits = song
        .map(|s| {
            if s.audio_traits.is_empty() {
                "未知".to_string()
            } else {
                s.audio_traits.join(", ")
            }
        })
        .unwrap_or_else(|| "未知".to_string());

    format!(
        "当前未启用完整 FairPlay 解密环境（{wrapper_url} 不可达）；曲目音质标签: [{traits}]。\n\
         根据架构决策 D2/D3，Hesper 不集成 Widevine L3；未连接 Wrapper v2 时仅提供明文 `previews` 试听。\n\
         解锁完整 Hi-Res ALAC / AAC 256 解密步骤：\n\
         1. 在外部通过 Docker/Podman 本地构建并启动 `glomatico/wrapper-v2` (1.0.1+)，仅映射回环端口 `-p 127.0.0.1:10021:10021`；\n\
         2. 确保挂载持久化 `wrapper_data` 卷（禁止使用 `docker compose down -v` 删除随机 device_id）；\n\
         3. 启动后运行 `hesper smoke play-online <adam_id>` 验证完整无损解码。"
    )
}

pub fn recommended_route_mode(strict: bool) -> OutputRouteMode {
    if strict {
        OutputRouteMode::PcmBitPerfect
    } else {
        OutputRouteMode::PcmStandard
    }
}

fn map_apple_khz_token(tok: &str) -> u32 {
    match tok {
        "44" | "44.1" => 44_100,
        "48" => 48_000,
        "88" | "88.2" => 88_200,
        "96" => 96_000,
        "176" | "176.4" => 176_400,
        "192" => 192_000,
        other => other
            .parse::<f64>()
            .map(|khz| (khz * 1_000.0).round() as u32)
            .unwrap_or(44_100),
    }
}

pub fn parse_m3u8_attr_list(input: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key = input[key_start..i].trim().to_ascii_uppercase();
        i += 1; // skip '='
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' {
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            let v = input[val_start..i].to_string();
            if i < bytes.len() && bytes[i] == b'"' {
                i += 1;
            }
            v
        } else {
            let val_start = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            input[val_start..i].trim().to_string()
        };
        out.push((key, val));
    }

    out
}

pub fn attr_value<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_account_status_with_us_fallback() {
        let json: Value = serde_json::from_str(
            r#"{
                "data": [{"attributes": {"restrictions": ["explicit"]}}],
                "meta": {"subscription": {"active": true, "storefront": "jp"}}
            }"#,
        )
        .unwrap();
        let st = parse_account_status_json(&json).expect("parse account");
        assert_eq!(st.storefront, "jp");
        assert!(st.subscription_active);
        assert_eq!(st.restrictions, vec!["explicit"]);

        let missing_sf: Value =
            serde_json::from_str(r#"{"meta":{"subscription":{"active":false}}}"#).unwrap();
        let st2 = parse_account_status_json(&missing_sf).expect("fallback");
        assert_eq!(st2.storefront, "us");
        assert!(!st2.subscription_active);
    }

    #[test]
    fn parses_catalog_song_traits_and_previews() {
        let json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "1440857781",
                    "attributes": {
                        "name": "Example Lossless",
                        "artistName": "Artist",
                        "albumName": "Album",
                        "durationInMillis": 215000,
                        "audioTraits": ["lossless", "hi-res-lossless", "atmos"],
                        "previews": [{"url": "https://audio-ssl.itunes.apple.com/example.m4a"}],
                        "extendedAssetUrls": {"enhancedHls": "https://play.itunes.apple.com/master.m3u8"}
                    }
                }]
            }"#,
        )
        .unwrap();
        let song = parse_catalog_song_json(&json, "1440857781").expect("song");
        assert_eq!(song.duration_ms, 215_000);
        assert!(song.audio_traits.contains(&"hi-res-lossless".to_string()));
        assert_eq!(song.previews.len(), 1);
        assert!(song.enhanced_hls_url.is_some());
    }

    #[test]
    fn enhanced_hls_master_maps_rates_isolates_atmos_and_falls_back_to_aac256() {
        let master = r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-alac-stereo-44-16",NAME="Lossless 16/44.1",CHANNELS="2",URI="alac44.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-alac-stereo-96-24",NAME="Hi-Res 24/96",CHANNELS="2",URI="alac96.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-alac-stereo-192-24",NAME="Hi-Res 24/192",CHANNELS="2",URI="alac192.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-atmos-2448",NAME="Dolby Atmos",CHANNELS="16/JOC",URI="atmos.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-256",NAME="AAC 256",CHANNELS="2",URI="aac256.m3u8"
"#;
        let vars = parse_enhanced_hls_master(master, "https://cdn.example.com/root/master.m3u8");
        assert_eq!(vars.len(), 5);
        assert_eq!(vars[0].sample_rate_hz, 44_100);
        assert_eq!(vars[1].sample_rate_hz, 96_000);
        assert_eq!(vars[2].sample_rate_hz, 192_000);
        assert_eq!(vars[3].codec_kind, AudioCodecKind::AtmosEac3);

        let hires = select_best_pcm_variant(&vars, true).expect("hires");
        assert_eq!(hires.sample_rate_hz, 192_000);
        assert_eq!(hires.bit_depth, 24);
        assert_eq!(hires.uri, "https://cdn.example.com/root/alac192.m3u8");

        let standard = select_best_pcm_variant(&vars, false).expect("standard");
        assert_eq!(standard.sample_rate_hz, 44_100);

        // 无 ALAC 资源的旧曲目（仅有 Atmos + AAC 256）必须严禁走 Atmos，自动回退 AAC 256
        let aac_only_master = r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-atmos-2448",NAME="Dolby Atmos",CHANNELS="16/JOC",URI="atmos.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-256",NAME="AAC 256",CHANNELS="2",URI="aac256.m3u8"
"#;
        let fallback_vars =
            parse_enhanced_hls_master(aac_only_master, "https://cdn.example.com/m.m3u8");
        let chosen = select_best_pcm_variant(&fallback_vars, true).expect("aac fallback");
        assert_eq!(chosen.codec_kind, AudioCodecKind::Aac256);
    }

    #[test]
    fn parses_multi_type_search_collection_artwork_and_ttml() {
        let search_json: Value = serde_json::from_str(
            r#"{
                "results": {
                    "songs": {
                        "data": [{
                            "id": "101",
                            "attributes": {
                                "name": "Track One",
                                "artistName": "Artist",
                                "albumName": "Album",
                                "durationInMillis": 180000,
                                "artwork": {"url": "https://is1-ssl.mzstatic.com/image/thumb/{w}x{h}bb.jpg"}
                            }
                        }]
                    },
                    "albums": {
                        "data": [{
                            "id": "202",
                            "attributes": {
                                "name": "Album One",
                                "artistName": "Artist",
                                "artwork": {"url": "https://is1-ssl.mzstatic.com/image/thumb/{w}x{h}bb.jpg"}
                            }
                        }]
                    },
                    "playlists": {
                        "data": [{
                            "id": "pl.u-303",
                            "attributes": {
                                "name": "Playlist One",
                                "curatorName": "Apple Music"
                            }
                        }]
                    }
                }
            }"#,
        )
        .unwrap();
        let search = parse_search_results_json(&search_json).expect("search results");
        assert_eq!(search.songs.len(), 1);
        assert_eq!(
            search.songs[0].artwork_url.as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/thumb/512x512bb.jpg")
        );
        assert_eq!(search.albums.len(), 1);
        assert_eq!(search.albums[0].kind, CatalogCollectionKind::Album);
        assert_eq!(search.playlists.len(), 1);
        assert_eq!(search.playlists[0].kind, CatalogCollectionKind::Playlist);

        let col_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "202",
                    "attributes": {
                        "name": "Album One",
                        "artistName": "Artist"
                    },
                    "relationships": {
                        "tracks": {
                            "data": [{
                                "id": "101",
                                "attributes": {
                                    "name": "Track One",
                                    "artistName": "Artist",
                                    "albumName": "Album One",
                                    "durationInMillis": 180000
                                }
                            }]
                        }
                    }
                }]
            }"#,
        )
        .unwrap();
        let col = parse_catalog_collection_json(&col_json, CatalogCollectionKind::Album, "202")
            .expect("collection");
        assert_eq!(col.tracks.len(), 1);

        let ttml_json: Value = serde_json::from_str(
            r#"{"data":[{"attributes":{"ttml":"<tt xmlns=\"http://www.w3.org/ns/ttml\"></tt>"}}]}"#,
        )
        .unwrap();
        assert!(parse_lyrics_ttml_json(&ttml_json).is_some());
        assert_eq!(parse_lyrics_ttml_json(&serde_json::json!({})), None);
    }

    #[test]
    fn parses_library_songs_albums_playlists_pagination_and_collection() {
        let songs_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "i.abc123",
                    "attributes": {
                        "name": "Saved Track",
                        "artistName": "Library Artist",
                        "albumName": "Library Album",
                        "durationInMillis": 210000,
                        "playParams": {"id": "i.abc123", "catalogId": "1440857781"},
                        "artwork": {"url": "https://is1-ssl.mzstatic.com/image/thumb/{w}x{h}bb.jpg"}
                    },
                    "relationships": {
                        "catalog": {
                            "data": [{
                                "id": "1440857781",
                                "attributes": {
                                    "audioTraits": ["lossless", "hi-res-lossless"],
                                    "previews": [{"url": "https://audio-ssl.itunes.apple.com/saved.m4a"}],
                                    "extendedAssetUrls": {"enhancedHls": "https://play.itunes.apple.com/saved.m3u8"}
                                }
                            }]
                        }
                    }
                }],
                "next": "/v1/me/library/songs?offset=25",
                "meta": {"total": 42}
            }"#,
        )
        .unwrap();
        let songs_page = parse_library_songs_page_json(&songs_json, 0, 25).expect("songs page");
        assert_eq!(songs_page.items.len(), 1);
        assert_eq!(songs_page.items[0].id, "1440857781");
        assert_eq!(songs_page.items[0].name, "Saved Track");
        assert!(
            songs_page.items[0]
                .audio_traits
                .contains(&"hi-res-lossless".to_string())
        );
        assert_eq!(songs_page.items[0].previews.len(), 1);
        assert_eq!(songs_page.total, Some(42));
        assert!(songs_page.has_more);

        let albums_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "l.alb1",
                    "attributes": {
                        "name": "Saved Album",
                        "artistName": "Album Artist",
                        "artwork": {"url": "https://is1-ssl.mzstatic.com/image/thumb/{w}x{h}bb.jpg"}
                    }
                }],
                "meta": {"total": 1}
            }"#,
        )
        .unwrap();
        let albums_page =
            parse_library_collections_page_json(&albums_json, CatalogCollectionKind::Album, 0, 25)
                .expect("albums page");
        assert_eq!(albums_page.items.len(), 1);
        assert_eq!(albums_page.items[0].id, "l.alb1");
        assert_eq!(albums_page.items[0].subtitle, "Album Artist");
        assert!(!albums_page.has_more);

        let playlists_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "p.pl1",
                    "attributes": {
                        "name": "My Playlist"
                    }
                }],
                "meta": {"total": 10}
            }"#,
        )
        .unwrap();
        let playlists_page = parse_library_collections_page_json(
            &playlists_json,
            CatalogCollectionKind::Playlist,
            0,
            1,
        )
        .expect("playlists page");
        assert_eq!(playlists_page.items[0].subtitle, "Library Playlist");
        assert!(playlists_page.has_more);

        let lib_col_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "p.pl1",
                    "attributes": {
                        "name": "My Playlist",
                        "description": {"standard": "Late night hi-res rotation"}
                    },
                    "relationships": {
                        "tracks": {
                            "data": [{
                                "id": "i.trk1",
                                "attributes": {
                                    "name": "Track One",
                                    "artistName": "Artist",
                                    "albumName": "Album",
                                    "durationInMillis": 180000,
                                    "playParams": {"catalogId": "9990001"}
                                }
                            }]
                        }
                    }
                }]
            }"#,
        )
        .unwrap();
        let lib_col =
            parse_library_collection_json(&lib_col_json, CatalogCollectionKind::Playlist, "p.pl1")
                .expect("lib collection");
        assert_eq!(lib_col.tracks.len(), 1);
        assert_eq!(lib_col.tracks[0].id, "9990001");
    }
}
