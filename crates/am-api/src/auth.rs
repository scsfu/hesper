//! Apple Music 三要素认证与系统密钥环存储（M1b CP1）。
//!
//! 安全边界：
//! - 绝不记录或打印明文 `developer-token`、`media-user-token` 与 Cookie 内容；
//! - `media-user-token` 仅通过 `oo7 0.7.3` (`org.freedesktop.secrets`) 加密保存，绝不回退明文落盘；
//! - `401/403` 恢复最多强制刷新一次 `developer-token` 并重放幂等请求，再败则冻结 Prefetch 并提示重新导入。

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use am_core::HesperConfig;
use am_core::config::ENV_HESPER_DEV_TOKEN;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use directories::ProjectDirs;
use oo7::{Keyring, Secret};
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const APPLE_MUSIC_WEB_URL: &str = "https://music.apple.com/";
const TOKEN_REFRESH_LEAD_SECS: u64 = 3_600;
const KEYRING_ATTRS: [(&str, &str); 3] = [
    ("application", "hesper"),
    ("service", "apple-music"),
    ("key", "media-user-token"),
];

/// 带自动内存擦除与脱敏 `Debug` 的敏感字符串包装。
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 输出脱敏摘要（仅长度与极短前后缀提示，禁止用于还原）。
    pub fn mask(&self) -> String {
        format!("<redacted len={}>", self.0.len())
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretString(\"<redacted len={}>\")", self.0.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeveloperTokenSource {
    EnvOverride,
    TomlOverride,
    XdgCache,
    WebJsExtracted,
}

#[derive(Debug, Clone)]
pub struct ResolvedDeveloperToken {
    pub token: SecretString,
    pub source: DeveloperTokenSource,
    pub exp_unix: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthSessionState {
    Ready,
    ReauthRequired { reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("HTTP 请求失败: {0}")]
    Http(#[from] reqwest::Error),
    #[error("I/O 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 解析错误: {0}")]
    Json(#[from] serde_json::Error),
    #[error("系统密钥环被锁定，请先解锁桌面密钥环（gnome-keyring / KWallet）：{0}")]
    KeyringLocked(String),
    #[error("系统密钥环不可用（禁止回退为明文文件存储）：{0}")]
    Keyring(String),
    #[error(
        "无法从 music.apple.com 提取 developer-token：{0}（可通过 {ENV_HESPER_DEV_TOKEN} 或 config.toml 手动覆盖）"
    )]
    DevTokenExtractionFailed(String),
    #[error("Netscape Cookie 格式无效：{0}")]
    InvalidCookieFormat(String),
    #[error("Cookie 中未找到域名为 music.apple.com 的 media-user-token")]
    CookieNotFound,
    #[error("导入的 media-user-token Cookie 已过期")]
    CookieExpired,
    #[error("media-user-token 无效：{0}")]
    InvalidToken(String),
    #[error(
        "Apple Music 会话已失效（401/403）：{0}。请通过外部浏览器重新导出 cookies.txt 并执行 `hesper smoke import-cookie` 或在设置中重新导入 Token"
    )]
    MediaUserTokenExpired(String),
    #[error("Apple Music 登录账号已改变，请重试操作")]
    SessionChanged,
}

#[derive(Debug)]
pub enum AuthCallError<E> {
    Unauthorized { status: u16, detail: String },
    Other(E),
}

#[derive(Debug, thiserror::Error)]
pub enum AuthRecoveryError<E> {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error("{0}")]
    Call(E),
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedDevTokenDisk {
    token: String,
    exp_unix: Option<u64>,
    fetched_unix: u64,
}

/// 异步系统密钥环抽象（生产实现为 `KeyringStore`，仅 `#[cfg(test)]` 可用内存替身）。
pub trait SecretStorage: Send + Sync {
    fn save_media_user_token(
        &self,
        token: &SecretString,
    ) -> impl Future<Output = Result<(), AuthError>> + Send;

    fn load_media_user_token(
        &self,
    ) -> impl Future<Output = Result<Option<SecretString>, AuthError>> + Send;

    fn delete_media_user_token(&self) -> impl Future<Output = Result<(), AuthError>> + Send;
}

/// 基于纯 Rust `oo7 0.7.3` (`org.freedesktop.secrets`) 的加密密钥环存储。
pub struct KeyringStore {
    init_lock: Mutex<()>,
    cached_keyring: RwLock<Option<Arc<Keyring>>>,
}

impl Default for KeyringStore {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyringStore {
    pub fn new() -> Self {
        Self {
            init_lock: Mutex::new(()),
            cached_keyring: RwLock::new(None),
        }
    }

    async fn keyring(&self) -> Result<Arc<Keyring>, AuthError> {
        if let Some(kg) = self.cached_keyring.read().await.as_ref() {
            return Ok(Arc::clone(kg));
        }
        let _guard = self.init_lock.lock().await;
        if let Some(kg) = self.cached_keyring.read().await.as_ref() {
            return Ok(Arc::clone(kg));
        }
        let kg = Arc::new(Keyring::new().await.map_err(map_oo7_error)?);
        *self.cached_keyring.write().await = Some(Arc::clone(&kg));
        Ok(kg)
    }
}

impl SecretStorage for KeyringStore {
    async fn save_media_user_token(&self, token: &SecretString) -> Result<(), AuthError> {
        let kg = self.keyring().await?;
        kg.create_item(
            "Hesper Apple Music media-user-token",
            &KEYRING_ATTRS,
            Secret::text(token.expose()),
            true,
        )
        .await
        .map_err(map_oo7_error)?;
        Ok(())
    }

    async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
        let kg = self.keyring().await?;
        let items = kg
            .search_items(&KEYRING_ATTRS)
            .await
            .map_err(map_oo7_error)?;
        let Some(item) = items.into_iter().next() else {
            return Ok(None);
        };
        let secret = item.secret().await.map_err(map_oo7_error)?;
        let raw = match &secret {
            Secret::Text(s) => s.clone(),
            Secret::Blob(b) => String::from_utf8(b.clone())
                .map_err(|_| AuthError::Keyring("密钥环内媒体凭证不是有效 UTF-8".to_string()))?,
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        Ok(Some(SecretString::new(trimmed.to_string())))
    }

    async fn delete_media_user_token(&self) -> Result<(), AuthError> {
        let kg = self.keyring().await?;
        kg.delete(&KEYRING_ATTRS).await.map_err(map_oo7_error)?;
        Ok(())
    }
}

fn map_oo7_error(err: oo7::Error) -> AuthError {
    match &err {
        oo7::Error::DBus(oo7::dbus::Error::Service(oo7::dbus::ServiceError::IsLocked(msg))) => {
            AuthError::KeyringLocked(msg.clone())
        }
        oo7::Error::DBus(oo7::dbus::Error::Dismissed) => {
            AuthError::KeyringLocked("系统密钥环解锁弹窗被取消".to_string())
        }
        oo7::Error::File(file_err) if matches!(**file_err, oo7::file::Error::Locked) => {
            AuthError::KeyringLocked("文件密钥环已锁定".to_string())
        }
        _ => AuthError::Keyring(err.to_string()),
    }
}

/// 解析手动覆盖逃生口：`HESPER_DEV_TOKEN` 环境变量 > `config.toml`。
pub fn resolve_override_with(
    env_val: Option<&str>,
    toml_val: Option<&str>,
) -> Option<(SecretString, DeveloperTokenSource)> {
    if let Some(raw) = env_val.map(str::trim).filter(|s| !s.is_empty()) {
        return Some((
            SecretString::new(raw.to_string()),
            DeveloperTokenSource::EnvOverride,
        ));
    }
    if let Some(raw) = toml_val.map(str::trim).filter(|s| !s.is_empty()) {
        return Some((
            SecretString::new(raw.to_string()),
            DeveloperTokenSource::TomlOverride,
        ));
    }
    None
}

/// 从 `https://music.apple.com` HTML 页面匹配入口 JS 路径（`/assets/index~*.js` 等）。
pub fn extract_index_js_path(html: &str) -> Option<String> {
    let re = Regex::new(r#"/((?:assets/)?index[~-][^/"'\s>]+\.js)"#).ok()?;
    re.captures(html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// 从前端 JS Bundle 中提取合法的 Apple Music `developer-token` JWT。
pub fn extract_jwt_from_js(js: &str) -> Option<String> {
    let re = Regex::new(r"eyJ[A-Za-z0-9_\-]+\.eyJ[A-Za-z0-9_\-]+\.[A-Za-z0-9_\-]+").ok()?;
    for mat in re.find_iter(js) {
        let candidate = mat.as_str();
        if parse_jwt_exp(candidate).is_some() {
            return Some(candidate.to_string());
        }
    }
    None
}

/// 解析 JWT Payload 中的 `exp` 秒级时间戳。
pub fn parse_jwt_exp(jwt: &str) -> Option<u64> {
    let mut parts = jwt.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    v.get("exp").and_then(|e| e.as_u64()).filter(|&t| t > 0)
}

/// 从 Netscape `cookies.txt` 文本中解析 `music.apple.com` 的 `media-user-token`。
pub fn parse_media_user_token_from_netscape_cookies(
    raw: &str,
    now_unix: u64,
) -> Result<SecretString, AuthError> {
    let mut matched: Option<(String, u64)> = None;

    for (line_idx, raw_line) in raw.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let line = if let Some(rest) = trimmed.strip_prefix("#HttpOnly_") {
            rest
        } else if trimmed.starts_with('#') {
            continue;
        } else {
            trimmed
        };

        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 7 {
            return Err(AuthError::InvalidCookieFormat(format!(
                "第 {} 行列数不足（需要 Netscape 7 列制表符分隔）",
                line_idx + 1
            )));
        }

        let domain = cols[0].trim().trim_start_matches('.').to_ascii_lowercase();
        let expires = cols[4].trim().parse::<u64>().unwrap_or(0);
        let name = cols[5].trim();
        let value = cols[6].trim();

        if domain == "music.apple.com" && name == "media-user-token" && !value.is_empty() {
            matched = Some((value.to_string(), expires));
        }
    }

    let Some((val, expires)) = matched else {
        return Err(AuthError::CookieNotFound);
    };
    if expires > 0 && expires < now_unix {
        return Err(AuthError::CookieExpired);
    }
    validate_media_user_token(&val)
}

pub fn parse_media_user_token_from_file(path: &Path) -> Result<SecretString, AuthError> {
    let raw = std::fs::read_to_string(path)?;
    parse_media_user_token_from_netscape_cookies(&raw, current_unix_secs())
}

pub fn validate_media_user_token(raw: &str) -> Result<SecretString, AuthError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AuthError::InvalidToken("Token 不能为空".to_string()));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(AuthError::InvalidToken(
            "Token 包含非法空白或控制字符".to_string(),
        ));
    }
    Ok(SecretString::new(trimmed.to_string()))
}

pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 自动抓取与缓存 Apple Music `developer-token`，并保留环境变量/TOML 手动覆盖逃生口。
pub struct DeveloperTokenProvider {
    http: Client,
    base_web_url: String,
    toml_override: Option<String>,
    cache_path: Option<PathBuf>,
    mem_cache: RwLock<Option<ResolvedDeveloperToken>>,
    refresh_lock: Mutex<()>,
}

impl DeveloperTokenProvider {
    pub fn from_config(http: Client, config: &HesperConfig) -> Self {
        let cache_path = ProjectDirs::from("io", "hesper", "hesper")
            .map(|d| d.cache_dir().join("developer_token.json"));
        Self {
            http,
            base_web_url: APPLE_MUSIC_WEB_URL.to_string(),
            toml_override: config.developer_token_override.clone(),
            cache_path,
            mem_cache: RwLock::new(None),
            refresh_lock: Mutex::new(()),
        }
    }

    /// 供离线单元测试注入本地 HTTP 地址与临时缓存路径。
    pub fn with_custom_endpoints(
        http: Client,
        base_web_url: impl Into<String>,
        toml_override: Option<String>,
        cache_path: Option<PathBuf>,
    ) -> Self {
        Self {
            http,
            base_web_url: base_web_url.into(),
            toml_override,
            cache_path,
            mem_cache: RwLock::new(None),
            refresh_lock: Mutex::new(()),
        }
    }

    pub async fn get_token(
        &self,
        force_refresh: bool,
    ) -> Result<ResolvedDeveloperToken, AuthError> {
        let env_val = std::env::var(ENV_HESPER_DEV_TOKEN).ok();
        if let Some((token, source)) =
            resolve_override_with(env_val.as_deref(), self.toml_override.as_deref())
        {
            let exp_unix = parse_jwt_exp(token.expose());
            return Ok(ResolvedDeveloperToken {
                token,
                source,
                exp_unix,
            });
        }

        let now = current_unix_secs();
        if !force_refresh {
            if let Some(cached) = self.mem_cache.read().await.as_ref()
                && is_token_fresh(cached.exp_unix, now)
            {
                return Ok(cached.clone());
            }
            if let Some(disk_tok) = self.load_disk_cache(now).await {
                *self.mem_cache.write().await = Some(disk_tok.clone());
                return Ok(disk_tok);
            }
        }

        let _guard = self.refresh_lock.lock().await;
        if !force_refresh
            && let Some(cached) = self.mem_cache.read().await.as_ref()
            && is_token_fresh(cached.exp_unix, current_unix_secs())
        {
            return Ok(cached.clone());
        }

        let extracted = self.fetch_from_web().await?;
        self.save_disk_cache(&extracted).await;
        *self.mem_cache.write().await = Some(extracted.clone());
        Ok(extracted)
    }

    async fn fetch_from_web(&self) -> Result<ResolvedDeveloperToken, AuthError> {
        let html = self
            .http
            .get(&self.base_web_url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;

        let js_rel = extract_index_js_path(&html).ok_or_else(|| {
            AuthError::DevTokenExtractionFailed("首页 HTML 中未匹配到 index JS 入口".to_string())
        })?;
        let base = url::Url::parse(&self.base_web_url)
            .map_err(|e| AuthError::DevTokenExtractionFailed(format!("基础 URL 无效: {e}")))?;
        let js_url = base
            .join(&js_rel)
            .map_err(|e| AuthError::DevTokenExtractionFailed(format!("拼接 JS URL 失败: {e}")))?;

        let js_body = self
            .http
            .get(js_url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;

        let jwt = extract_jwt_from_js(&js_body).ok_or_else(|| {
            AuthError::DevTokenExtractionFailed("前端 JS 中未提取到有效 JWT".to_string())
        })?;
        let exp_unix = parse_jwt_exp(&jwt);
        Ok(ResolvedDeveloperToken {
            token: SecretString::new(jwt),
            source: DeveloperTokenSource::WebJsExtracted,
            exp_unix,
        })
    }

    async fn load_disk_cache(&self, now_unix: u64) -> Option<ResolvedDeveloperToken> {
        let path = self.cache_path.as_ref()?;
        let raw = tokio::fs::read_to_string(path).await.ok()?;
        let cached: CachedDevTokenDisk = serde_json::from_str(&raw).ok()?;
        if cached.token.trim().is_empty() || !is_token_fresh(cached.exp_unix, now_unix) {
            return None;
        }
        Some(ResolvedDeveloperToken {
            token: SecretString::new(cached.token),
            source: DeveloperTokenSource::XdgCache,
            exp_unix: cached.exp_unix,
        })
    }

    async fn save_disk_cache(&self, resolved: &ResolvedDeveloperToken) {
        let Some(path) = self.cache_path.as_ref() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        let disk = CachedDevTokenDisk {
            token: resolved.token.expose().to_string(),
            exp_unix: resolved.exp_unix,
            fetched_unix: current_unix_secs(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&disk) {
            let tmp = path.with_extension("json.tmp");
            if tokio::fs::write(&tmp, json.as_bytes()).await.is_ok() {
                let _ = tokio::fs::rename(&tmp, path).await;
            }
        }
    }
}

fn is_token_fresh(exp_unix: Option<u64>, now_unix: u64) -> bool {
    match exp_unix {
        Some(exp) => exp > now_unix.saturating_add(TOKEN_REFRESH_LEAD_SECS),
        None => false,
    }
}

/// 统一管理 `developer-token` + `media-user-token` 内存缓存及 `401/403` 恢复状态机。
pub struct AuthSessionManager<S: SecretStorage = KeyringStore> {
    dev_provider: Arc<DeveloperTokenProvider>,
    storage: Arc<S>,
    media_user_token: RwLock<Option<SecretString>>,
    state: RwLock<AuthSessionState>,
    identity_update: Mutex<()>,
    generation: AtomicU64,
}

/// A request sequence keeps one identity even if credentials are imported while
/// it waits for another operation. The token remains memory-only and redacted.
pub(crate) struct BoundAuthSession {
    generation: u64,
    media_user_token: Option<SecretString>,
}

impl BoundAuthSession {
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

impl<S: SecretStorage> AuthSessionManager<S> {
    pub fn new(dev_provider: Arc<DeveloperTokenProvider>, storage: Arc<S>) -> Self {
        Self {
            dev_provider,
            storage,
            media_user_token: RwLock::new(None),
            state: RwLock::new(AuthSessionState::Ready),
            identity_update: Mutex::new(()),
            generation: AtomicU64::new(0),
        }
    }

    /// Changes whenever credentials are imported, cleared, or frozen.
    pub fn auth_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(crate) fn ensure_session_current(
        &self,
        session: &BoundAuthSession,
    ) -> Result<(), AuthError> {
        if self.auth_generation() != session.generation {
            return Err(AuthError::SessionChanged);
        }
        Ok(())
    }

    pub async fn session_state(&self) -> AuthSessionState {
        self.state.read().await.clone()
    }

    /// 遇到 401/403 冻结后立即禁止 Prefetch Worker 继续后台请求。
    pub async fn is_prefetch_allowed(&self) -> bool {
        matches!(*self.state.read().await, AuthSessionState::Ready)
    }

    pub async fn developer_token(
        &self,
        force_refresh: bool,
    ) -> Result<ResolvedDeveloperToken, AuthError> {
        self.dev_provider.get_token(force_refresh).await
    }

    /// 读取 `media-user-token`（优先内存缓存，其次通过 `oo7` 系统密钥环查询）。
    pub async fn media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
        Ok(self.bind_session().await?.media_user_token)
    }

    pub(crate) async fn bind_session(&self) -> Result<BoundAuthSession, AuthError> {
        // Loading from the keyring and replacing an identity must be ordered so
        // a slow old load cannot restore credentials after an import or logout.
        let _identity_guard = self.identity_update.lock().await;
        if let AuthSessionState::ReauthRequired { reason } = &*self.state.read().await {
            return Err(AuthError::MediaUserTokenExpired(reason.clone()));
        }
        if let Some(tok) = self.media_user_token.read().await.as_ref() {
            return Ok(BoundAuthSession {
                generation: self.auth_generation(),
                media_user_token: Some(tok.clone()),
            });
        }
        let loaded = self.storage.load_media_user_token().await?;
        if let Some(ref tok) = loaded {
            *self.media_user_token.write().await = Some(tok.clone());
        }
        Ok(BoundAuthSession {
            generation: self.auth_generation(),
            media_user_token: loaded,
        })
    }

    /// 导入新的 `media-user-token` 至系统密钥环并恢复 `Ready` 状态。
    pub async fn import_media_user_token(&self, token: SecretString) -> Result<(), AuthError> {
        let _identity_guard = self.identity_update.lock().await;
        // Invalidate operations as soon as replacement starts so requests
        // already waiting on per-playlist locks cannot proceed as the old user.
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.storage.save_media_user_token(&token).await?;
        *self.media_user_token.write().await = Some(token);
        *self.state.write().await = AuthSessionState::Ready;
        tracing::info!("已安全导入 media-user-token 至系统密钥环");
        Ok(())
    }

    pub async fn clear_media_user_token(&self) -> Result<(), AuthError> {
        let _identity_guard = self.identity_update.lock().await;
        self.generation.fetch_add(1, Ordering::AcqRel);
        {
            let mut guard = self.media_user_token.write().await;
            if let Some(ref mut tok) = *guard {
                tok.zeroize();
            }
            *guard = None;
        }
        self.storage.delete_media_user_token().await
    }

    /// 执行需鉴权的 API 调用，严格执行 `401/403` 恢复状态机：
    /// 1. 首次 401/403 → 强制刷新一次 `developer-token`；
    /// 2. 幂等请求用新 `developer-token` 重放一次；
    /// 3. 仍 401/403（或非幂等）→ 零化内存 `media-user-token`、冻结 Prefetch、进 `ReauthRequired` 并明确提示重导。
    pub async fn execute_with_auth_recovery<T, E, F, Fut>(
        &self,
        is_idempotent: bool,
        require_user_token: bool,
        op: F,
    ) -> Result<T, AuthRecoveryError<E>>
    where
        F: FnMut(SecretString, Option<SecretString>) -> Fut,
        Fut: Future<Output = Result<T, AuthCallError<E>>>,
    {
        let session = self.bind_session().await?;
        self.execute_with_bound_auth_recovery(&session, is_idempotent, require_user_token, op)
            .await
    }

    pub(crate) async fn execute_with_bound_auth_recovery<T, E, F, Fut>(
        &self,
        session: &BoundAuthSession,
        is_idempotent: bool,
        require_user_token: bool,
        mut op: F,
    ) -> Result<T, AuthRecoveryError<E>>
    where
        F: FnMut(SecretString, Option<SecretString>) -> Fut,
        Fut: Future<Output = Result<T, AuthCallError<E>>>,
    {
        self.ensure_session_current(session)?;
        let dev = self.dev_provider.get_token(false).await?;
        self.ensure_session_current(session)?;
        let user_tok = session.media_user_token.clone();
        if require_user_token && user_tok.is_none() {
            return Err(AuthRecoveryError::Auth(AuthError::MediaUserTokenExpired(
                "尚未导入 media-user-token".to_string(),
            )));
        }

        match op(dev.token, user_tok.clone()).await {
            Ok(v) => Ok(v),
            Err(AuthCallError::Other(e)) => Err(AuthRecoveryError::Call(e)),
            Err(AuthCallError::Unauthorized { status, detail }) => {
                self.ensure_session_current(session)?;
                tracing::warn!(
                    status,
                    "Apple Music 返回鉴权拒绝，尝试强制刷新一次 developer-token"
                );
                let refreshed = self.dev_provider.get_token(true).await?;
                self.ensure_session_current(session)?;
                if is_idempotent {
                    match op(refreshed.token, user_tok).await {
                        Ok(v) => return Ok(v),
                        Err(AuthCallError::Other(e)) => return Err(AuthRecoveryError::Call(e)),
                        Err(AuthCallError::Unauthorized {
                            status: s2,
                            detail: d2,
                        }) => {
                            let reason = format!("HTTP {s2} ({d2})");
                            self.freeze_reauth(session.generation, reason.clone())
                                .await?;
                            return Err(AuthRecoveryError::Auth(AuthError::MediaUserTokenExpired(
                                reason,
                            )));
                        }
                    }
                }

                let reason = format!("HTTP {status} ({detail})");
                self.freeze_reauth(session.generation, reason.clone())
                    .await?;
                Err(AuthRecoveryError::Auth(AuthError::MediaUserTokenExpired(
                    reason,
                )))
            }
        }
    }

    async fn freeze_reauth(&self, generation: u64, reason: String) -> Result<(), AuthError> {
        let _identity_guard = self.identity_update.lock().await;
        if self.auth_generation() != generation {
            return Err(AuthError::SessionChanged);
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
        {
            let mut guard = self.media_user_token.write().await;
            if let Some(ref mut tok) = *guard {
                tok.zeroize();
            }
            *guard = None;
        }
        *self.state.write().await = AuthSessionState::ReauthRequired { reason };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct InMemorySecretStore {
        slot: Mutex<Option<SecretString>>,
    }

    impl InMemorySecretStore {
        fn with_token(tok: Option<&str>) -> Self {
            Self {
                slot: Mutex::new(tok.map(|s| SecretString::new(s.to_string()))),
            }
        }
    }

    impl SecretStorage for InMemorySecretStore {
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

    fn make_fake_jwt(exp_unix: u64) -> String {
        let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES256","typ":"JWT"}"#);
        let p = URL_SAFE_NO_PAD.encode(format!(r#"{{"iss":"APPLE","exp":{exp_unix}}}"#).as_bytes());
        format!("{h}.{p}.signature_part")
    }

    #[test]
    fn secret_string_debug_never_exposes_plaintext() {
        let s = SecretString::new("super_secret_mut_token_12345".to_string());
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("super_secret"));
        assert!(dbg.contains("redacted"));
        assert!(!s.mask().contains("super_secret"));
    }

    fn test_auth_session() -> AuthSessionManager<InMemorySecretStore> {
        AuthSessionManager::new(
            Arc::new(DeveloperTokenProvider::with_custom_endpoints(
                Client::new(),
                "http://127.0.0.1:9/",
                Some("synthetic-developer-token".to_owned()),
                None,
            )),
            Arc::new(InMemorySecretStore::with_token(Some("synthetic-user-a"))),
        )
    }

    #[tokio::test]
    async fn auth_generation_changes_on_reimport_and_clear_and_rejects_old_binding() {
        let mgr = test_auth_session();
        let bound = mgr.bind_session().await.expect("bind identity");
        let initial = mgr.auth_generation();
        mgr.import_media_user_token(SecretString::new("synthetic-user-b"))
            .await
            .expect("import replacement");
        assert_eq!(mgr.auth_generation(), initial + 1);
        let calls = AtomicUsize::new(0);
        let result: Result<(), AuthRecoveryError<()>> = mgr
            .execute_with_bound_auth_recovery(&bound, true, true, |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(()) }
            })
            .await;
        assert!(matches!(
            result,
            Err(AuthRecoveryError::Auth(AuthError::SessionChanged))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        mgr.import_media_user_token(SecretString::new("synthetic-user-b"))
            .await
            .expect("reimport signed-in identity");
        assert_eq!(mgr.auth_generation(), initial + 2);
        mgr.clear_media_user_token().await.expect("clear identity");
        assert_eq!(mgr.auth_generation(), initial + 3);
        assert!(
            mgr.media_user_token()
                .await
                .expect("cleared token")
                .is_none()
        );
    }

    #[tokio::test]
    async fn late_unauthorized_responses_cannot_retry_or_freeze_replacement_identity() {
        // Cover a replacement during the first request and during the dev-token
        // retry. Neither response may clear the newly imported credentials.
        for replace_on_attempt in [0, 1] {
            let mgr = test_auth_session();
            let initial = mgr.auth_generation();
            let calls = AtomicUsize::new(0);
            let mgr_ref = &mgr;
            let result: Result<(), AuthRecoveryError<()>> = mgr
                .execute_with_auth_recovery(true, true, |_, token| {
                    let attempt = calls.fetch_add(1, Ordering::SeqCst);
                    async move {
                        assert!(token.is_some());
                        if attempt == replace_on_attempt {
                            mgr_ref
                                .import_media_user_token(SecretString::new("synthetic-user-b"))
                                .await
                                .expect("replace identity during request");
                        }
                        Err(AuthCallError::Unauthorized {
                            status: 401,
                            detail: "synthetic authorization rejection".to_owned(),
                        })
                    }
                })
                .await;
            assert!(matches!(
                result,
                Err(AuthRecoveryError::Auth(AuthError::SessionChanged))
            ));
            assert_eq!(calls.load(Ordering::SeqCst), replace_on_attempt + 1);
            assert_eq!(mgr.auth_generation(), initial + 1);
            assert!(matches!(mgr.session_state().await, AuthSessionState::Ready));
            assert_eq!(
                mgr.media_user_token().await.expect("new identity"),
                Some(SecretString::new("synthetic-user-b"))
            );
        }
    }

    #[test]
    fn override_priority_prefers_env_over_toml() {
        let both = resolve_override_with(Some(" env-tok "), Some("toml-tok"));
        assert_eq!(
            both.as_ref().map(|(t, s)| (t.expose(), *s)),
            Some(("env-tok", DeveloperTokenSource::EnvOverride))
        );

        let toml_only = resolve_override_with(Some("   "), Some(" toml-tok "));
        assert_eq!(
            toml_only.as_ref().map(|(t, s)| (t.expose(), *s)),
            Some(("toml-tok", DeveloperTokenSource::TomlOverride))
        );

        assert!(resolve_override_with(None, Some("")).is_none());
    }

    #[test]
    fn extract_index_js_and_jwt_from_fixtures() {
        let html =
            r#"<html><script type="module" src="/assets/index~B8RKPfmaCI.js"></script></html>"#;
        assert_eq!(
            extract_index_js_path(html).as_deref(),
            Some("assets/index~B8RKPfmaCI.js")
        );

        let jwt = make_fake_jwt(2_000_000_000);
        let js = format!("const ignored=\"eyJaaaa.eyJbbbb.cccc\";const devToken=\"{jwt}\";");
        assert_eq!(extract_jwt_from_js(&js).as_deref(), Some(jwt.as_str()));
    }

    #[test]
    fn netscape_cookie_parser_handles_httponly_and_expiry() {
        let cookies = "\
# Netscape HTTP Cookie File
#HttpOnly_.music.apple.com\tTRUE\t/\tTRUE\t1999999999\tmedia-user-token\tAmUserTok==
.example.com\tTRUE\t/\tFALSE\t1999999999\tmedia-user-token\twrong-domain
";
        let tok = parse_media_user_token_from_netscape_cookies(cookies, 1_700_000_000)
            .expect("valid cookie");
        assert_eq!(tok.expose(), "AmUserTok==");

        let expired = parse_media_user_token_from_netscape_cookies(cookies, 2_100_000_000);
        assert!(matches!(expired, Err(AuthError::CookieExpired)));
    }

    #[tokio::test]
    async fn dev_token_provider_extracts_from_local_http_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let expected_jwt = make_fake_jwt(current_unix_secs() + 86_400);
        let jwt_clone = expected_jwt.clone();

        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.expect("read");
                let req = String::from_utf8_lossy(&buf[..n]);
                let (ct, body) = if req.contains("index~test123.js") {
                    (
                        "application/javascript",
                        format!("export const TOKEN=\"{jwt_clone}\";"),
                    )
                } else {
                    (
                        "text/html",
                        r#"<script src="/assets/index~test123.js"></script>"#.to_string(),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.expect("write");
            }
        });

        let temp_cache = std::env::temp_dir().join(format!(
            "hesper-devtok-{}-{}.json",
            std::process::id(),
            current_unix_secs()
        ));
        let provider = DeveloperTokenProvider::with_custom_endpoints(
            Client::new(),
            format!("http://{addr}/"),
            None,
            Some(temp_cache.clone()),
        );

        let res = provider.get_token(true).await.expect("extract");
        assert_eq!(res.token.expose(), expected_jwt);
        assert_eq!(res.source, DeveloperTokenSource::WebJsExtracted);

        // 第二次命中内存/磁盘缓存，不再访问已退出监听的 HTTP 服务
        let res2 = provider.get_token(false).await.expect("cached");
        assert_eq!(res2.token.expose(), expected_jwt);
        let _ = std::fs::remove_file(&temp_cache);
    }

    #[tokio::test]
    async fn auth_recovery_refreshes_dev_token_once_and_freezes_on_double_401() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let jwt_fresh = make_fake_jwt(current_unix_secs() + 86_400);
        let jwt_clone = jwt_fresh.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("index~refresh.js") {
                    format!("var t = \"{jwt_clone}\";")
                } else {
                    r#"<script src="/assets/index~refresh.js"></script>"#.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let provider = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            Client::new(),
            format!("http://{addr}/"),
            None,
            None,
        ));
        // 预先写入旧内存缓存，模拟 dev-token 刚好过期触发首次 401
        *provider.mem_cache.write().await = Some(ResolvedDeveloperToken {
            token: SecretString::new("stale-dev-jwt".to_string()),
            source: DeveloperTokenSource::WebJsExtracted,
            exp_unix: Some(current_unix_secs() + 7_200),
        });

        let store = Arc::new(InMemorySecretStore::with_token(Some("user-tok-1")));
        let mgr = AuthSessionManager::new(provider, store);

        // 1) 首次 401 后刷新 dev-token，幂等重试成功
        let calls = AtomicUsize::new(0);
        let ok: Result<&'static str, AuthRecoveryError<&'static str>> = mgr
            .execute_with_auth_recovery(true, true, |dev, _| {
                let c = calls.fetch_add(1, Ordering::SeqCst);
                let expected = jwt_fresh.clone();
                async move {
                    if c == 0 {
                        assert_eq!(dev.expose(), "stale-dev-jwt");
                        Err(AuthCallError::Unauthorized {
                            status: 401,
                            detail: "dev expired".to_string(),
                        })
                    } else {
                        assert_eq!(dev.expose(), expected);
                        Ok("recovered")
                    }
                }
            })
            .await;
        assert_eq!(ok.expect("should recover"), "recovered");
        assert!(mgr.is_prefetch_allowed().await);

        // 2) 连续 401 冻结状态机：只额外调 2 次（首调 + 1 次重试），之后不再触发网络回调
        let fail_calls = AtomicUsize::new(0);
        let err: Result<(), AuthRecoveryError<&'static str>> = mgr
            .execute_with_auth_recovery(true, true, |_, _| {
                fail_calls.fetch_add(1, Ordering::SeqCst);
                async {
                    Err(AuthCallError::Unauthorized {
                        status: 403,
                        detail: "mut revoked".to_string(),
                    })
                }
            })
            .await;
        assert!(matches!(
            err,
            Err(AuthRecoveryError::Auth(AuthError::MediaUserTokenExpired(_)))
        ));
        assert_eq!(fail_calls.load(Ordering::SeqCst), 2);
        assert!(!mgr.is_prefetch_allowed().await);
        assert!(matches!(
            mgr.session_state().await,
            AuthSessionState::ReauthRequired { .. }
        ));

        // 3) 冻结后再次请求直接在本地短路拒绝，不进入闭包
        let third_calls = AtomicUsize::new(0);
        let blocked: Result<(), AuthRecoveryError<&'static str>> = mgr
            .execute_with_auth_recovery(true, true, |_, _| {
                third_calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(()) }
            })
            .await;
        assert!(matches!(
            blocked,
            Err(AuthRecoveryError::Auth(AuthError::MediaUserTokenExpired(_)))
        ));
        assert_eq!(third_calls.load(Ordering::SeqCst), 0);
    }
}
