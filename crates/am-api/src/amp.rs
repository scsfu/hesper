//! Apple Music AMP API 客户端、Enhanced HLS Master 解析与 `previews` 引导（M1b CP1）。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use am_core::OutputRouteMode;
use regex::Regex;
use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderValue, ORIGIN, REFERER};
use reqwest::{Client, StatusCode};
use serde_json::Value;

use crate::auth::{
    AuthCallError, AuthError, AuthRecoveryError, AuthSessionManager, BoundAuthSession,
    SecretStorage,
};
use crate::editorial_video::{MotionArtworkSlot, extract_editorial_video};

mod credits;
mod live_radio;
#[path = "amp/performance.rs"]
mod performance;
mod radio_discovery;
mod search;
pub use credits::{CreditArtist, CreditGroup, SongCredits};
pub use live_radio::{LiveRadioAsset, RadioStream};
use live_radio::{is_live_station, is_station_stream};
pub use radio_discovery::station_link;
pub use search::{CatalogSearchResults, SearchMedia, SearchSection};

pub type HttpClient = Client;

pub const AMP_API_BASE_URL: &str = "https://amp-api.music.apple.com";

/// 构建带统一 User-Agent、连接池复用与低延迟 TCP 参数的共享 `reqwest::Client`。
pub fn default_http_client() -> Result<Client, AmpError> {
    Ok(Client::builder()
        .user_agent("Hesper/0.1 (Linux GTK4 Apple Music Client)")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(16)
        .tcp_nodelay(true)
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
pub struct ArtistRef {
    pub id: String,
    pub name: Option<String>,
    pub is_library: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSong {
    pub id: String,
    pub library_id: Option<String>,
    pub artists: Vec<ArtistRef>,
    pub album_id: Option<String>,
    pub is_explicit: bool,
    pub track_number: Option<u32>,
    pub release_year: Option<String>,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    pub next_offset: Option<u32>,
}

/// 搜索结果或资料库中的专辑/歌单摘要条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogCollectionSummary {
    pub id: String,
    pub kind: CatalogCollectionKind,
    pub name: String,
    pub subtitle: String,
    pub description: Option<String>,
    pub artwork_url: Option<String>,
    pub is_explicit: bool,
    pub is_favorite_songs: bool,
    pub can_edit: Option<bool>,
    pub can_delete: Option<bool>,
    pub catalog_id: Option<String>,
}

/// 个人资料库或目录中的艺人摘要条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryArtistSummary {
    pub id: String,
    pub catalog_id: Option<String>,
    pub name: String,
    pub genre: String,
    pub artwork_url: Option<String>,
}

pub struct ArtistSongPage {
    pub tracks: Vec<CatalogSong>,
    pub next: Option<String>,
}

/// 艺人目录详情及最新发行的入库状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistDetail {
    pub id: String,
    pub catalog_id: Option<String>,
    pub name: String,
    pub genre: String,
    pub artwork_url: Option<String>,
    pub motion_artwork_url: Option<String>,
    pub logo_url: Option<String>,
    pub avatar_only: bool,
    /// 保留原图与预览帧焦点元数据（千分比 `0..=1000`）。桌面宽幅 Hero 统一顶对齐。
    pub artwork_focal_y_permille: Option<u16>,
    pub motion_focal_y_permille: Option<u16>,
    pub biography: Option<String>,
    pub latest_release: Option<ArtistLatestRelease>,
    pub top_songs: Vec<CatalogSong>,
    pub catalog_albums: Vec<CatalogCollectionSummary>,
    pub singles: Vec<CatalogCollectionSummary>,
    pub appears_on: Vec<CatalogCollectionSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistLatestRelease {
    pub album: CatalogCollectionSummary,
    pub release_date: Option<String>,
    pub track_count: Option<u32>,
    pub in_library: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumDetail {
    pub artists: Vec<ArtistRef>,
    pub catalog_id: Option<String>,
    pub genre: Option<String>,
    pub year: Option<String>,
    pub artwork_color: Option<String>,
    pub motion_artwork_url: Option<String>,
    pub in_library: bool,
    pub release_date: Option<String>,
    pub track_count: Option<u32>,
    pub catalog_track_count: Option<u32>,
    pub copyright: Option<String>,
    pub audio_traits: Vec<String>,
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
    pub album: Option<AlbumDetail>,
    pub tracks: Vec<CatalogSong>,
    pub can_edit: Option<bool>,
    pub can_delete: Option<bool>,
    pub catalog_id: Option<String>,
    pub is_favorite_songs: bool,
}

/// 搜索分类与广播编辑卡片的下钻目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseCategoryTarget {
    Room(String),
    RadioShow(String),
    Curator(String),
    Grouping(String),
    Charts { genre_id: Option<String> },
}

/// 搜索空态「类别浏览」卡片条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseCategory {
    pub id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub bg_color: Option<String>,
    pub target: BrowseCategoryTarget,
}

/// Apple Music 流派摘要条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenreSummary {
    pub id: String,
    pub name: String,
}

/// 发现页/推荐货架统一条目类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryItemKind {
    Song,
    Album,
    Playlist,
    Artist,
    Station,
    LiveStation,
    RadioEpisodeStream,
    RadioEpisode(Option<String>),
    Browse(BrowseCategoryTarget),
    RadioLink(String),
}

/// 发现页/推荐货架单张卡片或单曲条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryItem {
    pub badge: Option<String>,
    pub station_url: Option<String>,
    pub id: String,
    pub kind: DiscoveryItemKind,
    pub title: String,
    pub subtitle: String,
    pub artwork_url: Option<String>,
    pub has_portrait_artwork: bool,
    pub has_wide_artwork: bool,
    pub song: Option<CatalogSong>,
    pub is_library: bool,
}

/// 发现页/主页/广播单个横向或网格货架。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryShelf {
    pub id: String,
    pub title: String,
    pub is_hero: bool,
    pub is_wide_hero: bool,
    pub items: Vec<DiscoveryItem>,
}

/// 目录排行榜聚合结果（仅纯音频资源）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChartsData {
    pub songs: Vec<CatalogSong>,
    pub albums: Vec<CatalogCollectionSummary>,
    pub playlists: Vec<CatalogCollectionSummary>,
}

/// 搜索空态页视图数据（仅官方「类别浏览」彩色分类网格）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchLandingData {
    pub categories: Vec<BrowseCategory>,
}

/// 主页（Home）个性化货架数据。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HomePageData {
    pub shelves: Vec<DiscoveryShelf>,
}

/// 新发现（New）页面聚合数据。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewPageData {
    pub shelves: Vec<DiscoveryShelf>,
    pub genres: Vec<GenreSummary>,
    pub top_songs: Vec<CatalogSong>,
    pub top_albums: Vec<CatalogCollectionSummary>,
    pub top_playlists: Vec<CatalogCollectionSummary>,
}

/// 广播（直播与点播电台）页面聚合数据。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RadioPageData {
    pub hero_artwork_url: Option<String>,
    pub hero_artwork_size: Option<(u32, u32)>,
    pub description: Option<String>,
    pub shelves: Vec<DiscoveryShelf>,
}

/// 依据环境变量解析 AMP `l` 语言参数。
pub fn amp_locale_tag() -> &'static str {
    let lang = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_MESSAGES"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if lang.starts_with("zh_tw")
        || lang.starts_with("zh_hk")
        || lang.starts_with("zh_mo")
        || lang.contains("hant")
    {
        "zh-Hant-TW"
    } else if lang.starts_with("zh") || lang.contains("hans") {
        "zh-Hans-CN"
    } else if lang.starts_with("ja") {
        "ja-JP"
    } else if lang.starts_with("ko") {
        "ko-KR"
    } else {
        "en-US"
    }
}

/// 严格 5 条件白名单判定电台是否为兼容当前解密链路的纯音频点播曲目流电台。
///
/// 必须同时满足：
/// 1. `attributes.isLive == false`
/// 2. `attributes.playParams.format == "tracks"`
/// 3. `attributes.kind != "streaming"`
/// 4. `attributes.streamingRadioSubType` 缺失或为空（严禁 `Shoutcast` / `Episode`）
/// 5. `attributes.mediaKind` 缺失或为 `"audio"`
pub fn is_playable_on_demand_station(item: &Value) -> bool {
    let Some(attrs) = item.get("attributes") else {
        return false;
    };
    if attrs.get("isLive").and_then(Value::as_bool) != Some(false) {
        return false;
    }
    if attrs.pointer("/playParams/format").and_then(Value::as_str) != Some("tracks") {
        return false;
    }
    if attrs
        .get("kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k.eq_ignore_ascii_case("streaming"))
    {
        return false;
    }
    if attrs
        .get("streamingRadioSubType")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return false;
    }
    attrs
        .get("mediaKind")
        .and_then(Value::as_str)
        .is_none_or(|mk| mk.eq_ignore_ascii_case("audio"))
}

/// 判断资源类型是否属于纯音频客户端允许的资源（过滤音乐视频与视频流）。
pub fn is_audio_only_resource_type(resource_type: &str) -> bool {
    !matches!(
        resource_type.trim(),
        "music-videos" | "library-music-videos" | "uploaded-videos" | "movies" | "tv-episodes"
    )
}

/// 判断分组 ID 或链接是否指向「音乐视频」分组（ID `170872`）。
pub fn is_music_videos_grouping(id_or_url: &str) -> bool {
    let trimmed = id_or_url.trim();
    trimmed == "170872" || trimmed.contains("/grouping/170872") || trimmed.contains("id=170872")
}

/// 识别系统内置「喜爱歌曲」歌单（仅依赖非敏感布尔标记与固定本地化系统名）。
pub fn detect_favorite_songs_playlist(item: &Value) -> bool {
    let Some(attrs) = item.get("attributes") else {
        return false;
    };
    if attrs.get("isFavoriteSongs").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let can_delete = attrs.get("canDelete").and_then(Value::as_bool);
    let can_edit = attrs.get("canEdit").and_then(Value::as_bool);
    let has_catalog = attrs.get("hasCatalog").and_then(Value::as_bool);
    if can_delete != Some(false) || can_edit != Some(false) || has_catalog != Some(true) {
        return false;
    }
    let name = attrs
        .get("name")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        name.as_str(),
        "favorite songs" | "favourite songs" | "喜爱歌曲" | "喜爱的歌曲" | "喜愛的歌曲"
    )
}

/// Apple Music 个人评分支持的实体资源类别（对应 `/v1/me/ratings/{resource}/{id}`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatingResourceKind {
    Song,
    Album,
    Playlist,
    Artist,
    Station,
}

/// Apple Music 曲目/实体个人偏好评分（喜爱 / 减少推荐）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SongRating {
    /// 喜爱（AMP `value = 1`）。
    Love,
    /// 减少推荐 / 不喜欢（AMP `value = -1`）。
    Dislike,
}

impl SongRating {
    pub const fn amp_value(self) -> i8 {
        match self {
            Self::Love => 1,
            Self::Dislike => -1,
        }
    }

    pub const fn from_amp_value(value: i64) -> Option<Self> {
        match value {
            1 => Some(Self::Love),
            -1 => Some(Self::Dislike),
            _ => None,
        }
    }
}

/// 基于曲目创建的相似电台结果（含电台 ID、可选名称与首批推荐曲目列表）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongStationResult {
    pub station_id: String,
    pub station_name: Option<String>,
    pub tracks: Vec<CatalogSong>,
}

/// 将 Apple Music `artwork.url` 模板（`{w}`、`{h}`、`{c}`、`{f}`）按指定宽高和裁剪模式（`bb`/`cc`/`sr`）展开为实图 URL。
pub fn format_artwork_url_crop(
    template: &str,
    width_px: u32,
    height_px: u32,
    crop: &str,
) -> Option<String> {
    let trimmed = template.trim();
    if trimmed.is_empty() || (!trimmed.starts_with("https://") && !trimmed.starts_with("http://")) {
        return None;
    }
    let width = width_px.clamp(64, 2048).to_string();
    let height = height_px.clamp(64, 2048).to_string();
    let crop_mode = if crop.trim().is_empty() {
        "bb"
    } else {
        crop.trim()
    };
    let expanded = trimmed
        .replace("{w}", &width)
        .replace("{W}", &width)
        .replace("{h}", &height)
        .replace("{H}", &height)
        .replace("{c}", crop_mode)
        .replace("{C}", crop_mode)
        .replace("{f}", "jpg")
        .replace("{F}", "jpg");
    if expanded.contains('{') && expanded.contains('}') {
        return None;
    }
    Some(expanded)
}

/// 将 Apple Music `artwork.url` 模板（`{w}`、`{h}`、`{c}`、`{f}` 等）按指定宽高展开为实图 URL。
pub fn format_artwork_url_wh(template: &str, width_px: u32, height_px: u32) -> Option<String> {
    format_artwork_url_crop(template, width_px, height_px, "bb")
}

/// 将 Apple Music `artwork.url` 模板展开为目标正方形尺寸 URL。
pub fn format_artwork_url(template: &str, size_px: u32) -> Option<String> {
    format_artwork_url_wh(template, size_px, size_px)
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
    Http(reqwest::Error),
    #[error("API 返回异常状态 HTTP {status}: {body}")]
    ApiStatus { status: u16, body: String },
    #[error("响应体解析失败: {0}")]
    Parse(String),
    #[error("未找到目标曲目：{0}")]
    NotFound(String),
    #[error("此加密广播流需要通过 amhelper 播放")]
    UnsupportedLiveDrm,
    #[error("当前播放列表权限不允许此操作：{0}")]
    PermissionDenied(String),
}

impl From<reqwest::Error> for AmpError {
    fn from(value: reqwest::Error) -> Self {
        Self::Http(value.without_url())
    }
}

impl AmpError {
    /// 是否属于 `media-user-token` 失效 / 未授权（401/403）需要重新导入凭证。
    pub fn is_auth_expired(&self) -> bool {
        matches!(self, Self::Auth(AuthError::MediaUserTokenExpired(_)))
    }

    /// 返回面向 UI Toast 的脱敏语义提示（绝不泄露任何 Token / Cookie / 签名 URL）。
    pub fn user_toast_message(&self) -> String {
        match self {
            Self::Auth(AuthError::MediaUserTokenExpired(_)) => {
                "Apple Music 登录态已失效（401/403），请在设置中重新导入凭证".to_string()
            }
            Self::Auth(AuthError::KeyringLocked(_)) => {
                "系统密钥环已锁定，请先解锁密钥环后重试".to_string()
            }
            Self::Auth(AuthError::SessionChanged) => {
                "Apple Music 登录账号已改变，请重试操作".to_string()
            }
            Self::Auth(_) => "Apple Music 鉴权失败，请检查账号登录状态".to_string(),
            Self::NotFound(_) => "未找到目标曲目、歌单或电台".to_string(),
            Self::UnsupportedLiveDrm => self.to_string(),
            Self::PermissionDenied(_) => "当前播放列表为只读或不允许此操作".to_string(),
            Self::ApiStatus { status, .. } => {
                format!("Apple Music 服务返回异常状态（HTTP {status}）")
            }
            Self::Http(_) => "网络请求失败，请检查网络连接后重试".to_string(),
            Self::Parse(_) => "Apple Music 响应解析失败".to_string(),
        }
    }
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
    library_catalog_index: LibraryCatalogIndex,
    playlist_write_locks: PlaylistWriteLocks,
}

/// Serialize each playlist's permission check and write without blocking other
/// playlists. Weak entries let completed and cancelled operations release keys.
#[derive(Default)]
struct PlaylistWriteLocks {
    locks: parking_lot::Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
}

impl PlaylistWriteLocks {
    fn for_playlist(&self, playlist_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock();
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(playlist_id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(playlist_id.to_owned(), Arc::downgrade(&lock));
        lock
    }

    async fn lock(&self, playlist_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.for_playlist(playlist_id.trim()).lock_owned().await
    }
}

#[derive(Default)]
struct LibraryCatalogIndex {
    generation: AtomicU64,
    songs: tokio::sync::Mutex<Option<CatalogIndexEntry>>,
    albums: tokio::sync::Mutex<Option<CatalogIndexEntry>>,
    artists: tokio::sync::Mutex<Option<CatalogIndexEntry>>,
}

struct CatalogIndexEntry {
    generation: u64,
    catalog_to_library: HashMap<String, String>,
    fetched_at: Instant,
}

#[derive(Clone, Copy)]
enum LibraryResource {
    Songs,
    Albums,
    Artists,
}

impl LibraryResource {
    fn path(self) -> &'static str {
        match self {
            Self::Songs => "songs",
            Self::Albums => "albums",
            Self::Artists => "artists",
        }
    }

    fn index(self, index: &LibraryCatalogIndex) -> &tokio::sync::Mutex<Option<CatalogIndexEntry>> {
        match self {
            Self::Songs => &index.songs,
            Self::Albums => &index.albums,
            Self::Artists => &index.artists,
        }
    }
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
            library_catalog_index: LibraryCatalogIndex::default(),
            playlist_write_locks: PlaylistWriteLocks::default(),
        }
    }

    pub fn auth(&self) -> &Arc<AuthSessionManager<S>> {
        &self.auth
    }

    /// Identify the current login without exposing credentials.
    pub fn auth_generation(&self) -> u64 {
        self.auth.auth_generation()
    }

    /// 探测当前登录账号的 `storefront`、订阅激活状态与限制标记。
    pub async fn fetch_account_status(&self) -> Result<AccountStatus, AmpError> {
        let url = format!("{}/v1/me/account?meta=subscription", self.base_url);
        let json = self.get_json_with_auth(&url, true).await?;
        parse_account_status_json(&json)
    }

    /// 仅取歌词页需要的专辑视频，不分页加载曲目、艺人或资料库状态。
    pub async fn fetch_album_motion_artwork(
        &self,
        storefront: &str,
        track_id: &str,
        album_id: Option<&str>,
    ) -> Result<Option<String>, AmpError> {
        let sf = normalize_storefront(storefront);
        let album_id =
            match album_id.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())) {
                Some(id) => id.to_owned(),
                None => {
                    // 恢复的播放队列和部分资料库歌曲没有目录专辑 ID。
                    let song_id = self.resolve_catalog_song_id(track_id).await?;
                    let Some(id) = self.fetch_catalog_song(sf, &song_id).await?.album_id else {
                        return Ok(None);
                    };
                    id
                }
            };
        let url = format!(
            "{}/v1/catalog/{sf}/albums/{album_id}?extend=editorialVideo&platform=web",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, false).await?;
        Ok(json.pointer("/data/0").and_then(|item| {
            parse_album_detail(&json, resolve_map_node(&json, item), false).motion_artwork_url
        }))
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
            "{}/v1/catalog/{sf}/songs/{song_id}?extend=extendedAssetUrls&include=artists,albums",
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
            .append_pair("include[songs]", "artists,albums")
            .append_pair("extend", "extendedAssetUrls");

        let json = self.get_json_with_auth(url.as_str(), false).await?;
        parse_search_songs_json(&json)
    }

    /// 搜索 Apple Music 目录（同时返回歌曲、专辑、歌单与艺人）。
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
            .append_pair("types", "songs,albums,playlists,artists")
            .append_pair("term", term)
            .append_pair("limit", &limit.clamp(1, 25).to_string())
            .append_pair("include[songs]", "artists,albums")
            .append_pair("extend", "extendedAssetUrls");

        let json = self.get_json_with_auth(url.as_str(), false).await?;
        search::parse_search_results_json(&json, false, 0, limit)
    }

    /// 拉取搜索空态「类别浏览」彩色分类卡片（跳过外部外链与 `grouping/170872` 音乐视频分组）。
    pub async fn fetch_search_landing(
        &self,
        storefront: &str,
    ) -> Result<SearchLandingData, AmpError> {
        let sf = normalize_storefront(storefront);
        let lang = amp_locale_tag();
        let mut landing_url =
            url::Url::parse(&format!("{}/v1/recommendations/{sf}", self.base_url))
                .map_err(|e| AmpError::Parse(e.to_string()))?;
        landing_url
            .query_pairs_mut()
            .append_pair("name", "search-landing")
            .append_pair("types", "activities,apple-curators,editorial-items")
            .append_pair("art[url]", "c,f")
            .append_pair("extend", "editorialArtwork")
            .append_pair("format[resources]", "map")
            .append_pair("omit[resource]", "autos")
            .append_pair("l", lang)
            .append_pair("platform", "web");

        let landing_json = self.get_json_with_auth(landing_url.as_str(), false).await?;
        let categories = parse_search_landing_json(&landing_json);
        Ok(SearchLandingData { categories })
    }

    /// 查询 Apple Music 目录排行榜（仅曲目、专辑、歌单，自动排除音乐视频）。
    pub async fn fetch_charts(
        &self,
        storefront: &str,
        genre_id: Option<&str>,
        limit: u32,
    ) -> Result<ChartsData, AmpError> {
        let sf = normalize_storefront(storefront);
        let lang = amp_locale_tag();
        let mut url = url::Url::parse(&format!("{}/v1/catalog/{sf}/charts", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("types", "songs,albums,playlists")
                .append_pair("limit", &limit.clamp(1, 50).to_string())
                .append_pair("extend", "extendedAssetUrls")
                .append_pair("l", lang)
                .append_pair("platform", "web");
            if let Some(gid) = genre_id.map(str::trim).filter(|s| !s.is_empty()) {
                qp.append_pair("genre", gid);
            }
        }
        let json = self.get_json_with_auth(url.as_str(), false).await?;
        Ok(parse_charts_json(&json))
    }

    /// 查询 Apple Music 音乐流派列表。
    pub async fn fetch_genres(
        &self,
        storefront: &str,
        limit: u32,
    ) -> Result<Vec<GenreSummary>, AmpError> {
        let sf = normalize_storefront(storefront);
        let lang = amp_locale_tag();
        let mut url = url::Url::parse(&format!("{}/v1/catalog/{sf}/genres", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("limit", &limit.clamp(1, 50).to_string())
            .append_pair("l", lang);
        let json = self.get_json_with_auth(url.as_str(), false).await?;
        Ok(parse_genres_json(&json))
    }

    /// 拉取个性化主页推荐货架（含竖版精选海报、最近播放与推荐电台）。
    pub async fn fetch_home_recommendations(
        &self,
        _storefront: &str,
    ) -> Result<HomePageData, AmpError> {
        let lang = amp_locale_tag();
        let mut rec_url = url::Url::parse(&format!("{}/v1/me/recommendations", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        rec_url
            .query_pairs_mut()
            .append_pair("limit", "20")
            .append_pair("platform", "web")
            .append_pair("art[url]", "c,f")
            .append_pair("extend", "editorialArtwork")
            .append_pair("format[resources]", "map")
            .append_pair("l", lang);

        let rec_json = self.get_json_with_auth(rec_url.as_str(), true).await?;
        let mut data = parse_home_recommendations_json(&rec_json);

        // 若推荐流未返回独立最近播放货架，则回退补充 /v1/me/recent/played
        let has_recent = data
            .shelves
            .iter()
            .any(|s| s.id.starts_with("7-") || s.title.to_ascii_lowercase().contains("recent"));
        if !has_recent
            && let Ok(recent_items) = self.fetch_recent_played(12).await
            && !recent_items.is_empty()
        {
            data.shelves.insert(
                data.shelves.len().min(1),
                DiscoveryShelf {
                    id: "recent-played".to_string(),
                    title: "Recently Played".to_string(),
                    is_hero: false,
                    is_wide_hero: false,
                    items: recent_items,
                },
            );
        }
        Ok(data)
    }

    /// 拉取最近播放合集与可播电台条目。
    pub async fn fetch_recent_played(&self, limit: u32) -> Result<Vec<DiscoveryItem>, AmpError> {
        let lang = amp_locale_tag();
        let mut url = url::Url::parse(&format!("{}/v1/me/recent/played", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("limit", &limit.clamp(1, 30).to_string())
            .append_pair("types", "albums,playlists,stations")
            .append_pair("l", lang);
        let json = self.get_json_with_auth(url.as_str(), true).await?;
        Ok(parse_recent_played_items_json(&json))
    }

    /// 拉取「新发现（New）」页面数据（编辑精选货架 + 排行榜 + 流派，严格过滤视频与电台回放）。
    pub async fn fetch_new_discovery(
        &self,
        storefront: &str,
        signed_in: bool,
    ) -> Result<NewPageData, AmpError> {
        let sf = normalize_storefront(storefront);
        let lang = amp_locale_tag();
        let tabs = if signed_in {
            "subscriber"
        } else {
            "nonsubscriber"
        };
        let mut ed_url = url::Url::parse(&format!("{}/v1/editorial/{sf}/groupings", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        ed_url
            .query_pairs_mut()
            .append_pair("name", "music")
            .append_pair("tabs", tabs)
            .append_pair("art[url]", "c,f")
            .append_pair("extend", "editorialArtwork")
            .append_pair("format[resources]", "map")
            .append_pair("include[albums]", "artists")
            .append_pair("include[songs]", "artists")
            .append_pair("include[stations]", "events,radio-show")
            .append_pair("omit[resource:artists]", "autos")
            .append_pair("l", lang)
            .append_pair("platform", "web");

        let (ed_res, charts_res, genres_res) = tokio::join!(
            self.get_json_with_auth(ed_url.as_str(), false),
            self.fetch_charts(sf, None, 15),
            self.fetch_genres(sf, 24)
        );
        let shelves = match ed_res {
            Ok(ref j) => parse_editorial_groupings_map_json(j, false),
            Err(e) if charts_res.is_err() => return Err(e),
            Err(_) => Vec::new(),
        };
        let charts = charts_res.unwrap_or_default();
        let genres = genres_res.unwrap_or_default();
        Ok(NewPageData {
            shelves,
            genres,
            top_songs: charts.songs,
            top_albums: charts.albums,
            top_playlists: charts.playlists,
        })
    }

    /// 从 `editorial/groupings?name=radio` 拉取广播货架，保留节目下钻和单集播放信息。
    pub async fn fetch_radio_discovery(
        &self,
        storefront: &str,
        signed_in: bool,
    ) -> Result<RadioPageData, AmpError> {
        let sf = normalize_storefront(storefront);
        let lang = amp_locale_tag();
        let tabs = if signed_in {
            "subscriber"
        } else {
            "nonsubscriber"
        };
        let mut ed_url = url::Url::parse(&format!("{}/v1/editorial/{sf}/groupings", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        ed_url
            .query_pairs_mut()
            .append_pair("name", "radio")
            .append_pair("tabs", tabs)
            .append_pair("art[url]", "c,f")
            .append_pair("extend", "editorialArtwork")
            .append_pair("format[resources]", "map")
            .append_pair("include[stations]", "events,radio-show")
            .append_pair("omit[resource:artists]", "autos")
            .append_pair("l", lang)
            .append_pair("platform", "web");

        let ed_json = self.get_json_with_auth(ed_url.as_str(), false).await?;
        let mut shelves = parse_editorial_groupings_map_json(&ed_json, true);
        // Some storefronts publish no live shelf. Query their own catalog,
        // without pinning station IDs or borrowing another region's lineup.
        if !shelves
            .iter()
            .flat_map(|s| &s.items)
            .any(|i| i.kind == DiscoveryItemKind::LiveStation)
        {
            match self
                .search_page(sf, "FM", false, Some(SearchSection::Stations), 0, 25)
                .await
            {
                Ok(page) => radio_discovery::supplement_live(&mut shelves, page.stations),
                Err(err @ AmpError::Auth(_)) => return Err(err),
                Err(_) => {} // An optional shelf must not hide the editorial page.
            }
        }
        Ok(dedup_editorial_radio_shelves(shelves))
    }

    /// 从任意兼容的点播电台拉取下一批可播放曲目队列（`POST /v1/me/stations/next-tracks/{station_id}`）。
    pub async fn fetch_station_next_tracks(
        &self,
        station_id: &str,
        limit: usize,
    ) -> Result<Vec<CatalogSong>, AmpError> {
        let sid = station_id.trim();
        if sid.is_empty() {
            return Err(AmpError::NotFound("电台 ID 不能为空".to_string()));
        }
        let max_items = limit.clamp(1, 25);
        let url = format!(
            "{}/v1/me/stations/next-tracks/{sid}?limit={max_items}&extend=extendedAssetUrls",
            self.base_url
        );
        let json = self.post_json_with_auth(&url, true).await?;
        Ok(parse_song_list_data_json(&json))
    }

    /// 拉取 Apple Curator 下的推荐歌单列表（用于 Search 分类卡片点击下钻）。
    pub async fn fetch_curator_playlists(
        &self,
        storefront: &str,
        curator_id: &str,
        limit: u32,
    ) -> Result<Vec<CatalogCollectionSummary>, AmpError> {
        let sf = normalize_storefront(storefront);
        let lang = amp_locale_tag();
        let url = format!(
            "{}/v1/catalog/{sf}/apple-curators/{curator_id}/playlists?limit={}&l={lang}",
            self.base_url,
            limit.clamp(1, 50)
        );
        let json = self.get_json_with_auth(&url, false).await?;
        Ok(parse_collection_array_json(
            json.get("data").and_then(Value::as_array),
            CatalogCollectionKind::Playlist,
        ))
    }

    /// 拉取 Apple Curator 完整多货架分组（优先 `/v1/catalog/{sf}/apple-curators/{id}/grouping`，空或失败时回退到歌单列表）。
    pub async fn fetch_curator_grouping(
        &self,
        storefront: &str,
        curator_id: &str,
    ) -> Result<RadioPageData, AmpError> {
        let sf = normalize_storefront(storefront);
        let lang = amp_locale_tag();
        let url = format!(
            "{}/v1/catalog/{sf}/apple-curators/{curator_id}/grouping?art[url]=c,f&extend=editorialArtwork&format[resources]=map&include[albums]=artists&include[songs]=artists&include[stations]=events,radio-show&omit[resource:artists]=autos&l={lang}&platform=web",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, false).await?;
        // Radio show curators also contain episode stations and related hosts.
        Ok(radio_discovery::parse_curator_grouping(&json, curator_id))
    }

    /// Search 分类卡片下钻（Apple Curator 多货架优先，无分组时平滑回退到推荐歌单列表）。
    pub async fn fetch_curator_drilldown(
        &self,
        storefront: &str,
        curator_id: &str,
    ) -> Result<RadioPageData, AmpError> {
        let mut page = self
            .fetch_curator_grouping(storefront, curator_id)
            .await
            .unwrap_or_default();
        if !page.shelves.is_empty() {
            return Ok(page);
        }
        let pls = self
            .fetch_curator_playlists(storefront, curator_id, 25)
            .await?;
        if pls.is_empty() {
            return Ok(page);
        }
        let items = pls
            .into_iter()
            .map(|p| DiscoveryItem {
                badge: None,
                station_url: None,
                id: p.id,
                kind: DiscoveryItemKind::Playlist,
                title: p.name,
                subtitle: p.subtitle,
                artwork_url: p.artwork_url,
                has_portrait_artwork: false,
                has_wide_artwork: false,
                song: None,
                is_library: false,
            })
            .collect();
        page.shelves.push(DiscoveryShelf {
            id: format!("curator-{curator_id}"),
            title: "Curated Playlists".to_string(),
            is_hero: false,
            is_wide_hero: false,
            items,
        });
        Ok(page)
    }

    /// 拉取编辑分类分组详情（`/v1/editorial/{sf}/groupings/{id}`，自动跳过音乐视频分组）。
    pub async fn fetch_editorial_grouping(
        &self,
        storefront: &str,
        grouping_id: &str,
        signed_in: bool,
    ) -> Result<Vec<DiscoveryShelf>, AmpError> {
        if is_music_videos_grouping(grouping_id) {
            return Ok(Vec::new());
        }
        let sf = normalize_storefront(storefront);
        let lang = amp_locale_tag();
        let tabs = if signed_in {
            "subscriber"
        } else {
            "nonsubscriber"
        };
        let url = format!(
            "{}/v1/editorial/{sf}/groupings/{grouping_id}?tabs={tabs}&art[url]=c,f&extend=editorialArtwork&format[resources]=map&include[albums]=artists&include[songs]=artists&include[stations]=events,radio-show&l={lang}&platform=web",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, false).await?;
        Ok(parse_editorial_groupings_map_json(&json, false))
    }

    fn catalog_collection_url(
        &self,
        sf: &str,
        kind: CatalogCollectionKind,
        collection_id: &str,
    ) -> String {
        let (resource, include, extend) = match kind {
            CatalogCollectionKind::Album => (
                "albums",
                "tracks,artists",
                "extendedAssetUrls,editorialVideo",
            ),
            CatalogCollectionKind::Playlist => ("playlists", "tracks", "extendedAssetUrls"),
        };
        format!(
            "{}/v1/catalog/{sf}/{resource}/{collection_id}?include={include}&include[songs]=artists,albums&extend={extend}",
            self.base_url
        )
    }

    /// 获取专辑或歌单详情及其曲目列表。
    pub async fn fetch_catalog_collection(
        &self,
        storefront: &str,
        kind: CatalogCollectionKind,
        collection_id: &str,
    ) -> Result<CatalogCollection, AmpError> {
        let sf = normalize_storefront(storefront);
        let url = self.catalog_collection_url(sf, kind, collection_id);
        let json = self.get_json_with_auth(&url, false).await?;
        let mut collection = parse_catalog_collection_json(&json, kind, collection_id)?;
        let mut next = collection_tracks_next(&json).map(ToOwned::to_owned);
        let mut visited = HashSet::new();
        while let Some(path) = next.filter(|p| p.starts_with("/v1/")) {
            if !visited.insert(path.clone()) {
                break;
            }
            let url = collection_tracks_page_url(&self.base_url, &path, false)?;
            let page = self.get_json_with_auth(url.as_str(), false).await?;
            if let Some(items) = page.get("data").and_then(Value::as_array) {
                collection.tracks.extend(
                    items
                        .iter()
                        .filter_map(|item| parse_song_node(&page, item).ok()),
                );
            }
            next = non_empty_str(page.get("next")).map(ToOwned::to_owned);
        }
        if let Some(album) = collection.album.as_mut() {
            for track in &mut collection.tracks {
                track.album_id.get_or_insert_with(|| collection.id.clone());
                if track.artists.is_empty() && track.artist_name == collection.subtitle {
                    track.artists.clone_from(&album.artists);
                }
            }
            album.in_library = self.catalog_album_is_in_library(&collection.id).await;
        }
        Ok(collection)
    }

    /// 分页获取用户个人资料库歌曲（含可选 catalog 关系与 `reportingId` 目录封面补全）。
    pub async fn fetch_library_songs(
        &self,
        storefront: &str,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage<CatalogSong>, AmpError> {
        let clamped_limit = limit.clamp(1, 100);
        let url = format!(
            "{}/v1/me/library/songs?limit={clamped_limit}&offset={offset}&include=artists,catalog&include[library-artists]=catalog&include[songs]=artists,albums&extend=extendedAssetUrls",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, true).await?;
        let mut page = parse_library_songs_page_json(&json, offset, clamped_limit)?;
        let raw_items = json
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::as_slice);
        self.backfill_library_songs_artwork(storefront, raw_items, &mut page.items)
            .await;
        Ok(page)
    }

    /// 分页获取用户个人资料库专辑（附带 catalog 关系并在缺失时按曲目 `reportingId` 批量补查目录封面）。
    pub async fn fetch_library_albums(
        &self,
        storefront: &str,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage<CatalogCollectionSummary>, AmpError> {
        let clamped_limit = limit.clamp(1, 100);
        let url = format!(
            "{}/v1/me/library/albums?limit={clamped_limit}&offset={offset}&include=catalog",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, true).await?;
        let mut page = parse_library_collections_page_json(
            &json,
            CatalogCollectionKind::Album,
            offset,
            clamped_limit,
        )?;
        self.backfill_library_collections_artwork(storefront, &mut page.items)
            .await;
        Ok(page)
    }

    /// 分页获取用户个人资料库歌单（支持 `detect_favorite_songs_playlist` 识别系统「喜爱歌曲」）。
    pub async fn fetch_library_playlists(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage<CatalogCollectionSummary>, AmpError> {
        let clamped_limit = limit.clamp(1, 100);
        let lang = amp_locale_tag();
        let url = format!(
            "{}/v1/me/library/playlists?limit={clamped_limit}&offset={offset}&include=catalog&l={lang}",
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

    /// 拉取侧边栏与「所有播放列表」根目录下的用户歌单（优先 `p.playlistsroot/children`，失败时回退 `/v1/me/library/playlists`）。
    pub async fn fetch_sidebar_playlists(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage<CatalogCollectionSummary>, AmpError> {
        let clamped_limit = limit.clamp(1, 100);
        let lang = amp_locale_tag();
        let url = format!(
            "{}/v1/me/library/playlist-folders/p.playlistsroot/children?limit={clamped_limit}&offset={offset}&include=catalog&extend[library-playlists]=tags&l={lang}&platform=web",
            self.base_url
        );
        match self.get_json_with_auth(&url, true).await {
            Ok(json) => parse_library_collections_page_json(
                &json,
                CatalogCollectionKind::Playlist,
                offset,
                clamped_limit,
            ),
            Err(AmpError::Auth(e)) => Err(AmpError::Auth(e)),
            Err(_) => self.fetch_library_playlists(clamped_limit, offset).await,
        }
    }

    pub async fn find_favorite_songs_playlist(&self) -> Result<Option<String>, AmpError> {
        let mut offset = 0;
        loop {
            let page = self.fetch_sidebar_playlists(100, offset).await?;
            if let Some(playlist) = page.items.into_iter().find(|item| item.is_favorite_songs) {
                return Ok(Some(playlist.id));
            }
            let Some(next_offset) = page.next_offset else {
                return Ok(None);
            };
            offset = next_offset;
        }
    }

    /// 分页获取个人资料库「最近添加」（专辑与歌单，自动跳过视频并补查缺失目录封面）。
    pub async fn fetch_library_recently_added(
        &self,
        storefront: &str,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage<CatalogCollectionSummary>, AmpError> {
        let clamped_limit = limit.clamp(1, 25);
        let lang = amp_locale_tag();
        let url = format!(
            "{}/v1/me/library/recently-added?limit={clamped_limit}&offset={offset}&include=catalog&l={lang}",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, true).await?;
        let mut page = parse_library_recently_added_page_json(&json, offset, clamped_limit)?;
        self.backfill_library_collections_artwork(storefront, &mut page.items)
            .await;
        Ok(page)
    }

    /// 分页获取个人资料库艺人列表（按名称排序并附带 catalog 关联）。
    pub async fn fetch_library_artists(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage<LibraryArtistSummary>, AmpError> {
        let clamped_limit = limit.clamp(1, 100);
        let lang = amp_locale_tag();
        let url = format!(
            "{}/v1/me/library/artists?limit={clamped_limit}&offset={offset}&sort=name&include=catalog&l={lang}",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, true).await?;
        parse_library_artists_page_json(&json, offset, clamped_limit)
    }

    /// 获取资料库某位艺人的全部入库专辑。
    pub async fn fetch_library_artist_albums(
        &self,
        storefront: &str,
        library_artist_id: &str,
        limit: u32,
    ) -> Result<Vec<CatalogCollectionSummary>, AmpError> {
        let clamped_limit = limit.clamp(1, 100);
        let url = format!(
            "{}/v1/me/library/artists/{library_artist_id}/albums?limit={clamped_limit}&include=catalog",
            self.base_url
        );
        let mut next = Some(url);
        let mut visited = HashSet::new();
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        while let Some(url) = next.take().filter(|url| visited.insert(url.clone())) {
            let json = self.get_json_with_auth(&url, true).await?;
            items.extend(
                parse_library_collections_page_json(
                    &json,
                    CatalogCollectionKind::Album,
                    0,
                    clamped_limit,
                )?
                .items
                .into_iter()
                .filter(|album| seen.insert(album.id.clone())),
            );
            next = non_empty_str(json.get("next"))
                .filter(|path| path.starts_with("/v1/"))
                .map(|path| format!("{}{path}", self.base_url));
        }
        self.backfill_library_collections_artwork(storefront, &mut items)
            .await;
        Ok(items)
    }

    pub async fn fetch_library_artist(
        &self,
        id: &str,
    ) -> Result<(LibraryArtistSummary, bool), AmpError> {
        let url = format!(
            "{}/v1/me/library/artists/{id}?include=catalog&extend=tags&l={}",
            self.base_url,
            amp_locale_tag()
        );
        let json = self.get_json_with_auth(&url, true).await?;
        let mut artist = parse_library_artists_page_json(&json, 0, 1)?
            .items
            .into_iter()
            .next()
            .ok_or_else(|| AmpError::NotFound(id.to_owned()))?;
        if artist.catalog_id.is_none() {
            let url = format!("{}/v1/me/library/artists/{id}/catalog", self.base_url);
            match self.get_json_with_auth(&url, true).await {
                Ok(catalog) => {
                    artist.catalog_id =
                        numeric_id(catalog.pointer("/data/0/id")).map(ToOwned::to_owned);
                }
                Err(AmpError::NotFound(_) | AmpError::ApiStatus { status: 404, .. }) => {}
                Err(error) => return Err(error),
            }
        }
        let favorite = json
            .pointer("/data/0")
            .map(|node| resolve_map_node(&json, node))
            .and_then(|node| node.pointer("/attributes/tags"))
            .and_then(Value::as_array)
            .is_some_and(|tags| tags.iter().any(|tag| tag.as_str() == Some("favorited")));
        Ok((artist, favorite))
    }

    pub async fn fetch_library_artist_album_tracks(
        &self,
        storefront: &str,
        albums: &[String],
    ) -> Result<Vec<CatalogSong>, AmpError> {
        let mut tracks = Vec::new();
        for batch in albums.chunks(4) {
            let requests = batch.iter().map(|id| {
                self.fetch_library_collection(storefront, CatalogCollectionKind::Album, id)
            });
            for album in futures_util::future::try_join_all(requests).await? {
                tracks.extend(album.tracks);
            }
        }
        Ok(tracks)
    }

    fn catalog_artist_detail_url(&self, sf: &str, id: &str) -> String {
        let lang = amp_locale_tag();
        format!(
            "{}/v1/catalog/{sf}/artists/{id}?views=latest-release,top-songs,full-albums,singles,appears-on-albums&include[songs]=artists,albums&limit[views]=12&extend=extendedAssetUrls,editorialArtwork,editorialVideo,artistBio,hero,keyColor&l={lang}&platform=web",
            self.base_url
        )
    }

    async fn resolve_artist_for_detail(
        &self,
        library_artist_id: Option<&str>,
        catalog_artist_id: Option<&str>,
    ) -> Result<(String, Option<String>), AmpError> {
        if let Some(id) = catalog_artist_id
            .map(str::trim)
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return Ok((id.to_owned(), None));
        }
        let id = library_artist_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| AmpError::NotFound("Artist".to_owned()))?;
        let (artist, _) = self.fetch_library_artist(id).await?;
        let catalog_id = artist
            .catalog_id
            .ok_or_else(|| AmpError::NotFound(id.to_owned()))?;
        Ok((catalog_id, Some(artist.name)))
    }

    /// 获取艺人目录详情与最新发行的入库状态。
    pub async fn fetch_artist_detail(
        &self,
        storefront: &str,
        library_artist_id: Option<&str>,
        catalog_artist_id: Option<&str>,
    ) -> Result<ArtistDetail, AmpError> {
        let sf = normalize_storefront(storefront);
        let (id, fallback_name) = self
            .resolve_artist_for_detail(library_artist_id, catalog_artist_id)
            .await?;
        let url = self.catalog_artist_detail_url(sf, &id);
        let catalog = self.get_json_with_auth(&url, false).await?;
        let mut detail = parse_catalog_artist_detail_json(&catalog, &id)?;
        if let Some(release) = detail.latest_release.as_mut() {
            release.in_library = self.catalog_album_is_in_library(&release.album.id).await;
        }
        if detail.name == "Unknown Artist"
            && let Some(name) = fallback_name
        {
            detail.name = name;
        }
        Ok(detail)
    }

    /// Read one chart page. The preview must never follow a cursor, since
    /// some classical artists have thousands of recordings in this view.
    pub async fn fetch_artist_top_songs_page(
        &self,
        storefront: &str,
        artist_id: &str,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<ArtistSongPage, AmpError> {
        let sf = normalize_storefront(storefront);
        let artist_id = artist_id.trim();
        if artist_id.is_empty() || !artist_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(AmpError::NotFound(artist_id.to_owned()));
        }
        let path = format!("/v1/catalog/{sf}/artists/{artist_id}/view/top-songs");
        let valid = |page: &str| page.split_once('?').is_some_and(|(p, _)| p == path);
        let page = match cursor {
            Some(page) if valid(page) => page.to_owned(),
            Some(_) => return Err(AmpError::Parse("Invalid artist top songs next link".into())),
            None => format!(
                "{path}?limit={}&include=artists,albums&extend=extendedAssetUrls&l={}",
                limit.clamp(1, 100),
                amp_locale_tag()
            ),
        };
        let json = self
            .get_json_with_auth(&format!("{}{page}", self.base_url), false)
            .await?;
        let mut tracks = parse_song_list_data_json(&json);
        let mut seen = HashSet::new();
        tracks.retain(|track| seen.insert(track.id.clone()));
        // A bad continuation must not discard songs already parsed.
        let next = non_empty_str(json.get("next"))
            .filter(|next| !tracks.is_empty() && *next != page && valid(next))
            .map(ToOwned::to_owned);
        Ok(ArtistSongPage { tracks, next })
    }

    /// Fetch a complete ranking only when the caller explicitly needs it.
    pub async fn fetch_artist_top_songs(
        &self,
        storefront: &str,
        artist_id: &str,
        limit: u32,
    ) -> Result<Vec<CatalogSong>, AmpError> {
        let mut visited = HashSet::new();
        let mut seen = HashSet::new();
        let mut tracks = Vec::new();
        let mut cursor = None;
        loop {
            let page = self
                .fetch_artist_top_songs_page(storefront, artist_id, limit, cursor.as_deref())
                .await?;
            let start = tracks.len();
            tracks.extend(
                page.tracks
                    .into_iter()
                    .filter(|track| seen.insert(track.id.clone())),
            );
            let Some(next) = page.next else { break };
            if start == tracks.len() || !visited.insert(next.clone()) {
                break;
            }
            cursor = Some(next);
        }
        Ok(tracks)
    }

    /// 拉取「专属推荐（Made For You）」歌单组（合并入库 `made-for-you` 与 `/v1/me/recommendations` 个人混音并按 catalog/globalId 与歌单名去重）。
    pub async fn fetch_made_for_you_playlists(
        &self,
    ) -> Result<Vec<CatalogCollectionSummary>, AmpError> {
        let lang = amp_locale_tag();
        let lib_url = format!(
            "{}/v1/me/library/playlists?limit=50&filter[featured]=made-for-you&include=catalog&art[url]=c,f&extend=editorialArtwork&l={lang}",
            self.base_url
        );
        let rec_url = format!(
            "{}/v1/me/recommendations?limit=15&types=playlists&art[url]=c,f&extend=editorialArtwork&platform=web&format[resources]=map&l={lang}",
            self.base_url
        );
        let (lib_res, rec_res) = tokio::join!(
            self.get_json_with_auth(&lib_url, true),
            self.get_json_with_auth(&rec_url, true)
        );
        if lib_res.is_err()
            && let Err(e) = rec_res
        {
            return Err(e);
        }
        Ok(merge_and_dedup_made_for_you_playlists(
            lib_res.ok().as_ref(),
            rec_res.ok().as_ref(),
        ))
    }

    fn library_collection_url(&self, kind: CatalogCollectionKind, collection_id: &str) -> String {
        let (resource, include, video) = match kind {
            CatalogCollectionKind::Album => (
                "albums",
                "tracks,artists,catalog",
                "&extend[albums]=editorialVideo",
            ),
            CatalogCollectionKind::Playlist => ("playlists", "tracks,catalog", ""),
        };
        format!(
            "{}/v1/me/library/{resource}/{collection_id}?include={include}&include[albums]=artists&include[library-artists]=catalog&include[library-songs]=artists,catalog&include[songs]=artists,albums&extend=extendedAssetUrls{video}",
            self.base_url
        )
    }

    /// 获取个人资料库专辑或歌单详情及曲目列表。
    pub async fn fetch_library_collection(
        &self,
        storefront: &str,
        kind: CatalogCollectionKind,
        collection_id: &str,
    ) -> Result<CatalogCollection, AmpError> {
        let url = self.library_collection_url(kind, collection_id);
        let json = self.get_json_with_auth(&url, true).await?;
        let mut col = parse_library_collection_json(&json, kind, collection_id)?;
        let raw_tracks = json
            .pointer("/data/0/relationships/tracks/data")
            .and_then(Value::as_array)
            .map(Vec::as_slice);
        self.backfill_library_songs_artwork(storefront, raw_tracks, &mut col.tracks)
            .await;
        if col.artwork_url.is_none() {
            col.artwork_url = col.tracks.iter().find_map(|t| t.artwork_url.clone());
        }
        let mut next = collection_tracks_next(&json).map(ToOwned::to_owned);
        let mut visited = HashSet::new();
        while let Some(path) = next.filter(|path| path.starts_with("/v1/")) {
            if !visited.insert(path.clone()) {
                break;
            }
            let url = collection_tracks_page_url(&self.base_url, &path, true)?;
            let page = self.get_json_with_auth(url.as_str(), true).await?;
            if let Some(items) = page.get("data").and_then(Value::as_array) {
                let mut tracks: Vec<_> = items
                    .iter()
                    .filter_map(|item| {
                        parse_library_song_node(&page, resolve_map_node(&page, item)).ok()
                    })
                    .collect();
                self.backfill_library_songs_artwork(storefront, Some(items), &mut tracks)
                    .await;
                col.tracks.extend(tracks);
            }
            next = non_empty_str(page.get("next")).map(ToOwned::to_owned);
        }
        if let Some(album) = col.album.as_mut()
            && (album.catalog_track_count.is_none()
                || album.artists.is_empty()
                || col.artwork_url.is_none()
                || col.description.is_none())
            && let Some(catalog_id) = album.catalog_id.as_deref()
        {
            let url = format!(
                "{}/v1/catalog/{}/albums/{catalog_id}?include=artists&extend=editorialVideo",
                self.base_url,
                normalize_storefront(storefront)
            );
            if let Ok(catalog) = self.get_json_with_auth(&url, false).await
                && let Some(item) = catalog.pointer("/data/0")
            {
                let resolved_item = resolve_map_node(&catalog, item);
                if col.artwork_url.is_none() {
                    col.artwork_url = extract_item_artwork_url(&catalog, resolved_item, 600);
                }
                if col.description.is_none() {
                    col.description = resolved_item
                        .get("attributes")
                        .and_then(extract_collection_description);
                }
                let catalog = parse_album_detail(&catalog, resolved_item, false);
                album.catalog_track_count = catalog.track_count.or(album.catalog_track_count);
                if !catalog.artists.is_empty() {
                    album.artists = catalog.artists;
                }
                album.release_date = catalog.release_date.or_else(|| album.release_date.take());
                album.copyright = catalog.copyright.or_else(|| album.copyright.take());
                album.year = catalog.year.or_else(|| album.year.take());
                album.genre = catalog.genre.or_else(|| album.genre.take());
                album.artwork_color = catalog.artwork_color.or_else(|| album.artwork_color.take());
                if album.motion_artwork_url.is_none() {
                    album.motion_artwork_url = catalog.motion_artwork_url;
                }
                if !catalog.audio_traits.is_empty() {
                    album.audio_traits = catalog.audio_traits;
                }
            }
        }
        Ok(col)
    }

    async fn fetch_catalog_album_artworks_batch(
        &self,
        storefront: &str,
        ids: &[String],
    ) -> std::collections::HashMap<String, String> {
        let sf = normalize_storefront(storefront);
        let mut map = std::collections::HashMap::new();
        let mut unique = Vec::new();
        let mut seen = HashSet::new();
        for id in ids {
            let t = id.trim();
            if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) && seen.insert(t.to_string())
            {
                unique.push(t.to_string());
            }
        }
        for chunk in unique.chunks(50) {
            let joined = chunk.join(",");
            let url = format!("{}/v1/catalog/{sf}/albums?ids={joined}", self.base_url);
            let Ok(json) = self.get_json_with_auth(&url, false).await else {
                continue;
            };
            let Some(data) = json.get("data").and_then(Value::as_array) else {
                continue;
            };
            for raw_node in data {
                let node = resolve_map_node(&json, raw_node);
                let Some(id) = non_empty_str(node.get("id")) else {
                    continue;
                };
                if let Some(art_url) = extract_item_artwork_url(&json, node, 600) {
                    map.insert(id.to_string(), art_url);
                }
            }
        }
        map
    }

    async fn fetch_catalog_song_artworks_batch(
        &self,
        storefront: &str,
        ids: &[String],
    ) -> std::collections::HashMap<String, String> {
        let sf = normalize_storefront(storefront);
        let mut map = std::collections::HashMap::new();
        let mut unique = Vec::new();
        let mut seen = HashSet::new();
        for id in ids {
            let t = id.trim();
            if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) && seen.insert(t.to_string())
            {
                unique.push(t.to_string());
            }
        }
        for chunk in unique.chunks(50) {
            let joined = chunk.join(",");
            let url = format!("{}/v1/catalog/{sf}/songs?ids={joined}", self.base_url);
            let Ok(json) = self.get_json_with_auth(&url, false).await else {
                continue;
            };
            let Some(data) = json.get("data").and_then(Value::as_array) else {
                continue;
            };
            for node in data {
                let Some(id) = non_empty_str(node.get("id")) else {
                    continue;
                };
                if let Some(art_url) = extract_item_artwork_url(&json, node, 600) {
                    map.insert(id.to_string(), art_url);
                }
            }
        }
        map
    }

    async fn backfill_library_songs_artwork(
        &self,
        storefront: &str,
        raw_nodes: Option<&[Value]>,
        songs: &mut [CatalogSong],
    ) {
        let Some(raw) = raw_nodes else {
            return;
        };
        let candidates = extract_missing_song_artwork_candidates(raw, songs);
        if candidates.is_empty() {
            return;
        }
        let flat_ids: Vec<String> = candidates
            .iter()
            .flat_map(|(_, ids)| ids.iter().cloned())
            .collect();
        let resolved = self
            .fetch_catalog_song_artworks_batch(storefront, &flat_ids)
            .await;
        for (idx, cand_ids) in candidates {
            if let Some(found) = cand_ids.iter().find_map(|id| resolved.get(id))
                && let Some(song) = songs.get_mut(idx)
            {
                song.artwork_url = Some(found.clone());
            }
        }
    }

    async fn backfill_library_collections_artwork(
        &self,
        storefront: &str,
        items: &mut [CatalogCollectionSummary],
    ) {
        let missing_album_ids: Vec<String> = items
            .iter()
            .filter(|it| it.artwork_url.is_none() && it.id.starts_with("l."))
            .map(|it| it.id.clone())
            .collect();
        let missing_playlist_ids: Vec<String> = items
            .iter()
            .filter(|it| it.artwork_url.is_none() && it.id.starts_with("p."))
            .map(|it| it.id.clone())
            .collect();

        let mut album_catalog_candidates: Vec<(String, String)> = Vec::new();
        let mut song_candidates_per_col: Vec<(String, Vec<String>)> = Vec::new();

        let inspect_node =
            |json: &Value,
             raw_node: &Value,
             items: &mut [CatalogCollectionSummary],
             album_catalog_candidates: &mut Vec<(String, String)>,
             song_candidates_per_col: &mut Vec<(String, Vec<String>)>| {
                let node = resolve_map_node(json, raw_node);
                let Some(cid) = non_empty_str(node.get("id")) else {
                    return;
                };
                if let Some(direct) = extract_item_artwork_url(json, node, 600) {
                    for it in items.iter_mut().filter(|it| it.id == cid) {
                        it.artwork_url = Some(direct.clone());
                    }
                    return;
                }
                if cid.starts_with("l.")
                    && let Some(cat_alb_id) =
                        numeric_id(node.pointer("/relationships/catalog/data/0/id")).or_else(|| {
                            numeric_id(node.pointer("/attributes/playParams/catalogId"))
                        })
                {
                    album_catalog_candidates.push((cid.to_string(), cat_alb_id.to_string()));
                }
                let mut cands = Vec::new();
                if let Some(tracks) = node
                    .pointer("/relationships/tracks/data")
                    .and_then(Value::as_array)
                {
                    for raw_t in tracks {
                        let t = resolve_map_node(json, raw_t);
                        if let Some(t_art) = extract_item_artwork_url(json, t, 600) {
                            for it in items.iter_mut().filter(|it| it.id == cid) {
                                it.artwork_url = Some(t_art.clone());
                            }
                            return;
                        }
                        collect_song_node_artwork_ids(t, &mut cands);
                        if cands.len() >= 4 {
                            break;
                        }
                    }
                }
                if !cands.is_empty() {
                    song_candidates_per_col.push((cid.to_string(), cands));
                }
            };

        for (resource, batch_ids) in [
            ("albums", &missing_album_ids),
            ("playlists", &missing_playlist_ids),
        ] {
            for chunk in batch_ids.chunks(25) {
                let joined = chunk.join(",");
                let url = format!(
                    "{}/v1/me/library/{resource}?ids={joined}&include=tracks,catalog&include[library-songs]=catalog",
                    self.base_url
                );
                let Ok(json) = self.get_json_with_auth(&url, true).await else {
                    continue;
                };
                let Some(data) = json.get("data").and_then(Value::as_array) else {
                    continue;
                };
                for raw_node in data {
                    inspect_node(
                        &json,
                        raw_node,
                        items,
                        &mut album_catalog_candidates,
                        &mut song_candidates_per_col,
                    );
                }
            }
        }

        // Batch `?ids=` endpoints can reject mixed batches or omit `tracks` on regional/matched
        // library albums; fall back to single-album detail lookup for remaining missing albums.
        let still_missing_albums: Vec<String> = items
            .iter()
            .filter(|it| {
                it.artwork_url.is_none()
                    && it.id.starts_with("l.")
                    && !album_catalog_candidates
                        .iter()
                        .any(|(cid, _)| cid == &it.id)
                    && !song_candidates_per_col.iter().any(|(cid, _)| cid == &it.id)
            })
            .map(|it| it.id.clone())
            .take(16)
            .collect();
        for album_id in still_missing_albums {
            let url = format!(
                "{}/v1/me/library/albums/{album_id}?include=tracks,catalog&include[library-songs]=catalog",
                self.base_url
            );
            if let Ok(json) = self.get_json_with_auth(&url, true).await
                && let Some(raw_node) = json.pointer("/data/0")
            {
                inspect_node(
                    &json,
                    raw_node,
                    items,
                    &mut album_catalog_candidates,
                    &mut song_candidates_per_col,
                );
            }
        }

        if !album_catalog_candidates.is_empty() {
            let cat_ids: Vec<String> = album_catalog_candidates
                .iter()
                .map(|(_, cat_id)| cat_id.clone())
                .collect();
            let resolved_albums = self
                .fetch_catalog_album_artworks_batch(storefront, &cat_ids)
                .await;
            for (cid, cat_id) in &album_catalog_candidates {
                if let Some(found) = resolved_albums.get(cat_id) {
                    for it in items
                        .iter_mut()
                        .filter(|it| it.id == *cid && it.artwork_url.is_none())
                    {
                        it.artwork_url = Some(found.clone());
                    }
                }
            }
        }

        if song_candidates_per_col.is_empty() {
            return;
        }
        let flat_ids: Vec<String> = song_candidates_per_col
            .iter()
            .filter(|(cid, _)| {
                items
                    .iter()
                    .any(|it| it.id == *cid && it.artwork_url.is_none())
            })
            .flat_map(|(_, ids)| ids.iter().cloned())
            .collect();
        if flat_ids.is_empty() {
            return;
        }
        let resolved = self
            .fetch_catalog_song_artworks_batch(storefront, &flat_ids)
            .await;
        for (cid, cand_ids) in song_candidates_per_col {
            if let Some(found) = cand_ids.iter().find_map(|id| resolved.get(id)) {
                for it in items
                    .iter_mut()
                    .filter(|it| it.id == cid && it.artwork_url.is_none())
                {
                    it.artwork_url = Some(found.clone());
                }
            }
        }
    }

    /// 将资料库曲目 ID (`i.XXXX`) 归一化解析为标准 Apple Music Catalog ID；纯数字 ID 直接透传。
    pub async fn resolve_catalog_song_id(&self, song_id: &str) -> Result<String, AmpError> {
        let trimmed = song_id.trim();
        if trimmed.is_empty() {
            return Err(AmpError::NotFound(song_id.to_string()));
        }
        if trimmed.chars().all(|c| c.is_ascii_digit()) {
            return Ok(trimmed.to_string());
        }

        let catalog_rel_url = format!("{}/v1/me/library/songs/{trimmed}/catalog", self.base_url);
        match self.get_json_with_auth(&catalog_rel_url, true).await {
            Ok(json) => {
                if let Some(id) = catalog_song_number(json.pointer("/data/0/id")) {
                    return Ok(id);
                }
            }
            Err(error @ AmpError::Auth(_)) => return Err(error),
            Err(_) => {}
        }

        let detail_url = format!(
            "{}/v1/me/library/songs/{trimmed}?include=catalog",
            self.base_url
        );
        let json = self.get_json_with_auth(&detail_url, true).await?;
        json.pointer("/data/0")
            .and_then(|item| library_catalog_song_id(resolve_map_node(&json, item)))
            .ok_or_else(|| AmpError::NotFound(trimmed.to_string()))
    }

    pub async fn fetch_song_lyrics_ttml(
        &self,
        storefront: &str,
        song_id: &str,
    ) -> Result<Option<String>, AmpError> {
        self.fetch_song_lyrics(storefront, song_id, am_core::active_language(), |xml| {
            Some(xml.to_owned())
        })
        .await
    }

    /// Let the consumer validate the document before choosing it over line lyrics.
    /// AMP's hasLyrics hint may be absent or stale on library resources.
    pub async fn fetch_song_lyrics<T>(
        &self,
        storefront: &str,
        song_id: &str,
        language: am_core::ResolvedLanguage,
        parse: impl Fn(&str) -> Option<T>,
    ) -> Result<Option<T>, AmpError> {
        let sf = normalize_storefront(storefront);
        let id = self.resolve_catalog_song_id(song_id).await?;
        let locale = match language {
            am_core::ResolvedLanguage::ZhCn => "l[lyrics]=zh-Hans-CN&l[script]=zh-Hans",
            am_core::ResolvedLanguage::En => "l[lyrics]=en-US&l[script]=Latn",
        };
        let base = format!("{}/v1/catalog/{sf}/songs/{id}", self.base_url);
        for resource in ["syllable-lyrics", "lyrics"] {
            let url = format!("{base}/{resource}?{locale}&extend=ttmlLocalizations");
            match self.get_json_with_auth(&url, true).await {
                Ok(json) => {
                    if let Some(result) = lyrics_documents(&json).find_map(&parse) {
                        return Ok(Some(result));
                    }
                }
                Err(err @ AmpError::Auth(_)) => return Err(err),
                Err(AmpError::NotFound(_) | AmpError::ApiStatus { status: 404, .. }) => {}
                Err(_) if resource == "syllable-lyrics" => {}
                Err(err) => return Err(err),
            }
        }
        Ok(None)
    }

    /// 为 `∞` 自动播放拉取相关推荐/电台曲目（Station Next-Tracks -> Artist Top Songs + Similar Artists -> 搜索兜底）。
    pub async fn fetch_autoplay_tracks(
        &self,
        storefront: &str,
        seed_song_id: &str,
        seed_artist_name: &str,
        exclude_ids: &HashSet<String>,
        limit: usize,
    ) -> Result<Vec<CatalogSong>, AmpError> {
        let sf = normalize_storefront(storefront);
        let max_items = limit.clamp(1, 20);
        let mut collected: Vec<CatalogSong> = Vec::new();
        let mut seen: HashSet<String> = exclude_ids.clone();
        if !seed_song_id.trim().is_empty() {
            seen.insert(seed_song_id.trim().to_string());
        }

        let push_unique = |candidates: Vec<CatalogSong>,
                           out: &mut Vec<CatalogSong>,
                           seen_set: &mut HashSet<String>| {
            for song in candidates {
                if out.len() >= max_items {
                    break;
                }
                if !song.id.is_empty() && seen_set.insert(song.id.clone()) {
                    out.push(song);
                }
            }
        };

        // 1. 若已持有 media-user-token，优先尝试 Apple Music Song Station / next-tracks 电台流
        let has_user_token = matches!(self.auth.media_user_token().await, Ok(Some(_)));
        if has_user_token && !seed_song_id.trim().is_empty() {
            let station_url = format!(
                "{}/v1/catalog/{sf}/songs/{seed_song_id}/station",
                self.base_url
            );
            if let Ok(station_json) = self.get_json_with_auth(&station_url, true).await
                && let Some(station_id) = parse_station_id_json(&station_json)
            {
                let next_url = format!(
                    "{}/v1/me/stations/next-tracks/{station_id}?limit={max_items}&extend=extendedAssetUrls",
                    self.base_url
                );
                if let Ok(next_json) = self.post_json_with_auth(&next_url, true).await {
                    let list = parse_song_list_data_json(&next_json);
                    push_unique(list, &mut collected, &mut seen);
                }
            }
        }

        // 2. 回退到主唱艺人 Top Songs 与 Similar Artists
        if collected.len() < max_items && !seed_song_id.trim().is_empty() {
            let song_artists_url = format!(
                "{}/v1/catalog/{sf}/songs/{seed_song_id}?include=artists",
                self.base_url
            );
            if let Ok(song_json) = self.get_json_with_auth(&song_artists_url, false).await
                && let Some(artist_id) = parse_song_primary_artist_id(&song_json)
            {
                let top_url = format!(
                    "{}/v1/catalog/{sf}/artists/{artist_id}/view/top-songs?limit=15&extend=extendedAssetUrls",
                    self.base_url
                );
                if let Ok(top_json) = self.get_json_with_auth(&top_url, false).await {
                    push_unique(
                        parse_song_list_data_json(&top_json),
                        &mut collected,
                        &mut seen,
                    );
                }

                if collected.len() < max_items {
                    let sim_url = format!(
                        "{}/v1/catalog/{sf}/artists/{artist_id}/view/similar-artists?limit=4",
                        self.base_url
                    );
                    if let Ok(sim_json) = self.get_json_with_auth(&sim_url, false).await
                        && let Some(sim_id) = parse_first_data_id(&sim_json)
                    {
                        let sim_top_url = format!(
                            "{}/v1/catalog/{sf}/artists/{sim_id}/view/top-songs?limit=10&extend=extendedAssetUrls",
                            self.base_url
                        );
                        if let Ok(sim_top_json) = self.get_json_with_auth(&sim_top_url, false).await
                        {
                            push_unique(
                                parse_song_list_data_json(&sim_top_json),
                                &mut collected,
                                &mut seen,
                            );
                        }
                    }
                }
            }
        }

        // 3. 最终兜底：使用艺人名目录搜索
        if collected.len() < max_items
            && !seed_artist_name.trim().is_empty()
            && let Ok(songs) = self
                .search_catalog_songs(sf, seed_artist_name.trim(), 15)
                .await
        {
            push_unique(songs, &mut collected, &mut seen);
        }

        Ok(collected)
    }

    /// 下载任意公开静态资源字节（如专辑封面图，带短暂网络抖动与 429/5xx 重试）。
    pub async fn download_bytes(&self, url: &str) -> Result<Vec<u8>, AmpError> {
        const BACKOFFS_MS: [u64; 3] = [0, 250, 700];
        let mut last_err = None;
        for (attempt, delay_ms) in BACKOFFS_MS.iter().enumerate() {
            if *delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
            }
            match self.http.get(url).send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        match resp.bytes().await {
                            Ok(b) => return Ok(b.to_vec()),
                            Err(e) if attempt + 1 < BACKOFFS_MS.len() => {
                                last_err = Some(AmpError::from(e));
                                continue;
                            }
                            Err(e) => return Err(AmpError::from(e)),
                        }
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
                    let body = resp.text().await.unwrap_or_default();
                    return Err(AmpError::ApiStatus {
                        status: status.as_u16(),
                        body: truncate_detail(&body),
                    });
                }
                Err(e) if attempt + 1 < BACKOFFS_MS.len() => {
                    last_err = Some(AmpError::from(e));
                }
                Err(e) => return Err(AmpError::from(e)),
            }
        }
        Err(last_err.unwrap_or_else(|| AmpError::Parse("未知封面下载重试错误".to_string())))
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

    /// 查询曲目当前的个人评分状态（优先目录曲目 `GET /v1/me/ratings/songs?ids={id}`，仅资料库 ID 时回退 `library-songs`）。
    ///
    /// - `data[0].attributes.value == 1` -> `Ok(Some(SongRating::Love))`
    /// - `data[0].attributes.value == -1` -> `Ok(Some(SongRating::Dislike))`
    /// - HTTP `404` 或 `data` 为空数组视为正常未评分（`Ok(None)`）。
    pub async fn fetch_song_rating(&self, song_id: &str) -> Result<Option<SongRating>, AmpError> {
        self.fetch_entity_rating(RatingResourceKind::Song, song_id)
            .await
    }

    /// 查询任意支持实体的个人评分（`GET /v1/me/ratings/{resource}?ids={id}`；`404` 或空 `data` 视为 `Ok(None)`）。
    pub async fn fetch_entity_rating(
        &self,
        kind: RatingResourceKind,
        id: &str,
    ) -> Result<Option<SongRating>, AmpError> {
        let (resource, resolved_id) = self.resolve_entity_rating_target(kind, id).await?;
        let mut url = url::Url::parse(&format!("{}/v1/me/ratings/{resource}", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        url.query_pairs_mut().append_pair("ids", &resolved_id);
        match self
            .request_optional_json_with_auth(reqwest::Method::GET, url.as_str(), None, true, true)
            .await
        {
            Ok(Some(json)) => Ok(json
                .pointer("/data/0/attributes/value")
                .and_then(Value::as_i64)
                .and_then(SongRating::from_amp_value)),
            Ok(None) => Ok(None),
            Err(AmpError::NotFound(_)) | Err(AmpError::ApiStatus { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// 便捷查询曲目是否已喜爱（`value == 1` 映射 `Ok(true)`；`404` 或空 `data` 映射 `Ok(false)`）。
    pub async fn is_song_favorited(&self, song_id: &str) -> Result<bool, AmpError> {
        Ok(matches!(
            self.fetch_song_rating(song_id).await?,
            Some(SongRating::Love)
        ))
    }

    pub async fn fetch_favorite_song_ids(
        &self,
        song_ids: &[String],
    ) -> Result<HashSet<String>, AmpError> {
        let mut favorites = HashSet::new();
        for resource in ["songs", "library-songs"] {
            let ids: Vec<&str> = song_ids
                .iter()
                .map(String::as_str)
                .filter(|id| {
                    if resource == "songs" {
                        !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
                    } else {
                        id.starts_with("i.")
                    }
                })
                .collect();
            for batch in ids.chunks(50) {
                let mut url =
                    url::Url::parse(&format!("{}/v1/me/ratings/{resource}", self.base_url))
                        .map_err(|e| AmpError::Parse(e.to_string()))?;
                url.query_pairs_mut().append_pair("ids", &batch.join(","));
                let response = self
                    .request_optional_json_with_auth(
                        reqwest::Method::GET,
                        url.as_str(),
                        None,
                        true,
                        true,
                    )
                    .await;
                match response {
                    Ok(Some(json)) => {
                        for item in json
                            .get("data")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            if item.pointer("/attributes/value").and_then(Value::as_i64) == Some(1)
                                && let Some(id) = item.get("id").and_then(Value::as_str)
                            {
                                favorites.insert(id.to_owned());
                            }
                        }
                    }
                    Ok(None)
                    | Err(AmpError::NotFound(_))
                    | Err(AmpError::ApiStatus { status: 404, .. }) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(favorites)
    }

    /// 设置任意支持实体的个人评分（`PUT /v1/me/ratings/{resource}/{id}`，`value = 1 | -1`）。
    pub async fn set_entity_rating(
        &self,
        kind: RatingResourceKind,
        id: &str,
        rating: SongRating,
    ) -> Result<(), AmpError> {
        let (resource, resolved_id) = self.resolve_entity_rating_target(kind, id).await?;
        let url = format!("{}/v1/me/ratings/{resource}/{resolved_id}", self.base_url);
        let payload = serde_json::json!({
            "type": "rating",
            "attributes": {
                "value": rating.amp_value(),
            }
        });
        let _ = self
            .request_optional_json_with_auth(reqwest::Method::PUT, &url, Some(payload), true, true)
            .await?;
        Ok(())
    }

    /// 清除任意支持实体的个人评分（`DELETE /v1/me/ratings/{resource}/{id}`，`404` 按幂等成功处理）。
    pub async fn delete_entity_rating(
        &self,
        kind: RatingResourceKind,
        id: &str,
    ) -> Result<(), AmpError> {
        let (resource, resolved_id) = self.resolve_entity_rating_target(kind, id).await?;
        let url = format!("{}/v1/me/ratings/{resource}/{resolved_id}", self.base_url);
        match self
            .request_optional_json_with_auth(reqwest::Method::DELETE, &url, None, true, true)
            .await
        {
            Ok(_) => Ok(()),
            // 已无评分时按幂等删除成功处理
            Err(AmpError::NotFound(_)) | Err(AmpError::ApiStatus { status: 404, .. }) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// 设置曲目个人评分（按 ID 类型分流 `songs` / `library-songs`）：`SongRating::Love` (`value = 1`) 或 `SongRating::Dislike` (`value = -1`)。
    pub async fn set_song_rating(&self, song_id: &str, rating: SongRating) -> Result<(), AmpError> {
        self.set_entity_rating(RatingResourceKind::Song, song_id, rating)
            .await
    }

    /// 取消喜爱 / 清除曲目个人评分（按 ID 类型分流 `DELETE /v1/me/ratings/songs/{id}` 或 `library-songs/{id}`）。
    pub async fn delete_song_rating(&self, song_id: &str) -> Result<(), AmpError> {
        self.delete_entity_rating(RatingResourceKind::Song, song_id)
            .await
    }

    /// 喜爱曲目（`PUT /v1/me/ratings/{songs|library-songs}/{id}`，`value = 1`）。
    pub async fn love_song(&self, song_id: &str) -> Result<(), AmpError> {
        self.set_song_rating(song_id, SongRating::Love).await
    }

    /// 取消喜爱曲目（`DELETE /v1/me/ratings/{songs|library-songs}/{id}`）。
    pub async fn unlove_song(&self, song_id: &str) -> Result<(), AmpError> {
        self.delete_song_rating(song_id).await
    }

    /// 减少推荐 / 不喜欢曲目（`PUT /v1/me/ratings/{songs|library-songs}/{id}`，`value = -1`）。
    pub async fn dislike_song(&self, song_id: &str) -> Result<(), AmpError> {
        self.set_song_rating(song_id, SongRating::Dislike).await
    }

    /// 喜爱专辑（`PUT /v1/me/ratings/{albums|library-albums}/{id}`，`value = 1`）。
    pub async fn love_album(&self, album_id: &str) -> Result<(), AmpError> {
        self.set_entity_rating(RatingResourceKind::Album, album_id, SongRating::Love)
            .await
    }

    /// 取消喜爱专辑（`DELETE /v1/me/ratings/{albums|library-albums}/{id}`）。
    pub async fn unlove_album(&self, album_id: &str) -> Result<(), AmpError> {
        self.delete_entity_rating(RatingResourceKind::Album, album_id)
            .await
    }

    /// 减少推荐专辑（`PUT /v1/me/ratings/{albums|library-albums}/{id}`，`value = -1`）。
    pub async fn dislike_album(&self, album_id: &str) -> Result<(), AmpError> {
        self.set_entity_rating(RatingResourceKind::Album, album_id, SongRating::Dislike)
            .await
    }

    /// 喜爱歌单（`PUT /v1/me/ratings/{playlists|library-playlists}/{id}`，`value = 1`）。
    pub async fn love_playlist(&self, playlist_id: &str) -> Result<(), AmpError> {
        self.set_entity_rating(RatingResourceKind::Playlist, playlist_id, SongRating::Love)
            .await
    }

    /// 取消喜爱歌单（`DELETE /v1/me/ratings/{playlists|library-playlists}/{id}`）。
    pub async fn unlove_playlist(&self, playlist_id: &str) -> Result<(), AmpError> {
        self.delete_entity_rating(RatingResourceKind::Playlist, playlist_id)
            .await
    }

    /// 减少推荐歌单（`PUT /v1/me/ratings/{playlists|library-playlists}/{id}`，`value = -1`）。
    pub async fn dislike_playlist(&self, playlist_id: &str) -> Result<(), AmpError> {
        self.set_entity_rating(
            RatingResourceKind::Playlist,
            playlist_id,
            SongRating::Dislike,
        )
        .await
    }

    /// 减少推荐艺人（`PUT /v1/me/ratings/artists/{catalog_id}`，`value = -1`）。
    pub async fn dislike_artist(&self, artist_id: &str) -> Result<(), AmpError> {
        self.set_entity_rating(RatingResourceKind::Artist, artist_id, SongRating::Dislike)
            .await
    }

    /// 减少推荐电台（`PUT /v1/me/ratings/stations/{id}`，`value = -1`）。
    pub async fn dislike_station(&self, station_id: &str) -> Result<(), AmpError> {
        self.set_entity_rating(RatingResourceKind::Station, station_id, SongRating::Dislike)
            .await
    }

    /// 将目录曲目添加到用户个人资料库（`POST /v1/me/library?ids[songs]={catalog_id}`，返回 `202 Accepted`）。
    pub async fn add_song_to_library(&self, song_id: &str) -> Result<(), AmpError> {
        let catalog_id = self.resolve_catalog_song_id(song_id).await?;
        self.add_catalog_resource_to_library(LibraryResource::Songs, &catalog_id)
            .await
    }

    pub async fn add_album_to_library(&self, album_id: &str) -> Result<(), AmpError> {
        self.add_catalog_resource_to_library(LibraryResource::Albums, album_id)
            .await
    }

    /// 将目录播放列表添加到用户资料库（`POST /v1/me/library?ids[playlists]={playlist_id}`）。
    pub async fn add_playlist_to_library(&self, playlist_id: &str) -> Result<(), AmpError> {
        let trimmed = playlist_id.trim();
        if trimmed.is_empty() || trimmed.starts_with("p.") {
            return Err(AmpError::NotFound(playlist_id.to_owned()));
        }
        let mut url = url::Url::parse(&format!("{}/v1/me/library", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        url.query_pairs_mut().append_pair("ids[playlists]", trimmed);
        let _ = self
            .request_optional_json_with_auth(reqwest::Method::POST, url.as_str(), None, true, true)
            .await?;
        self.invalidate_library_catalog_index();
        Ok(())
    }

    /// 从资料库移除一个允许删除的播放列表。
    ///
    /// 先重新读取播放列表并要求服务端明确给出 `canDelete == true`，同时排除系统喜爱歌曲。
    /// 删除请求使用实测的 `DELETE /v1/me/library/playlists/{id}`，不附加 query 或 body。
    pub async fn remove_playlist_from_library(&self, playlist_id: &str) -> Result<(), AmpError> {
        let session = self.auth.bind_session().await?;
        let _write_guard = self.playlist_write_locks.lock(playlist_id).await;
        self.auth.ensure_session_current(&session)?;
        let id = self
            .verify_playlist_write_permission(&session, playlist_id, false)
            .await?;
        let delete_url = format!("{}/v1/me/library/playlists/{id}", self.base_url);
        self.request_optional_json_for_session(
            &session,
            reqwest::Method::DELETE,
            &delete_url,
            None,
            true,
            true,
        )
        .await?;
        self.invalidate_library_catalog_index();
        Ok(())
    }

    /// 编辑播放列表名称和描述，契约经临时私有列表实测。
    pub async fn edit_library_playlist(
        &self,
        playlist_id: &str,
        name: &str,
        description: &str,
    ) -> Result<(), AmpError> {
        let session = self.auth.bind_session().await?;
        let _write_guard = self.playlist_write_locks.lock(playlist_id).await;
        self.auth.ensure_session_current(&session)?;
        let id = self
            .verify_playlist_write_permission(&session, playlist_id, true)
            .await?;
        let mut url = url::Url::parse(&format!("{}/v1/me/library/playlists/{id}", self.base_url))
            .map_err(|err| AmpError::Parse(err.to_string()))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("l", amp_locale_tag());
            query.append_pair("platform", "web");
            query.append_pair("format[resources]", "map");
        }
        let payload = serde_json::json!({
            "attributes": {
                "name": name,
                "description": description,
            }
        });
        let _ = self
            .request_optional_json_for_session(
                &session,
                reqwest::Method::PATCH,
                url.as_str(),
                Some(payload),
                true,
                true,
            )
            .await?;
        self.invalidate_library_catalog_index();
        Ok(())
    }

    /// 删除当前用户可编辑的自建播放列表。订阅列表需走单独的资料库移除能力。
    pub async fn delete_library_playlist(&self, playlist_id: &str) -> Result<(), AmpError> {
        let session = self.auth.bind_session().await?;
        let _write_guard = self.playlist_write_locks.lock(playlist_id).await;
        self.auth.ensure_session_current(&session)?;
        let id = self
            .verify_playlist_write_permission(&session, playlist_id, true)
            .await?;
        let delete_url = format!("{}/v1/me/library/playlists/{id}", self.base_url);
        self.request_optional_json_for_session(
            &session,
            reqwest::Method::DELETE,
            &delete_url,
            None,
            true,
            true,
        )
        .await?;
        self.invalidate_library_catalog_index();
        Ok(())
    }

    /// 创建一个私有播放列表，并在同一 POST 中按给定次序加入曲目引用。
    pub async fn create_library_playlist_with_tracks(
        &self,
        name: &str,
        description: &str,
        track_ids: &[String],
    ) -> Result<String, AmpError> {
        let session = self.auth.bind_session().await?;
        let name = name.trim();
        if name.is_empty() {
            return Err(AmpError::PermissionDenied("empty playlist name".into()));
        }
        let data: Vec<Value> = track_ids
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| {
                serde_json::json!({
                    "id": id,
                    "type": if id.starts_with("i.") { "library-songs" } else { "songs" },
                })
            })
            .collect();
        if data.is_empty() {
            return Err(AmpError::NotFound("新播放列表没有可添加的曲目".into()));
        }
        let mut url = url::Url::parse(&format!("{}/v1/me/library/playlists", self.base_url))
            .map_err(|err| AmpError::Parse(err.to_string()))?;
        url.query_pairs_mut().append_pair("l", amp_locale_tag());
        let payload = serde_json::json!({
            "attributes": {
                "name": name,
                "description": description,
                "isPublic": false,
            },
            "relationships": {"tracks": {"data": data}},
        });
        // The creation payload must be sent exactly once. Use the optional-body
        // path directly so transient retries cannot duplicate a playlist.
        let response = self
            .request_optional_json_for_session(
                &session,
                reqwest::Method::POST,
                url.as_str(),
                Some(payload),
                true,
                false,
            )
            .await?;
        let playlist_id = response
            .as_ref()
            .and_then(|json| json.pointer("/data/0/id"))
            .and_then(Value::as_str)
            .filter(|id| id.starts_with("p."))
            .ok_or_else(|| AmpError::Parse("创建播放列表未返回资料库标识".into()))?
            .to_owned();
        self.invalidate_library_catalog_index();
        Ok(playlist_id)
    }

    /// 从可编辑播放列表移除指定位置的单条曲目引用，保留其余引用顺序及重复项。
    pub async fn remove_track_from_library_playlist_at(
        &self,
        playlist_id: &str,
        position: usize,
        expected_track_id: &str,
    ) -> Result<(), AmpError> {
        let session = self.auth.bind_session().await?;
        let _write_guard = self.playlist_write_locks.lock(playlist_id).await;
        self.auth.ensure_session_current(&session)?;
        let id = self
            .verify_playlist_write_permission(&session, playlist_id, true)
            .await?;
        let first_url = format!(
            "{}/v1/me/library/playlists/{id}?include=tracks,catalog&limit[tracks]=100",
            self.base_url
        );
        let first = self.get_json_for_session(&session, &first_url).await?;
        let item = first
            .pointer("/data/0")
            .map(|node| resolve_map_node(&first, node))
            .ok_or_else(|| AmpError::NotFound(id.clone()))?;
        let mut refs = Vec::<(String, String, Option<String>)>::new();
        let Some(entries) = item
            .pointer("/relationships/tracks/data")
            .and_then(Value::as_array)
        else {
            return Err(AmpError::Parse("播放列表没有可验证的曲目引用列表".into()));
        };
        refs.extend(
            entries
                .iter()
                .map(|entry| playlist_track_reference(&first, entry))
                .collect::<Result<Vec<_>, _>>()?,
        );
        let mut next = collection_tracks_next(&first).map(ToOwned::to_owned);
        let mut visited = HashSet::new();
        while let Some(path) = next {
            if !path.starts_with("/v1/") || !visited.insert(path.clone()) {
                return Err(AmpError::Parse("播放列表曲目分页游标无效或重复".into()));
            }
            let page_url = collection_tracks_page_url(&self.base_url, &path, true)?;
            let expected_offset = refs.len();
            if page_url
                .query_pairs()
                .find(|(key, _)| key == "offset")
                .and_then(|(_, value)| value.parse::<usize>().ok())
                != Some(expected_offset)
            {
                return Err(AmpError::Parse(
                    "播放列表曲目分页偏移与已读取条目不一致".into(),
                ));
            }
            let page = self
                .get_json_for_session(&session, page_url.as_str())
                .await?;
            let Some(entries) = page.get("data").and_then(Value::as_array) else {
                return Err(AmpError::Parse("播放列表曲目分页缺少 data".into()));
            };
            refs.extend(
                entries
                    .iter()
                    .map(|entry| playlist_track_reference(&page, entry))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            next = non_empty_str(page.get("next")).map(ToOwned::to_owned);
        }
        if let Some(total) = item
            .pointer("/attributes/trackCount")
            .and_then(Value::as_u64)
            .or_else(|| first.pointer("/meta/total").and_then(Value::as_u64))
            && usize::try_from(total).ok() != Some(refs.len())
        {
            return Err(AmpError::Parse(
                "播放列表总曲目数与完整分页结果不一致".into(),
            ));
        }
        let Some((target_id, _target_type, catalog_id)) = refs.get(position) else {
            return Err(AmpError::NotFound(format!(
                "播放列表位置 {position} 已不存在"
            )));
        };
        let expected = expected_track_id.trim();
        if target_id != expected && catalog_id.as_deref() != Some(expected) {
            return Err(AmpError::NotFound(format!(
                "播放列表位置 {position} 的曲目标识已变化"
            )));
        }
        let remaining: Vec<Value> = refs
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != position)
            .map(|(_, (ref_id, ref_type, _))| serde_json::json!({ "id": ref_id, "type": ref_type }))
            .collect();
        let mut url = url::Url::parse(&format!(
            "{}/v1/me/library/playlists/{id}/tracks",
            self.base_url
        ))
        .map_err(|err| AmpError::Parse(err.to_string()))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("l", amp_locale_tag());
            query.append_pair("platform", "web");
            query.append_pair("format[resources]", "map");
        }
        let payload = serde_json::json!({ "data": remaining });
        let _ = self
            .request_optional_json_for_session(
                &session,
                reqwest::Method::PUT,
                url.as_str(),
                Some(payload),
                true,
                false,
            )
            .await?;
        self.invalidate_library_catalog_index();
        Ok(())
    }

    async fn verify_playlist_write_permission(
        &self,
        session: &BoundAuthSession,
        playlist_id: &str,
        require_edit: bool,
    ) -> Result<String, AmpError> {
        let id = playlist_id.trim();
        if !id.starts_with("p.") || id.contains(['/', '?', '#']) {
            return Err(AmpError::NotFound(playlist_id.to_owned()));
        }
        let detail_url = format!(
            "{}/v1/me/library/playlists/{id}?include=catalog",
            self.base_url
        );
        let detail = self.get_json_for_session(session, &detail_url).await?;
        let item = detail
            .pointer("/data/0")
            .map(|node| resolve_map_node(&detail, node))
            .ok_or_else(|| AmpError::NotFound(id.to_owned()))?;
        let valid_id = item.get("id").and_then(Value::as_str) == Some(id);
        let can_delete = item
            .pointer("/attributes/canDelete")
            .and_then(Value::as_bool)
            == Some(true);
        let can_edit = item.pointer("/attributes/canEdit").and_then(Value::as_bool) == Some(true);
        if !valid_id
            || detect_favorite_songs_playlist(item)
            || !can_delete
            || require_edit && !can_edit
        {
            return Err(AmpError::PermissionDenied(id.to_owned()));
        }
        Ok(id.to_owned())
    }

    /// 尝试将资料库专辑/播放列表 ID（`l.` / `p.`）解析为可分享的目录 ID。
    pub async fn resolve_catalog_collection_id(
        &self,
        collection_id: &str,
        kind: CatalogCollectionKind,
    ) -> Result<Option<String>, AmpError> {
        let trimmed = collection_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        match kind {
            CatalogCollectionKind::Album => {
                if !trimmed.starts_with("l.") {
                    return Ok(Some(trimmed.to_owned()));
                }
                let url = format!("{}/v1/me/library/albums/{trimmed}/catalog", self.base_url);
                match self.get_json_with_auth(&url, true).await {
                    Ok(json) => Ok(json
                        .pointer("/data/0/id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(ToOwned::to_owned)),
                    Err(AmpError::NotFound(_)) | Err(AmpError::ApiStatus { status: 404, .. }) => {
                        Ok(None)
                    }
                    Err(err) => Err(err),
                }
            }
            CatalogCollectionKind::Playlist => {
                if !trimmed.starts_with("p.") {
                    return Ok(Some(trimmed.to_owned()));
                }
                let url = format!(
                    "{}/v1/me/library/playlists/{trimmed}?include=catalog",
                    self.base_url
                );
                match self.get_json_with_auth(&url, true).await {
                    Ok(json) => {
                        let node = json.pointer("/data/0");
                        let catalog_id = node
                            .and_then(catalog_relationship_id)
                            .or_else(|| {
                                node.and_then(|n| {
                                    non_empty_str(n.pointer("/attributes/playParams/globalId"))
                                })
                            })
                            .map(ToOwned::to_owned);
                        Ok(catalog_id)
                    }
                    Err(AmpError::NotFound(_)) | Err(AmpError::ApiStatus { status: 404, .. }) => {
                        Ok(None)
                    }
                    Err(err) => Err(err),
                }
            }
        }
    }

    async fn add_catalog_resource_to_library(
        &self,
        resource: LibraryResource,
        id: &str,
    ) -> Result<(), AmpError> {
        let mut url = url::Url::parse(&format!("{}/v1/me/library", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair(&format!("ids[{}]", resource.path()), id);
        let _ = self
            .request_optional_json_with_auth(reqwest::Method::POST, url.as_str(), None, true, true)
            .await?;
        self.invalidate_library_catalog_index();
        Ok(())
    }

    pub async fn fetch_library_song_ids(
        &self,
        song_ids: &[String],
    ) -> Result<HashMap<String, String>, AmpError> {
        self.fetch_library_catalog_mapping(LibraryResource::Songs, song_ids)
            .await
    }

    async fn catalog_album_is_in_library(&self, album_id: &str) -> bool {
        if !self
            .auth
            .media_user_token()
            .await
            .is_ok_and(|token| token.is_some())
        {
            return false;
        }
        self.fetch_library_catalog_mapping(LibraryResource::Albums, &[album_id.to_owned()])
            .await
            .is_ok_and(|mapping| mapping.contains_key(album_id))
    }

    async fn fetch_library_catalog_mapping(
        &self,
        resource: LibraryResource,
        ids: &[String],
    ) -> Result<HashMap<String, String>, AmpError> {
        let ids: HashSet<&str> = ids
            .iter()
            .map(String::as_str)
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
            .collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut index = resource.index(&self.library_catalog_index).lock().await;
        let generation = self
            .library_catalog_index
            .generation
            .load(Ordering::Acquire);
        if let Some(cached) = index.as_ref()
            && cached.generation == generation
            && cached.fetched_at.elapsed() < Duration::from_secs(60)
        {
            return Ok(cached
                .catalog_to_library
                .iter()
                .filter(|(id, _)| ids.contains(id.as_str()))
                .map(|(id, library_id)| (id.clone(), library_id.clone()))
                .collect());
        }

        // Library IDs are opaque, and AMP's library listings expose the catalog
        // identifier as a relationship on each resource.
        let mut mapping = HashMap::new();
        let mut next = Some(format!(
            "/v1/me/library/{}?limit=100&include=catalog",
            resource.path()
        ));
        let mut visited = HashSet::new();
        while let Some(path) = next.filter(|path| path.starts_with("/v1/me/library/")) {
            if !visited.insert(path.clone()) {
                break;
            }
            let mut request_url = url::Url::parse(&format!("{}{path}", self.base_url))
                .map_err(|err| AmpError::Parse(err.to_string()))?;
            let has_catalog = request_url.query_pairs().any(|(key, _)| key == "include");
            let has_limit = request_url.query_pairs().any(|(key, _)| key == "limit");
            if !has_catalog {
                request_url
                    .query_pairs_mut()
                    .append_pair("include", "catalog");
            }
            if !has_limit {
                request_url.query_pairs_mut().append_pair("limit", "100");
            }
            let json = self.get_json_with_auth(request_url.as_str(), true).await?;
            for item in json
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let item = resolve_map_node(&json, item);
                if let Some(catalog_id) = catalog_relationship_id(item)
                    .or_else(|| non_empty_str(item.pointer("/attributes/playParams/catalogId")))
                    && let Some(library_id) = non_empty_str(item.get("id"))
                {
                    mapping.insert(catalog_id.to_owned(), library_id.to_owned());
                }
            }
            next = non_empty_str(json.get("next")).map(ToOwned::to_owned);
        }
        let result = mapping
            .iter()
            .filter(|(id, _)| ids.contains(id.as_str()))
            .map(|(id, library_id)| (id.clone(), library_id.clone()))
            .collect();
        *index = Some(CatalogIndexEntry {
            generation,
            catalog_to_library: mapping,
            fetched_at: Instant::now(),
        });
        Ok(result)
    }

    pub fn invalidate_library_catalog_index(&self) {
        self.library_catalog_index
            .generation
            .fetch_add(1, Ordering::AcqRel);
    }

    pub async fn remove_song_from_library(&self, library_id: &str) -> Result<(), AmpError> {
        if !library_id.starts_with("i.") || library_id.contains(['/', '?', '#']) {
            return Err(AmpError::NotFound(library_id.to_owned()));
        }
        let url = format!("{}/v1/me/library/songs/{library_id}", self.base_url);
        let _ = self
            .request_optional_json_with_auth(reqwest::Method::DELETE, &url, None, true, true)
            .await?;
        self.invalidate_library_catalog_index();
        Ok(())
    }

    /// Resolve the library resource before removing a catalog album.
    pub async fn remove_album_from_library(&self, album_id: &str) -> Result<(), AmpError> {
        let library_id = if album_id.starts_with("l.") {
            album_id.to_owned()
        } else {
            self.fetch_library_catalog_mapping(LibraryResource::Albums, &[album_id.to_owned()])
                .await?
                .remove(album_id)
                .ok_or_else(|| AmpError::NotFound(album_id.to_owned()))?
        };
        if !library_id.starts_with("l.") || library_id.contains(['/', '?', '#']) {
            return Err(AmpError::NotFound(album_id.to_owned()));
        }
        let url = format!("{}/v1/me/library/albums/{library_id}", self.base_url);
        self.request_optional_json_with_auth(reqwest::Method::DELETE, &url, None, true, true)
            .await?;
        self.invalidate_library_catalog_index();
        Ok(())
    }

    pub async fn artist_is_favorite(&self, catalog_id: &str) -> Result<bool, AmpError> {
        let Some(library_id) = self
            .fetch_library_catalog_mapping(LibraryResource::Artists, &[catalog_id.to_owned()])
            .await?
            .remove(catalog_id)
        else {
            return Ok(false);
        };
        let url = format!(
            "{}/v1/me/library/artists/{library_id}?extend=tags",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, true).await?;
        Ok(json
            .pointer("/data/0/attributes/tags")
            .and_then(Value::as_array)
            .is_some_and(|tags| tags.iter().any(|tag| tag.as_str() == Some("favorited"))))
    }

    pub async fn set_artist_favorite(
        &self,
        artist_id: &str,
        favorite: bool,
    ) -> Result<(), AmpError> {
        if artist_id.is_empty() || !artist_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(AmpError::NotFound(artist_id.to_owned()));
        }
        let mut url = url::Url::parse(&format!("{}/v1/me/favorites", self.base_url))
            .map_err(|error| AmpError::Parse(error.to_string()))?;
        url.query_pairs_mut().append_pair("ids[artists]", artist_id);
        let method = if favorite {
            reqwest::Method::POST
        } else {
            reqwest::Method::DELETE
        };
        self.request_optional_json_with_auth(method, url.as_str(), None, true, true)
            .await?;
        self.invalidate_library_catalog_index();
        Ok(())
    }

    /// 将单首曲目添加到用户的资料库歌单（`POST /v1/me/library/playlists/{playlist_id}/tracks`）。
    pub async fn add_song_to_playlist(
        &self,
        playlist_id: &str,
        song_id: &str,
    ) -> Result<(), AmpError> {
        self.add_songs_to_playlist(playlist_id, &[song_id]).await
    }

    /// 将一首或多首曲目添加到用户的资料库歌单（自动区分目录曲目 `songs` 与资料库曲目 `library-songs`）。
    pub async fn add_songs_to_playlist(
        &self,
        playlist_id: &str,
        song_ids: &[&str],
    ) -> Result<(), AmpError> {
        let session = self.auth.bind_session().await?;
        let _write_guard = self.playlist_write_locks.lock(playlist_id).await;
        self.auth.ensure_session_current(&session)?;
        // Every entry point revalidates permissions at write time. This also
        // protects legacy picker surfaces and stale menu snapshots.
        let pid = self
            .verify_playlist_write_permission(&session, playlist_id, true)
            .await?;
        let entries: Vec<Value> = song_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(|id| {
                let item_type = if id.starts_with("i.") {
                    "library-songs"
                } else {
                    "songs"
                };
                serde_json::json!({
                    "id": id,
                    "type": item_type,
                })
            })
            .collect();
        if entries.is_empty() {
            return Err(AmpError::NotFound("待添加曲目列表不能为空".to_string()));
        }
        let url = format!("{}/v1/me/library/playlists/{pid}/tracks", self.base_url);
        let payload = serde_json::json!({ "data": entries });
        // 歌单追加在 5xx 上不盲目重试以避免重复添加，但在 401/403 拒绝时允许刷新一次 dev-token 后重试。
        let _ = self
            .request_optional_json_for_session(
                &session,
                reqwest::Method::POST,
                &url,
                Some(payload),
                true,
                false,
            )
            .await?;
        Ok(())
    }

    /// 基于种子曲目创建/获取相似电台并拉取首批电台推荐曲目（严格向上暴露 `401/403` 鉴权错误供 UI Toast 提示）。
    pub async fn create_song_station(
        &self,
        storefront: &str,
        song_id: &str,
        limit: usize,
    ) -> Result<SongStationResult, AmpError> {
        let sf = normalize_storefront(storefront);
        let catalog_id = self.resolve_catalog_song_id(song_id).await?;
        let station_url = format!(
            "{}/v1/catalog/{sf}/songs/{catalog_id}/station",
            self.base_url
        );
        let station_json = self.get_json_with_auth(&station_url, true).await?;
        let station_id = parse_station_id_json(&station_json)
            .ok_or_else(|| AmpError::NotFound(format!("曲目 {catalog_id} 无可用相似电台")))?;
        let station_name = station_json
            .pointer("/data/0/attributes/name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let max_items = limit.clamp(1, 25);
        let next_url = format!(
            "{}/v1/me/stations/next-tracks/{station_id}?limit={max_items}&extend=extendedAssetUrls",
            self.base_url
        );
        let next_json = self.post_json_with_auth(&next_url, true).await?;
        let tracks = parse_song_list_data_json(&next_json);
        Ok(SongStationResult {
            station_id,
            station_name,
            tracks,
        })
    }

    /// 基于艺人创建/获取相似艺人电台并拉取首批电台推荐曲目（自动将 `r.` 资料库艺人解析为 Catalog 艺人 ID）。
    pub async fn create_artist_station(
        &self,
        storefront: &str,
        artist_id: &str,
        limit: usize,
    ) -> Result<SongStationResult, AmpError> {
        let sf = normalize_storefront(storefront);
        let trimmed = artist_id.trim();
        let catalog_id = if trimmed.starts_with("r.") {
            self.fetch_library_artist(trimmed)
                .await?
                .0
                .catalog_id
                .ok_or_else(|| AmpError::NotFound(format!("艺人 {trimmed} 无对应曲库电台")))?
        } else if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
            trimmed.to_string()
        } else {
            return Err(AmpError::NotFound(trimmed.to_string()));
        };
        let station_url = format!(
            "{}/v1/catalog/{sf}/artists/{catalog_id}/station",
            self.base_url
        );
        let station_json = self.get_json_with_auth(&station_url, true).await?;
        let station_id = parse_station_id_json(&station_json)
            .ok_or_else(|| AmpError::NotFound(format!("艺人 {catalog_id} 无可用相似电台")))?;
        let station_name = station_json
            .pointer("/data/0/attributes/name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let max_items = limit.clamp(1, 25);
        let next_url = format!(
            "{}/v1/me/stations/next-tracks/{station_id}?limit={max_items}&extend=extendedAssetUrls",
            self.base_url
        );
        let next_json = self.post_json_with_auth(&next_url, true).await?;
        let tracks = parse_song_list_data_json(&next_json);
        Ok(SongStationResult {
            station_id,
            station_name,
            tracks,
        })
    }

    async fn resolve_entity_rating_target(
        &self,
        kind: RatingResourceKind,
        id: &str,
    ) -> Result<(&'static str, String), AmpError> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(AmpError::NotFound(id.to_string()));
        }
        match kind {
            RatingResourceKind::Song => self.resolve_rating_target(trimmed).await,
            RatingResourceKind::Album => {
                if trimmed.starts_with("l.") {
                    Ok(("library-albums", trimmed.to_string()))
                } else {
                    Ok(("albums", trimmed.to_string()))
                }
            }
            RatingResourceKind::Playlist => {
                if trimmed.starts_with("p.") {
                    Ok(("library-playlists", trimmed.to_string()))
                } else {
                    Ok(("playlists", trimmed.to_string()))
                }
            }
            RatingResourceKind::Artist => {
                if trimmed.starts_with("r.") {
                    let (artist, _) = self.fetch_library_artist(trimmed).await?;
                    let catalog_id = artist
                        .catalog_id
                        .filter(|cid| !cid.trim().is_empty())
                        .ok_or_else(|| AmpError::NotFound(trimmed.to_string()))?;
                    Ok(("artists", catalog_id))
                } else {
                    Ok(("artists", trimmed.to_string()))
                }
            }
            RatingResourceKind::Station => Ok(("stations", trimmed.to_string())),
        }
    }

    async fn resolve_rating_target(
        &self,
        song_id: &str,
    ) -> Result<(&'static str, String), AmpError> {
        let trimmed = song_id.trim();
        if trimmed.is_empty() {
            return Err(AmpError::NotFound(song_id.to_string()));
        }
        if trimmed.chars().all(|c| c.is_ascii_digit()) {
            return Ok(("songs", trimmed.to_string()));
        }
        match self.resolve_catalog_song_id(trimmed).await {
            Ok(cat_id) => Ok(("songs", cat_id)),
            Err(AmpError::Auth(e)) => Err(AmpError::Auth(e)),
            Err(_) if trimmed.starts_with("i.") => Ok(("library-songs", trimmed.to_string())),
            Err(e) => Err(e),
        }
    }

    async fn get_json_with_auth(
        &self,
        url: &str,
        require_user_token: bool,
    ) -> Result<Value, AmpError> {
        self.request_json_with_auth(reqwest::Method::GET, url, require_user_token)
            .await
    }

    async fn post_json_with_auth(
        &self,
        url: &str,
        require_user_token: bool,
    ) -> Result<Value, AmpError> {
        self.request_json_with_auth(reqwest::Method::POST, url, require_user_token)
            .await
    }

    async fn request_json_with_auth(
        &self,
        method: reqwest::Method,
        url: &str,
        require_user_token: bool,
    ) -> Result<Value, AmpError> {
        self.request_optional_json_with_auth(method, url, None, require_user_token, true)
            .await?
            .ok_or_else(|| AmpError::Parse("AMP 响应体为空（期望 JSON）".to_string()))
    }

    async fn request_optional_json_with_auth(
        &self,
        method: reqwest::Method,
        url: &str,
        json_body: Option<Value>,
        require_user_token: bool,
        retry_transient_errors: bool,
    ) -> Result<Option<Value>, AmpError> {
        let session = self.auth.bind_session().await?;
        self.request_optional_json_for_session(
            &session,
            method,
            url,
            json_body,
            require_user_token,
            retry_transient_errors,
        )
        .await
    }

    async fn get_json_for_session(
        &self,
        session: &BoundAuthSession,
        url: &str,
    ) -> Result<Value, AmpError> {
        self.request_optional_json_for_session(session, reqwest::Method::GET, url, None, true, true)
            .await?
            .ok_or_else(|| AmpError::Parse("AMP 响应体为空（期望 JSON）".to_string()))
    }

    async fn request_optional_json_for_session(
        &self,
        session: &BoundAuthSession,
        method: reqwest::Method,
        url: &str,
        json_body: Option<Value>,
        require_user_token: bool,
        retry_transient_errors: bool,
    ) -> Result<Option<Value>, AmpError> {
        let url_owned = url.to_string();
        let auth = Arc::clone(&self.auth);
        let session_generation = session.generation();
        self.auth
            .execute_with_bound_auth_recovery(
                session,
                true,
                require_user_token,
                |dev_tok, user_tok| {
                    let client = self.http.clone();
                    let u = url_owned.clone();
                    let m = method.clone();
                    let body_opt = json_body.clone();
                    let auth = Arc::clone(&auth);
                    async move {
                        if auth.auth_generation() != session_generation {
                            return Err(AuthCallError::Other(AmpError::Auth(
                                AuthError::SessionChanged,
                            )));
                        }
                        let mut headers = HeaderMap::new();
                        let dev_raw = dev_tok.expose().to_string();
                        let bearer = format!("Bearer {dev_raw}");
                        let auth_val = HeaderValue::from_str(&bearer).map_err(|e| {
                            AuthCallError::Other(AmpError::Parse(format!("无效 Bearer 头: {e}")))
                        })?;
                        headers.insert(AUTHORIZATION, auth_val);
                        headers.insert(ORIGIN, HeaderValue::from_static("https://music.apple.com"));
                        headers.insert(
                            REFERER,
                            HeaderValue::from_static("https://music.apple.com/"),
                        );

                        let mut user_raw = None;
                        if let Some(ref mut_tok) = user_tok {
                            let mut_str = mut_tok.expose();
                            user_raw = Some(mut_str.to_string());
                            if let Ok(hv) = HeaderValue::from_str(mut_str) {
                                headers.insert("media-user-token", hv);
                            }
                            if let Ok(ck) =
                                HeaderValue::from_str(&format!("media-user-token={mut_str}"))
                            {
                                headers.insert(COOKIE, ck);
                            }
                        }

                        let result = send_optional_json_with_backoff(
                            &client,
                            m,
                            &u,
                            headers,
                            body_opt,
                            retry_transient_errors,
                            &dev_raw,
                            user_raw.as_deref(),
                        )
                        .await;
                        if auth.auth_generation() != session_generation {
                            return Err(AuthCallError::Other(AmpError::Auth(
                                AuthError::SessionChanged,
                            )));
                        }
                        result
                    }
                },
            )
            .await
            .map_err(AmpError::from)
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_optional_json_with_backoff(
    client: &Client,
    method: reqwest::Method,
    url: &str,
    headers: HeaderMap,
    json_body: Option<Value>,
    retry_transient_errors: bool,
    dev_token_raw: &str,
    user_token_raw: Option<&str>,
) -> Result<Option<Value>, AuthCallError<AmpError>> {
    const BACKOFFS_MS: [u64; 3] = [0, 200, 500];
    let max_attempts = if retry_transient_errors {
        BACKOFFS_MS.len()
    } else {
        1
    };
    let mut last_err = None;

    for (attempt, delay_ms) in BACKOFFS_MS.iter().take(max_attempts).enumerate() {
        if *delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
        }
        let mut req = client.request(method.clone(), url).headers(headers.clone());
        if let Some(ref body_val) = json_body {
            req = req.json(body_val);
        } else if method == reqwest::Method::POST {
            req = req.body("");
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                if attempt + 1 < max_attempts {
                    last_err = Some(AmpError::from(e));
                    continue;
                }
                return Err(AuthCallError::Other(AmpError::from(e)));
            }
        };

        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let body = resp.text().await.unwrap_or_default();
            return Err(AuthCallError::Unauthorized {
                status: status.as_u16(),
                detail: sanitize_error_detail(&body, dev_token_raw, user_token_raw),
            });
        }
        if status == StatusCode::NOT_FOUND {
            let body = resp.text().await.unwrap_or_default();
            return Err(AuthCallError::Other(AmpError::NotFound(
                sanitize_error_detail(&body, dev_token_raw, user_token_raw),
            )));
        }
        if (status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error())
            && attempt + 1 < max_attempts
        {
            let body = resp.text().await.unwrap_or_default();
            last_err = Some(AmpError::ApiStatus {
                status: status.as_u16(),
                body: sanitize_error_detail(&body, dev_token_raw, user_token_raw),
            });
            continue;
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AuthCallError::Other(AmpError::ApiStatus {
                status: status.as_u16(),
                body: sanitize_error_detail(&body, dev_token_raw, user_token_raw),
            }));
        }

        if status == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let raw_bytes = resp
            .bytes()
            .await
            .map_err(|e| AuthCallError::Other(AmpError::from(e)))?;
        if raw_bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(None);
        }
        let json: Value = serde_json::from_slice(&raw_bytes)
            .map_err(|e| AuthCallError::Other(AmpError::Parse(e.to_string())))?;
        return Ok(Some(json));
    }

    Err(AuthCallError::Other(last_err.unwrap_or_else(|| {
        AmpError::Parse("未知 AMP 重试错误".to_string())
    })))
}

fn sanitize_error_detail(s: &str, dev_token: &str, user_token: Option<&str>) -> String {
    let mut cleaned = s.to_string();
    if !dev_token.is_empty() && cleaned.contains(dev_token) {
        cleaned = cleaned.replace(dev_token, "<redacted>");
    }
    if let Some(ut) = user_token
        && !ut.is_empty()
        && cleaned.contains(ut)
    {
        cleaned = cleaned.replace(ut, "<redacted>");
    }
    truncate_detail(&cleaned)
}

fn truncate_detail(s: &str) -> String {
    const LIMIT: usize = 200;
    if s.len() <= LIMIT {
        s.trim().to_string()
    } else {
        let mut end = LIMIT;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", s[..end].trim())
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
    parse_song_node(v, item)
}

fn normalize_storefront(storefront: &str) -> &str {
    let trimmed = storefront.trim();
    if trimmed.is_empty() { "us" } else { trimmed }
}

pub fn parse_lyrics_ttml_json(v: &Value) -> Option<String> {
    lyrics_documents(v).next().map(str::to_owned)
}

fn lyrics_documents(root: &Value) -> impl Iterator<Item = &str> {
    root["data"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|item| {
            let attrs = &resolve_map_node(root, item)["attributes"];
            ["ttmlLocalizations", "ttml"]
                .into_iter()
                .filter_map(move |key| non_empty_str(attrs.get(key)))
        })
}

pub fn parse_station_id_json(v: &Value) -> Option<String> {
    parse_first_data_id(v)
}

pub fn parse_song_list_data_json(v: &Value) -> Vec<CatalogSong> {
    v.get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|node| parse_song_node(v, node).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn parse_first_data_id(v: &Value) -> Option<String> {
    v.pointer("/data/0/id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_song_primary_artist_id(v: &Value) -> Option<String> {
    v.pointer("/data/0/relationships/artists/data/0/id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_collection_array_json(
    arr: Option<&Vec<Value>>,
    kind: CatalogCollectionKind,
) -> Vec<CatalogCollectionSummary> {
    arr.map(|list| {
        list.iter()
            .filter_map(|item| parse_collection_summary(item, kind))
            .collect()
    })
    .unwrap_or_default()
}

fn parse_catalog_artist_summary(item: &Value) -> Option<LibraryArtistSummary> {
    let id = item.get("id").and_then(Value::as_str)?.trim().to_string();
    if id.is_empty() {
        return None;
    }
    let attrs = item.get("attributes")?;
    let name = attrs
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Unknown Artist")
        .to_string();
    let genre = attrs
        .get("genreNames")
        .and_then(Value::as_array)
        .and_then(|g| g.first())
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let artwork_url = extract_best_artwork_url(attrs);
    Some(LibraryArtistSummary {
        id: id.clone(),
        catalog_id: Some(id),
        name,
        genre,
        artwork_url,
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
    let artwork_url = extract_best_artwork_url(attrs);

    Some(CatalogCollectionSummary {
        id,
        kind,
        name,
        subtitle,
        description: attrs
            .pointer("/description/standard")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        artwork_url,
        is_explicit: kind == CatalogCollectionKind::Album
            && attrs.get("contentRating").and_then(Value::as_str) == Some("explicit"),
        is_favorite_songs: false,
        can_edit: attrs.get("canEdit").and_then(Value::as_bool),
        can_delete: attrs.get("canDelete").and_then(Value::as_bool),
        catalog_id: collection_public_catalog_id(item, attrs),
    })
}

fn collection_public_catalog_id(item: &Value, attrs: &Value) -> Option<String> {
    catalog_relationship_id(item)
        .or_else(|| non_empty_str(attrs.pointer("/playParams/catalogId")))
        .or_else(|| non_empty_str(attrs.pointer("/playParams/globalId")))
        .or_else(|| {
            let id = non_empty_str(item.get("id"))?;
            (!id.starts_with("p.") && !id.starts_with("l.")).then_some(id)
        })
        .map(ToOwned::to_owned)
}

fn clean_editorial_text(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
            let mut tag = String::new();
            for tc in chars.by_ref() {
                if tc == '>' {
                    break;
                }
                tag.push(tc);
            }
            let norm = tag.trim().to_ascii_lowercase();
            let name = norm
                .split(|c: char| c.is_whitespace() || c == '/')
                .find(|s| !s.is_empty())
                .unwrap_or("");
            if norm.starts_with("br") {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            } else if name == "p" && norm.starts_with('/') {
                if !out.ends_with("\n\n") && !out.is_empty() {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push('\n');
                }
            } else if name == "p" && !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            continue;
        }
        out.push(ch);
    }
    let decoded = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut cleaned = String::with_capacity(decoded.len());
    let mut blank_run = 0usize;
    for line in decoded.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            blank_run += 1;
            if !cleaned.is_empty() && blank_run == 1 {
                cleaned.push('\n');
            }
            continue;
        }
        blank_run = 0;
        if !cleaned.is_empty() {
            cleaned.push('\n');
        }
        cleaned.push_str(trimmed);
    }
    let final_text = cleaned.trim();
    (!final_text.is_empty()).then(|| final_text.to_owned())
}

fn extract_collection_description(attrs: &Value) -> Option<String> {
    [
        "/description/standard",
        "/editorialNotes/standard",
        "/editorialNotes/short",
        "/description/short",
    ]
    .into_iter()
    .find_map(|ptr| {
        attrs
            .pointer(ptr)
            .and_then(Value::as_str)
            .and_then(clean_editorial_text)
    })
}

pub fn parse_catalog_collection_json(
    v: &Value,
    kind: CatalogCollectionKind,
    fallback_id: &str,
) -> Result<CatalogCollection, AmpError> {
    let item = v
        .pointer("/data/0")
        .map(|item| resolve_map_node(v, item))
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
    let description = extract_collection_description(attrs);
    let artwork_url = extract_item_artwork_url(v, item, 600);

    let tracks = item
        .pointer("/relationships/tracks/data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|node| parse_song_node(v, node).ok())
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
        album: (kind == CatalogCollectionKind::Album).then(|| parse_album_detail(v, item, false)),
        tracks,
        can_edit: attrs.get("canEdit").and_then(Value::as_bool),
        can_delete: attrs.get("canDelete").and_then(Value::as_bool),
        catalog_id: collection_public_catalog_id(item, attrs),
        is_favorite_songs: kind == CatalogCollectionKind::Playlist
            && detect_favorite_songs_playlist(item),
    })
}

fn catalog_relationship_id(item: &Value) -> Option<&str> {
    non_empty_str(item.pointer("/relationships/catalog/data/0/id"))
}

fn playlist_track_reference(
    root: &Value,
    reference: &Value,
) -> Result<(String, String, Option<String>), AmpError> {
    let id = reference
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AmpError::Parse("播放列表包含缺少 ID 的曲目引用".into()))?;
    let resource_type = reference
        .get("type")
        .and_then(Value::as_str)
        .filter(|resource_type| matches!(*resource_type, "songs" | "library-songs"))
        .ok_or_else(|| AmpError::Parse("播放列表包含不支持的曲目资源类型".into()))?;
    let resolved = resolve_map_node(root, reference);
    let attributes = resolved.get("attributes");
    let catalog_id = catalog_relationship_id(resolved)
        .or_else(|| {
            non_empty_str(attributes.and_then(|attrs| attrs.pointer("/playParams/catalogId")))
        })
        .map(ToOwned::to_owned);
    Ok((id.to_owned(), resource_type.to_owned(), catalog_id))
}

fn numeric_id(value: Option<&Value>) -> Option<&str> {
    non_empty_str(value).filter(|id| id.bytes().all(|byte| byte.is_ascii_digit()))
}

fn collection_tracks_next(root: &Value) -> Option<&str> {
    let item = resolve_map_node(root, root.pointer("/data/0")?);
    non_empty_str(item.pointer("/relationships/tracks/next"))
}

fn collection_tracks_page_url(
    base_url: &str,
    path: &str,
    library: bool,
) -> Result<url::Url, AmpError> {
    let mut url = url::Url::parse(&format!("{base_url}{path}"))
        .map_err(|err| AmpError::Parse(err.to_string()))?;
    let catalog_includes = [("include[songs]", "artists,albums")];
    let library_includes = [
        ("include[library-songs]", "artists,catalog"),
        ("include[library-artists]", "catalog"),
    ];
    let includes = catalog_includes
        .into_iter()
        .chain(library.then_some(library_includes).into_iter().flatten());
    for (key, value) in includes {
        if !url.query_pairs().any(|(existing, _)| existing == key) {
            url.query_pairs_mut().append_pair(key, value);
        }
    }
    Ok(url)
}

fn relationship_id(item: &Value, relationship: &str) -> Option<String> {
    non_empty_str(
        item.get("relationships")?
            .get(relationship)?
            .pointer("/data/0/id"),
    )
    .map(ToOwned::to_owned)
}

fn artist_relationships(
    root: &Value,
    item: &Value,
    catalog: Option<&Value>,
    credit: Option<&str>,
) -> Vec<ArtistRef> {
    fn relationship(node: &Value) -> Option<&[Value]> {
        node.pointer("/relationships/artists/data")
            .and_then(Value::as_array)
            .filter(|artists| !artists.is_empty())
            .map(Vec::as_slice)
    }
    let entries = catalog
        .and_then(relationship)
        .or_else(|| relationship(item))
        .unwrap_or_default();
    let mut artists = Vec::with_capacity(entries.len());
    for entry in entries {
        let artist = resolve_map_node(root, entry);
        let Some(id) = non_empty_str(artist.get("id")) else {
            continue;
        };
        let catalog = artist
            .pointer("/relationships/catalog/data/0")
            .and_then(|node| Some((node, non_empty_str(node.get("id"))?)));
        let id = catalog.map_or(id, |(_, catalog_id)| catalog_id);
        if artists.iter().any(|artist: &ArtistRef| artist.id == id) {
            continue;
        }
        let name = catalog
            .and_then(|(node, _)| {
                non_empty_str(resolve_map_node(root, node).pointer("/attributes/name"))
            })
            .or_else(|| non_empty_str(artist.pointer("/attributes/name")));
        artists.push(ArtistRef {
            id: id.to_owned(),
            name: name.map(ToOwned::to_owned),
            is_library: catalog.is_none()
                && (id.starts_with("r.")
                    || artist.get("type").and_then(Value::as_str) == Some("library-artists")),
        });
    }
    if let [artist] = artists.as_mut_slice()
        && artist.name.is_none()
    {
        artist.name = credit.map(ToOwned::to_owned);
    }
    artists
}

fn parse_album_detail(root: &Value, item: &Value, in_library: bool) -> AlbumDetail {
    let catalog = item
        .pointer("/relationships/catalog/data/0")
        .map(|node| resolve_map_node(root, node));
    let attrs = item.get("attributes");
    let attribute = |path| {
        catalog
            .and_then(|node| node.get("attributes"))
            .and_then(|attrs| attrs.pointer(path))
            .or_else(|| attrs.and_then(|attrs| attrs.pointer(path)))
    };
    let release_date = non_empty_str(attribute("/releaseDate"));
    AlbumDetail {
        motion_artwork_url: catalog
            .into_iter()
            .chain([item])
            .filter_map(|node| node.pointer("/attributes/editorialVideo"))
            .find_map(|video| extract_editorial_video(video, MotionArtworkSlot::AlbumSquare))
            .map(|asset| asset.video_hls_url),
        artists: artist_relationships(root, item, catalog, non_empty_str(attribute("/artistName"))),
        catalog_id: catalog_relationship_id(item).map(ToOwned::to_owned),
        genre: non_empty_str(attribute("/genreNames/0")).map(ToOwned::to_owned),
        year: release_year(release_date),
        artwork_color: non_empty_str(attribute("/artwork/bgColor"))
            .filter(|color| color.len() == 6 && color.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .map(ToOwned::to_owned),
        in_library,
        release_date: release_date.map(ToOwned::to_owned),
        track_count: parse_track_metadata_number(attrs.and_then(|a| a.get("trackCount"))),
        catalog_track_count: parse_track_metadata_number(
            catalog.and_then(|node| node.pointer("/attributes/trackCount")),
        ),
        copyright: non_empty_str(attribute("/copyright")).map(ToOwned::to_owned),
        audio_traits: attribute("/audioTraits")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn parse_track_metadata_number(value: Option<&Value>) -> Option<u32> {
    u32::try_from(value?.as_u64()?).ok().filter(|n| *n > 0)
}

fn release_year(date: Option<&str>) -> Option<String> {
    date?
        .get(..4)
        .filter(|year| year.bytes().all(|byte| byte.is_ascii_digit()))
        .map(ToOwned::to_owned)
}

fn parse_search_songs_json(v: &Value) -> Result<Vec<CatalogSong>, AmpError> {
    let Some(arr) = v.pointer("/results/songs/data").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    arr.iter().map(|item| parse_song_node(v, item)).collect()
}

fn parse_song_node(root: &Value, item: &Value) -> Result<CatalogSong, AmpError> {
    let item = resolve_map_node(root, item);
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
    let artwork_url = extract_item_artwork_url(root, item, 600);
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
        library_id: None,
        artists: artist_relationships(root, item, None, non_empty_str(attrs.get("artistName"))),
        album_id: relationship_id(item, "albums"),
        is_explicit: attrs.get("contentRating").and_then(Value::as_str) == Some("explicit"),
        track_number: parse_track_metadata_number(attrs.get("trackNumber")),
        release_year: release_year(non_empty_str(attrs.get("releaseDate"))),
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

fn catalog_song_number(value: Option<&Value>) -> Option<String> {
    let value = value?;
    numeric_id(Some(value))
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|id| id.to_string()))
        .filter(|id| id != "0")
}

fn library_catalog_song_id(item: &Value) -> Option<String> {
    [
        "/attributes/playParams/catalogId",
        "/relationships/catalog/data/0/id",
        "/attributes/playParams/reportingId",
    ]
    .into_iter()
    .find_map(|path| catalog_song_number(item.pointer(path)))
}

/// 解析个人资料库单曲节点，优先将 `playParams.catalogId` / `relationships.catalog` 归一化为可播放 Catalog ID。
fn parse_library_song_node(root: &Value, item: &Value) -> Result<CatalogSong, AmpError> {
    let attrs = item
        .get("attributes")
        .ok_or_else(|| AmpError::Parse("资料库曲目节点缺少 attributes".to_string()))?;
    let catalog_node = item
        .pointer("/relationships/catalog/data/0")
        .map(|c| resolve_map_node(root, c));

    let playable_id = library_catalog_song_id(item)
        .or_else(|| non_empty_str(item.get("id")).map(str::to_owned))
        .unwrap_or_default();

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
    let artwork_url = extract_item_artwork_url(root, item, 600);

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
        library_id: non_empty_str(item.get("id"))
            .filter(|id| id.starts_with("i."))
            .map(ToOwned::to_owned),
        artists: artist_relationships(root, item, catalog_node, Some(&artist_name)),
        album_id: catalog_node
            .and_then(|node| relationship_id(node, "albums"))
            .or_else(|| relationship_id(item, "albums")),
        is_explicit: catalog_attrs
            .and_then(|a| a.get("contentRating"))
            .or_else(|| attrs.get("contentRating"))
            .and_then(Value::as_str)
            == Some("explicit"),
        track_number: parse_track_metadata_number(catalog_attrs.and_then(|a| a.get("trackNumber")))
            .or_else(|| parse_track_metadata_number(attrs.get("trackNumber"))),
        release_year: release_year(
            non_empty_str(catalog_attrs.and_then(|a| a.get("releaseDate")))
                .or_else(|| non_empty_str(attrs.get("releaseDate"))),
        ),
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

fn page_next_offset(v: &Value, offset: u32) -> Option<u32> {
    let total = v.pointer("/meta/total").and_then(Value::as_u64);
    let next = non_empty_str(v.get("next"));
    let server_offset = next
        .and_then(|href| href.split_once('?'))
        .and_then(|(_, query)| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(name, _)| name == "offset")
                .and_then(|(_, value)| value.parse::<u32>().ok())
        });
    // Filtered resources still occupy a slot in the server's original page.
    let raw_count = v.get("data").and_then(Value::as_array).map_or(0, Vec::len);
    let next_by_count = offset.saturating_add(raw_count as u32);
    if let Some(server_offset) = server_offset {
        (server_offset > offset).then_some(server_offset)
    } else {
        (next_by_count > offset
            && (next.is_some() || total.is_some_and(|total| u64::from(next_by_count) < total)))
        .then_some(next_by_count)
    }
}

fn library_page<T>(v: &Value, items: Vec<T>, offset: u32, limit: u32) -> LibraryPage<T> {
    let total = v.pointer("/meta/total").and_then(Value::as_u64);
    let next_offset = page_next_offset(v, offset);
    LibraryPage {
        items,
        offset,
        limit,
        total,
        has_more: next_offset.is_some(),
        next_offset,
    }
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
                .filter_map(|node| parse_library_song_node(v, resolve_map_node(v, node)).ok())
                .collect()
        })
        .unwrap_or_default();
    Ok(library_page(v, items, offset, limit))
}

fn resolve_map_node<'a>(root: &'a Value, item: &'a Value) -> &'a Value {
    if item.get("attributes").is_some() {
        return item;
    }
    let Some(res_type) = item.get("type").and_then(Value::as_str) else {
        return item;
    };
    let Some(id) = item.get("id").and_then(Value::as_str) else {
        return item;
    };
    root.get("resources")
        .and_then(|r| r.get(res_type))
        .and_then(|m| m.get(id))
        .unwrap_or(item)
}

fn parse_library_collection_summary_node(
    root: &Value,
    item: &Value,
    kind: CatalogCollectionKind,
    default_sub: &str,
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
    let artwork_url = extract_item_artwork_url(root, item, 600);
    let is_favorite_songs =
        kind == CatalogCollectionKind::Playlist && detect_favorite_songs_playlist(item);
    Some(CatalogCollectionSummary {
        id,
        kind,
        name,
        subtitle,
        description: attrs
            .pointer("/description/standard")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        artwork_url,
        is_explicit: kind == CatalogCollectionKind::Album
            && attrs.get("contentRating").and_then(Value::as_str) == Some("explicit"),
        is_favorite_songs,
        can_edit: attrs.get("canEdit").and_then(Value::as_bool),
        can_delete: attrs.get("canDelete").and_then(Value::as_bool),
        catalog_id: collection_public_catalog_id(item, attrs),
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
                    let resolved = resolve_map_node(v, item);
                    if kind == CatalogCollectionKind::Playlist
                        && resolved.get("type").and_then(Value::as_str)
                            == Some("library-playlist-folders")
                    {
                        return None;
                    }
                    parse_library_collection_summary_node(v, resolved, kind, default_sub)
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(library_page(v, items, offset, limit))
}

/// 解析「最近添加」分页结果（仅保留专辑与歌单，自动过滤音乐视频）。
pub fn parse_library_recently_added_page_json(
    v: &Value,
    offset: u32,
    limit: u32,
) -> Result<LibraryPage<CatalogCollectionSummary>, AmpError> {
    let items: Vec<CatalogCollectionSummary> = v
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let resolved = resolve_map_node(v, item);
                    let item_type = resolved
                        .get("type")
                        .or_else(|| item.get("type"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !is_audio_only_resource_type(item_type) {
                        return None;
                    }
                    let (kind, default_sub) = match item_type {
                        "library-albums" | "albums" => {
                            (CatalogCollectionKind::Album, "Library Album")
                        }
                        "library-playlists" | "playlists" => {
                            (CatalogCollectionKind::Playlist, "Library Playlist")
                        }
                        _ => return None,
                    };
                    parse_library_collection_summary_node(v, resolved, kind, default_sub)
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(library_page(v, items, offset, limit))
}

/// 解析资料库艺人分页列表（支持关联 Catalog ID、头像与流派提取）。
pub fn parse_library_artists_page_json(
    v: &Value,
    offset: u32,
    limit: u32,
) -> Result<LibraryPage<LibraryArtistSummary>, AmpError> {
    let items: Vec<LibraryArtistSummary> = v
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|raw| {
                    let item = resolve_map_node(v, raw);
                    let id = item.get("id").and_then(Value::as_str)?.trim().to_string();
                    if id.is_empty() {
                        return None;
                    }
                    let attrs = item.get("attributes")?;
                    let name = attrs
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Unknown Artist")
                        .to_string();
                    let cat_ref = item.pointer("/relationships/catalog/data/0");
                    let catalog_id =
                        numeric_id(cat_ref.and_then(|c| c.get("id"))).map(ToOwned::to_owned);
                    let cat_node = cat_ref.map(|c| resolve_map_node(v, c));
                    let cat_attrs = cat_node.and_then(|c| c.get("attributes"));
                    let genre = cat_attrs
                        .and_then(|a| a.get("genreNames"))
                        .and_then(Value::as_array)
                        .and_then(|g| g.first())
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let artwork_url = cat_attrs
                        .and_then(|a| a.pointer("/artwork/url"))
                        .or_else(|| attrs.pointer("/artwork/url"))
                        .and_then(Value::as_str)
                        .and_then(|u| format_artwork_url(u, 600));
                    Some(LibraryArtistSummary {
                        id,
                        catalog_id,
                        name,
                        genre,
                        artwork_url,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(library_page(v, items, offset, limit))
}

/// 解析 Catalog 艺人详情与各分区。
pub fn parse_catalog_artist_detail_json(
    v: &Value,
    fallback_id: &str,
) -> Result<ArtistDetail, AmpError> {
    let raw = v
        .pointer("/data/0")
        .ok_or_else(|| AmpError::NotFound(fallback_id.to_string()))?;
    let node = resolve_map_node(v, raw);
    let id = node
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(fallback_id)
        .to_string();
    let attrs = node.get("attributes");
    let name = attrs
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("Unknown Artist")
        .to_string();
    let genre = attrs
        .and_then(|a| a.get("genreNames"))
        .and_then(Value::as_array)
        .and_then(|g| g.first())
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let editorial_video = attrs.and_then(|a| a.get("editorialVideo"));
    let motion = editorial_video
        .and_then(|video| extract_editorial_video(video, MotionArtworkSlot::ArtistTall))
        .filter(|asset| asset.variant_key.ends_with("16x9"));
    let preview = motion.as_ref().and_then(|asset| {
        editorial_video?
            .get(&asset.variant_key)?
            .get("previewFrame")
    });
    let motion_focal_y_permille = preview.and_then(extract_artwork_focal_y_permille);
    let motion_artwork_url = motion.map(|asset| asset.video_hls_url);
    let hero = attrs.and_then(|a| a.pointer("/hero/0/content/0/artwork"));
    let background =
        attrs.and_then(|a| a.pointer("/editorialArtwork/centeredFullscreenBackground"));
    let gallery = hero.filter(|art| {
        art.get("recommendedCropCodes")
            .and_then(Value::as_array)
            .is_some_and(|codes| codes.iter().any(|code| code == "vf"))
    });
    // The selected preview owns the video crop. Promotional banners and
    // uncropped portraits are never evidence of a desktop background.
    let poster = [(preview, "sr"), (background, "sr"), (gallery, "vf")]
        .into_iter()
        .find_map(|(art, crop)| {
            let art = art?;
            let url = format_artwork_url_crop(non_empty_str(art.get("url"))?, 1440, 810, crop)?;
            Some((url, extract_artwork_focal_y_permille(art)))
        });
    let avatar_only = motion_artwork_url.is_none() && poster.is_none();
    let (artwork_url, artwork_focal_y_permille) = poster
        .map(|(url, focal)| (Some(url), focal))
        .or_else(|| {
            [hero, attrs.and_then(|a| a.get("artwork"))]
                .into_iter()
                .flatten()
                .find_map(|art| {
                    let url =
                        format_artwork_url_crop(non_empty_str(art.get("url"))?, 600, 600, "sr")?;
                    Some((Some(url), extract_artwork_focal_y_permille(art)))
                })
        })
        .unwrap_or_default();
    let logo_url = attrs
        .and_then(|a| a.pointer("/editorialArtwork/musicContentColorLogoTrimmed"))
        .and_then(|logo| {
            let template = non_empty_str(logo.get("url"))?;
            let height = artwork_obj_aspect_ratio(logo)
                .map(|ratio| (720.0 / ratio).round() as u32)
                .unwrap_or(384);
            let mut url = format_artwork_url_wh(template, 720, height)?;
            // Change only the output extension. Earlier CDN path segments
            // may contain the original asset's filename.
            let end = url.find(['?', '#']).unwrap_or(url.len());
            if let Some((stem, "jpg" | "jpeg")) = url[..end].rsplit_once('.') {
                url.replace_range(stem.len() + 1..end, "png");
            }
            Some(url)
        });
    let biography = attrs
        .and_then(|attrs| {
            non_empty_str(attrs.get("artistBio"))
                .or_else(|| non_empty_str(attrs.pointer("/artistBio/standard")))
                .or_else(|| non_empty_str(attrs.pointer("/editorialNotes/standard")))
                .or_else(|| non_empty_str(attrs.pointer("/editorialNotes/short")))
        })
        .map(ToOwned::to_owned);

    let view_items = |name: &str| {
        let path = format!("/views/{name}/data");
        raw.pointer(&path)
            .or_else(|| node.pointer(&path))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|entry| resolve_map_node(v, entry))
    };
    let top_songs = view_items("top-songs")
        .filter_map(|entry| parse_song_node(v, entry).ok())
        .collect();
    let albums = |name| {
        view_items(name)
            .filter_map(|entry| parse_collection_summary(entry, CatalogCollectionKind::Album))
            .collect()
    };
    let latest_release = view_items("latest-release").find_map(|entry| {
        Some(ArtistLatestRelease {
            album: parse_collection_summary(entry, CatalogCollectionKind::Album)?,
            release_date: non_empty_str(entry.pointer("/attributes/releaseDate"))
                .map(ToOwned::to_owned),
            track_count: parse_track_metadata_number(entry.pointer("/attributes/trackCount")),
            in_library: false,
        })
    });

    if motion_artwork_url.is_none() {
        tracing::debug!(
            artist_id = %id,
            variants = editorial_video.and_then(serde_json::Value::as_object).map_or(0, |map| map.len()),
            "artist_detail: no usable editorialVideo, using static artwork"
        );
    }

    Ok(ArtistDetail {
        id: id.clone(),
        catalog_id: Some(id),
        name,
        genre,
        artwork_url,
        motion_artwork_url,
        logo_url,
        avatar_only,
        artwork_focal_y_permille,
        motion_focal_y_permille,
        biography,
        latest_release,
        top_songs,
        catalog_albums: albums("full-albums"),
        singles: albums("singles"),
        appears_on: albums("appears-on-albums"),
    })
}

fn extract_artwork_focal_y_permille(artwork: &Value) -> Option<u16> {
    let raw_y = artwork
        .pointer("/focalPoint/y")
        .or_else(|| artwork.pointer("/crop/focalPoint/y"))
        .and_then(Value::as_f64)?;
    if !raw_y.is_finite() || raw_y < 0.0 {
        return None;
    }
    let ratio = if raw_y <= 1.0 {
        raw_y
    } else {
        let height = artwork
            .get("height")
            .and_then(Value::as_f64)
            .filter(|h| h.is_finite() && *h > 1.0)?;
        (raw_y / height).clamp(0.0, 1.0)
    };
    Some((ratio.clamp(0.0, 1.0) * 1000.0).round() as u16)
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_editorial_artwork_template(attrs: &Value) -> Option<&str> {
    non_empty_str(attrs.pointer("/editorialArtwork/subscriptionCover/url"))
        .or_else(|| non_empty_str(attrs.pointer("/editorialArtwork/subscriptionHero/url")))
        .or_else(|| non_empty_str(attrs.pointer("/editorialArtwork/staticDetailTall/url")))
        .or_else(|| non_empty_str(attrs.pointer("/editorialArtwork/superHeroTall/url")))
        .or_else(|| non_empty_str(attrs.pointer("/editorialArtwork/brandLogo/url")))
}

fn extract_best_artwork_url(attrs: &Value) -> Option<String> {
    extract_square_artwork_url(Some(attrs), None, 600)
}

fn extract_square_artwork_url(
    attrs: Option<&Value>,
    catalog_attrs: Option<&Value>,
    size_px: u32,
) -> Option<String> {
    let mut sources = [attrs, catalog_attrs].into_iter().flatten();
    let mut standard = sources.clone().filter_map(|a| a.get("artwork"));
    let render = |art: &Value, crop| {
        format_artwork_url_crop(non_empty_str(art.get("url"))?, size_px, size_px, crop)
    };

    // 资料库与目录的标准方图均优先于动态封面的编辑首帧。只有横幅时先找专用方图，再居中裁剪。
    standard
        .clone()
        .filter(|art| artwork_obj_is_square(art))
        .find_map(|art| render(art, "bb"))
        .or_else(|| {
            sources
                .clone()
                .find_map(|a| render(a.pointer("/editorialArtwork/staticDetailSquare")?, "bb"))
        })
        .or_else(|| standard.find_map(|art| render(art, "cc")))
        .or_else(|| {
            sources.find_map(|a| {
                format_artwork_url_crop(
                    extract_editorial_artwork_template(a)?,
                    size_px,
                    size_px,
                    "cc",
                )
            })
        })
}

fn extract_category_artwork_url(attrs: &Value) -> Option<String> {
    let candidate = non_empty_str(attrs.pointer("/editorialArtwork/subscriptionHero/url"))
        .or_else(|| non_empty_str(attrs.pointer("/editorialArtwork/subscriptionCover/url")))
        .or_else(|| non_empty_str(attrs.pointer("/artwork/url")))
        .or_else(|| extract_editorial_artwork_template(attrs))?;
    format_artwork_url_crop(candidate, 640, 360, "sr")
}

fn artwork_obj_aspect_ratio(art: &Value) -> Option<f32> {
    let w = art.get("width").and_then(Value::as_u64)?;
    let h = art.get("height").and_then(Value::as_u64)?;
    if w == 0 || h == 0 {
        return None;
    }
    Some(w as f32 / h as f32)
}

fn artwork_obj_is_square(art: &Value) -> bool {
    match artwork_obj_aspect_ratio(art) {
        Some(ratio) => (ratio - 1.0).abs() <= 0.22,
        None => true,
    }
}

fn artwork_obj_is_portrait(art: &Value) -> bool {
    match artwork_obj_aspect_ratio(art) {
        Some(ratio) => ratio < 0.92,
        None => true,
    }
}

fn artwork_obj_is_wide(art: &Value) -> bool {
    match artwork_obj_aspect_ratio(art) {
        Some(ratio) => ratio >= 1.35,
        None => false,
    }
}

fn collect_song_node_artwork_ids(node: &Value, out: &mut Vec<String>) {
    let Some(attrs) = node.get("attributes") else {
        return;
    };
    for key in ["/playParams/reportingId", "/playParams/catalogId"] {
        if let Some(id) = non_empty_str(attrs.pointer(key))
            && id.chars().all(|c| c.is_ascii_digit())
            && !out.iter().any(|existing| existing == id)
        {
            out.push(id.to_string());
        }
    }
}

/// 从原始 JSON 数组与已解析曲目列表提取缺少封面的目录候选 ID（优先 `playParams.reportingId`）。
pub fn extract_missing_song_artwork_candidates(
    raw_nodes: &[Value],
    songs: &[CatalogSong],
) -> Vec<(usize, Vec<String>)> {
    let mut out = Vec::new();
    for (idx, song) in songs.iter().enumerate() {
        if song.artwork_url.is_some() {
            continue;
        }
        let mut cands = Vec::new();
        if let Some(raw) = raw_nodes.get(idx) {
            collect_song_node_artwork_ids(raw, &mut cands);
        }
        if !song.id.trim().is_empty()
            && song.id.chars().all(|c| c.is_ascii_digit())
            && !cands.iter().any(|existing| existing == &song.id)
        {
            cands.push(song.id.clone());
        }
        if !cands.is_empty() {
            out.push((idx, cands));
        }
    }
    out
}

fn extract_item_artwork_url(root: &Value, item: &Value, size_px: u32) -> Option<String> {
    let attrs = item.get("attributes");
    let catalog_node = item
        .pointer("/relationships/catalog/data/0")
        .map(|c| resolve_map_node(root, c));
    let catalog_attrs = catalog_node.and_then(|c| c.get("attributes"));

    // A library album can expose a square editorial montage as its own
    // artwork (e.g. Positions). Prefer the linked release's standard cover
    // for these assets, preserving custom and offline-only library covers.
    if item["type"] == "library-albums"
        && non_empty_str(item.pointer("/attributes/artwork/url"))
            .is_some_and(|url| url.contains("/image/thumb/Features"))
    {
        return extract_square_artwork_url(catalog_attrs, attrs, size_px);
    }
    extract_square_artwork_url(attrs, catalog_attrs, size_px)
}

fn extract_hero_item_artwork_url(root: &Value, item: &Value) -> (Option<String>, bool) {
    let attrs = item.get("attributes");
    let catalog_attrs = item
        .pointer("/relationships/catalog/data/0")
        .map(|c| resolve_map_node(root, c))
        .and_then(|c| c.get("attributes"));
    let tall_candidates = [
        attrs.and_then(|a| a.pointer("/editorialArtwork/superHeroTall")),
        attrs.and_then(|a| a.pointer("/editorialArtwork/staticDetailTall")),
        catalog_attrs.and_then(|a| a.pointer("/editorialArtwork/superHeroTall")),
        catalog_attrs.and_then(|a| a.pointer("/editorialArtwork/staticDetailTall")),
    ];
    for cand in tall_candidates.into_iter().flatten() {
        if let Some(tpl) = non_empty_str(cand.get("url"))
            && artwork_obj_is_portrait(cand)
        {
            return (format_artwork_url_crop(tpl, 600, 800, "bb"), true);
        }
    }
    (extract_item_artwork_url(root, item, 600), false)
}

fn wide_artwork_url(attrs: Option<&Value>, catalog_attrs: Option<&Value>) -> Option<String> {
    // storeFlowcase matches the 68:39 tile. Without it, the web radio carousel
    // uses the subscriptionHero crop even when superHeroWide is also present.
    [
        "/editorialArtwork/storeFlowcase",
        "/editorialArtwork/subscriptionHero",
        "/editorialArtwork/superHeroWide",
        "/editorialArtwork/subscriptionCover",
        "/artwork",
    ]
    .into_iter()
    .flat_map(|path| {
        [attrs, catalog_attrs]
            .into_iter()
            .flatten()
            .filter_map(move |a| a.pointer(path))
    })
    .filter(|art| artwork_obj_is_wide(art))
    .find_map(|art| format_artwork_url_crop(non_empty_str(art.get("url"))?, 800, 459, "sr"))
}

fn extract_wide_hero_item_artwork_url(root: &Value, item: &Value) -> (Option<String>, bool) {
    let attrs = item.get("attributes");
    let catalog_attrs = item
        .pointer("/relationships/catalog/data/0")
        .map(|c| resolve_map_node(root, c))
        .and_then(|c| c.get("attributes"));
    if let Some(url) = wide_artwork_url(attrs, catalog_attrs) {
        return (Some(url), true);
    }
    // 无专属横幅编辑图时保留完整 1:1 方图并标记 has_wide_artwork=false，禁止将方形封面硬裁成宽幅横图
    (extract_item_artwork_url(root, item, 600), false)
}

fn extract_query_param(raw_url: &str, key: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url).ok()?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn extract_grouping_id(raw_url: &str) -> Option<String> {
    if let Some(id) = extract_query_param(raw_url, "id") {
        return Some(id);
    }
    raw_url
        .split("/grouping/")
        .nth(1)
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// 解析 Search 空态「类别浏览」卡片（遍历全部 `data[]` 组、支持 `format[resources]=map`，过滤外部外链与音乐视频分组 `170872`）。
pub fn parse_search_landing_json(v: &Value) -> Vec<BrowseCategory> {
    let Some(data_arr) = v.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();

    for raw_shelf in data_arr {
        let shelf = resolve_map_node(v, raw_shelf);
        let Some(contents) = shelf
            .pointer("/relationships/contents/data")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for raw in contents {
            let node = resolve_map_node(v, raw);
            let item_type = node
                .get("type")
                .or_else(|| raw.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let id = node
                .get("id")
                .or_else(|| raw.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if id.is_empty() || !is_audio_only_resource_type(item_type) {
                continue;
            }
            let Some(attrs) = node.get("attributes") else {
                continue;
            };
            let link_url = attrs
                .pointer("/link/url")
                .or_else(|| attrs.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let feature = attrs
                .pointer("/link/feature")
                .and_then(Value::as_str)
                .unwrap_or("");

            if feature == "external"
                || link_url.contains("replay.music.apple.com")
                || is_music_videos_grouping(&id)
                || is_music_videos_grouping(link_url)
            {
                continue;
            }

            let target = if item_type == "apple-curators" || link_url.contains("/curator/") {
                BrowseCategoryTarget::Curator(id.clone())
            } else if feature == "top-charts" || link_url.contains("viewTop") {
                BrowseCategoryTarget::Charts {
                    genre_id: extract_query_param(link_url, "genreId"),
                }
            } else {
                let gid = extract_grouping_id(link_url).unwrap_or_else(|| id.clone());
                if is_music_videos_grouping(&gid) {
                    continue;
                }
                BrowseCategoryTarget::Grouping(gid)
            };

            let Some(name) = attrs
                .get("shortName")
                .or_else(|| attrs.get("name"))
                .or_else(|| attrs.pointer("/editorialNotes/name"))
                .or_else(|| attrs.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
            else {
                continue;
            };

            if !seen_ids.insert(id.clone()) {
                continue;
            }

            let bg_color = non_empty_str(attrs.pointer("/artwork/bgColor"))
                .or_else(|| {
                    non_empty_str(attrs.pointer("/editorialArtwork/subscriptionCover/bgColor"))
                })
                .or_else(|| {
                    non_empty_str(attrs.pointer("/editorialArtwork/subscriptionHero/bgColor"))
                })
                .map(|s| s.trim_start_matches('#').to_string())
                .filter(|s| !s.is_empty());

            out.push(BrowseCategory {
                id,
                name,
                artwork_url: extract_category_artwork_url(attrs),
                bg_color,
                target,
            });
        }
    }
    out
}

/// 解析目录排行榜 JSON（提取不重复的歌曲、专辑、歌单）。
pub fn parse_charts_json(v: &Value) -> ChartsData {
    let mut seen_songs = HashSet::new();
    let mut songs = Vec::new();
    if let Some(groups) = v.pointer("/results/songs").and_then(Value::as_array) {
        for group in groups {
            if let Some(arr) = group.get("data").and_then(Value::as_array) {
                for node in arr {
                    if let Ok(song) = parse_song_node(v, node)
                        && !song.id.is_empty()
                        && seen_songs.insert(song.id.clone())
                    {
                        songs.push(song);
                    }
                }
            }
        }
    }

    let mut seen_albums = HashSet::new();
    let mut albums = Vec::new();
    if let Some(groups) = v.pointer("/results/albums").and_then(Value::as_array) {
        for group in groups {
            if let Some(arr) = group.get("data").and_then(Value::as_array) {
                for node in arr {
                    if let Some(alb) = parse_collection_summary(
                        resolve_map_node(v, node),
                        CatalogCollectionKind::Album,
                    ) && seen_albums.insert(alb.id.clone())
                    {
                        albums.push(alb);
                    }
                }
            }
        }
    }

    let mut seen_playlists = HashSet::new();
    let mut playlists = Vec::new();
    if let Some(groups) = v.pointer("/results/playlists").and_then(Value::as_array) {
        for group in groups {
            if let Some(arr) = group.get("data").and_then(Value::as_array) {
                for node in arr {
                    if let Some(pl) = parse_collection_summary(
                        resolve_map_node(v, node),
                        CatalogCollectionKind::Playlist,
                    ) && seen_playlists.insert(pl.id.clone())
                    {
                        playlists.push(pl);
                    }
                }
            }
        }
    }

    ChartsData {
        songs,
        albums,
        playlists,
    }
}

/// 解析流派列表 JSON。
pub fn parse_genres_json(v: &Value) -> Vec<GenreSummary> {
    v.get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(Value::as_str)?.trim().to_string();
                    let name = item
                        .pointer("/attributes/name")
                        .and_then(Value::as_str)?
                        .trim()
                        .to_string();
                    if id.is_empty() || name.is_empty() {
                        None
                    } else {
                        Some(GenreSummary { id, name })
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeroArtMode {
    Standard,
    PortraitHero,
    WideHero,
}

fn parse_discovery_item(
    root: &Value,
    raw: &Value,
    radio_page: bool,
    hero_mode: HeroArtMode,
) -> Option<DiscoveryItem> {
    let node = resolve_map_node(root, raw);
    let res_type = node
        .get("type")
        .or_else(|| raw.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !is_audio_only_resource_type(res_type) {
        return None;
    }
    if radio_page
        && non_empty_str(node.pointer("/attributes/mediaKind"))
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("audio"))
    {
        return None;
    }
    let id = node
        .get("id")
        .or_else(|| raw.get("id"))
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if id.is_empty() {
        return None;
    }

    let resolve_art = || match hero_mode {
        HeroArtMode::WideHero => {
            let (url, has_wide) = extract_wide_hero_item_artwork_url(root, node);
            (url, false, has_wide)
        }
        HeroArtMode::PortraitHero => {
            let (url, has_portrait) = extract_hero_item_artwork_url(root, node);
            (url, has_portrait, false)
        }
        HeroArtMode::Standard => (extract_item_artwork_url(root, node, 600), false, false),
    };

    if radio_page && let Some(kind) = radio_discovery::media_kind(node, res_type, &id) {
        let attrs = &node["attributes"];
        let (artwork_url, has_portrait_artwork, has_wide_artwork) = resolve_art();
        return Some(DiscoveryItem {
            badge: None,
            station_url: if matches!(
                kind,
                DiscoveryItemKind::Station | DiscoveryItemKind::RadioEpisodeStream
            ) {
                non_empty_str(attrs.get("url")).and_then(radio_discovery::music_url)
            } else {
                None
            },
            id,
            kind,
            title: non_empty_str(attrs.get("name"))?.to_owned(),
            subtitle: non_empty_str(attrs.get("showHostName"))
                .or_else(|| non_empty_str(attrs.pointer("/editorialNotes/short")))
                .unwrap_or_default()
                .to_owned(),
            artwork_url,
            has_portrait_artwork,
            has_wide_artwork,
            song: None,
            is_library: false,
        });
    }

    match res_type {
        "stations" => {
            let live = is_live_station(node);
            if !live && !is_playable_on_demand_station(node) {
                return None;
            }
            let attrs = node.get("attributes")?;
            let title = attrs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Radio Station")
                .to_string();
            let subtitle = attrs
                .pointer("/editorialNotes/short")
                .or_else(|| attrs.pointer("/editorialNotes/tagline"))
                .or_else(|| attrs.get("stationProviderName"))
                .and_then(Value::as_str)
                .unwrap_or(if live { "LIVE" } else { "On-Demand Radio" })
                .to_string();
            let (artwork_url, has_portrait_artwork, has_wide_artwork) = resolve_art();
            Some(DiscoveryItem {
                badge: None,
                station_url: non_empty_str(attrs.get("url")).and_then(radio_discovery::music_url),
                id,
                kind: if live {
                    DiscoveryItemKind::LiveStation
                } else {
                    DiscoveryItemKind::Station
                },
                title,
                subtitle,
                artwork_url,
                has_portrait_artwork,
                has_wide_artwork,
                song: None,
                is_library: false,
            })
        }
        "songs" | "library-songs" => {
            let song = if res_type == "library-songs" {
                parse_library_song_node(root, node).ok()?
            } else {
                parse_song_node(root, node).ok()?
            };
            let title = song.name.clone();
            let subtitle = if song.album_name.is_empty() {
                song.artist_name.clone()
            } else {
                format!("{} — {}", song.artist_name, song.album_name)
            };
            let (art_opt, has_portrait_artwork, has_wide_artwork) = resolve_art();
            let artwork_url = art_opt.or_else(|| song.artwork_url.clone());
            Some(DiscoveryItem {
                badge: None,
                station_url: None,
                id: song.id.clone(),
                kind: DiscoveryItemKind::Song,
                title,
                subtitle,
                artwork_url,
                has_portrait_artwork,
                has_wide_artwork,
                song: Some(song),
                is_library: res_type == "library-songs",
            })
        }
        "albums" | "library-albums" => {
            let attrs = node.get("attributes")?;
            let title = attrs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Album")
                .to_string();
            let subtitle = attrs
                .get("artistName")
                .and_then(Value::as_str)
                .unwrap_or("Album")
                .to_string();
            let (artwork_url, has_portrait_artwork, has_wide_artwork) = resolve_art();
            Some(DiscoveryItem {
                badge: None,
                station_url: None,
                id,
                kind: DiscoveryItemKind::Album,
                title,
                subtitle,
                artwork_url,
                has_portrait_artwork,
                has_wide_artwork,
                song: None,
                is_library: res_type == "library-albums",
            })
        }
        "playlists" | "library-playlists" => {
            let attrs = node.get("attributes")?;
            let title = attrs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Playlist")
                .to_string();
            let subtitle = attrs
                .get("curatorName")
                .or_else(|| attrs.pointer("/description/short"))
                .or_else(|| attrs.pointer("/description/standard"))
                .and_then(Value::as_str)
                .unwrap_or("Playlist")
                .to_string();
            let (artwork_url, has_portrait_artwork, has_wide_artwork) = resolve_art();
            Some(DiscoveryItem {
                badge: None,
                station_url: None,
                id,
                kind: DiscoveryItemKind::Playlist,
                title,
                subtitle,
                artwork_url,
                has_portrait_artwork,
                has_wide_artwork,
                song: None,
                is_library: res_type == "library-playlists",
            })
        }
        "artists" | "library-artists" => {
            let attrs = node.get("attributes")?;
            let title = attrs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Artist")
                .to_string();
            let subtitle = attrs
                .get("genreNames")
                .and_then(Value::as_array)
                .and_then(|g| g.first())
                .and_then(Value::as_str)
                .unwrap_or("Artist")
                .to_string();
            let (artwork_url, has_portrait_artwork, has_wide_artwork) = resolve_art();
            Some(DiscoveryItem {
                badge: None,
                station_url: None,
                id,
                kind: DiscoveryItemKind::Artist,
                title,
                subtitle,
                artwork_url,
                has_portrait_artwork,
                has_wide_artwork,
                song: None,
                is_library: res_type == "library-artists",
            })
        }
        _ => None,
    }
}

/// 解析 `/v1/me/recommendations` 个性化推荐货架（支持竖版 Hero 海报与方卡，严格过滤视频与不兼容电台）。
pub fn parse_home_recommendations_json(v: &Value) -> HomePageData {
    let Some(data_arr) = v.get("data").and_then(Value::as_array) else {
        return HomePageData::default();
    };
    let mut shelves = Vec::new();
    for raw in data_arr {
        let shelf = resolve_map_node(v, raw);
        let id = shelf
            .get("id")
            .or_else(|| raw.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(attrs) = shelf.get("attributes") else {
            continue;
        };
        let title = attrs
            .pointer("/title/stringForDisplay")
            .or_else(|| attrs.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("Recommended")
            .to_string();
        let is_hero = attrs
            .pointer("/display/kind")
            .and_then(Value::as_str)
            .is_some_and(|k| k == "MusicNotesHeroShelf")
            && !title.contains("专属推荐歌单")
            && !title.to_ascii_lowercase().contains("made for you");

        let hero_mode = if is_hero {
            HeroArtMode::PortraitHero
        } else {
            HeroArtMode::Standard
        };

        let mut items = Vec::new();
        let mut seen_ids = HashSet::new();
        if let Some(contents) = shelf
            .pointer("/relationships/contents/data")
            .and_then(Value::as_array)
        {
            for entry in contents {
                if let Some(item) = parse_discovery_item(v, entry, false, hero_mode)
                    && seen_ids.insert(item.id.clone())
                {
                    items.push(item);
                }
            }
        }
        if items.is_empty()
            && let Some(sub_recs) = shelf
                .pointer("/relationships/recommendations/data")
                .and_then(Value::as_array)
        {
            for sub in sub_recs {
                let sub_node = resolve_map_node(v, sub);
                if let Some(contents) = sub_node
                    .pointer("/relationships/contents/data")
                    .and_then(Value::as_array)
                {
                    for entry in contents {
                        if let Some(item) = parse_discovery_item(v, entry, false, hero_mode)
                            && seen_ids.insert(item.id.clone())
                        {
                            items.push(item);
                        }
                    }
                }
            }
        }
        if !items.is_empty() {
            shelves.push(DiscoveryShelf {
                id,
                title,
                is_hero,
                is_wide_hero: false,
                items,
            });
        }
    }
    HomePageData { shelves }
}

fn normalize_playlist_dedup_name(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn collect_playlist_dedup_keys(node: &Value) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(id) = non_empty_str(node.get("id")) {
        keys.push(id.to_string());
    }
    if let Some(gid) = non_empty_str(node.pointer("/attributes/playParams/globalId")) {
        keys.push(gid.to_string());
    }
    if let Some(cat_arr) = node
        .pointer("/relationships/catalog/data")
        .and_then(Value::as_array)
    {
        for cat in cat_arr {
            if let Some(cid) = non_empty_str(cat.get("id")) {
                keys.push(cid.to_string());
            }
        }
    }
    keys
}

/// 合并并去重入库 `made-for-you` 与 `/v1/me/recommendations` 个人专属歌单（同时按 `id`/`catalogId`/`globalId` 与规范化歌单名去重）。
pub fn merge_and_dedup_made_for_you_playlists(
    lib_json: Option<&Value>,
    rec_json: Option<&Value>,
) -> Vec<CatalogCollectionSummary> {
    let mut out = Vec::new();
    let mut seen_keys = HashSet::new();
    let mut seen_names = HashSet::new();

    if let Some(lib_v) = lib_json
        && let Some(data_arr) = lib_v.get("data").and_then(Value::as_array)
    {
        for raw in data_arr {
            let node = resolve_map_node(lib_v, raw);
            if let Some(summary) = parse_library_collection_summary_node(
                lib_v,
                node,
                CatalogCollectionKind::Playlist,
                "Made For You",
            ) {
                let norm_name = normalize_playlist_dedup_name(&summary.name);
                let mut keys = collect_playlist_dedup_keys(node);
                if !keys.iter().any(|k| k == &summary.id) {
                    keys.push(summary.id.clone());
                }
                let already_seen = keys.iter().any(|k| seen_keys.contains(k))
                    || (!norm_name.is_empty() && seen_names.contains(&norm_name));
                if !already_seen {
                    for k in keys {
                        seen_keys.insert(k);
                    }
                    if !norm_name.is_empty() {
                        seen_names.insert(norm_name);
                    }
                    out.push(summary);
                }
            }
        }
    }

    if let Some(rec_v) = rec_json {
        let mut rec_nodes: Vec<&Value> = Vec::new();
        if let Some(data_arr) = rec_v.get("data").and_then(Value::as_array) {
            for raw in data_arr {
                let shelf = resolve_map_node(rec_v, raw);
                if let Some(contents) = shelf
                    .pointer("/relationships/contents/data")
                    .and_then(Value::as_array)
                {
                    for entry in contents {
                        let resolved = resolve_map_node(rec_v, entry);
                        if resolved.get("type").and_then(Value::as_str) == Some("playlists") {
                            rec_nodes.push(resolved);
                        }
                    }
                }
            }
        }
        if let Some(pl_map) = rec_v
            .pointer("/resources/playlists")
            .and_then(Value::as_object)
        {
            let mut keys: Vec<&String> = pl_map.keys().collect();
            keys.sort();
            for k in keys {
                if let Some(node) = pl_map.get(k) {
                    rec_nodes.push(node);
                }
            }
        }

        for node in rec_nodes {
            let Some(id) = non_empty_str(node.get("id")) else {
                continue;
            };
            let ptype = non_empty_str(node.pointer("/attributes/playlistType")).unwrap_or("");
            if ptype != "personal-mix" && !id.starts_with("pl.pm-") {
                continue;
            }
            let Some(mut summary) = parse_collection_summary(node, CatalogCollectionKind::Playlist)
            else {
                continue;
            };
            if let Some(art) = extract_item_artwork_url(rec_v, node, 600) {
                summary.artwork_url = Some(art);
            }
            let norm_name = normalize_playlist_dedup_name(&summary.name);
            let mut keys = collect_playlist_dedup_keys(node);
            if !keys.iter().any(|k| k == &summary.id) {
                keys.push(summary.id.clone());
            }
            let already_seen = keys.iter().any(|k| seen_keys.contains(k))
                || (!norm_name.is_empty() && seen_names.contains(&norm_name));
            if already_seen {
                continue;
            }
            for k in keys {
                seen_keys.insert(k);
            }
            if !norm_name.is_empty() {
                seen_names.insert(norm_name);
            }
            out.push(summary);
        }
    }

    out
}

/// 从 `/v1/me/recommendations` 中提取个人专属混音歌单（`playlistType == "personal-mix"` 或 `pl.pm-*`）。
pub fn extract_made_for_you_from_recommendations(v: &Value) -> Vec<CatalogCollectionSummary> {
    merge_and_dedup_made_for_you_playlists(None, Some(v))
}

fn editorial_node_title(attrs: &Value) -> Option<String> {
    attrs
        .get("title")
        .or_else(|| attrs.get("name"))
        .or_else(|| attrs.pointer("/editorialNotes/name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn collect_editorial_items_into(
    root: &Value,
    elem_node: &Value,
    radio_page: bool,
    hero_mode: HeroArtMode,
    seen_item_ids: &mut HashSet<String>,
    items: &mut Vec<DiscoveryItem>,
) {
    if radio_page {
        items.extend(
            radio_discovery::links(elem_node, hero_mode == HeroArtMode::WideHero)
                .filter(|item| seen_item_ids.insert(item.id.clone())),
        );
    }
    let badge = elem_node
        .pointer("/attributes/designBadge")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(contents) = elem_node
        .pointer("/relationships/contents/data")
        .and_then(Value::as_array)
    {
        for entry in contents {
            if let Some(mut item) = parse_discovery_item(root, entry, radio_page, hero_mode)
                && seen_item_ids.insert(item.id.clone())
            {
                if radio_page {
                    if let Some(tag) = non_empty_str(elem_node.pointer("/attributes/designTag")) {
                        item.subtitle = tag.to_owned();
                    }
                    if hero_mode == HeroArtMode::WideHero {
                        item.badge = badge.map(str::to_owned);
                        if !item.has_wide_artwork
                            && let Some(url) = wide_artwork_url(elem_node.get("attributes"), None)
                        {
                            item.artwork_url = Some(url);
                            item.has_wide_artwork = true;
                        }
                    } else if matches!(
                        item.kind,
                        DiscoveryItemKind::Browse(_) | DiscoveryItemKind::RadioLink(_)
                    ) && let Some(url) = radio_discovery::show_cover_url(
                        (contents.len() == 1).then_some(&elem_node["attributes"]),
                        &resolve_map_node(root, entry)["attributes"],
                    ) {
                        item.artwork_url = Some(url);
                        item.has_wide_artwork = true;
                    }
                } else if hero_mode == HeroArtMode::WideHero
                    && let Some(b) = badge
                {
                    item.subtitle = b.to_string();
                }
                items.push(item);
            }
        }
    }
}

fn collect_editorial_element(
    root: &Value,
    elem_id: &str,
    elem_node: &Value,
    radio_page: bool,
    seen_shelf_ids: &mut HashSet<String>,
    shelves: &mut Vec<DiscoveryShelf>,
) {
    if !seen_shelf_ids.insert(elem_id.to_string()) {
        return;
    }
    let Some(attrs) = elem_node.get("attributes") else {
        return;
    };
    let elem_kind = attrs
        .get("editorialElementKind")
        .and_then(Value::as_str)
        .unwrap_or("");
    let is_hero = matches!(elem_kind, "316" | "317" | "322");
    let hero_mode = if is_hero {
        HeroArtMode::WideHero
    } else {
        HeroArtMode::Standard
    };
    let mut items = Vec::new();
    let mut seen_item_ids = HashSet::new();
    collect_editorial_items_into(
        root,
        elem_node,
        radio_page,
        hero_mode,
        &mut seen_item_ids,
        &mut items,
    );

    // 仅当子元素为无标题容器或单卡轮播子项时聚合进当前父货架，避免生成多行“Featured”
    let mut sub_named_shelves = Vec::new();
    if let Some(sub_children) = elem_node
        .pointer("/relationships/children/data")
        .and_then(Value::as_array)
    {
        for sub_ref in sub_children {
            let sub = resolve_map_node(root, sub_ref);
            let sid = sub
                .get("id")
                .or_else(|| sub_ref.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if sid.is_empty() {
                continue;
            }
            let sub_attrs = sub.get("attributes");
            let sub_title = sub_attrs.and_then(editorial_node_title);
            let sub_content_count = sub
                .pointer("/relationships/contents/data")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let merge_into_parent = is_hero || sub_title.is_none() || sub_content_count <= 1;
            if merge_into_parent {
                seen_shelf_ids.insert(sid.to_string());
                collect_editorial_items_into(
                    root,
                    sub,
                    radio_page,
                    hero_mode,
                    &mut seen_item_ids,
                    &mut items,
                );
            } else {
                sub_named_shelves.push((sid.to_string(), sub));
            }
        }
    }

    if !items.is_empty() {
        let title = editorial_node_title(attrs).unwrap_or_else(|| {
            if radio_page
                && items
                    .iter()
                    .all(|item| item.kind == DiscoveryItemKind::LiveStation)
            {
                "Live Radio".to_string()
            } else {
                "Featured".to_string()
            }
        });
        shelves.push(DiscoveryShelf {
            id: elem_id.to_string(),
            title,
            is_hero,
            is_wide_hero: is_hero,
            items,
        });
    }

    for (sid, sub) in sub_named_shelves {
        collect_editorial_element(root, &sid, sub, radio_page, seen_shelf_ids, shelves);
    }
}

/// 解析 `/v1/editorial/{sf}/groupings?...&format[resources]=map` 货架列表（父级容器聚合同组单卡，剔除空/全视频货架，并对顶部 Hero 与后续同名条目去重）。
pub fn parse_editorial_groupings_map_json(v: &Value, radio_page: bool) -> Vec<DiscoveryShelf> {
    let mut shelves = Vec::new();
    let mut seen_shelf_ids = HashSet::new();

    // 1. 按 groupings -> tabs -> children 的官方拓扑序遍历并聚合子项
    if let Some(data_arr) = v.get("data").and_then(Value::as_array) {
        for raw_grp in data_arr {
            let grp = resolve_map_node(v, raw_grp);
            if let Some(tabs) = grp
                .pointer("/relationships/tabs/data")
                .and_then(Value::as_array)
            {
                for tab_ref in tabs {
                    let tab = resolve_map_node(v, tab_ref);
                    if let Some(children) = tab
                        .pointer("/relationships/children/data")
                        .and_then(Value::as_array)
                    {
                        for child_ref in children {
                            let child = resolve_map_node(v, child_ref);
                            let cid = child
                                .get("id")
                                .or_else(|| child_ref.get("id"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if !cid.is_empty() {
                                collect_editorial_element(
                                    v,
                                    cid,
                                    child,
                                    radio_page,
                                    &mut seen_shelf_ids,
                                    &mut shelves,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. 兜底扫描其余 editorial-elements（支持无 tabs 精简响应用例）
    if shelves.is_empty()
        && let Some(elems) = v
            .pointer("/resources/editorial-elements")
            .and_then(Value::as_object)
    {
        let mut keys: Vec<&String> = elems.keys().collect();
        keys.sort();
        for key in keys {
            if let Some(node) = elems.get(key) {
                collect_editorial_element(
                    v,
                    key,
                    node,
                    radio_page,
                    &mut seen_shelf_ids,
                    &mut shelves,
                );
            }
        }
    }

    // 3. 若顶部宽版 Hero 中的条目与下方具名货架（如「2026 热门歌曲」）重复且剔除后仍有独有编辑精选，则剥离重复条目
    if !radio_page && shelves.len() >= 2 && shelves[0].is_wide_hero {
        let later_ids: HashSet<String> = shelves[1..]
            .iter()
            .flat_map(|s| s.items.iter().map(|it| it.id.clone()))
            .collect();
        if shelves[0]
            .items
            .iter()
            .any(|it| !later_ids.contains(&it.id))
        {
            shelves[0].items.retain(|it| !later_ids.contains(&it.id));
        }
    }

    shelves
}

/// 整理并去重官方 `Radio` 编辑推荐电台货架（如「热门电台」「风格电台」）。
pub fn dedup_editorial_radio_shelves(editorial_shelves: Vec<DiscoveryShelf>) -> RadioPageData {
    let mut shelves = Vec::new();
    let mut seen_shelf_ids = HashSet::new();
    for shelf in editorial_shelves {
        if !seen_shelf_ids.insert(shelf.id.clone()) {
            continue;
        }
        let mut seen_items = HashSet::new();
        let items: Vec<DiscoveryItem> = shelf
            .items
            .into_iter()
            .filter(|it| seen_items.insert(it.id.clone()))
            .collect();
        if !items.is_empty() {
            shelves.push(DiscoveryShelf { items, ..shelf });
        }
    }
    RadioPageData {
        shelves,
        ..Default::default()
    }
}

/// 解析 `/v1/me/recent/played` 最近播放条目（自动过滤视频与电台回放）。
pub fn parse_recent_played_items_json(v: &Value) -> Vec<DiscoveryItem> {
    v.get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|raw| parse_discovery_item(v, raw, false, HeroArtMode::Standard))
                .collect()
        })
        .unwrap_or_default()
}

/// 解析 `/v1/me/recent/radio-stations` 最近直播与点播电台。
pub fn parse_recent_radio_stations_json(v: &Value) -> Vec<DiscoveryItem> {
    v.get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|raw| parse_discovery_item(v, raw, false, HeroArtMode::Standard))
                .filter(|item| {
                    matches!(
                        item.kind,
                        DiscoveryItemKind::LiveStation | DiscoveryItemKind::Station
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_library_collection_json(
    v: &Value,
    kind: CatalogCollectionKind,
    fallback_id: &str,
) -> Result<CatalogCollection, AmpError> {
    let item = v
        .pointer("/data/0")
        .map(|item| resolve_map_node(v, item))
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
    let description = extract_collection_description(attrs).or_else(|| {
        item.pointer("/relationships/catalog/data/0")
            .map(|node| resolve_map_node(v, node))
            .and_then(|node| node.get("attributes"))
            .and_then(extract_collection_description)
    });
    let tracks: Vec<CatalogSong> = item
        .pointer("/relationships/tracks/data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|node| parse_library_song_node(v, resolve_map_node(v, node)).ok())
                .collect()
        })
        .unwrap_or_default();
    let artwork_url = extract_item_artwork_url(v, item, 600)
        .or_else(|| tracks.first().and_then(|t| t.artwork_url.clone()));

    Ok(CatalogCollection {
        id,
        kind,
        name,
        subtitle,
        description,
        artwork_url,
        album: (kind == CatalogCollectionKind::Album).then(|| parse_album_detail(v, item, true)),
        tracks,
        can_edit: attrs.get("canEdit").and_then(Value::as_bool),
        can_delete: attrs.get("canDelete").and_then(Value::as_bool),
        catalog_id: collection_public_catalog_id(item, attrs),
        is_favorite_songs: kind == CatalogCollectionKind::Playlist
            && detect_favorite_songs_playlist(item),
    })
}

#[derive(Debug, Clone)]
struct MediaGroupInfo {
    group_id: String,
    name: String,
    channels_raw: Option<String>,
    channels: u16,
    sample_rate_hz: Option<u32>,
    bit_depth: Option<u8>,
}

fn resolve_m3u8_uri(base: Option<&url::Url>, raw_uri: &str) -> String {
    match base {
        Some(b) => b
            .join(raw_uri)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| raw_uri.to_string()),
        None => raw_uri.to_string(),
    }
}

fn is_downmix_or_binaural(group_lower: &str, channels_upper: &str) -> bool {
    group_lower.contains("downmix")
        || group_lower.contains("binaural")
        || channels_upper.contains("DOWNMIX")
        || channels_upper.contains("BINAURAL")
}

fn classify_hls_audio_variant(
    group_id: &str,
    codecs: Option<&str>,
    channels_raw: Option<&str>,
    explicit_sr: Option<u32>,
    explicit_bd: Option<u8>,
    bandwidth: Option<u64>,
    alac_re: &Regex,
) -> (AudioCodecKind, u32, u8) {
    let group_lower = group_id.to_ascii_lowercase();
    let codecs_lower = codecs.unwrap_or("").to_ascii_lowercase();
    let channels_upper = channels_raw.unwrap_or("").to_ascii_uppercase();

    // 1. Atmos 严格隔离（优先级高于其他判断）
    if codecs_lower.contains("ec-3")
        || codecs_lower.contains("ac-3")
        || codecs_lower.contains("ac-4")
        || group_lower.contains("atmos")
        || group_lower.contains("ec-3")
        || channels_upper.contains("JOC")
    {
        return (
            AudioCodecKind::AtmosEac3,
            explicit_sr.unwrap_or(48_000),
            explicit_bd.unwrap_or(24),
        );
    }

    // 2. ALAC 无损/Hi-Res
    if codecs_lower.contains("alac") || group_lower.contains("alac") {
        let caps = alac_re.captures(&group_lower);
        let parsed_sr = caps
            .as_ref()
            .and_then(|c| c.get(1))
            .map(|m| map_apple_rate_token(m.as_str()));
        let parsed_bd = caps
            .as_ref()
            .and_then(|c| c.get(2))
            .and_then(|m| m.as_str().parse::<u8>().ok());
        return (
            AudioCodecKind::Alac,
            explicit_sr.or(parsed_sr).unwrap_or(44_100),
            explicit_bd.or(parsed_bd).unwrap_or(16),
        );
    }

    // 3. 标准立体声 AAC 256 回退（排除 downmix / binaural 衍生轨）
    if !is_downmix_or_binaural(&group_lower, &channels_upper)
        && (group_lower.contains("audio-stereo-256")
            || group_lower.contains("aac")
            || (codecs_lower.contains("mp4a.40.2") && bandwidth.is_some_and(|b| b >= 200_000)))
    {
        return (
            AudioCodecKind::Aac256,
            explicit_sr.unwrap_or(44_100),
            explicit_bd.unwrap_or(16),
        );
    }

    (
        AudioCodecKind::Unknown,
        explicit_sr.unwrap_or(44_100),
        explicit_bd.unwrap_or(16),
    )
}

/// 解析 Apple Music Enhanced HLS Master Playlist 中的 `AUDIO` 变体列表。
/// 支持 `#EXT-X-MEDIA` 直带 `URI` 以及 Apple Music 真实格式（`#EXT-X-MEDIA` 无 `URI` + `#EXT-X-STREAM-INF` 后接相对 `.m3u8`）。
pub fn parse_enhanced_hls_master(m3u8: &str, base_url: &str) -> Vec<HlsAudioVariant> {
    let base = url::Url::parse(base_url).ok();
    let alac_re =
        Regex::new(r"audio-alac-(?:stereo-)?(\d+(?:\.\d+)?)-(16|20|24|32)").expect("valid regex");
    let mut media_by_group: HashMap<String, MediaGroupInfo> = HashMap::new();
    let mut variants = Vec::new();
    let mut seen_uris: HashSet<String> = HashSet::new();

    // Pass 1: 收集 #EXT-X-MEDIA:TYPE=AUDIO 元数据，并直接收录自带 URI 的条目
    for line in m3u8.lines() {
        let trimmed = line.trim();
        let Some(attrs_str) = trimmed.strip_prefix("#EXT-X-MEDIA:") else {
            continue;
        };
        let attrs = parse_m3u8_attr_list(attrs_str);
        if attr_value(&attrs, "TYPE") != Some("AUDIO") {
            continue;
        }
        let group_id = attr_value(&attrs, "GROUP-ID").unwrap_or("").to_string();
        let name = attr_value(&attrs, "NAME").unwrap_or("").to_string();
        let channels_raw = attr_value(&attrs, "CHANNELS").map(ToString::to_string);
        let channels = channels_raw
            .as_deref()
            .and_then(|c| c.split('/').next())
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(2);
        let explicit_sr = attr_value(&attrs, "SAMPLE-RATE").and_then(|s| s.parse::<u32>().ok());
        let explicit_bd = attr_value(&attrs, "BIT-DEPTH").and_then(|s| s.parse::<u8>().ok());

        let info = MediaGroupInfo {
            group_id: group_id.clone(),
            name: name.clone(),
            channels_raw: channels_raw.clone(),
            channels,
            sample_rate_hz: explicit_sr,
            bit_depth: explicit_bd,
        };
        if !group_id.is_empty() {
            media_by_group.insert(group_id.clone(), info);
        }

        if let Some(raw_uri) = attr_value(&attrs, "URI").filter(|u| !u.trim().is_empty()) {
            let uri = resolve_m3u8_uri(base.as_ref(), raw_uri.trim());
            let (codec_kind, sample_rate_hz, bit_depth) = classify_hls_audio_variant(
                &group_id,
                attr_value(&attrs, "CODECS"),
                channels_raw.as_deref(),
                explicit_sr,
                explicit_bd,
                None,
                &alac_re,
            );
            seen_uris.insert(uri.clone());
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
    }

    // Pass 2: 解析 #EXT-X-STREAM-INF 及其紧随其后的播放列表 URI 行
    let mut pending_stream_inf: Option<Vec<(String, String)>> = None;
    for line in m3u8.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(attrs_str) = trimmed.strip_prefix("#EXT-X-STREAM-INF:") {
            pending_stream_inf = Some(parse_m3u8_attr_list(attrs_str));
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        let Some(attrs) = pending_stream_inf.take() else {
            continue;
        };

        let uri = resolve_m3u8_uri(base.as_ref(), trimmed);
        if !seen_uris.insert(uri.clone()) {
            continue;
        }

        let audio_group = attr_value(&attrs, "AUDIO").unwrap_or("");
        let media = media_by_group.get(audio_group);
        let group_id = media
            .map(|m| m.group_id.clone())
            .unwrap_or_else(|| audio_group.to_string());
        let name = media.map(|m| m.name.clone()).unwrap_or_default();
        let channels = media.map(|m| m.channels).unwrap_or(2);
        let channels_raw = media.and_then(|m| m.channels_raw.as_deref());
        let explicit_sr = media
            .and_then(|m| m.sample_rate_hz)
            .or_else(|| attr_value(&attrs, "SAMPLE-RATE").and_then(|s| s.parse::<u32>().ok()));
        let explicit_bd = media
            .and_then(|m| m.bit_depth)
            .or_else(|| attr_value(&attrs, "BIT-DEPTH").and_then(|s| s.parse::<u8>().ok()));
        let codecs = attr_value(&attrs, "CODECS");
        let bandwidth = attr_value(&attrs, "AVERAGE-BANDWIDTH")
            .or_else(|| attr_value(&attrs, "BANDWIDTH"))
            .and_then(|b| b.parse::<u64>().ok());

        let (codec_kind, sample_rate_hz, bit_depth) = classify_hls_audio_variant(
            &group_id,
            codecs,
            channels_raw,
            explicit_sr,
            explicit_bd,
            bandwidth,
            &alac_re,
        );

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
/// - 无 ALAC 的旧曲目显式回退 Enhanced HLS **AAC 256 kbps**（优先普通立体声而非 downmix/binaural）；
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
        .find(|v| {
            v.codec_kind == AudioCodecKind::Aac256
                && !is_downmix_or_binaural(&v.group_id.to_ascii_lowercase(), "")
        })
        .or_else(|| {
            variants
                .iter()
                .find(|v| v.codec_kind == AudioCodecKind::Aac256)
        })
}

/// 按用户选定的 `AudioQualityPriority` 选择最佳 HLS 音频变体。
pub fn select_best_audio_variant_for_priority(
    variants: &[HlsAudioVariant],
    priority: am_core::AudioQualityPriority,
) -> Option<&HlsAudioVariant> {
    match priority {
        am_core::AudioQualityPriority::HiResLossless => select_best_pcm_variant(variants, true),
        am_core::AudioQualityPriority::Lossless48k => select_best_pcm_variant(variants, false),
        am_core::AudioQualityPriority::DolbyAtmos => {
            select_best_audio_variant(variants, true, true)
        }
        am_core::AudioQualityPriority::HighQualityAac => variants
            .iter()
            .find(|v| {
                v.codec_kind == AudioCodecKind::Aac256
                    && !is_downmix_or_binaural(&v.group_id.to_ascii_lowercase(), "")
            })
            .or_else(|| {
                variants
                    .iter()
                    .find(|v| v.codec_kind == AudioCodecKind::Aac256)
            })
            .or_else(|| select_best_pcm_variant(variants, false)),
    }
}

/// M3 音轨选择器：
/// - `allow_atmos == false` 时严格委托给 `select_best_pcm_variant`（零行为回归）；
/// - `allow_atmos == true` 时优先匹配 `AudioCodecKind::AtmosEac3`（优先多声道 / 高码率），无 Atmos 时回退 PCM/AAC。
pub fn select_best_audio_variant(
    variants: &[HlsAudioVariant],
    prefer_hires: bool,
    allow_atmos: bool,
) -> Option<&HlsAudioVariant> {
    if allow_atmos
        && let Some(atmos) = variants
            .iter()
            .filter(|v| v.codec_kind == AudioCodecKind::AtmosEac3)
            .max_by_key(|v| (v.channels, v.sample_rate_hz))
    {
        return Some(atmos);
    }
    select_best_pcm_variant(variants, prefer_hires)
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
         1. 在外部通过 Docker/Podman 本地构建并启动 `glomatico/wrapper-v2` (1.0.1+)，仅映射回环端口 `-p 127.0.0.1:8080:8080`；\n\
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

fn map_apple_rate_token(tok: &str) -> u32 {
    match tok {
        "44" | "44.1" | "44100" => 44_100,
        "48" | "48000" => 48_000,
        "88" | "88.2" | "88200" => 88_200,
        "96" | "96000" => 96_000,
        "176" | "176.4" | "176400" => 176_400,
        "192" | "192000" => 192_000,
        other => other
            .parse::<f64>()
            .map(|val| {
                if val >= 8_000.0 {
                    val.round() as u32
                } else {
                    (val * 1_000.0).round() as u32
                }
            })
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

    #[tokio::test]
    async fn playlist_write_locks_serialize_same_id_without_blocking_other_playlists() {
        let locks = PlaylistWriteLocks::default();
        let first = locks.lock("p.shared").await;
        let mut same_playlist = std::pin::pin!(locks.lock(" p.shared "));
        assert!(futures_util::poll!(same_playlist.as_mut()).is_pending());

        let mut other_playlist = std::pin::pin!(locks.lock("p.other"));
        let std::task::Poll::Ready(other) = futures_util::poll!(other_playlist.as_mut()) else {
            panic!("another playlist must have an independent write lock");
        };
        drop(first);
        let std::task::Poll::Ready(second) = futures_util::poll!(same_playlist.as_mut()) else {
            panic!("the next write must resume after its predecessor finishes");
        };
        drop((second, other));
        assert!(
            locks
                .locks
                .lock()
                .values()
                .all(|lock| lock.upgrade().is_none())
        );
    }

    #[tokio::test]
    async fn playlist_write_locks_release_cancelled_waiters_and_prune_completed_keys() {
        let locks = PlaylistWriteLocks::default();
        let first = locks.lock("p.cancelled").await;
        let mut waiter = Box::pin(locks.lock("p.cancelled"));
        assert!(futures_util::poll!(waiter.as_mut()).is_pending());
        assert_eq!(locks.locks.lock()["p.cancelled"].strong_count(), 2);
        drop(waiter);
        assert_eq!(locks.locks.lock()["p.cancelled"].strong_count(), 1);
        drop(first);

        let next = locks.lock("p.next").await;
        let keys = locks.locks.lock();
        assert_eq!(keys.len(), 1);
        assert!(keys.contains_key("p.next"));
        drop(keys);
        drop(next);
    }

    #[test]
    fn playlist_write_guards_and_catalog_permissions_are_explicit() {
        let read_only: Value = serde_json::json!({
            "id": "p.subscribed",
            "type": "library-playlists",
            "attributes": {"name":"Subscribed", "canEdit":false, "canDelete":true,
                "playParams":{"globalId":"pl.public"}}
        });
        assert!(!detect_favorite_songs_playlist(&read_only));
        assert_eq!(
            read_only
                .pointer("/attributes/canEdit")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            read_only
                .pointer("/attributes/canDelete")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            collection_public_catalog_id(&read_only, &read_only["attributes"]).as_deref(),
            Some("pl.public")
        );

        let favorites: Value = serde_json::json!({
            "id":"p.favorite", "type":"library-playlists",
            "attributes":{"name":"Favorite Songs", "canEdit":false,"canDelete":false,"hasCatalog":true}
        });
        assert!(detect_favorite_songs_playlist(&favorites));
    }

    #[tokio::test]
    async fn playlist_writes_match_verified_contracts_and_remove_duplicate_by_position() {
        use crate::auth::{AuthError, DeveloperTokenProvider, SecretString};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct TestSecretStore;
        impl SecretStorage for TestSecretStore {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(Some(SecretString::new("test-user-token")))
            }
            async fn save_media_user_token(&self, _: &SecretString) -> Result<(), AuthError> {
                unreachable!("test never refreshes media-user-token")
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                unreachable!("test never deletes media-user-token")
            }
        }

        async fn request(socket: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
            let mut bytes = Vec::new();
            while !bytes.windows(4).any(|part| part == b"\r\n\r\n") {
                bytes.push(socket.read_u8().await.unwrap());
            }
            let header_end = bytes
                .windows(4)
                .position(|part| part == b"\r\n\r\n")
                .unwrap()
                + 4;
            let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while bytes.len() < header_end + length {
                bytes.push(socket.read_u8().await.unwrap());
            }
            let mut request_line = headers.lines().next().unwrap().split_ascii_whitespace();
            let method = request_line.next().unwrap();
            let target = request_line.next().unwrap();
            (format!("{method} {target}"), bytes[header_end..].to_vec())
        }

        async fn respond(socket: &mut tokio::net::TcpStream, status: &str, body: &str) {
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server_base_url = base_url.clone();
        let server = tokio::spawn(async move {
            let permission_edit = r#"{"data":[{"id":"p.probe","type":"library-playlists","attributes":{"canEdit":true,"canDelete":true,"hasCatalog":false}}]}"#;
            for step in 0..9 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (target, body) = request(&mut socket).await;
                let (method, path) = target.split_once(' ').unwrap_or(("", ""));
                let path = if path.is_empty() {
                    target.as_str()
                } else {
                    path
                };
                match step {
                    0 => {
                        assert_eq!(method, "GET");
                        assert!(
                            path.starts_with("/v1/me/library/playlists/p.probe?include=catalog")
                        );
                        respond(&mut socket, "200 OK", permission_edit).await;
                    }
                    1 => {
                        assert_eq!(method, "PATCH");
                        let url = url::Url::parse(&format!("{server_base_url}{path}")).unwrap();
                        assert_eq!(url.path(), "/v1/me/library/playlists/p.probe");
                        let query: HashMap<_, _> = url.query_pairs().collect();
                        assert!(query.contains_key("l"));
                        assert_eq!(query["platform"], "web");
                        assert_eq!(query["format[resources]"], "map");
                        let payload: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(
                            payload.pointer("/attributes/name").and_then(Value::as_str),
                            Some("Renamed")
                        );
                        assert_eq!(
                            payload
                                .pointer("/attributes/description")
                                .and_then(Value::as_str),
                            Some("Updated description")
                        );
                        respond(&mut socket, "204 No Content", "").await;
                    }
                    2 => {
                        assert_eq!(method, "GET");
                        assert!(
                            path.starts_with("/v1/me/library/playlists/p.probe?include=catalog")
                        );
                        respond(&mut socket, "200 OK", permission_edit).await;
                    }
                    3 => {
                        assert_eq!(method, "GET");
                        assert!(path.starts_with(
                            "/v1/me/library/playlists/p.probe?include=tracks,catalog"
                        ));
                        let payload = serde_json::json!({
                            "data":[{"id":"p.probe","type":"library-playlists","attributes":{"canEdit":true,"canDelete":true,"trackCount":2},
                                "relationships":{"tracks":{"data":[
                                    {"id":"i.first","type":"library-songs"},
                                    {"id":"i.second","type":"library-songs"}
                                ]}}}],
                            "resources":{"library-songs":{
                                "i.first":{"id":"i.first","type":"library-songs","attributes":{"playParams":{"catalogId":"42"}}},
                                "i.second":{"id":"i.second","type":"library-songs","attributes":{"playParams":{"catalogId":"42"}}}
                            }}
                        }).to_string();
                        respond(&mut socket, "200 OK", &payload).await;
                    }
                    4 => {
                        assert_eq!(method, "PUT");
                        let url = url::Url::parse(&format!("{server_base_url}{path}")).unwrap();
                        assert_eq!(url.path(), "/v1/me/library/playlists/p.probe/tracks");
                        let query: HashMap<_, _> = url.query_pairs().collect();
                        assert_eq!(query["platform"], "web");
                        assert_eq!(query["format[resources]"], "map");
                        let payload: Value = serde_json::from_slice(&body).unwrap();
                        let remaining = payload.pointer("/data").and_then(Value::as_array).unwrap();
                        assert_eq!(remaining.len(), 1);
                        assert_eq!(remaining[0]["id"], "i.first");
                        assert_eq!(remaining[0]["type"], "library-songs");
                        respond(&mut socket, "204 No Content", "").await;
                    }
                    5 => {
                        assert_eq!(method, "GET");
                        respond(&mut socket, "200 OK", permission_edit).await;
                    }
                    6 => {
                        assert_eq!(method, "DELETE");
                        assert_eq!(path, "/v1/me/library/playlists/p.probe");
                        respond(&mut socket, "204 No Content", "").await;
                    }
                    7 => {
                        assert_eq!(method, "POST");
                        let url = url::Url::parse(&format!("{server_base_url}{path}")).unwrap();
                        assert_eq!(url.path(), "/v1/me/library/playlists");
                        let payload: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(
                            payload
                                .pointer("/attributes/isPublic")
                                .and_then(Value::as_bool),
                            Some(false)
                        );
                        assert_eq!(
                            payload
                                .pointer("/relationships/tracks/data/0/id")
                                .and_then(Value::as_str),
                            Some("101")
                        );
                        assert_eq!(
                            payload
                                .pointer("/relationships/tracks/data/0/type")
                                .and_then(Value::as_str),
                            Some("songs")
                        );
                        assert_eq!(
                            payload
                                .pointer("/relationships/tracks/data/1/id")
                                .and_then(Value::as_str),
                            Some("i.202")
                        );
                        assert_eq!(
                            payload
                                .pointer("/relationships/tracks/data/1/type")
                                .and_then(Value::as_str),
                            Some("library-songs")
                        );
                        respond(
                            &mut socket,
                            "201 Created",
                            r#"{"data":[{"id":"p.created","type":"library-playlists"}]}"#,
                        )
                        .await;
                    }
                    8 => {
                        assert_eq!(method, "GET");
                        assert_eq!(path, "/v1/me/library/playlists/p.readonly?include=catalog");
                        respond(
                            &mut socket,
                            "200 OK",
                            r#"{"data":[{"id":"p.readonly","type":"library-playlists","attributes":{"canEdit":false,"canDelete":true}}]}"#,
                        )
                        .await;
                    }
                    _ => unreachable!(),
                }
            }
        });

        let http = default_http_client().unwrap();
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            &base_url,
            Some("test.dev.jwt".into()),
            None,
        ));
        let auth = Arc::new(AuthSessionManager::new(dev, Arc::new(TestSecretStore)));
        let amp = AmpClient::with_base_url(http, auth, base_url);

        let edit_guard = amp.playlist_write_locks.lock("p.probe").await;
        let mut edit =
            Box::pin(amp.edit_library_playlist("p.probe", "Renamed", "Updated description"));
        assert!(futures_util::poll!(edit.as_mut()).is_pending());
        drop(edit_guard);
        edit.await.unwrap();
        let remove_guard = amp.playlist_write_locks.lock("p.probe").await;
        let mut remove = Box::pin(amp.remove_track_from_library_playlist_at("p.probe", 1, "42"));
        assert!(futures_util::poll!(remove.as_mut()).is_pending());
        drop(remove_guard);
        remove.await.unwrap();
        amp.delete_library_playlist("p.probe").await.unwrap();
        let created = amp
            .create_library_playlist_with_tracks(
                "Created",
                "Description",
                &["101".into(), "i.202".into()],
            )
            .await
            .unwrap();
        assert_eq!(created, "p.created");
        assert!(matches!(
            amp.add_song_to_playlist("p.readonly", "i.song").await,
            Err(AmpError::PermissionDenied(_))
        ));
        assert!(
            amp.playlist_write_locks
                .locks
                .lock()
                .values()
                .all(|lock| lock.upgrade().is_none())
        );
        server.await.unwrap();
    }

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

        // M3 select_best_audio_variant：开启 allow_atmos 选 Atmos，关闭严格走 PCM
        let atmos = select_best_audio_variant(&vars, true, true).expect("atmos enabled");
        assert_eq!(atmos.codec_kind, AudioCodecKind::AtmosEac3);
        let pcm_only = select_best_audio_variant(&vars, true, false).expect("atmos disabled");
        assert_eq!(pcm_only.codec_kind, AudioCodecKind::Alac);
        assert_eq!(pcm_only.sample_rate_hz, 192_000);
    }

    #[test]
    fn enhanced_hls_master_parses_stream_inf_variants_with_hz_rates_and_isolates_atmos_and_downmix()
    {
        // 脱敏自真实 Apple Music Enhanced HLS Master 格式：#EXT-X-MEDIA 无 URI，URI 跟随 #EXT-X-STREAM-INF
        let real_style_master = r#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-256-downmix",AUTOSELECT=YES,CHANNELS="2/-/DOWNMIX",NAME="songEnhanced"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-256-binaural",AUTOSELECT=YES,CHANNELS="2/-/BINAURAL",NAME="songEnhanced"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-256",AUTOSELECT=YES,CHANNELS="2",NAME="songEnhanced"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-atmos-2768",AUTOSELECT=YES,CHANNELS="16/JOC",NAME="songEnhanced"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-alac-stereo-44100-24",AUTOSELECT=YES,CHANNELS="2",NAME="songEnhanced",SAMPLE-RATE=44100,BIT-DEPTH=24
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-alac-stereo-48000-24",AUTOSELECT=YES,CHANNELS="2",NAME="songEnhanced",SAMPLE-RATE=48000,BIT-DEPTH=24
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-alac-stereo-96000-24",AUTOSELECT=YES,CHANNELS="2",NAME="songEnhanced",SAMPLE-RATE=96000,BIT-DEPTH=24
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-alac-stereo-192000-24",AUTOSELECT=YES,CHANNELS="2",NAME="songEnhanced",SAMPLE-RATE=192000,BIT-DEPTH=24
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-128",AUTOSELECT=YES,CHANNELS="2",NAME="songEnhanced"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-HE-stereo-64",AUTOSELECT=YES,CHANNELS="2",NAME="songEnhanced"

#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=254493,BANDWIDTH=269854,CODECS="mp4a.40.2",AUDIO="audio-stereo-256-downmix"
track_gr256_dm.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=255249,BANDWIDTH=270071,CODECS="mp4a.40.2",AUDIO="audio-stereo-256-binaural"
track_gr256_bm.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=260109,BANDWIDTH=268281,CODECS="mp4a.40.2",AUDIO="audio-stereo-256"
track_gr256.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=770156,BANDWIDTH=770845,CODECS="ec-3",AUDIO="audio-atmos-2768"
track_atmos.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=1666635,BANDWIDTH=1755680,CODECS="alac",AUDIO="audio-alac-stereo-44100-24"
track_alac_44.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=1798811,BANDWIDTH=1898818,CODECS="alac",AUDIO="audio-alac-stereo-48000-24"
track_alac_48.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=3200000,BANDWIDTH=3400000,CODECS="alac",AUDIO="audio-alac-stereo-96000-24"
track_alac_96.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=6100000,BANDWIDTH=6400000,CODECS="alac",AUDIO="audio-alac-stereo-192000-24"
track_alac_192.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=130531,BANDWIDTH=138867,CODECS="mp4a.40.2",AUDIO="audio-stereo-128"
track_gr128.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=69394,BANDWIDTH=76551,CODECS="mp4a.40.5",AUDIO="audio-HE-stereo-64"
track_gr64.m3u8
"#;

        let vars =
            parse_enhanced_hls_master(real_style_master, "https://cdn.example.com/hls/master.m3u8");
        assert_eq!(vars.len(), 10);

        let alac_rates: Vec<u32> = vars
            .iter()
            .filter(|v| v.codec_kind == AudioCodecKind::Alac)
            .map(|v| v.sample_rate_hz)
            .collect();
        assert_eq!(alac_rates, vec![44_100, 48_000, 96_000, 192_000]);

        let atmos = vars
            .iter()
            .find(|v| v.group_id == "audio-atmos-2768")
            .expect("atmos present");
        assert_eq!(atmos.codec_kind, AudioCodecKind::AtmosEac3);
        assert_eq!(atmos.channels, 16);

        let hires = select_best_pcm_variant(&vars, true).expect("hires");
        assert_eq!(hires.sample_rate_hz, 192_000);
        assert_eq!(hires.bit_depth, 24);
        assert_eq!(hires.uri, "https://cdn.example.com/hls/track_alac_192.m3u8");

        let standard = select_best_pcm_variant(&vars, false).expect("standard");
        assert_eq!(standard.sample_rate_hz, 48_000);
        assert_eq!(standard.bit_depth, 24);
        assert_eq!(
            standard.uri,
            "https://cdn.example.com/hls/track_alac_48.m3u8"
        );

        // 无 ALAC 的纯 AAC + Atmos 流：忽略 downmix/binaural 与 Atmos，准确选中纯立体声 256kbps AAC
        let aac_only = r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-256-downmix",AUTOSELECT=YES,CHANNELS="2/-/DOWNMIX",NAME="songEnhanced"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-256-binaural",AUTOSELECT=YES,CHANNELS="2/-/BINAURAL",NAME="songEnhanced"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-256",AUTOSELECT=YES,CHANNELS="2",NAME="songEnhanced"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-atmos-2768",AUTOSELECT=YES,CHANNELS="16/JOC",NAME="songEnhanced"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-stereo-128",AUTOSELECT=YES,CHANNELS="2",NAME="songEnhanced"

#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=254493,BANDWIDTH=269854,CODECS="mp4a.40.2",AUDIO="audio-stereo-256-downmix"
track_gr256_dm.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=255249,BANDWIDTH=270071,CODECS="mp4a.40.2",AUDIO="audio-stereo-256-binaural"
track_gr256_bm.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=260109,BANDWIDTH=268281,CODECS="mp4a.40.2",AUDIO="audio-stereo-256"
track_aac256.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=770156,BANDWIDTH=770845,CODECS="ec-3",AUDIO="audio-atmos-2768"
track_atmos.m3u8
#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=130531,BANDWIDTH=138867,CODECS="mp4a.40.2",AUDIO="audio-stereo-128"
track_gr128.m3u8
"#;
        let aac_vars =
            parse_enhanced_hls_master(aac_only, "https://cdn.example.com/hls/master.m3u8");
        let fallback = select_best_pcm_variant(&aac_vars, true).expect("aac fallback");
        assert_eq!(fallback.codec_kind, AudioCodecKind::Aac256);
        assert_eq!(fallback.group_id, "audio-stereo-256");
        assert_eq!(
            fallback.uri,
            "https://cdn.example.com/hls/track_aac256.m3u8"
        );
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
        let search =
            search::parse_search_results_json(&search_json, false, 0, 25).expect("search results");
        assert_eq!(search.songs.len(), 1);
        assert_eq!(
            search.songs[0].artwork_url.as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/thumb/600x600bb.jpg")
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
    fn library_song_uses_valid_catalog_id_even_when_lyrics_flag_is_false() {
        for invalid in [
            serde_json::json!("i.invalid"),
            serde_json::json!(""),
            serde_json::json!(null),
        ] {
            let item = serde_json::json!({
                "id":"i.song", "attributes":{"playParams":{"catalogId":invalid},"hasLyrics":false},
                "relationships":{"catalog":{"data":[{"type":"songs","id":6827121761_u64}]}}
            });
            assert_eq!(
                parse_library_song_node(&item, &item).unwrap().id,
                "6827121761"
            );
        }
    }

    #[test]
    fn lyrics_skip_empty_fields_and_resolve_map_references() {
        let payload = serde_json::json!({
            "data":[{"type":"lyrics","id":"1"}],
            "resources":{"lyrics":{"1":{"attributes":{"ttml":" ", "ttmlLocalizations":"<tt/>"}}}}
        });
        assert_eq!(parse_lyrics_ttml_json(&payload).as_deref(), Some("<tt/>"));
    }

    #[test]
    fn library_album_editorial_tile_uses_the_linked_catalog_cover() {
        // AMP can expose the same montage as staticDetailSquare through
        // library-albums.attributes.artwork, even at a square 1200×1200.
        let mut page = serde_json::json!({
            "data": [{"type":"library-albums", "id":"l.saved",
                "attributes":{"artwork":{"width":1200,"height":1200,
                    "url":"https://is1-ssl.mzstatic.com/image/thumb/Features125/v4/tile/{w}x{h}bb.jpg"}},
                "relationships":{"catalog":{"data":[{"type":"albums","id":"123"}]}}
            }],
            "resources":{"albums":{"123":{"attributes":{"artwork":{
                "width":3000,"height":3000,"url":"https://example.com/cover/{w}x{h}bb.jpg"
            }}}}}
        });
        let cover = |page: &Value| {
            parse_library_collections_page_json(page, CatalogCollectionKind::Album, 0, 10)
                .unwrap()
                .items
                .remove(0)
                .artwork_url
                .unwrap()
        };
        assert_eq!(cover(&page), "https://example.com/cover/600x600bb.jpg");
        page["resources"] = Value::Null;
        assert!(cover(&page).ends_with("/tile/600x600bb.jpg"));
    }

    #[test]
    fn square_cards_prefer_standard_library_and_catalog_art_over_editorial_frames() {
        let mut item = serde_json::json!({
            "id": "l.saved",
            "attributes": {
                "artwork": {"url": "https://example.com/local/{w}x{h}{c}.{f}"},
                "editorialArtwork": {
                    "staticDetailSquare": {"url": "https://example.com/frame/{w}x{h}{c}.{f}"}
                }
            },
            "relationships": {"catalog": {"data": [{"type": "albums", "id": "123"}]}}
        });
        let root = serde_json::json!({"resources": {"albums": {"123": {"attributes": {
            "artwork": {"url": "https://example.com/catalog/{w}x{h}{c}.{f}", "width": 3000, "height": 3000}
        }}}}});
        let album = parse_collection_summary(&item, CatalogCollectionKind::Album).unwrap();
        assert_eq!(
            album.artwork_url.as_deref(),
            Some("https://example.com/local/600x600bb.jpg")
        );
        assert_eq!(
            parse_song_node(&root, &item).unwrap().artwork_url,
            album.artwork_url
        );

        item["attributes"]["artwork"] = Value::Null;
        assert_eq!(
            extract_item_artwork_url(&root, &item, 320).as_deref(),
            Some("https://example.com/catalog/320x320bb.jpg")
        );
        item["attributes"]["artwork"] = serde_json::json!({
            "url": "https://example.com/banner/{w}x{h}{c}.{f}", "width": 4320, "height": 1080
        });
        assert_eq!(
            extract_item_artwork_url(&Value::Null, &item, 320).as_deref(),
            Some("https://example.com/frame/320x320bb.jpg")
        );
    }

    #[test]
    fn artist_hero_prefers_the_wide_preview_and_preserves_the_transparent_wordmark() {
        let mut payload = serde_json::json!({"data": [{"attributes": {
            "artwork": {"url": "https://example.com/avatar/{w}x{h}.jpg", "width": 600, "height": 600},
            "editorialArtwork": {
                "centeredFullscreenBackground": {"url": "https://example.com/hero.jpg", "width": 2040, "height": 1170, "focalPoint": {"y": 0.31}},
                "musicContentColorLogoTrimmed": {
                    "url": "https://example.com/logo/{w}x{h}{c}.{f}", "width": 3000, "height": 1605
                }
            },
            "editorialVideo": {
                "motionArtistWide16x9": {
                    "video": "wide",
                    "previewFrame": {
                        "url": "https://example.com/preview/{w}x{h}bb.jpg",
                        "width": 1920, "height": 1080, "focalPoint": {"y": 0.6}
                    }
                },
                "motionArtistSquare1x1": {"video": "square"}
            }
        }}]});
        let parse = |payload: &Value| parse_catalog_artist_detail_json(payload, "123").unwrap();
        let movie = parse(&payload);
        assert_eq!(
            movie.artwork_url.as_deref(),
            Some("https://example.com/preview/1440x810bb.jpg")
        );
        assert_eq!(
            movie.logo_url.as_deref(),
            Some("https://example.com/logo/720x385bb.png")
        );
        assert_eq!(movie.artwork_focal_y_permille, Some(600));
        assert_eq!(movie.motion_focal_y_permille, Some(600));
        assert!(!movie.avatar_only);
        payload["data"][0]["attributes"]["editorialVideo"]["motionArtistWide16x9"] = Value::Null;
        let still = parse(&payload);
        assert_eq!(
            still.artwork_url.as_deref(),
            Some("https://example.com/hero.jpg")
        );
        assert_eq!(still.motion_artwork_url, None);
        assert_eq!(still.artwork_focal_y_permille, Some(310));
        assert!(!still.avatar_only);
        payload["data"][0]["attributes"]["editorialArtwork"] = Value::Null;
        let avatar = parse(&payload);
        assert!(avatar.avatar_only);
        assert_eq!(avatar.logo_url, None);
        assert_eq!(
            avatar.artwork_url.as_deref(),
            Some("https://example.com/avatar/600x600.jpg")
        );
    }

    #[test]
    fn artist_hero_requires_an_explicit_background_or_gallery_crop() {
        let mut attrs = serde_json::json!({
            "artwork": {"url": "https://example.org/avatar/{w}x{h}.jpg", "width": 4320, "height": 1080},
            "hero": [{"content":[{"artwork":{
                "url":"https://example.org/face/{w}x{h}{c}.{f}", "recommendedCropCodes":["va","vn"]
            }}]}]
        });
        let parse = |attrs: &Value| {
            parse_catalog_artist_detail_json(
                &serde_json::json!({"data":[{"attributes":attrs}]}),
                "504189",
            )
            .unwrap()
        };
        for key in [
            "originalFlowcaseBrick",
            "storeFlowcase",
            "staticDetailHero",
            "subscriptionHero",
            "superHeroWide",
        ] {
            attrs["editorialArtwork"][key] = serde_json::json!({
                "url":"https://example.org/promo.jpg","width":1778,"height":600
            });
        }
        let avatar = parse(&attrs);
        assert!(avatar.avatar_only);
        assert_eq!(
            avatar.artwork_url.as_deref(),
            Some("https://example.org/face/600x600sr.jpg")
        );
        attrs["hero"][0]["content"][0]["artwork"]["recommendedCropCodes"] =
            serde_json::json!(["va", "vf"]);
        attrs["editorialArtwork"]["centeredFullscreenBackground"]["url"] = "bad".into();
        let cropped = parse(&attrs);
        assert!(!cropped.avatar_only);
        assert_eq!(cropped.motion_artwork_url, None);
        assert_eq!(
            cropped.artwork_url.as_deref(),
            Some("https://example.org/face/1440x810vf.jpg")
        );
        attrs["editorialArtwork"]["centeredFullscreenBackground"]["url"] =
            "https://example.org/wide/{w}x{h}{c}.{f}".into();
        let still = parse(&attrs);
        assert_eq!(
            still.artwork_url.as_deref(),
            Some("https://example.org/wide/1440x810sr.jpg")
        );
        attrs["editorialArtwork"] = Value::Null;
        attrs["hero"] = Value::Null;
        assert!(parse(&attrs).avatar_only);
        assert!(parse(&Value::Null).avatar_only);
    }

    #[test]
    fn artist_desktop_video_and_poster_share_the_first_available_variant() {
        let mut attrs = serde_json::json!({});
        let keys = [
            "motionArtistFullscreen16x9",
            "motionArtistWide16x9",
            "motionArtistSingular16x9",
        ];
        for key in keys {
            attrs["editorialVideo"][key] = serde_json::json!({
                "video":key, "previewFrame":{"url":format!("https://example.org/{key}/{{w}}x{{h}}{{c}}.jpg")}
            });
        }
        for key in keys {
            let artist = parse_catalog_artist_detail_json(
                &serde_json::json!({"data":[{"attributes":attrs}]}),
                "1",
            )
            .unwrap();
            assert_eq!(artist.motion_artwork_url.as_deref(), Some(key));
            assert_eq!(
                artist.artwork_url,
                Some(format!("https://example.org/{key}/1440x810sr.jpg"))
            );
            attrs["editorialVideo"][key]["video"] = " ".into();
        }
    }

    #[test]
    fn artist_video_uses_only_the_selected_preview_frame_focal_point() {
        let mut payload = serde_json::json!({"data": [{"attributes": {
            "artwork": {"url": "https://example.com/image.jpg", "focalPoint": {"y": 0.21}},
            "editorialVideo": {
                "motionArtistWide16x9": {"video": "wide", "previewFrame": {"height": 900}},
                "motionArtistSquare1x1": {"video": "square", "previewFrame": {"focalPoint": {"y": 0.8}}}
            }
        }}]});
        let artist = parse_catalog_artist_detail_json(&payload, "123").unwrap();
        assert_eq!(artist.artwork_focal_y_permille, Some(210));
        assert_eq!(artist.motion_focal_y_permille, None);
        payload["data"][0]["attributes"]["editorialVideo"]["motionArtistWide16x9"]["previewFrame"]
            ["focalPoint"] = serde_json::json!({"y": 360});
        let artist = parse_catalog_artist_detail_json(&payload, "123").unwrap();
        assert_eq!(artist.motion_focal_y_permille, Some(400));
    }

    #[test]
    fn motion_artwork_preserves_static_album_and_artist_detail_urls() {
        let payload = serde_json::json!({
            "data": [{"id": "123", "attributes": {
                "artwork": {"url": "https://example.com/{w}x{h}.jpg"},
                "editorialArtwork": {
                    "centeredFullscreenBackground": {"url": "https://example.com/hero/{w}x{h}.jpg"}
                },
                "editorialVideo": {
                    "motionArtistWide16x9": {"video": "https://example.com/wide.m3u8"},
                    "motionDetailSquare": {"video": "https://example.com/square.m3u8"}
                }
            }}]
        });
        let album =
            parse_catalog_collection_json(&payload, CatalogCollectionKind::Album, "123").unwrap();
        assert_eq!(
            album.artwork_url.as_deref(),
            Some("https://example.com/600x600.jpg")
        );
        assert_eq!(
            album.album.unwrap().motion_artwork_url.as_deref(),
            Some("https://example.com/square.m3u8")
        );
        let artist = parse_catalog_artist_detail_json(&payload, "123").unwrap();
        assert_eq!(
            artist.artwork_url.as_deref(),
            Some("https://example.com/hero/1440x810.jpg")
        );
        assert_eq!(
            artist.motion_artwork_url.as_deref(),
            Some("https://example.com/wide.m3u8")
        );
    }

    #[test]
    fn library_album_preserves_its_catalog_link_and_track_relationships() {
        let payload = serde_json::json!({
            "data": [{
                "id": "l.saved",
                "attributes": {"name": "Saved Album", "artistName": "Artist", "trackCount": 1},
                "relationships": {
                    "catalog": {"data": [{
                        "id": "202",
                        "attributes": {
                            "genreNames": ["Electronic"],
                            "releaseDate": "2024-02-01",
                            "trackCount": 12,
                            "copyright": "℗ Example Records",
                            "artwork": {"bgColor": "1050a0"},
                            "editorialVideo": {
                                "motionTallVideo3x4": {"video": "https://example.com/tall.m3u8"}
                            }
                        },
                        "relationships": {"artists": {"data": [{"id": "303"}]}}
                    }]},
                    "tracks": {"data": [{
                        "id": "i.saved",
                        "attributes": {"name": "Saved Song", "playParams": {"catalogId": "101"}},
                        "relationships": {"catalog": {"data": [{
                            "id": "101",
                            "attributes": {"contentRating": "explicit", "trackNumber": 8},
                            "relationships": {
                                "artists": {"data": [{"id": "303"}]},
                                "albums": {"data": [{"id": "202"}]}
                            }
                        }]}}
                    }]}
                }
            }]
        });
        let collection =
            parse_library_collection_json(&payload, CatalogCollectionKind::Album, "l.saved")
                .unwrap();
        let album = collection.album.unwrap();
        assert!(album.in_library);
        assert_eq!(album.catalog_id.as_deref(), Some("202"));
        assert_eq!(album.artists[0].id, "303");
        assert_eq!(album.genre.as_deref(), Some("Electronic"));
        assert_eq!(album.year.as_deref(), Some("2024"));
        assert_eq!(album.release_date.as_deref(), Some("2024-02-01"));
        assert_eq!(album.track_count, Some(1));
        assert_eq!(album.catalog_track_count, Some(12));
        assert_eq!(album.copyright.as_deref(), Some("℗ Example Records"));
        assert_eq!(album.artwork_color.as_deref(), Some("1050a0"));
        assert_eq!(
            album.motion_artwork_url.as_deref(),
            Some("https://example.com/tall.m3u8")
        );
        let track = &collection.tracks[0];
        assert_eq!(track.id, "101");
        assert_eq!(track.library_id.as_deref(), Some("i.saved"));
        assert_eq!(track.artists[0].id, "303");
        assert_eq!(track.album_id.as_deref(), Some("202"));
        assert!(track.is_explicit);
        assert_eq!(track.track_number, Some(8));
    }

    #[test]
    fn library_album_extracts_catalog_editorial_notes_and_cleans_html() {
        let payload = serde_json::json!({
            "data": [{
                "id": "l.notes",
                "type": "library-albums",
                "attributes": {
                    "name": "Notes Album",
                    "artistName": "Artist"
                },
                "relationships": {
                    "catalog": {
                        "data": [{
                            "id": "999",
                            "type": "albums",
                            "attributes": {
                                "name": "Notes Album",
                                "artistName": "Artist",
                                "editorialNotes": {
                                    "standard": "<p>First paragraph with <i>italic</i> &amp; nuance.</p><p>Second paragraph.<br/>Line two.</p>",
                                    "short": "Short note."
                                }
                            }
                        }]
                    }
                }
            }]
        });
        let col = parse_library_collection_json(&payload, CatalogCollectionKind::Album, "l.notes")
            .unwrap();
        assert_eq!(
            col.description.as_deref(),
            Some("First paragraph with italic & nuance.\n\nSecond paragraph.\nLine two.")
        );
    }

    #[test]
    fn resolves_each_artist_credit_from_nested_resources() {
        let artist_relationship = serde_json::json!({"data": [
            {"id": "303", "type": "artists"},
            {"id": "r.collaborator", "type": "library-artists"},
            {"id": "r.independent", "type": "library-artists"}
        ]});
        let payload = serde_json::json!({
            "data": [{
                "id": "l.saved",
                "attributes": {"name": "Collaboration", "artistName": "First & Second & Third"},
                "relationships": {
                    "artists": artist_relationship,
                    "tracks": {"data": [{
                        "id": "i.saved",
                        "attributes": {"name": "Track", "artistName": "First & Second & Third"},
                        "relationships": {"artists": artist_relationship}
                    }]}
                }
            }],
            "resources": {
                "artists": {
                    "303": {"id": "303", "attributes": {"name": "First"}},
                    "404": {"id": "404", "attributes": {"name": "Second"}}
                },
                "library-artists": {
                    "r.collaborator": {
                        "id": "r.collaborator", "type": "library-artists",
                        "attributes": {"name": "Saved Second"},
                        "relationships": {"catalog": {"data": [{"id": "404", "type": "artists"}]}}
                    },
                    "r.independent": {
                        "id": "r.independent", "type": "library-artists",
                        "attributes": {"name": "Third"}
                    }
                }
            }
        });
        let collection =
            parse_library_collection_json(&payload, CatalogCollectionKind::Album, "l.saved")
                .unwrap();
        let expected = [
            ArtistRef {
                id: "303".into(),
                name: Some("First".into()),
                is_library: false,
            },
            ArtistRef {
                id: "404".into(),
                name: Some("Second".into()),
                is_library: false,
            },
            ArtistRef {
                id: "r.independent".into(),
                name: Some("Third".into()),
                is_library: true,
            },
        ];
        assert_eq!(collection.album.unwrap().artists, expected);
        assert_eq!(collection.tracks[0].artists, expected);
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
        assert_eq!(songs_page.next_offset, Some(25));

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
        assert_eq!(albums_page.next_offset, None);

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

    #[test]
    fn parses_autoplay_station_artist_and_song_list() {
        let station_json: Value = serde_json::from_str(r#"{"data":[{"id":"ra.123456"}]}"#).unwrap();
        assert_eq!(
            parse_station_id_json(&station_json).as_deref(),
            Some("ra.123456")
        );

        let song_artists_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "101",
                    "relationships": {
                        "artists": { "data": [{ "id": "artist-99", "type": "artists" }] }
                    }
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(
            parse_song_primary_artist_id(&song_artists_json).as_deref(),
            Some("artist-99")
        );

        let next_tracks_json: Value = serde_json::from_str(
            r#"{
                "data": [
                    {
                        "id": "501",
                        "attributes": {
                            "name": "Recommended One",
                            "artistName": "Artist",
                            "albumName": "Album",
                            "durationInMillis": 195000,
                            "audioTraits": ["lossless"]
                        }
                    },
                    {
                        "id": "502",
                        "attributes": {
                            "name": "Recommended Two",
                            "artistName": "Artist",
                            "albumName": "Album",
                            "durationInMillis": 210000
                        }
                    }
                ]
            }"#,
        )
        .unwrap();
        let parsed = parse_song_list_data_json(&next_tracks_json);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "501");
        assert_eq!(parsed[1].id, "502");
    }

    #[tokio::test]
    async fn resolves_library_song_id_falls_back_from_syllable_to_line_lyrics_and_retries_download()
    {
        use crate::auth::{AuthError, DeveloperTokenProvider, SecretStorage, SecretString};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::Mutex as TokioMutex;

        #[derive(Default)]
        struct LocalMockSecretStore {
            tok: TokioMutex<Option<SecretString>>,
        }
        impl SecretStorage for LocalMockSecretStore {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(self.tok.lock().await.clone())
            }
            async fn save_media_user_token(&self, token: &SecretString) -> Result<(), AuthError> {
                *self.tok.lock().await = Some(token.clone());
                Ok(())
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                *self.tok.lock().await = None;
                Ok(())
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");
        let art_attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let art_attempts_srv = Arc::clone(&art_attempts);

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let art_cnt = Arc::clone(&art_attempts_srv);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");

                    let (status, content_type, body): (&str, &str, Vec<u8>) = if path
                        .starts_with("/v1/me/library/songs/i.lib999/catalog")
                    {
                        (
                            "200 OK",
                            "application/json",
                            br#"{"data":[{"id":"1800580288","type":"songs"}]}"#.to_vec(),
                        )
                    } else if path == "/v1/me/library/songs/i.fallback/catalog" {
                        (
                            "200 OK",
                            "application/json",
                            br#"{"data":[{"id":"i.fallback"}]}"#.to_vec(),
                        )
                    } else if path == "/v1/me/library/songs/i.fallback?include=catalog" {
                        ("200 OK", "application/json", br#"{"data":[{"attributes":{"hasLyrics":false,"playParams":{"catalogId":""}},"relationships":{"catalog":{"data":[{"id":42}]}}}]}"#.to_vec())
                    } else if path.starts_with("/v1/catalog/cn/songs/42/syllable-lyrics?") {
                        ("200 OK", "application/json", br#"{"data":[{"attributes":{"ttmlLocalizations":"<tt><body/></tt>"}}]}"#.to_vec())
                    } else if path.contains("/syllable-lyrics") {
                        (
                            "400 Bad Request",
                            "application/json",
                            br#"{"errors":[{"status":"400"}]}"#.to_vec(),
                        )
                    } else if path.starts_with("/v1/catalog/us/songs/1800580288/lyrics?")
                        || (path.starts_with("/v1/catalog/cn/songs/42/lyrics?")
                            && path.contains("zh-Hans-CN")
                            && path.contains("ttmlLocalizations"))
                    {
                        (
                            "200 OK",
                            "application/json",
                            br#"{"data":[{"attributes":{"ttml":"<tt xmlns=\"http://www.w3.org/ns/ttml\"><body><div><p begin=\"1s\" end=\"3s\">Fallback Line</p></div></body></tt>"}}]}"#
                                .to_vec(),
                        )
                    } else if path == "/cover.jpg" {
                        let attempt = art_cnt.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                        if attempt == 0 {
                            ("503 Service Unavailable", "text/plain", b"busy".to_vec())
                        } else {
                            ("200 OK", "image/jpeg", vec![0xFF, 0xD8, 0xFF, 0xD9])
                        }
                    } else {
                        ("404 Not Found", "text/plain", Vec::new())
                    };

                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });

        let http = Client::new();
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            base_url.clone(),
            Some("test.dev.jwt".to_string()),
            None,
        ));
        let store = Arc::new(LocalMockSecretStore::default());
        let auth = Arc::new(AuthSessionManager::new(dev, store));
        auth.import_media_user_token(SecretString::new(
            "AoFakeUserToken_1234567890abcdef".to_string(),
        ))
        .await
        .expect("import token");
        let amp = AmpClient::with_base_url(http, auth, base_url.clone());

        assert_eq!(
            amp.resolve_catalog_song_id("1800580288")
                .await
                .expect("numeric passthrough"),
            "1800580288"
        );
        assert_eq!(
            amp.resolve_catalog_song_id("i.lib999")
                .await
                .expect("resolve library id"),
            "1800580288"
        );

        let ttml = amp
            .fetch_song_lyrics_ttml("us", "i.lib999")
            .await
            .expect("fallback lyrics result")
            .expect("ttml body");
        assert!(ttml.contains("Fallback Line"));

        let valid = amp
            .fetch_song_lyrics("cn", "i.fallback", am_core::ResolvedLanguage::ZhCn, |xml| {
                xml.contains("<p ").then(|| xml.to_owned())
            })
            .await
            .unwrap()
            .unwrap();
        assert!(valid.contains("Fallback Line"));

        let art = amp
            .download_bytes(&format!("{base_url}/cover.jpg"))
            .await
            .expect("download_bytes recovers after transient 503");
        assert_eq!(art, vec![0xFF, 0xD8, 0xFF, 0xD9]);
        assert_eq!(art_attempts.load(std::sync::atomic::Ordering::Acquire), 2);
    }

    #[tokio::test]
    async fn song_actions_love_unlove_dislike_library_playlist_station_and_401_403_redaction() {
        use crate::auth::{AuthError, DeveloperTokenProvider, SecretStorage, SecretString};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::Mutex as TokioMutex;

        #[derive(Default)]
        struct ActionMockStore {
            tok: TokioMutex<Option<SecretString>>,
        }
        impl SecretStorage for ActionMockStore {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(self.tok.lock().await.clone())
            }
            async fn save_media_user_token(&self, token: &SecretString) -> Result<(), AuthError> {
                *self.tok.lock().await = Some(token.clone());
                Ok(())
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                *self.tok.lock().await = None;
                Ok(())
            }
        }

        let dev_secret = "FAKE_DEV_JWT_SHOULD_NEVER_LEAK_998877";
        let user_secret = "FAKE_MUT_TOKEN_SHOULD_NEVER_LEAK_112233";
        let recorded: Arc<TokioMutex<Vec<(String, String, String)>>> =
            Arc::new(TokioMutex::new(Vec::new()));
        let recorded_srv = Arc::clone(&recorded);
        let force_status = Arc::new(std::sync::atomic::AtomicU16::new(0));
        let force_status_srv = Arc::clone(&force_status);
        let secret_echo = user_secret.to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let rec = Arc::clone(&recorded_srv);
                let force_st = Arc::clone(&force_status_srv);
                let echo_tok = secret_echo.clone();
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 2048];
                    let header_end = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
                    let content_len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while raw.len() < header_end + content_len {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                    }
                    let first_line = head.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let body_str =
                        String::from_utf8_lossy(&raw[header_end..header_end + content_len])
                            .to_string();
                    rec.lock()
                        .await
                        .push((method.clone(), path.clone(), body_str));

                    let forced = force_st.load(std::sync::atomic::Ordering::Acquire);
                    let (status, body): (&str, Vec<u8>) = if forced == 401 {
                        (
                            "401 Unauthorized",
                            format!(r#"{{"error":"expired","echo":"{echo_tok}"}}"#).into_bytes(),
                        )
                    } else if forced == 403 {
                        (
                            "403 Forbidden",
                            format!(r#"{{"error":"forbidden","echo":"{echo_tok}"}}"#).into_bytes(),
                        )
                    } else if (method == "GET" && path == "/v1/me/ratings/songs?ids=1440857781")
                        || (method == "PUT" && path == "/v1/me/ratings/songs/1440857781")
                    {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"1440857781","type":"ratings","attributes":{"value":1}}]}"#
                                .to_vec(),
                        )
                    } else if method == "DELETE" && path == "/v1/me/ratings/songs/1440857781" {
                        ("204 No Content", Vec::new())
                    } else if method == "POST"
                        && (path == "/v1/me/library?ids%5Bsongs%5D=1440857781"
                            || path == "/v1/me/library?ids[songs]=1440857781")
                    {
                        ("202 Accepted", Vec::new())
                    } else if method == "GET"
                        && path == "/v1/me/library/playlists/p.pl77?include=catalog"
                    {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"p.pl77","type":"library-playlists","attributes":{"canEdit":true,"canDelete":true,"hasCatalog":false}}]}"#.to_vec(),
                        )
                    } else if method == "POST" && path == "/v1/me/library/playlists/p.pl77/tracks" {
                        ("204 No Content", Vec::new())
                    } else if method == "GET" && path == "/v1/catalog/us/songs/1440857781/station" {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"ra.7781","type":"stations","attributes":{"name":"Similar Mix"}}]}"#
                                .to_vec(),
                        )
                    } else if method == "POST"
                        && path.starts_with("/v1/me/stations/next-tracks/ra.7781?")
                    {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"9001","type":"songs","attributes":{"name":"Station Song 1","artistName":"Artist A","albumName":"Album A","durationInMillis":205000}}]}"#
                                .to_vec(),
                        )
                    } else {
                        ("404 Not Found", Vec::new())
                    };

                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });

        let http = Client::new();
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            base_url.clone(),
            Some(dev_secret.to_string()),
            None,
        ));
        let store = Arc::new(ActionMockStore::default());
        let auth = Arc::new(AuthSessionManager::new(dev, store));
        auth.import_media_user_token(SecretString::new(user_secret.to_string()))
            .await
            .expect("import mut");
        let amp = AmpClient::with_base_url(http, Arc::clone(&auth), base_url);

        // 1. 喜爱 / 查询评分 / 减少推荐 / 取消喜爱
        amp.love_song("1440857781").await.expect("love song");
        assert_eq!(
            amp.fetch_song_rating("1440857781")
                .await
                .expect("fetch rating"),
            Some(SongRating::Love)
        );
        amp.dislike_song("1440857781").await.expect("dislike song");
        amp.unlove_song("1440857781").await.expect("unlove song");

        // 2. 添加到资料库 (202 empty body)
        amp.add_song_to_library("1440857781")
            .await
            .expect("add to library");

        // 3. 添加到歌单（目录 ID + 资料库 ID 混合）
        amp.add_songs_to_playlist("p.pl77", &["1440857781", "i.lib42"])
            .await
            .expect("add to playlist");

        // 4. 基于曲目创建相似电台
        let station = amp
            .create_song_station("us", "1440857781", 8)
            .await
            .expect("create station");
        assert_eq!(station.station_id, "ra.7781");
        assert_eq!(station.station_name.as_deref(), Some("Similar Mix"));
        assert_eq!(station.tracks.len(), 1);
        assert_eq!(station.tracks[0].id, "9001");

        // 核对真实发送的 payload 符合 Apple Music AMP 规范
        let logs = recorded.lock().await.clone();
        let love_req = logs.iter().find(|(m, p, b)| {
            m == "PUT" && p.ends_with("/1440857781") && b.contains("\"value\":1")
        });
        assert!(love_req.is_some(), "missing love PUT payload");
        let dislike_req = logs.iter().find(|(m, p, b)| {
            m == "PUT" && p.ends_with("/1440857781") && b.contains("\"value\":-1")
        });
        assert!(dislike_req.is_some(), "missing dislike PUT payload");
        let playlist_req = logs
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/v1/me/library/playlists/p.pl77/tracks")
            .expect("playlist POST");
        let pl_json: Value = serde_json::from_str(&playlist_req.2).expect("playlist json");
        assert_eq!(pl_json["data"][0]["type"], "songs");
        assert_eq!(pl_json["data"][1]["type"], "library-songs");

        // 5. 401 清晰语义错误 + 严禁泄露 token
        force_status.store(401, std::sync::atomic::Ordering::Release);
        let err401 = amp
            .love_song("1440857781")
            .await
            .expect_err("401 must fail");
        assert!(err401.is_auth_expired());
        let err401_text = format!("{err401}");
        let toast401 = err401.user_toast_message();
        assert!(!err401_text.contains(user_secret));
        assert!(!err401_text.contains(dev_secret));
        assert!(!toast401.contains(user_secret));
        assert!(toast401.contains("401/403"));

        // 重新导入恢复会话后测试 403
        auth.import_media_user_token(SecretString::new(user_secret.to_string()))
            .await
            .expect("re-import");
        force_status.store(403, std::sync::atomic::Ordering::Release);
        let err403 = amp
            .create_song_station("us", "1440857781", 5)
            .await
            .expect_err("403 must fail");
        assert!(err403.is_auth_expired());
        assert!(!format!("{err403}").contains(user_secret));
        assert!(!err403.user_toast_message().contains(user_secret));
    }

    #[tokio::test]
    async fn ratings_route_catalog_vs_library_ids_and_handle_404_and_empty_data() {
        use crate::auth::{AuthError, DeveloperTokenProvider, SecretStorage, SecretString};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::Mutex as TokioMutex;

        #[derive(Default)]
        struct RatingMockStore {
            tok: TokioMutex<Option<SecretString>>,
        }
        impl SecretStorage for RatingMockStore {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(self.tok.lock().await.clone())
            }
            async fn save_media_user_token(&self, token: &SecretString) -> Result<(), AuthError> {
                *self.tok.lock().await = Some(token.clone());
                Ok(())
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                *self.tok.lock().await = None;
                Ok(())
            }
        }

        let recorded: Arc<TokioMutex<Vec<(String, String, String)>>> =
            Arc::new(TokioMutex::new(Vec::new()));
        let recorded_srv = Arc::clone(&recorded);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let rec = Arc::clone(&recorded_srv);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 2048];
                    let header_end = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
                    let content_len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while raw.len() < header_end + content_len {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                    }
                    let first_line = head.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let body_str =
                        String::from_utf8_lossy(&raw[header_end..header_end + content_len])
                            .to_string();
                    rec.lock()
                        .await
                        .push((method.clone(), path.clone(), body_str));

                    let (status, body): (&str, Vec<u8>) = if method == "GET"
                        && path == "/v1/me/library/songs/i.withcat88/catalog"
                    {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"88001","type":"songs"}]}"#.to_vec(),
                        )
                    } else if method == "GET" && path == "/v1/me/ratings/songs?ids=88001" {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"88001","type":"ratings","attributes":{"value":1}}]}"#
                                .to_vec(),
                        )
                    } else if method == "GET" && path == "/v1/me/ratings/songs?ids=99002" {
                        ("200 OK", br#"{"data":[]}"#.to_vec())
                    } else if method == "GET" && path == "/v1/me/ratings/songs?ids=99003" {
                        ("404 Not Found", Vec::new())
                    } else if method == "GET" && path == "/v1/me/ratings/songs?ids=99004" {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"99004","type":"ratings","attributes":{"value":-1}}]}"#
                                .to_vec(),
                        )
                    } else if method == "GET"
                        && path == "/v1/me/ratings/library-songs?ids=i.libonly99"
                    {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"i.libonly99","type":"ratings","attributes":{"value":1}}]}"#
                                .to_vec(),
                        )
                    } else if method == "GET"
                        && path == "/v1/me/ratings/library-songs?ids=i.libempty10"
                    {
                        ("200 OK", br#"{"data":[]}"#.to_vec())
                    } else if method == "GET" && path == "/v1/me/ratings/library-songs?ids=i.lib404"
                    {
                        ("404 Not Found", Vec::new())
                    } else if method == "PUT"
                        && (path == "/v1/me/ratings/library-songs/i.libonly99"
                            || path == "/v1/me/ratings/songs/88001")
                    {
                        ("200 OK", br#"{"data":[]}"#.to_vec())
                    } else if method == "DELETE"
                        && (path == "/v1/me/ratings/library-songs/i.libonly99"
                            || path == "/v1/me/ratings/songs/88001")
                    {
                        ("204 No Content", Vec::new())
                    } else {
                        ("404 Not Found", Vec::new())
                    };

                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });

        let http = Client::new();
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            base_url.clone(),
            Some("TEST_DEV_TOKEN".to_string()),
            None,
        ));
        let store = Arc::new(RatingMockStore::default());
        let auth = Arc::new(AuthSessionManager::new(dev, store));
        auth.import_media_user_token(SecretString::new("TEST_MUT_TOKEN".to_string()))
            .await
            .expect("import mut");
        let amp = AmpClient::with_base_url(http, Arc::clone(&auth), base_url);

        // Catalog ID 分流与解析：value == 1 / data == [] / HTTP 404 / value == -1
        assert!(amp.is_song_favorited("88001").await.expect("88001 fav"));
        assert!(!amp.is_song_favorited("99002").await.expect("99002 empty"));
        assert!(!amp.is_song_favorited("99003").await.expect("99003 404"));
        assert!(!amp.is_song_favorited("99004").await.expect("99004 dislike"));
        assert_eq!(
            amp.fetch_song_rating("99004").await.expect("99004 rating"),
            Some(SongRating::Dislike)
        );

        // 仅资料库 ID（catalog 查无此曲）分流到 library-songs
        assert!(
            amp.is_song_favorited("i.libonly99")
                .await
                .expect("i.libonly99 fav")
        );
        assert!(
            !amp.is_song_favorited("i.libempty10")
                .await
                .expect("i.libempty10 empty")
        );
        assert!(
            !amp.is_song_favorited("i.lib404")
                .await
                .expect("i.lib404 404")
        );
        amp.love_song("i.libonly99")
            .await
            .expect("put library love");
        amp.unlove_song("i.libonly99")
            .await
            .expect("delete library unlove");

        // 有关联 catalog ID 的资料库 ID 优先走 songs
        assert!(
            amp.is_song_favorited("i.withcat88")
                .await
                .expect("i.withcat88 fav")
        );
        amp.love_song("i.withcat88")
            .await
            .expect("put resolved catalog love");
        amp.unlove_song("i.withcat88")
            .await
            .expect("delete resolved catalog unlove");

        let logs = recorded.lock().await.clone();
        assert!(logs.iter().any(|(m, p, b)| {
            m == "PUT"
                && p == "/v1/me/ratings/library-songs/i.libonly99"
                && b == r#"{"attributes":{"value":1},"type":"rating"}"#
        }));
        assert!(
            logs.iter().any(|(m, p, _)| {
                m == "DELETE" && p == "/v1/me/ratings/library-songs/i.libonly99"
            })
        );
        assert!(
            logs.iter()
                .any(|(m, p, _)| { m == "GET" && p == "/v1/me/ratings/songs?ids=88001" })
        );
        assert!(logs.iter().any(|(m, p, b)| {
            m == "PUT"
                && p == "/v1/me/ratings/songs/88001"
                && b == r#"{"attributes":{"value":1},"type":"rating"}"#
        }));
        assert!(
            logs.iter()
                .any(|(m, p, _)| { m == "DELETE" && p == "/v1/me/ratings/songs/88001" })
        );
    }

    #[tokio::test]
    async fn unified_entity_ratings_route_albums_playlists_artists_and_stations() {
        use crate::auth::{AuthError, DeveloperTokenProvider, SecretStorage, SecretString};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::Mutex as TokioMutex;

        #[derive(Default)]
        struct RatingMockStore {
            tok: TokioMutex<Option<SecretString>>,
        }
        impl SecretStorage for RatingMockStore {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(self.tok.lock().await.clone())
            }
            async fn save_media_user_token(&self, token: &SecretString) -> Result<(), AuthError> {
                *self.tok.lock().await = Some(token.clone());
                Ok(())
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                *self.tok.lock().await = None;
                Ok(())
            }
        }

        let recorded = Arc::new(TokioMutex::new(Vec::<(String, String, String)>::new()));
        let recorded_srv = Arc::clone(&recorded);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let rec = Arc::clone(&recorded_srv);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 2048];
                    let header_end = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
                    let content_len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while raw.len() < header_end + content_len {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                    }
                    let first_line = head.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let body_str =
                        String::from_utf8_lossy(&raw[header_end..header_end + content_len])
                            .to_string();
                    rec.lock()
                        .await
                        .push((method.clone(), path.clone(), body_str));

                    let (status, body): (&str, Vec<u8>) = if method == "GET"
                        && path == "/v1/me/ratings/albums?ids=150001"
                    {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"150001","type":"ratings","attributes":{"value":1}}]}"#
                                .to_vec(),
                        )
                    } else if method == "GET"
                        && path == "/v1/me/ratings/library-playlists?ids=p.mix1"
                    {
                        ("404 Not Found", Vec::new())
                    } else if method == "GET" && path.starts_with("/v1/me/library/artists/r.art9") {
                        (
                            "200 OK",
                            br#"{"data":[{"id":"r.art9","type":"library-artists","attributes":{"name":"Mock Artist"},"relationships":{"catalog":{"data":[{"id":"9001","type":"artists"}]}}}]}"#.to_vec(),
                        )
                    } else if method == "PUT" {
                        ("200 OK", br#"{"data":[]}"#.to_vec())
                    } else if method == "DELETE" {
                        ("204 No Content", Vec::new())
                    } else {
                        ("404 Not Found", Vec::new())
                    };

                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });

        let http = Client::new();
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            base_url.clone(),
            Some("TEST_DEV_TOKEN".to_string()),
            None,
        ));
        let store = Arc::new(RatingMockStore::default());
        let auth = Arc::new(AuthSessionManager::new(dev, store));
        auth.import_media_user_token(SecretString::new("TEST_MUT_TOKEN".to_string()))
            .await
            .expect("import mut");
        let amp = AmpClient::with_base_url(http, Arc::clone(&auth), base_url);

        assert_eq!(
            amp.fetch_entity_rating(RatingResourceKind::Album, "150001")
                .await
                .unwrap(),
            Some(SongRating::Love)
        );
        assert_eq!(
            amp.fetch_entity_rating(RatingResourceKind::Playlist, "p.mix1")
                .await
                .unwrap(),
            None
        );

        amp.love_album("150001").await.unwrap();
        amp.unlove_album("150001").await.unwrap();
        amp.dislike_album("l.libalb1").await.unwrap();
        amp.love_playlist("pl.cat1").await.unwrap();
        amp.dislike_playlist("p.mix1").await.unwrap();
        amp.unlove_playlist("p.mix1").await.unwrap();
        amp.dislike_artist("r.art9").await.unwrap();
        amp.dislike_station("ra.12345").await.unwrap();

        let logs = recorded.lock().await.clone();
        for (method, path, body) in [
            (
                "PUT",
                "/v1/me/ratings/albums/150001",
                r#"{"attributes":{"value":1},"type":"rating"}"#,
            ),
            ("DELETE", "/v1/me/ratings/albums/150001", ""),
            (
                "PUT",
                "/v1/me/ratings/library-albums/l.libalb1",
                r#"{"attributes":{"value":-1},"type":"rating"}"#,
            ),
            (
                "PUT",
                "/v1/me/ratings/playlists/pl.cat1",
                r#"{"attributes":{"value":1},"type":"rating"}"#,
            ),
            (
                "PUT",
                "/v1/me/ratings/library-playlists/p.mix1",
                r#"{"attributes":{"value":-1},"type":"rating"}"#,
            ),
            ("DELETE", "/v1/me/ratings/library-playlists/p.mix1", ""),
            (
                "PUT",
                "/v1/me/ratings/artists/9001",
                r#"{"attributes":{"value":-1},"type":"rating"}"#,
            ),
            (
                "PUT",
                "/v1/me/ratings/stations/ra.12345",
                r#"{"attributes":{"value":-1},"type":"rating"}"#,
            ),
        ] {
            assert!(
                logs.iter()
                    .any(|(m, p, b)| m == method && p == path && b == body),
                "missing expected AMP rating request: {method} {path} {body:?}; got {logs:?}"
            );
        }
    }

    #[test]
    fn filters_radio_stations_strictly_to_on_demand_tracks_only() {
        let cases: &[(&str, &str, bool)] = &[
            (
                "editorial_tracks",
                r#"{"id":"ra.1","type":"stations","attributes":{"isLive":false,"kind":"editorial","mediaKind":"audio","playParams":{"format":"tracks"}}}"#,
                true,
            ),
            (
                "user_tracks",
                r#"{"id":"ra.2","type":"stations","attributes":{"isLive":false,"kind":"user","mediaKind":"audio","playParams":{"format":"tracks"}}}"#,
                true,
            ),
            (
                "discovery_tracks",
                r#"{"id":"ra.3","type":"stations","attributes":{"isLive":false,"kind":"discovery","mediaKind":"audio","playParams":{"format":"tracks"}}}"#,
                true,
            ),
            (
                "artist_seeded_tracks",
                r#"{"id":"ra.4","type":"stations","attributes":{"isLive":false,"kind":"artistSeeded","mediaKind":"audio","playParams":{"format":"tracks"}}}"#,
                true,
            ),
            (
                "artist_only_tracks",
                r#"{"id":"ra.5","type":"stations","attributes":{"isLive":false,"kind":"artistOnly","mediaKind":"audio","playParams":{"format":"tracks"}}}"#,
                true,
            ),
            (
                "live_am1",
                r#"{"id":"ra.6","type":"stations","attributes":{"isLive":true,"kind":"streaming","mediaKind":"audio","playParams":{"format":"stream"}}}"#,
                false,
            ),
            (
                "shoutcast_stream",
                r#"{"id":"ra.7","type":"stations","attributes":{"isLive":true,"kind":"streaming","streamingRadioSubType":"Shoutcast","mediaKind":"audio","playParams":{"format":"stream"}}}"#,
                false,
            ),
            (
                "episode_stream",
                r#"{"id":"ra.8","type":"stations","attributes":{"isLive":false,"kind":"streaming","streamingRadioSubType":"Episode","mediaKind":"audio","playParams":{"format":"stream"}}}"#,
                false,
            ),
            (
                "missing_format",
                r#"{"id":"ra.9","type":"stations","attributes":{"isLive":false,"kind":"editorial","mediaKind":"audio","playParams":{"id":"ra.9"}}}"#,
                false,
            ),
            (
                "video_station",
                r#"{"id":"ra.10","type":"stations","attributes":{"isLive":false,"kind":"editorial","mediaKind":"video","playParams":{"format":"tracks"}}}"#,
                false,
            ),
        ];
        for (name, raw, expected) in cases {
            let val: Value = serde_json::from_str(raw).expect("valid json");
            assert_eq!(
                is_playable_on_demand_station(&val),
                *expected,
                "station case `{name}` mismatch"
            );
        }
    }

    #[test]
    fn parses_search_landing_and_excludes_music_videos_grouping() {
        let json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "sl-1",
                    "type": "personal-recommendation",
                    "relationships": {
                        "contents": {
                            "data": [
                                {"id": "1019400042", "type": "apple-curators"},
                                {"id": "1514706977", "type": "editorial-items"},
                                {"id": "170872", "type": "editorial-items"},
                                {"id": "188741", "type": "editorial-items"}
                            ]
                        }
                    }
                }],
                "resources": {
                    "apple-curators": {
                        "1019400042": {
                            "id": "1019400042",
                            "type": "apple-curators",
                            "attributes": {
                                "name": "Mandopop",
                                "artwork": {"url": "https://example.com/{w}x{h}bb.jpg"}
                            }
                        }
                    },
                    "editorial-items": {
                        "1514706977": {
                            "id": "1514706977",
                            "type": "editorial-items",
                            "attributes": {
                                "editorialNotes": {"name": "Top Charts"},
                                "link": {"feature": "top-charts", "url": "https://itunes.apple.com/WebObjects/MZStore.woa/wa/viewTop?genreId=34"}
                            }
                        },
                        "170872": {
                            "id": "170872",
                            "type": "editorial-items",
                            "attributes": {
                                "editorialNotes": {"name": "Music Videos"},
                                "link": {"feature": "groupings", "url": "https://itunes.apple.com/WebObjects/MZStore.woa/wa/viewGrouping?cc=cn&id=170872"}
                            }
                        },
                        "188741": {
                            "id": "188741",
                            "type": "editorial-items",
                            "attributes": {
                                "editorialNotes": {"name": "Spatial Audio"},
                                "link": {"feature": "groupings", "url": "https://itunes.apple.com/WebObjects/MZStore.woa/wa/viewGrouping?cc=cn&id=188741"}
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let categories = parse_search_landing_json(&json);
        assert_eq!(categories.len(), 3);
        assert_eq!(categories[0].name, "Mandopop");
        assert_eq!(
            categories[0].target,
            BrowseCategoryTarget::Curator("1019400042".to_string())
        );
        assert_eq!(
            categories[1].target,
            BrowseCategoryTarget::Charts {
                genre_id: Some("34".to_string())
            }
        );
        assert_eq!(
            categories[2].target,
            BrowseCategoryTarget::Grouping("188741".to_string())
        );
        assert!(!categories.iter().any(|c| c.id == "170872"));
    }

    #[test]
    fn parses_home_recommendations_and_extracts_made_for_you_mixes() {
        let json: Value = serde_json::from_str(
            r#"{
                "data": [
                    {"id": "6-hero", "type": "personal-recommendation"},
                    {"id": "20-stations", "type": "personal-recommendation"}
                ],
                "resources": {
                    "personal-recommendation": {
                        "6-hero": {
                            "id": "6-hero",
                            "type": "personal-recommendation",
                            "attributes": {
                                "display": {"kind": "MusicNotesHeroShelf"},
                                "title": {"stringForDisplay": "Top Picks"}
                            },
                            "relationships": {
                                "contents": {
                                    "data": [
                                        {"id": "pl.pm-mix1", "type": "playlists"},
                                        {"id": "mv.99", "type": "music-videos"}
                                    ]
                                }
                            }
                        },
                        "20-stations": {
                            "id": "20-stations",
                            "type": "personal-recommendation",
                            "attributes": {
                                "display": {"kind": "MusicCoverShelf"},
                                "title": {"stringForDisplay": "Stations for You"}
                            },
                            "relationships": {
                                "contents": {
                                    "data": [
                                        {"id": "ra.u-1", "type": "stations"},
                                        {"id": "ra.live", "type": "stations"}
                                    ]
                                }
                            }
                        }
                    },
                    "playlists": {
                        "pl.pm-mix1": {
                            "id": "pl.pm-mix1",
                            "type": "playlists",
                            "attributes": {
                                "name": "Favorites Mix",
                                "curatorName": "Apple Music",
                                "playlistType": "personal-mix"
                            }
                        }
                    },
                    "stations": {
                        "ra.u-1": {
                            "id": "ra.u-1",
                            "type": "stations",
                            "attributes": {
                                "name": "Personal Station",
                                "isLive": false,
                                "kind": "user",
                                "playParams": {"format": "tracks"}
                            }
                        },
                        "ra.live": {
                            "id": "ra.live",
                            "type": "stations",
                            "attributes": {
                                "name": "Live Broadcast",
                                "isLive": true,
                                "kind": "streaming",
                                "playParams": {"format": "stream"}
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let home = parse_home_recommendations_json(&json);
        assert_eq!(home.shelves.len(), 2);
        assert!(home.shelves[0].is_hero);
        assert_eq!(home.shelves[0].items.len(), 1);
        assert_eq!(home.shelves[0].items[0].kind, DiscoveryItemKind::Playlist);
        assert!(!home.shelves[1].is_hero);
        assert_eq!(home.shelves[1].items.len(), 2);
        assert_eq!(home.shelves[1].items[0].id, "ra.u-1");
        assert_eq!(
            home.shelves[1].items[1].kind,
            DiscoveryItemKind::LiveStation
        );

        let mixes = extract_made_for_you_from_recommendations(&json);
        assert_eq!(mixes.len(), 1);
        assert_eq!(mixes[0].id, "pl.pm-mix1");
        assert_eq!(mixes[0].name, "Favorites Mix");
    }

    #[test]
    fn radio_keeps_episode_and_album_while_new_still_skips_replays() {
        let json: Value = serde_json::from_str(
            r#"{
                "data": [{"id": "grp-1", "type": "groupings"}],
                "resources": {
                    "groupings": {
                        "grp-1": {
                            "id": "grp-1",
                            "type": "groupings",
                            "relationships": {
                                "tabs": {"data": [{"id": "tab-1", "type": "editorial-elements"}]}
                            }
                        }
                    },
                    "editorial-elements": {
                        "tab-1": {
                            "id": "tab-1",
                            "type": "editorial-elements",
                            "relationships": {
                                "children": {
                                    "data": [
                                        {"id": "shelf-a", "type": "editorial-elements"},
                                        {"id": "shelf-vid", "type": "editorial-elements"}
                                    ]
                                }
                            }
                        },
                        "shelf-a": {
                            "id": "shelf-a",
                            "type": "editorial-elements",
                            "attributes": {"name": "Genre Stations", "editorialElementKind": "317"},
                            "relationships": {
                                "contents": {
                                    "data": [
                                        {"id": "ra.ok", "type": "stations"},
                                        {"id": "ra.ep", "type": "stations"},
                                        {"id": "mv.1", "type": "music-videos"},
                                        {"id": "alb.1", "type": "albums"}
                                    ]
                                }
                            }
                        },
                        "shelf-vid": {
                            "id": "shelf-vid",
                            "type": "editorial-elements",
                            "attributes": {"name": "Videos Only"},
                            "relationships": {
                                "contents": {
                                    "data": [{"id": "uv.1", "type": "uploaded-videos"}]
                                }
                            }
                        }
                    },
                    "stations": {
                        "ra.ok": {
                            "id": "ra.ok",
                            "type": "stations",
                            "attributes": {"name": "Pop Radio", "isLive": false, "kind": "editorial", "playParams": {"format": "tracks"}}
                        },
                        "ra.ep": {
                            "id": "ra.ep",
                            "type": "stations",
                            "attributes": {"name": "Show Episode", "url":"https://music.apple.com/us/station/demo/ra.ep", "isLive": false, "kind": "streaming", "streamingRadioSubType": "Episode", "playParams": {"format": "stream"}}
                        }
                    },
                    "albums": {
                        "alb.1": {
                            "id": "alb.1",
                            "type": "albums",
                            "attributes": {"name": "New Album", "artistName": "Artist X"}
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let new_shelves = parse_editorial_groupings_map_json(&json, false);
        assert_eq!(new_shelves.len(), 1);
        assert!(new_shelves[0].is_hero);
        assert!(new_shelves[0].is_wide_hero);
        assert_eq!(new_shelves[0].items.len(), 2);
        assert_eq!(new_shelves[0].items[0].id, "ra.ok");
        assert_eq!(new_shelves[0].items[1].id, "alb.1");

        let radio_shelves = parse_editorial_groupings_map_json(&json, true);
        assert_eq!(radio_shelves.len(), 1);
        assert_eq!(radio_shelves[0].items.len(), 3);
        assert_eq!(radio_shelves[0].items[0].id, "ra.ok");
        assert!(matches!(
            radio_shelves[0].items[1].kind,
            DiscoveryItemKind::RadioEpisodeStream
        ));
        assert_eq!(radio_shelves[0].items[2].kind, DiscoveryItemKind::Album);
    }

    #[test]
    fn parses_catalog_charts_and_genres() {
        let charts_json: Value = serde_json::from_str(
            r#"{
                "results": {
                    "songs": [{
                        "chart": "most-played",
                        "name": "Top Songs",
                        "data": [{
                            "id": "101",
                            "type": "songs",
                            "attributes": {"name": "Hit One", "artistName": "Artist", "albumName": "Album", "durationInMillis": 200000}
                        }]
                    }],
                    "albums": [{
                        "chart": "most-played",
                        "name": "Top Albums",
                        "data": [{
                            "id": "201",
                            "type": "albums",
                            "attributes": {"name": "Album One", "artistName": "Artist"}
                        }]
                    }],
                    "playlists": [{
                        "chart": "daily-global",
                        "name": "Top Playlists",
                        "data": [{
                            "id": "pl.301",
                            "type": "playlists",
                            "attributes": {"name": "Top 100", "curatorName": "Apple Music"}
                        }]
                    }]
                }
            }"#,
        )
        .unwrap();
        let charts = parse_charts_json(&charts_json);
        assert_eq!(charts.songs.len(), 1);
        assert_eq!(charts.songs[0].id, "101");
        assert_eq!(charts.albums.len(), 1);
        assert_eq!(charts.albums[0].id, "201");
        assert_eq!(charts.playlists.len(), 1);
        assert_eq!(charts.playlists[0].id, "pl.301");

        let genres_json: Value = serde_json::from_str(
            r#"{"data":[{"id":"14","type":"genres","attributes":{"name":"Pop"}},{"id":"21","type":"genres","attributes":{"name":"Rock"}}]}"#,
        )
        .unwrap();
        let genres = parse_genres_json(&genres_json);
        assert_eq!(genres.len(), 2);
        assert_eq!(genres[0].name, "Pop");
    }

    #[tokio::test]
    async fn artist_top_songs_follows_next_pages_in_order() {
        use crate::auth::{AuthError, DeveloperTokenProvider, SecretString};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct GuestStore;
        impl SecretStorage for GuestStore {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(None)
            }
            async fn save_media_user_token(&self, _: &SecretString) -> Result<(), AuthError> {
                unreachable!("read-only test")
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                unreachable!("read-only test")
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let path = "/v1/catalog/jp/artists/123/view/top-songs";
        let next = format!("{path}?offset=2&limit=2&token=cursor");
        let server = tokio::spawn(async move {
            let song = |id| {
                serde_json::json!({"id": id, "type": "songs", "attributes": {
                    "name": id, "artistName": "Artist", "durationInMillis": 180000
                }})
            };
            for (is_first, json) in [
                (
                    true,
                    serde_json::json!({"data": [song("101"), song("102")], "next": &next}),
                ),
                (
                    false,
                    serde_json::json!({"data": [song("102"), song("103")]}),
                ),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                let target = str::from_utf8(&request)
                    .unwrap()
                    .split_ascii_whitespace()
                    .nth(1)
                    .unwrap();
                if is_first {
                    assert!(target.starts_with(&format!("{path}?limit=2&")));
                } else {
                    assert_eq!(target, next);
                }
                let body = json.to_string();
                socket.write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                ).as_bytes()).await.unwrap();
            }
        });
        let http = default_http_client().unwrap();
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            &base_url,
            Some("test.dev.jwt".into()),
            None,
        ));
        let auth = Arc::new(AuthSessionManager::new(dev, Arc::new(GuestStore)));
        let amp = AmpClient::with_base_url(http, auth, base_url);

        let tracks = amp.fetch_artist_top_songs("jp", "123", 2).await.unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["101", "102", "103"],
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn recently_added_caps_requests_at_25_and_keeps_pagination() {
        use crate::auth::{AuthError, DeveloperTokenProvider, SecretString};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct MockSecretStore;
        impl SecretStorage for MockSecretStore {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(Some(SecretString::new("test-user-token")))
            }
            async fn save_media_user_token(&self, _: &SecretString) -> Result<(), AuthError> {
                unreachable!("read-only test")
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                unreachable!("read-only test")
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server_url = base_url.clone();
        let server = tokio::spawn(async move {
            for offset in [0, 25] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                let path = str::from_utf8(&request)
                    .unwrap()
                    .split_ascii_whitespace()
                    .nth(1)
                    .unwrap();
                let url = url::Url::parse(&format!("{server_url}{path}")).unwrap();
                let query: HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(url.path(), "/v1/me/library/recently-added");
                assert_eq!(query["offset"], offset.to_string());
                let (status, body) = if query["limit"] != "25" {
                    ("400 Bad Request", r#"{"errors":[{"status":"400"}]}"#)
                } else if offset == 0 {
                    (
                        "200 OK",
                        r#"{"data":[],"next":"/v1/me/library/recently-added?offset=25"}"#,
                    )
                } else {
                    ("200 OK", r#"{"data":[]}"#)
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        });

        let http = default_http_client().unwrap();
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            &base_url,
            Some("test.dev.jwt".into()),
            None,
        ));
        let auth = Arc::new(AuthSessionManager::new(dev, Arc::new(MockSecretStore)));
        let amp = AmpClient::with_base_url(http, auth, &base_url);

        let first = amp
            .fetch_library_recently_added("us", 100, 0)
            .await
            .unwrap();
        assert_eq!(first.limit, 25);
        let next = first.next_offset.expect("next page");
        assert_eq!(next, 25);
        let last = amp
            .fetch_library_recently_added("us", 100, next)
            .await
            .unwrap();
        assert_eq!(last.limit, 25);
        assert_eq!(last.next_offset, None);
        server.await.unwrap();
    }

    #[test]
    fn library_pagination_advances_past_unrenderable_entries() {
        let mut response = serde_json::json!({
            "data": [{"id": "v.1", "type": "library-music-videos"}],
            "next": "/v1/me/library/recently-added?offset=25",
            "meta": {"total": 26}
        });
        let parse =
            |response: &Value| parse_library_recently_added_page_json(response, 0, 25).unwrap();
        let page = parse(&response);
        assert!(page.items.is_empty());
        assert_eq!(page.next_offset, Some(25));

        response.as_object_mut().unwrap().remove("next");
        assert_eq!(parse(&response).next_offset, Some(1));

        response["next"] = serde_json::json!("/v1/me/library/recently-added?offset=0");
        assert_eq!(parse(&response).next_offset, None);
    }

    #[test]
    fn parses_library_recently_added_artists_and_artist_detail() {
        let recent_json: Value = serde_json::from_str(
            r#"{
                "data": [
                    {"id": "l.1", "type": "library-albums", "attributes": {"name": "Saved Album", "artistName": "Artist A"}},
                    {"id": "p.2", "type": "library-playlists", "attributes": {"name": "Saved Mix"}},
                    {"id": "v.3", "type": "library-music-videos", "attributes": {"name": "Skip Video"}}
                ],
                "meta": {"total": 2}
            }"#,
        )
        .unwrap();
        let recent = parse_library_recently_added_page_json(&recent_json, 0, 25).expect("recent");
        assert_eq!(recent.items.len(), 2);
        assert_eq!(recent.items[0].kind, CatalogCollectionKind::Album);
        assert_eq!(recent.items[1].kind, CatalogCollectionKind::Playlist);

        let artists_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "r.10",
                    "type": "library-artists",
                    "attributes": {"name": "Artist Alpha"},
                    "relationships": {
                        "catalog": {
                            "data": [{
                                "id": "555",
                                "type": "artists",
                                "attributes": {"name": "Artist Alpha", "genreNames": ["Electronic"], "artwork": {"url": "https://example.com/{w}x{h}.jpg"}}
                            }]
                        }
                    }
                }],
                "meta": {"total": 1}
            }"#,
        )
        .unwrap();
        let artists = parse_library_artists_page_json(&artists_json, 0, 25).expect("artists");
        assert_eq!(artists.items.len(), 1);
        assert_eq!(artists.items[0].catalog_id.as_deref(), Some("555"));
        assert_eq!(artists.items[0].genre, "Electronic");

        let detail_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "555",
                    "type": "artists",
                    "attributes": {"name": "Artist Alpha", "genreNames": ["Electronic"]},
                    "views": {
                        "latest-release": {"data": [{"id": "601", "type": "albums", "attributes": {"name": "Latest LP", "releaseDate": "2026-02-17", "trackCount": 11, "contentRating": "explicit"}}]},
                        "top-songs": {"data": [{"id": "901", "type": "songs", "attributes": {"name": "Top Song", "artistName": "Artist Alpha", "albumName": "LP", "durationInMillis": 180000, "releaseDate": "2020-11-30", "trackNumber": 5}}]},
                        "full-albums": {"data": [{"id": "801", "type": "albums", "attributes": {"name": "Full LP", "artistName": "Artist Alpha"}}]},
                        "singles": {"data": [{"id": "701", "type": "albums", "attributes": {"name": "Single EP", "artistName": "Artist Alpha"}}]},
                        "appears-on-albums": {"data": [{"id": "501", "type": "albums"}]}
                    }
                }],
                "resources": {"albums": {"501": {"id": "501", "type": "albums", "attributes": {"name": "Collaboration"}}}}
            }"#,
        )
        .unwrap();
        let detail = parse_catalog_artist_detail_json(&detail_json, "555").expect("artist detail");
        assert_eq!(detail.top_songs.len(), 1);
        assert_eq!(detail.top_songs[0].track_number, Some(5));
        assert_eq!(detail.top_songs[0].release_year.as_deref(), Some("2020"));
        assert_eq!(detail.catalog_albums.len(), 1);
        assert_eq!(detail.singles.len(), 1);
        assert_eq!(detail.appears_on[0].name, "Collaboration");
        let latest = detail.latest_release.unwrap();
        assert_eq!(latest.album.name, "Latest LP");
        assert_eq!(latest.release_date.as_deref(), Some("2026-02-17"));
        assert_eq!(latest.track_count, Some(11));
        assert!(latest.album.is_explicit);
    }

    #[test]
    fn identifies_favorite_songs_playlist_and_handles_absent_case() {
        let with_fav_json: Value = serde_json::from_str(
            r#"{
                "data": [
                    {
                        "id": "p.fav1",
                        "type": "library-playlists",
                        "attributes": {"name": "Favorite Songs", "canDelete": false, "canEdit": false, "hasCatalog": true}
                    },
                    {
                        "id": "p.fav2",
                        "type": "library-playlists",
                        "attributes": {"name": "喜爱歌曲", "canDelete": false, "canEdit": false, "hasCatalog": true}
                    },
                    {
                        "id": "p.custom1",
                        "type": "library-playlists",
                        "attributes": {"name": "Favorite Songs", "canDelete": true, "canEdit": true, "hasCatalog": false}
                    }
                ]
            }"#,
        )
        .unwrap();
        let page = parse_library_collections_page_json(
            &with_fav_json,
            CatalogCollectionKind::Playlist,
            0,
            25,
        )
        .expect("playlists");
        assert!(page.items[0].is_favorite_songs);
        assert!(page.items[1].is_favorite_songs);
        assert!(!page.items[2].is_favorite_songs);

        let no_fav_json: Value = serde_json::from_str(
            r#"{"data":[{"id":"p.user1","type":"library-playlists","attributes":{"name":"Roadtrip","canDelete":true,"canEdit":true,"hasCatalog":false}}]}"#,
        )
        .unwrap();
        let no_fav_page = parse_library_collections_page_json(
            &no_fav_json,
            CatalogCollectionKind::Playlist,
            0,
            25,
        )
        .expect("no fav");
        assert!(no_fav_page.items.iter().all(|p| !p.is_favorite_songs));
    }

    #[test]
    fn expands_all_artwork_template_placeholders_and_falls_back_to_catalog_artwork() {
        assert_eq!(
            format_artwork_url("https://is1-ssl.mzstatic.com/image/{w}x{h}bb.{f}", 600).as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/600x600bb.jpg")
        );
        assert_eq!(
            format_artwork_url("https://is1-ssl.mzstatic.com/image/{w}x{h}{c}.{f}", 320).as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/320x320bb.jpg")
        );
        assert_eq!(
            format_artwork_url_crop(
                "https://is1-ssl.mzstatic.com/image/{w}x{h}{c}.{f}",
                800,
                450,
                "sr"
            )
            .as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/800x450sr.jpg")
        );
        assert_eq!(
            format_artwork_url_wh(
                "https://is1-ssl.mzstatic.com/image/{w}x{h}{c}.{f}",
                420,
                600
            )
            .as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/420x600bb.jpg")
        );

        let albums_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "l.alb1",
                    "type": "library-albums",
                    "attributes": { "name": "Catalog Fallback Album", "artistName": "Artist A", "artwork": { "url": "" } },
                    "relationships": {
                        "catalog": {
                            "data": [{
                                "id": "1001",
                                "type": "albums",
                                "attributes": { "artwork": { "url": "https://cdn.example.com/{w}x{h}{c}.{f}" } }
                            }]
                        }
                    }
                }]
            }"#,
        )
        .unwrap();
        let albums =
            parse_library_collections_page_json(&albums_json, CatalogCollectionKind::Album, 0, 25)
                .expect("library albums");
        assert_eq!(
            albums.items[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/600x600bb.jpg")
        );

        let songs_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "i.song1",
                    "type": "library-songs",
                    "attributes": { "name": "Track Fallback", "artistName": "Artist A", "albumName": "LP", "durationInMillis": 195000 },
                    "relationships": {
                        "catalog": {
                            "data": [{
                                "id": "2002",
                                "type": "songs",
                                "attributes": { "artwork": { "url": "https://cdn.example.com/s/{w}x{h}bb.{f}" } }
                            }]
                        }
                    }
                }]
            }"#,
        )
        .unwrap();
        let songs = parse_library_songs_page_json(&songs_json, 0, 25).expect("library songs");
        assert_eq!(
            songs.items[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/s/600x600bb.jpg")
        );

        let recent_and_col_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "p.pl1",
                    "type": "library-playlists",
                    "attributes": { "name": "Fallback Mix", "curatorName": "Me" },
                    "relationships": {
                        "catalog": {
                            "data": [{
                                "id": "pl.u-123",
                                "type": "playlists",
                                "attributes": { "artwork": { "url": "https://cdn.example.com/p/{w}x{h}{c}.{f}" } }
                            }]
                        },
                        "tracks": { "data": [] }
                    }
                }]
            }"#,
        )
        .unwrap();
        let recent = parse_library_recently_added_page_json(&recent_and_col_json, 0, 25)
            .expect("recently added");
        assert_eq!(
            recent.items[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/p/600x600bb.jpg")
        );
        let col = parse_library_collection_json(
            &recent_and_col_json,
            CatalogCollectionKind::Playlist,
            "p.pl1",
        )
        .expect("library collection");
        assert_eq!(
            col.artwork_url.as_deref(),
            Some("https://cdn.example.com/p/600x600bb.jpg")
        );
    }

    #[test]
    fn aggregates_editorial_child_cards_into_parent_shelf_without_featured_splitting() {
        let j: Value = serde_json::from_str(
            r#"{
                "data": [{"id": "g1", "type": "groupings"}],
                "resources": {
                    "groupings": {
                        "g1": {
                            "id": "g1",
                            "type": "groupings",
                            "relationships": {"tabs": {"data": [{"id": "tab-default", "type": "editorial-elements"}]}}
                        }
                    },
                    "editorial-elements": {
                        "tab-default": {
                            "id": "tab-default",
                            "type": "editorial-elements",
                            "relationships": {
                                "children": {
                                    "data": [
                                        {"id": "hero-row", "type": "editorial-elements"},
                                        {"id": "hot-2026", "type": "editorial-elements"},
                                        {"id": "mv-only", "type": "editorial-elements"}
                                    ]
                                }
                            }
                        },
                        "hero-row": {
                            "id": "hero-row",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "316"},
                            "relationships": {
                                "children": {
                                    "data": [
                                        {"id": "hero-card-1", "type": "editorial-elements"},
                                        {"id": "hero-card-2", "type": "editorial-elements"},
                                        {"id": "hero-card-3", "type": "editorial-elements"}
                                    ]
                                }
                            }
                        },
                        "hero-card-1": {
                            "id": "hero-card-1",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "317"},
                            "relationships": {"contents": {"data": [{"id": "pl.h1", "type": "playlists"}]}}
                        },
                        "hero-card-2": {
                            "id": "hero-card-2",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "317"},
                            "relationships": {"contents": {"data": [{"id": "pl.h2", "type": "playlists"}]}}
                        },
                        "hero-card-3": {
                            "id": "hero-card-3",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "317", "designBadge": "正在巡演中"},
                            "relationships": {"contents": {"data": [{"id": "alb.h3", "type": "albums"}]}}
                        },
                        "hot-2026": {
                            "id": "hot-2026",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "326", "name": "2026 热门歌曲"},
                            "relationships": {"contents": {"data": [{"id": "pl.h1", "type": "playlists"}, {"id": "pl.h2", "type": "playlists"}]}}
                        },
                        "mv-only": {
                            "id": "mv-only",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "326", "name": "全新 MV"},
                            "relationships": {"contents": {"data": [{"id": "mv.1", "type": "music-videos"}]}}
                        }
                    },
                    "playlists": {
                        "pl.h1": {"id": "pl.h1", "type": "playlists", "attributes": {"name": "Mix 1", "curatorName": "Apple Music"}},
                        "pl.h2": {"id": "pl.h2", "type": "playlists", "attributes": {"name": "Mix 2", "curatorName": "Apple Music"}}
                    },
                    "albums": {
                        "alb.h3": {
                            "id": "alb.h3",
                            "type": "albums",
                            "attributes": {
                                "name": "New Album",
                                "artistName": "Artist",
                                "editorialArtwork": {
                                    "superHeroWide": {"url": "https://cdn.example.com/wide/{w}x{h}{c}.{f}", "width": 4320, "height": 1800}
                                }
                            }
                        }
                    },
                    "music-videos": {
                        "mv.1": {"id": "mv.1", "type": "music-videos", "attributes": {"name": "MV"}}
                    }
                }
            }"#,
        )
        .unwrap();

        let shelves = parse_editorial_groupings_map_json(&j, false);
        assert_eq!(shelves.len(), 2);
        assert_eq!(shelves[0].id, "hero-row");
        assert!(shelves[0].is_wide_hero);
        assert_eq!(shelves[0].items.len(), 1);
        assert_eq!(shelves[0].items[0].id, "alb.h3");
        assert!(shelves[0].items[0].has_wide_artwork);
        assert_eq!(shelves[0].items[0].subtitle, "正在巡演中");
        assert_eq!(
            shelves[0].items[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/wide/800x459sr.jpg")
        );
        assert_eq!(shelves[1].title, "2026 热门歌曲");
        assert!(!shelves[1].is_wide_hero);
        assert_eq!(shelves[1].items.len(), 2);

        // 验证无 wide editorialArtwork 的纯正方形歌单（如排行榜歌单）在 Hero 行不会强制裁为宽图，保留完整 600x600bb
        let square_hero: Value = serde_json::from_str(
            r#"{
                "data": [{"id": "g-sq", "type": "groupings"}],
                "resources": {
                    "groupings": {
                        "g-sq": {
                            "id": "g-sq",
                            "type": "groupings",
                            "relationships": {"tabs": {"data": [{"id": "tab-sq", "type": "editorial-elements"}]}}
                        }
                    },
                    "editorial-elements": {
                        "tab-sq": {
                            "id": "tab-sq",
                            "type": "editorial-elements",
                            "relationships": {"children": {"data": [{"id": "hero-sq", "type": "editorial-elements"}]}}
                        },
                        "hero-sq": {
                            "id": "hero-sq",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "316"},
                            "relationships": {"contents": {"data": [{"id": "pl.sq1", "type": "playlists"}]}}
                        }
                    },
                    "playlists": {
                        "pl.sq1": {
                            "id": "pl.sq1",
                            "type": "playlists",
                            "attributes": {
                                "name": "Square Only Chart",
                                "artwork": {"url": "https://cdn.example.com/sq/{w}x{h}{c}.{f}", "width": 2400, "height": 2400}
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        let sq_shelves = parse_editorial_groupings_map_json(&square_hero, false);
        assert_eq!(sq_shelves.len(), 1);
        assert!(sq_shelves[0].is_wide_hero);
        assert!(!sq_shelves[0].items[0].has_wide_artwork);
        assert_eq!(
            sq_shelves[0].items[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/sq/600x600bb.jpg")
        );
    }

    #[test]
    fn parses_apple_curator_multi_shelf_grouping_and_skips_empty_video_shelf() {
        let curator_grouping_json: Value = serde_json::from_str(
            r#"{
                "data": [{"id": "170724", "type": "groupings"}],
                "resources": {
                    "groupings": {
                        "170724": {
                            "id": "170724",
                            "type": "groupings",
                            "relationships": {"tabs": {"data": [{"id": "tab-kpop", "type": "editorial-elements"}]}}
                        }
                    },
                    "editorial-elements": {
                        "tab-kpop": {
                            "id": "tab-kpop",
                            "type": "editorial-elements",
                            "relationships": {
                                "children": {
                                    "data": [
                                        {"id": "k-hero", "type": "editorial-elements"},
                                        {"id": "k-pls", "type": "editorial-elements"},
                                        {"id": "k-vid", "type": "editorial-elements"},
                                        {"id": "k-artists", "type": "editorial-elements"}
                                    ]
                                }
                            }
                        },
                        "k-hero": {
                            "id": "k-hero",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "316"},
                            "relationships": {"children": {"data": [{"id": "k-hero-1", "type": "editorial-elements"}]}}
                        },
                        "k-hero-1": {
                            "id": "k-hero-1",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "317", "designBadge": "2026 年度最佳"},
                            "relationships": {"contents": {"data": [{"id": "pl.k1", "type": "playlists"}]}}
                        },
                        "k-pls": {
                            "id": "k-pls",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "326", "name": "歌单"},
                            "relationships": {"contents": {"data": [{"id": "pl.k2", "type": "playlists"}]}}
                        },
                        "k-vid": {
                            "id": "k-vid",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "326", "name": "视频"},
                            "relationships": {"contents": {"data": []}}
                        },
                        "k-artists": {
                            "id": "k-artists",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "326", "name": "我们喜欢的艺人"},
                            "relationships": {"contents": {"data": [{"id": "ar.k1", "type": "artists"}]}}
                        }
                    },
                    "playlists": {
                        "pl.k1": {
                            "id": "pl.k1",
                            "type": "playlists",
                            "attributes": {
                                "name": "KPOPWRLD: Best of 2026",
                                "editorialArtwork": {"subscriptionHero": {"url": "https://cdn.example.com/kp/{w}x{h}{c}.{f}", "width": 4320, "height": 1080}}
                            }
                        },
                        "pl.k2": {
                            "id": "pl.k2",
                            "type": "playlists",
                            "attributes": {
                                "name": "K-Pop Replay",
                                "artwork": {"url": "https://cdn.example.com/k2/{w}x{h}{c}.{f}", "width": 1080, "height": 1080}
                            }
                        }
                    },
                    "artists": {
                        "ar.k1": {
                            "id": "ar.k1",
                            "type": "artists",
                            "attributes": {"name": "NewJeans", "genreNames": ["K-Pop"], "artwork": {"url": "https://cdn.example.com/nj/{w}x{h}{c}.{f}", "width": 1200, "height": 1200}}
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let shelves = parse_editorial_groupings_map_json(&curator_grouping_json, false);
        assert_eq!(shelves.len(), 3);
        assert!(shelves[0].is_wide_hero);
        assert!(shelves[0].items[0].has_wide_artwork);
        assert_eq!(shelves[0].items[0].subtitle, "2026 年度最佳");
        assert_eq!(shelves[1].title, "歌单");
        assert_eq!(
            shelves[1].items[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/k2/600x600bb.jpg")
        );
        assert_eq!(shelves[2].title, "我们喜欢的艺人");
        assert_eq!(shelves[2].items[0].kind, DiscoveryItemKind::Artist);
    }

    #[test]
    fn deduplicates_editorial_radio_shelves_and_uses_highres_square_cc_artwork() {
        let radio_json: Value = serde_json::from_str(
            r#"{
                "data": [{"id": "g-rad", "type": "groupings"}],
                "resources": {
                    "groupings": {
                        "g-rad": {
                            "id": "g-rad",
                            "type": "groupings",
                            "relationships": {"tabs": {"data": [{"id": "tab-r", "type": "editorial-elements"}]}}
                        }
                    },
                    "editorial-elements": {
                        "tab-r": {
                            "id": "tab-r",
                            "type": "editorial-elements",
                            "relationships": {
                                "children": {
                                    "data": [
                                        {"id": "hot-st", "type": "editorial-elements"},
                                        {"id": "hot-st", "type": "editorial-elements"}
                                    ]
                                }
                            }
                        },
                        "hot-st": {
                            "id": "hot-st",
                            "type": "editorial-elements",
                            "attributes": {"editorialElementKind": "326", "name": "热门电台"},
                            "relationships": {
                                "contents": {
                                    "data": [
                                        {"id": "ra.985488923", "type": "stations"},
                                        {"id": "ra.985488923", "type": "stations"},
                                        {"id": "ra.live", "type": "stations"}
                                    ]
                                }
                            }
                        }
                    },
                    "stations": {
                        "ra.985488923": {
                            "id": "ra.985488923",
                            "type": "stations",
                            "attributes": {
                                "name": "嘻哈电台",
                                "isLive": false,
                                "kind": "editorial",
                                "playParams": {"format": "tracks"},
                                "artwork": {"url": "https://cdn.example.com/banner/{w}x{h}{c}.{f}", "width": 4320, "height": 1080}
                            }
                        },
                        "ra.live": {
                            "id": "ra.live",
                            "type": "stations",
                            "attributes": {"name": "Live Broadcast", "isLive": true, "playParams": {"format": "stream"}}
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let raw_shelves = parse_editorial_groupings_map_json(&radio_json, true);
        let radio = dedup_editorial_radio_shelves(raw_shelves);
        assert_eq!(radio.shelves.len(), 1);
        assert_eq!(radio.shelves[0].title, "热门电台");
        assert_eq!(radio.shelves[0].items.len(), 2);
        assert_eq!(
            radio.shelves[0].items[1].kind,
            DiscoveryItemKind::LiveStation
        );
        assert_eq!(radio.shelves[0].items[0].id, "ra.985488923");
        assert_eq!(
            radio.shelves[0].items[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/banner/600x600cc.jpg")
        );
    }

    #[test]
    fn parses_signed_in_multi_data_search_landing_with_short_names_bg_color_and_wide_art() {
        let json: Value = serde_json::from_str(
            r#"{
                "data": [
                    {"id": "15-replay", "type": "personal-recommendation"},
                    {"id": "15-curated", "type": "personal-recommendation"},
                    {"id": "15-browse", "type": "personal-recommendation"}
                ],
                "resources": {
                    "personal-recommendation": {
                        "15-replay": {
                            "id": "15-replay",
                            "type": "personal-recommendation",
                            "relationships": {"contents": {"data": [{"id": "6444321639", "type": "editorial-items"}]}}
                        },
                        "15-curated": {
                            "id": "15-curated",
                            "type": "personal-recommendation",
                            "relationships": {"contents": {"data": [{"id": "1019400042", "type": "apple-curators"}]}}
                        },
                        "15-browse": {
                            "id": "15-browse",
                            "type": "personal-recommendation",
                            "relationships": {
                                "contents": {
                                    "data": [
                                        {"id": "1019400042", "type": "apple-curators"},
                                        {"id": "989061415", "type": "apple-curators"},
                                        {"id": "170872", "type": "editorial-items"}
                                    ]
                                }
                            }
                        }
                    },
                    "editorial-items": {
                        "6444321639": {
                            "id": "6444321639",
                            "type": "editorial-items",
                            "attributes": {"link": {"feature": "external", "url": "https://replay.music.apple.com/cn"}}
                        },
                        "170872": {
                            "id": "170872",
                            "type": "editorial-items",
                            "attributes": {"name": "Music Videos", "link": {"url": "https://music.apple.com/cn/grouping/170872"}}
                        }
                    },
                    "apple-curators": {
                        "1019400042": {
                            "id": "1019400042",
                            "type": "apple-curators",
                            "attributes": {
                                "name": "Apple Music 国语流行",
                                "shortName": "国语流行",
                                "artwork": {"url": "https://cdn.example.com/sq/{w}x{h}{c}.{f}", "bgColor": "e46689"},
                                "editorialArtwork": {
                                    "subscriptionHero": {"url": "https://cdn.example.com/hero/{w}x{h}{c}.{f}", "width": 4320, "height": 1080}
                                }
                            }
                        },
                        "989061415": {
                            "id": "989061415",
                            "type": "apple-curators",
                            "attributes": {
                                "name": "Apple Music 嘻哈/说唱",
                                "shortName": "嘻哈/说唱",
                                "artwork": {"url": "https://cdn.example.com/hh/{w}x{h}{c}.{f}", "bgColor": "6b8ce9"}
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let categories = parse_search_landing_json(&json);
        assert_eq!(categories.len(), 2);
        assert_eq!(categories[0].name, "国语流行");
        assert_eq!(categories[0].bg_color.as_deref(), Some("e46689"));
        assert_eq!(
            categories[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/hero/640x360sr.jpg")
        );
        assert_eq!(categories[1].name, "嘻哈/说唱");
        assert_eq!(categories[1].bg_color.as_deref(), Some("6b8ce9"));
    }

    #[test]
    fn deduplicates_made_for_you_playlists_by_catalog_global_id_and_normalized_name() {
        let lib_json: Value = serde_json::from_str(
            r#"{
                "data": [
                    {
                        "id": "p.lib1",
                        "type": "library-playlists",
                        "attributes": {
                            "name": "你的精选集",
                            "playParams": {"id": "p.lib1", "globalId": "pl.pm-favs"}
                        },
                        "relationships": {
                            "catalog": {"data": [{"id": "pl.pm-favs", "type": "playlists"}]}
                        }
                    },
                    {
                        "id": "p.lib2",
                        "type": "library-playlists",
                        "attributes": {
                            "name": "音乐 新发现！"
                        }
                    }
                ]
            }"#,
        )
        .unwrap();
        let rec_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "6-mix",
                    "type": "personal-recommendation",
                    "relationships": {
                        "contents": {
                            "data": [
                                {"id": "pl.pm-favs", "type": "playlists"},
                                {"id": "pl.pm-discovery", "type": "playlists"},
                                {"id": "pl.pm-chill", "type": "playlists"}
                            ]
                        }
                    }
                }],
                "resources": {
                    "playlists": {
                        "pl.pm-favs": {
                            "id": "pl.pm-favs",
                            "type": "playlists",
                            "attributes": {"name": "你的精选集", "playlistType": "personal-mix"}
                        },
                        "pl.pm-discovery": {
                            "id": "pl.pm-discovery",
                            "type": "playlists",
                            "attributes": {"name": "音乐新发现", "playlistType": "personal-mix"}
                        },
                        "pl.pm-chill": {
                            "id": "pl.pm-chill",
                            "type": "playlists",
                            "attributes": {"name": "放松歌单", "playlistType": "personal-mix"}
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let merged = merge_and_dedup_made_for_you_playlists(Some(&lib_json), Some(&rec_json));
        assert_eq!(merged.len(), 3);
        let ids: Vec<&str> = merged.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["p.lib1", "p.lib2", "pl.pm-chill"]);
    }

    #[test]
    fn extracts_reporting_id_fallback_candidates_and_avoids_cropping_square_hero_cards() {
        let missing_song_json: Value = serde_json::from_str(
            r#"{
                "data": [{
                    "id": "i.XMDVN3Riv1PoYb4",
                    "type": "library-songs",
                    "attributes": {
                        "name": "巴拉莱卡 (The Rod)",
                        "artistName": "门尼",
                        "albumName": "门尼Ⅲ:贵族",
                        "durationInMillis": 210000,
                        "playParams": {
                            "id": "i.XMDVN3Riv1PoYb4",
                            "catalogId": "1872937404",
                            "reportingId": "1889323713",
                            "isLibrary": true,
                            "kind": "song"
                        }
                    }
                }]
            }"#,
        )
        .unwrap();
        let page = parse_library_songs_page_json(&missing_song_json, 0, 25).expect("songs");
        assert!(page.items[0].artwork_url.is_none());
        let raw_nodes = missing_song_json
            .get("data")
            .and_then(Value::as_array)
            .unwrap();
        let candidates = extract_missing_song_artwork_candidates(raw_nodes, &page.items);
        assert_eq!(
            candidates,
            vec![(0, vec!["1889323713".to_string(), "1872937404".to_string()])]
        );

        // 验证 Home Hero 货架不会把 1:1 专辑封面标记为 portrait 裁切，且专属推荐歌单强制走正方形方卡
        let home_json: Value = serde_json::from_str(
            r#"{
                "data": [
                    {
                        "id": "6-mix",
                        "type": "personal-recommendation",
                        "attributes": {
                            "title": {"stringForDisplay": "专属推荐歌单"},
                            "display": {"kind": "MusicNotesHeroShelf"}
                        },
                        "relationships": {
                            "contents": {"data": [{"id": "pl.pm-1", "type": "playlists"}]}
                        }
                    },
                    {
                        "id": "1-hero",
                        "type": "personal-recommendation",
                        "attributes": {
                            "title": {"stringForDisplay": "Top Picks"},
                            "display": {"kind": "MusicNotesHeroShelf"}
                        },
                        "relationships": {
                            "contents": {"data": [
                                {"id": "alb.sq", "type": "albums"},
                                {"id": "alb.tall", "type": "albums"}
                            ]}
                        }
                    }
                ],
                "resources": {
                    "playlists": {
                        "pl.pm-1": {
                            "id": "pl.pm-1",
                            "type": "playlists",
                            "attributes": {
                                "name": "音乐新发现",
                                "artwork": {"url": "https://cdn.example.com/banner/{w}x{h}{c}.{f}", "width": 4320, "height": 1080},
                                "editorialArtwork": {
                                    "superHeroTall": {"url": "https://cdn.example.com/tall/{w}x{h}{c}.{f}", "width": 1680, "height": 2240}
                                }
                            }
                        }
                    },
                    "albums": {
                        "alb.sq": {
                            "id": "alb.sq",
                            "type": "albums",
                            "attributes": {
                                "name": "Square Only Album",
                                "artistName": "Artist S",
                                "artwork": {"url": "https://cdn.example.com/sq/{w}x{h}bb.{f}", "width": 3000, "height": 3000}
                            }
                        },
                        "alb.tall": {
                            "id": "alb.tall",
                            "type": "albums",
                            "attributes": {
                                "name": "Tall Poster Album",
                                "artistName": "Artist T",
                                "artwork": {"url": "https://cdn.example.com/sq2/{w}x{h}bb.{f}", "width": 3000, "height": 3000},
                                "editorialArtwork": {
                                    "superHeroTall": {"url": "https://cdn.example.com/tall2/{w}x{h}bb.{f}", "width": 1680, "height": 2240}
                                }
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        let home = parse_home_recommendations_json(&home_json);
        assert_eq!(home.shelves.len(), 2);
        assert!(
            !home.shelves[0].is_hero,
            "专属推荐歌单 must render 1:1 square cards"
        );
        assert_eq!(
            home.shelves[0].items[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/banner/600x600cc.jpg"),
            "must resolve 4320x1080 square cards via center-crop cc without tall portrait distortion"
        );
        assert!(home.shelves[1].is_hero);
        assert!(!home.shelves[1].items[0].has_portrait_artwork);
        assert_eq!(
            home.shelves[1].items[0].artwork_url.as_deref(),
            Some("https://cdn.example.com/sq/600x600bb.jpg")
        );
        assert!(home.shelves[1].items[1].has_portrait_artwork);
        assert_eq!(
            home.shelves[1].items[1].artwork_url.as_deref(),
            Some("https://cdn.example.com/tall2/600x800bb.jpg")
        );
    }

    #[tokio::test]
    async fn library_albums_backfill_single_album_and_artist_station_work() {
        use crate::auth::{AuthError, DeveloperTokenProvider, SecretStorage, SecretString};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::Mutex as TokioMutex;

        #[derive(Default)]
        struct Store {
            tok: TokioMutex<Option<SecretString>>,
        }
        impl SecretStorage for Store {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(self.tok.lock().await.clone())
            }
            async fn save_media_user_token(&self, token: &SecretString) -> Result<(), AuthError> {
                *self.tok.lock().await = Some(token.clone());
                Ok(())
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                *self.tok.lock().await = None;
                Ok(())
            }
        }

        // Non-HTTP or malformed template URLs must be rejected so catalog fallback runs.
        assert_eq!(
            format_artwork_url("music-library://local/{w}x{h}.jpg", 600),
            None
        );
        assert_eq!(
            format_artwork_url("https://cdn.example.com/{w}x{h}{unknown}.{f}", 600),
            None
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let _method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");

                let (status, body) = if path.starts_with("/v1/me/library/albums?limit=") {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"l.jp8","type":"library-albums","attributes":{"name":"常夏☆サンシャイン / Wish Song 【第8話盤】 - Single","artistName":"Liella!"}}]}"#,
                    )
                } else if path.starts_with("/v1/me/library/albums?ids=l.jp8") {
                    // Simulate batch endpoint failing so single-album fallback must run.
                    ("400 Bad Request", r#"{"errors":[{"status":"400"}]}"#)
                } else if path.starts_with("/v1/me/library/albums/l.jp8?") {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"l.jp8","type":"library-albums","attributes":{"name":"常夏☆サンシャイン"},"relationships":{"catalog":{"data":[{"id":"1584001234","type":"albums"}]}}}]}"#,
                    )
                } else if path.starts_with("/v1/catalog/jp/albums?ids=1584001234") {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"1584001234","type":"albums","attributes":{"name":"常夏☆サンシャイン","artwork":{"url":"https://is1-ssl.mzstatic.com/image/thumb/Music/{w}x{h}bb.{f}","width":3000,"height":3000}}}]}"#,
                    )
                } else if path.starts_with("/v1/catalog/jp/songs/777111?") {
                    assert!(path.contains("include=artists,albums"));
                    (
                        "200 OK",
                        r#"{"data":[{"id":"777111","attributes":{"name":"Song"},"relationships":{"albums":{"data":[{"id":"123"}]}}}]}"#,
                    )
                } else if path == "/v1/catalog/jp/albums/123?extend=editorialVideo&platform=web" {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"123","attributes":{"editorialVideo":{"motionDetailSquare":{"video":"https://example.com/album.m3u8"}}}}]}"#,
                    )
                } else if path.starts_with("/v1/catalog/jp/albums/456?") {
                    ("200 OK", r#"{"data":[{"id":"456","attributes":{}}]}"#)
                } else if path.starts_with("/v1/me/library/artists/r.art9?") {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"r.art9","type":"library-artists","attributes":{"name":"Baekhyun"},"relationships":{"catalog":{"data":[{"id":"900900","type":"artists"}]}}}]}"#,
                    )
                } else if path.starts_with("/v1/catalog/jp/artists/900900/station") {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"ra.a-900900","type":"stations","attributes":{"name":"Baekhyun Station"}}]}"#,
                    )
                } else if path.starts_with("/v1/me/stations/next-tracks/ra.a-900900?") {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"777111","type":"songs","attributes":{"name":"Candy","artistName":"Baekhyun","albumName":"Delight","durationInMillis":227000}}]}"#,
                    )
                } else {
                    ("404 Not Found", r#"{"errors":[{"status":"404"}]}"#)
                };

                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let base_url = format!("http://{addr}");
        let http = Client::new();
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            base_url.clone(),
            Some("dev-token".to_string()),
            None,
        ));
        let store = Arc::new(Store::default());
        let auth = Arc::new(AuthSessionManager::new(dev, store));
        auth.import_media_user_token(SecretString::new("user-token".to_string()))
            .await
            .unwrap();
        let amp = AmpClient::with_base_url(http, auth, base_url);

        let albums = amp.fetch_library_albums("jp", 25, 0).await.unwrap();
        assert_eq!(albums.items.len(), 1);
        assert_eq!(
            albums.items[0].artwork_url.as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/thumb/Music/600x600bb.jpg")
        );

        let station = amp.create_artist_station("jp", "r.art9", 10).await.unwrap();
        assert_eq!(station.station_id, "ra.a-900900");
        assert_eq!(station.station_name.as_deref(), Some("Baekhyun Station"));
        assert_eq!(station.tracks.len(), 1);
        assert_eq!(station.tracks[0].name, "Candy");

        // 缺失专辑 ID 的电台歌曲和恢复队列走曲目关系。已知 ID 时直接请求专辑。
        assert_eq!(
            amp.fetch_album_motion_artwork("jp", &station.tracks[0].id, None)
                .await
                .unwrap()
                .as_deref(),
            Some("https://example.com/album.m3u8")
        );
        assert_eq!(
            amp.fetch_album_motion_artwork("jp", "888", Some("456"))
                .await
                .unwrap(),
            None
        );

        server.abort();
    }
}
