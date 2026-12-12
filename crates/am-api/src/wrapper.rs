//! `Wrapper v2 1.0.1` 回环客户端、`/info` 契约校验、2FA 取消句柄与 `P0/P1/P2` 优先调度（M1b CP2）。
//!
//! 强制安全与并发规则（D3）：
//! - 仅允许连接回环地址（`127.0.0.1` / `::1` / `localhost`），严禁暴露或连接非回环主机；
//! - `WrapperPriorityScheduler` 仅串行化转发向单一 C++ worker 的 HTTP 锁接口，**绝不**锁定客户端 `Temari` 解密；
//! - 2FA `TwoFactorChallengeHandle` 关闭/丢弃时主动发 `code=""` 取消挂起挑战，防止 C++ worker 锁死。

use std::collections::BinaryHeap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Notify, oneshot};
use url::{Host, Url};

use crate::auth::SecretString;

const CONTEXT_TIMEOUT_SECS: u64 = 125;
const MAX_BUSY_RETRIES_P0: usize = 6;
const MAX_BUSY_RETRIES_BG: usize = 3;

/// Wrapper v2 严格请求优先级：`P0` 实时播放/Seek > `P1` 临近切歌预开(<15s) > `P2` 后台预取。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WrapperPriority {
    P2BackgroundPrefetch = 0,
    P1UpcomingTrack = 1,
    P0Realtime = 2,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WrapperHealth {
    pub status: String,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WrapperInfo {
    pub version: String,
    pub protocol_version: u32,
    pub context_format: String,
    pub decryption: String,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default, alias = "architecture")]
    pub arch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WrapperSessionStatus {
    #[serde(default)]
    pub authenticated: bool,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub challenge_id: Option<String>,
}

impl WrapperSessionStatus {
    /// 仅当 `state == "authenticated"`（或未提供 `state` 字段且 `authenticated == true`）时判定已登录。
    pub fn is_authenticated(&self) -> bool {
        match self
            .state
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(state) => state.eq_ignore_ascii_case("authenticated"),
            None => self.authenticated,
        }
    }

    /// 判断当前会话是否正处于等待 2FA 验证码状态。
    pub fn is_two_factor_pending(&self) -> bool {
        if self
            .challenge_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        {
            return true;
        }
        self.state.as_deref().is_some_and(|s| {
            let trimmed = s.trim();
            trimmed.eq_ignore_ascii_case("two_factor")
                || trimmed.eq_ignore_ascii_case("awaiting_challenge")
                || trimmed.eq_ignore_ascii_case("challenge")
        })
    }

    /// 判断当前会话是否已显式过期或失效。
    pub fn is_session_expired(&self) -> bool {
        self.state.as_deref().is_some_and(|s| {
            let trimmed = s.trim();
            trimmed.eq_ignore_ascii_case("expired")
                || trimmed.eq_ignore_ascii_case("session_expired")
                || trimmed.eq_ignore_ascii_case("unauthorized")
        })
    }
}

#[derive(Debug, Clone)]
pub struct WrapperCredentials {
    pub dev_token: SecretString,
    pub music_user_token: SecretString,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrapperPlaybackResponse {
    pub enhanced_hls_url: Option<String>,
    pub raw_json: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum WrapperError {
    #[error("Wrapper v2 地址非法或非回环（安全策略禁止非回环连接 `{0}`）")]
    NonLoopbackUrl(String),
    #[error("Wrapper v2 `/info` 协议校验失败：{0}")]
    IncompatibleProtocol(String),
    #[error("HTTP 通信失败: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Wrapper v2 播放租约已失效，需要重建会话并重开当前分片：{0}")]
    PlaybackLeaseUnavailable(String),
    #[error("Wrapper v2 正在忙 (`503 worker_busy`)，请稍后重试")]
    WorkerBusy,
    #[error("Wrapper v2 登录或会话需要认证：{0}")]
    AuthFailed(String),
    #[error("Wrapper v2 返回错误 HTTP {status}: {body}")]
    ApiStatus { status: u16, body: String },
    #[error("响应解析失败: {0}")]
    Parse(String),
}

impl WrapperError {
    /// 是否为 `POST /session/restore` 返回的磁盘无缓存会话（HTTP 404 `no_cached_session`）。
    pub fn is_no_cached_session(&self) -> bool {
        matches!(
            self,
            Self::ApiStatus { status: 404, body }
                if body.contains("no_cached_session") || !body.contains("not_found")
        )
    }

    /// 是否为认证失败或会话已过期（HTTP 401/403，如 `session_expired` / `authentication_required`）。
    pub fn is_auth_or_session_expired(&self) -> bool {
        matches!(self, Self::AuthFailed(_))
    }

    /// 播放/取钥过程中可尝试通过 `POST /session/restore` 自愈的错误类型。
    pub fn is_recoverable_session_error(&self) -> bool {
        matches!(
            self,
            Self::AuthFailed(_) | Self::PlaybackLeaseUnavailable(_)
        )
    }
}

/// 严格校验 URL 必须为回环地址：`localhost`、IPv4 loopback (`127.0.0.0/8`) 或 IPv6 loopback (`::1`)。
/// 明确拒绝 `0.0.0.0`、`[::]`、局域网/公网 IP 与任意非回环域名。
pub fn validate_loopback_url(raw: &str) -> Result<Url, WrapperError> {
    let trimmed = raw.trim();
    let parsed =
        Url::parse(trimmed).map_err(|_| WrapperError::NonLoopbackUrl(trimmed.to_string()))?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err(WrapperError::NonLoopbackUrl(trimmed.to_string())),
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(WrapperError::NonLoopbackUrl(trimmed.to_string()));
    }

    let is_loopback = match parsed.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    };

    if !is_loopback {
        return Err(WrapperError::NonLoopbackUrl(trimmed.to_string()));
    }
    Ok(parsed)
}

/// 校验 Wrapper v2 `/info` 返回契约（`1.x.y`, `protocol_version == 1`, `temari`, `client_side`）。
pub fn validate_wrapper_info(info: &WrapperInfo) -> Result<(), WrapperError> {
    let ver = info.version.trim().trim_start_matches('v');
    let major = ver
        .split('.')
        .next()
        .and_then(|m| m.parse::<u32>().ok())
        .ok_or_else(|| {
            WrapperError::IncompatibleProtocol(format!("无法解析版本号 `{}`", info.version))
        })?;
    if major != 1 {
        return Err(WrapperError::IncompatibleProtocol(format!(
            "期望 Wrapper v2 主版本 1.x，实得 `{}`",
            info.version
        )));
    }
    if info.protocol_version != 1 {
        return Err(WrapperError::IncompatibleProtocol(format!(
            "期望 protocol_version == 1，实得 {}",
            info.protocol_version
        )));
    }
    if info.context_format != "temari" {
        return Err(WrapperError::IncompatibleProtocol(format!(
            "期望 context_format == \"temari\"，实得 `{}`",
            info.context_format
        )));
    }
    if info.decryption != "client_side" {
        return Err(WrapperError::IncompatibleProtocol(format!(
            "期望 decryption == \"client_side\"，实得 `{}`",
            info.decryption
        )));
    }
    Ok(())
}

struct QueuedRequest {
    priority: WrapperPriority,
    seq: u64,
    wake: oneshot::Sender<()>,
}

impl PartialEq for QueuedRequest {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}
impl Eq for QueuedRequest {}

impl PartialOrd for QueuedRequest {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueuedRequest {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.priority
            .cmp(&other.priority)
            // 同优先级 FIFO：seq 越小越先出队
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

struct SchedulerInner {
    in_flight: bool,
    queue: BinaryHeap<QueuedRequest>,
}

/// Wrapper v2 客户端优先级门控器（仅串行化向单一 C++ worker 的 IPC，确保 P0 永不被 P1/P2 饿死）。
pub struct WrapperPriorityScheduler {
    inner: Mutex<SchedulerInner>,
    seq: AtomicU64,
    pending_p0: AtomicUsize,
    p0_clear_notify: Notify,
}

impl Default for WrapperPriorityScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl WrapperPriorityScheduler {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SchedulerInner {
                in_flight: false,
                queue: BinaryHeap::new(),
            }),
            seq: AtomicU64::new(0),
            pending_p0: AtomicUsize::new(0),
            p0_clear_notify: Notify::new(),
        }
    }

    pub fn has_pending_p0(&self) -> bool {
        self.pending_p0.load(Ordering::Acquire) > 0
    }

    async fn acquire(self: &Arc<Self>, priority: WrapperPriority) -> PriorityLease {
        let mut p0_guard = if priority == WrapperPriority::P0Realtime {
            self.pending_p0.fetch_add(1, Ordering::AcqRel);
            Some(P0PendingGuard {
                scheduler: Arc::clone(self),
                active: true,
            })
        } else {
            None
        };

        loop {
            // 若当前为后台请求且队列存在 P0 实时请求，先挂起等待 P0 清空，绝不抢占锁
            if priority != WrapperPriority::P0Realtime && self.has_pending_p0() {
                self.p0_clear_notify.notified().await;
                continue;
            }

            let rx_opt = {
                let mut guard = self.inner.lock();
                if !guard.in_flight
                    && (priority == WrapperPriority::P0Realtime || !self.has_pending_p0())
                {
                    guard.in_flight = true;
                    None
                } else {
                    let (tx, rx) = oneshot::channel();
                    let seq = self.seq.fetch_add(1, Ordering::Relaxed);
                    guard.queue.push(QueuedRequest {
                        priority,
                        seq,
                        wake: tx,
                    });
                    Some(rx)
                }
            };

            if let Some(rx) = rx_opt {
                let _ = rx.await;
            }

            let is_p0 = p0_guard.take().is_some_and(|mut g| {
                g.active = false;
                true
            });
            return PriorityLease {
                scheduler: Arc::clone(self),
                is_p0,
                released: false,
            };
        }
    }

    fn release_locked(&self, is_p0: bool) {
        if is_p0 && self.pending_p0.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.p0_clear_notify.notify_waiters();
        }
        let mut guard = self.inner.lock();
        Self::wake_next_locked(&mut guard);
    }

    fn wake_next_locked(guard: &mut SchedulerInner) {
        while let Some(next) = guard.queue.pop() {
            if next.wake.send(()).is_ok() {
                guard.in_flight = true;
                return;
            }
        }
        guard.in_flight = false;
    }
}

struct P0PendingGuard {
    scheduler: Arc<WrapperPriorityScheduler>,
    active: bool,
}

impl Drop for P0PendingGuard {
    fn drop(&mut self) {
        if self.active && self.scheduler.pending_p0.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.scheduler.p0_clear_notify.notify_waiters();
        }
    }
}

struct PriorityLease {
    scheduler: Arc<WrapperPriorityScheduler>,
    is_p0: bool,
    released: bool,
}

impl PriorityLease {
    fn release(mut self) {
        if !self.released {
            self.released = true;
            self.scheduler.release_locked(self.is_p0);
        }
    }
}

impl Drop for PriorityLease {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            self.scheduler.release_locked(self.is_p0);
        }
    }
}

/// 挂起的 2FA 挑战句柄：关闭或 Drop 时主动发空串 `code=""` 取消，避免 Wrapper v2 持锁僵死。
pub struct TwoFactorChallengeHandle {
    pub challenge_id: String,
    pub kind: String,
    client: WrapperClient,
    resolved: AtomicBool,
}

impl TwoFactorChallengeHandle {
    pub async fn submit_code(self, code: &str) -> Result<(), WrapperError> {
        self.resolved.store(true, Ordering::Release);
        self.client
            .post_challenge(&self.challenge_id, code.trim())
            .await
    }

    pub async fn cancel(self) -> Result<(), WrapperError> {
        self.resolved.store(true, Ordering::Release);
        self.client.post_challenge(&self.challenge_id, "").await
    }
}

impl Drop for TwoFactorChallengeHandle {
    fn drop(&mut self) {
        if self.resolved.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let client = self.client.clone();
            let id = self.challenge_id.clone();
            handle.spawn(async move {
                let _ = client.post_challenge(&id, "").await;
            });
        }
    }
}

pub enum LoginOutcome {
    Authenticated,
    TwoFactorRequired(TwoFactorChallengeHandle),
}

#[derive(Clone)]
pub struct WrapperClient {
    base_url: Url,
    http: Client,
    scheduler: Arc<WrapperPriorityScheduler>,
}

/// 播放/密钥路径遇到瞬时上游抖动（502/503/504 或 `retryable: true`）时的短退避间隔（毫秒）。
const TRANSIENT_RETRY_BACKOFFS_MS: [u64; 2] = [300, 800];

impl WrapperClient {
    pub fn new(raw_base_url: &str, _http: Client) -> Result<Self, WrapperError> {
        let base_url = validate_loopback_url(raw_base_url)?;
        // Wrapper v2 HTTP 接口无鉴权且直传登录凭据，强制构造禁用重定向与代理的专用回环客户端。
        let loopback_http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .user_agent("Hesper/0.1 (Linux GTK4 Apple Music Client)")
            .connect_timeout(Duration::from_secs(5))
            .tcp_nodelay(true)
            .build()?;
        Ok(Self {
            base_url,
            http: loopback_http,
            scheduler: Arc::new(WrapperPriorityScheduler::new()),
        })
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    pub fn scheduler(&self) -> &Arc<WrapperPriorityScheduler> {
        &self.scheduler
    }

    fn endpoint(&self, path: &str) -> Result<Url, WrapperError> {
        let joined = self
            .base_url
            .join(path.trim_start_matches('/'))
            .map_err(|e| WrapperError::Parse(e.to_string()))?;
        validate_loopback_url(joined.as_str())
    }

    /// 无锁高频探活 (`GET /health`)。
    pub async fn health(&self) -> Result<WrapperHealth, WrapperError> {
        let url = self.endpoint("health")?;
        let resp = self
            .http
            .get(url)
            .timeout(Duration::from_secs(3))
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(WrapperError::ApiStatus { status, body });
        }
        Ok(resp.json().await?)
    }

    /// 首检协议握手并校验 (`GET /info`)。
    pub async fn info(&self) -> Result<WrapperInfo, WrapperError> {
        let url = self.endpoint("info")?;
        let resp = self
            .http
            .get(url)
            .timeout(Duration::from_secs(5))
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(WrapperError::ApiStatus { status, body });
        }
        let info: WrapperInfo = resp.json().await?;
        validate_wrapper_info(&info)?;
        Ok(info)
    }

    pub async fn session_status(
        &self,
        priority: WrapperPriority,
    ) -> Result<WrapperSessionStatus, WrapperError> {
        let url = self.endpoint("session")?;
        let (status, body) = self
            .send_serialized(priority, Duration::from_secs(15), || {
                self.http.get(url.clone())
            })
            .await?;
        if !status.is_success() {
            return Err(classify_error(status.as_u16(), body));
        }
        serde_json::from_str(&body).map_err(|e| WrapperError::Parse(e.to_string()))
    }

    pub async fn restore_session(&self, priority: WrapperPriority) -> Result<(), WrapperError> {
        let url = self.endpoint("session/restore")?;
        let (status, body) = self
            .send_serialized(priority, Duration::from_secs(20), || {
                self.http.post(url.clone())
            })
            .await?;
        if !status.is_success() {
            return Err(classify_error(status.as_u16(), body));
        }
        Ok(())
    }

    pub async fn close_session(&self) -> Result<(), WrapperError> {
        let url = self.endpoint("session/close")?;
        let (status, body) = self
            .send_serialized(WrapperPriority::P0Realtime, Duration::from_secs(10), || {
                self.http.post(url.clone())
            })
            .await?;
        if !status.is_success() {
            return Err(classify_error(status.as_u16(), body));
        }
        Ok(())
    }

    pub async fn credentials(&self) -> Result<WrapperCredentials, WrapperError> {
        let url = self.endpoint("session/credentials")?;
        let (status, body) = self
            .send_serialized(WrapperPriority::P0Realtime, Duration::from_secs(10), || {
                self.http.get(url.clone())
            })
            .await?;
        if !status.is_success() {
            return Err(classify_error(status.as_u16(), body));
        }
        let v: Value =
            serde_json::from_str(&body).map_err(|e| WrapperError::Parse(e.to_string()))?;
        let dev = v
            .get("dev_token")
            .or_else(|| v.get("developer_token"))
            .and_then(Value::as_str)
            .ok_or_else(|| WrapperError::Parse("credentials 缺少 dev_token".to_string()))?;
        let mut_tok = v
            .get("music_user_token")
            .or_else(|| v.get("media_user_token"))
            .and_then(Value::as_str)
            .ok_or_else(|| WrapperError::Parse("credentials 缺少 music_user_token".to_string()))?;
        Ok(WrapperCredentials {
            dev_token: SecretString::new(dev.to_string()),
            music_user_token: SecretString::new(mut_tok.to_string()),
        })
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<LoginOutcome, WrapperError> {
        #[derive(Serialize)]
        struct LoginBody<'a> {
            username: &'a str,
            password: &'a str,
        }
        let trimmed_username = username.trim();
        let url = self.endpoint("session/login")?;
        let (status, body) = self
            .send_serialized(WrapperPriority::P0Realtime, Duration::from_secs(60), || {
                self.http.post(url.clone()).json(&LoginBody {
                    username: trimmed_username,
                    password,
                })
            })
            .await?;

        if status == StatusCode::ACCEPTED {
            let v: Value =
                serde_json::from_str(&body).map_err(|e| WrapperError::Parse(e.to_string()))?;
            let challenge_id = extract_challenge_id(&v).ok_or_else(|| {
                WrapperError::Parse("202 Accepted 响应缺少有效的 challenge_id".to_string())
            })?;
            let kind = v
                .get("kind")
                .or_else(|| v.get("challenge").and_then(|c| c.get("kind")))
                .and_then(Value::as_str)
                .unwrap_or("two_factor")
                .to_string();
            return Ok(LoginOutcome::TwoFactorRequired(TwoFactorChallengeHandle {
                challenge_id,
                kind,
                client: self.clone(),
                resolved: AtomicBool::new(false),
            }));
        }

        if !status.is_success() {
            return Err(classify_error(status.as_u16(), body));
        }
        Ok(LoginOutcome::Authenticated)
    }

    /// 显式提交或取消挂起的 2FA 挑战（`code = ""` 表示取消并释放 C++ worker 锁）。
    pub async fn submit_challenge(
        &self,
        challenge_id: &str,
        code: &str,
    ) -> Result<(), WrapperError> {
        self.post_challenge(challenge_id, code.trim()).await
    }

    async fn post_challenge(&self, challenge_id: &str, code: &str) -> Result<(), WrapperError> {
        #[derive(Serialize)]
        struct ChallengeBody<'a> {
            challenge_id: &'a str,
            code: &'a str,
        }
        let url = self.endpoint("session/challenge")?;
        let (status, body) = self
            .send_serialized(WrapperPriority::P0Realtime, Duration::from_secs(60), || {
                self.http
                    .post(url.clone())
                    .json(&ChallengeBody { challenge_id, code })
            })
            .await?;
        if !status.is_success() {
            return Err(classify_error(status.as_u16(), body));
        }
        Ok(())
    }

    /// 请求 Wrapper v2 `GET /playback?adam_id=...`。
    pub async fn get_playback(
        &self,
        adam_id: &str,
        priority: WrapperPriority,
    ) -> Result<WrapperPlaybackResponse, WrapperError> {
        let mut url = self.endpoint("playback")?;
        url.query_pairs_mut().append_pair("adam_id", adam_id);
        let (status, body) = self
            .send_playback_with_retry("playback", priority, Duration::from_secs(30), || {
                self.http.get(url.clone())
            })
            .await?;
        if !status.is_success() {
            return Err(classify_error(status.as_u16(), body));
        }
        let raw_json: Value =
            serde_json::from_str(&body).map_err(|e| WrapperError::Parse(e.to_string()))?;
        let enhanced_hls_url = extract_enhanced_hls_from_playback(&raw_json);
        Ok(WrapperPlaybackResponse {
            enhanced_hls_url,
            raw_json,
        })
    }

    /// 请求 Wrapper v2 `GET /context?adam_id=...&key_uri=...` 获取原始 Temari 上下文 JSON（125s 超时）。
    pub async fn get_context(
        &self,
        adam_id: &str,
        key_uri: &str,
        priority: WrapperPriority,
    ) -> Result<String, WrapperError> {
        let mut url = self.endpoint("context")?;
        url.query_pairs_mut()
            .append_pair("adam_id", adam_id)
            .append_pair("key_uri", key_uri);
        let (status, body) = self
            .send_playback_with_retry(
                "context",
                priority,
                Duration::from_secs(CONTEXT_TIMEOUT_SECS),
                || self.http.get(url.clone()),
            )
            .await?;
        if !status.is_success() {
            return Err(classify_error(status.as_u16(), body));
        }
        Ok(body)
    }

    /// 播放与密钥路径的短退避重试包装：仅对 HTTP 502/503/504 或显式 `retryable: true`（且 `restart_required` 非 true）
    /// 自动执行 1–2 次短退避重试（300ms / 800ms），退避期间不占用调度器租约。
    async fn send_playback_with_retry<F>(
        &self,
        endpoint: &'static str,
        priority: WrapperPriority,
        timeout: Duration,
        mut build_req: F,
    ) -> Result<(StatusCode, String), WrapperError>
    where
        F: FnMut() -> reqwest::RequestBuilder,
    {
        for attempt in 0..=TRANSIENT_RETRY_BACKOFFS_MS.len() {
            let (status, body) = self
                .send_serialized(priority, timeout, &mut build_req)
                .await?;
            if let Some(&backoff_ms) = TRANSIENT_RETRY_BACKOFFS_MS.get(attempt)
                && is_retryable_upstream_error(status, &body)
            {
                tracing::warn!(
                    endpoint,
                    status = status.as_u16(),
                    attempt = attempt + 1,
                    backoff_ms,
                    "Wrapper v2 返回可重试上游错误，短退避后自动重试"
                );
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                continue;
            }
            return Ok((status, body));
        }
        unreachable!("retry loop always returns on final attempt")
    }

    async fn send_serialized<F>(
        &self,
        priority: WrapperPriority,
        timeout: Duration,
        mut build_req: F,
    ) -> Result<(StatusCode, String), WrapperError>
    where
        F: FnMut() -> reqwest::RequestBuilder,
    {
        let max_retries = match priority {
            WrapperPriority::P0Realtime => MAX_BUSY_RETRIES_P0,
            _ => MAX_BUSY_RETRIES_BG,
        };

        for attempt in 0..=max_retries {
            let lease = self.scheduler.acquire(priority).await;
            let res = build_req().timeout(timeout).send().await;
            let out = match res {
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    Ok((status, text))
                }
                Err(e) => Err(WrapperError::Http(e)),
            };
            lease.release();

            match out {
                Ok((status, body)) if is_worker_busy(status, &body) && attempt < max_retries => {
                    let backoff_ms = if priority == WrapperPriority::P0Realtime {
                        60 * (attempt as u64 + 1)
                    } else {
                        180 * (attempt as u64 + 1)
                    };
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    continue;
                }
                Ok((status, body)) if is_worker_busy(status, &body) => {
                    return Err(WrapperError::WorkerBusy);
                }
                other => return other,
            }
        }

        Err(WrapperError::WorkerBusy)
    }
}

fn extract_json_bool_field(body: &str, key: &str) -> Option<bool> {
    let v: Value = serde_json::from_str(body).ok()?;
    v.get(key).and_then(Value::as_bool).or_else(|| {
        v.get("error")
            .and_then(|e| e.get(key))
            .and_then(Value::as_bool)
    })
}

fn is_restart_required_response(body: &str) -> bool {
    body.contains("playback_lease_unavailable")
        || extract_json_bool_field(body, "restart_required") == Some(true)
}

fn is_retryable_upstream_error(status: StatusCode, body: &str) -> bool {
    if status.is_success()
        || status == StatusCode::UNAUTHORIZED
        || status == StatusCode::FORBIDDEN
        || is_restart_required_response(body)
    {
        return false;
    }
    if matches!(
        status,
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
    ) {
        return true;
    }
    extract_json_bool_field(body, "retryable") == Some(true)
}

fn is_worker_busy(status: StatusCode, body: &str) -> bool {
    if is_restart_required_response(body) {
        return false;
    }
    if body.contains("worker_busy") {
        return true;
    }
    status == StatusCode::SERVICE_UNAVAILABLE
        && extract_json_bool_field(body, "retryable").is_none()
}

fn classify_error(status: u16, body: String) -> WrapperError {
    if body.contains("playback_lease_unavailable")
        || (body.contains("lease") && body.contains("restart_required"))
    {
        return WrapperError::PlaybackLeaseUnavailable(body);
    }
    if status == 401 || status == 403 {
        return WrapperError::AuthFailed(body);
    }
    WrapperError::ApiStatus { status, body }
}

fn extract_enhanced_hls_from_playback(v: &Value) -> Option<String> {
    for ptr in [
        "/enhanced_hls_url",
        "/enhancedHls",
        "/hls_url",
        "/songList/0/hls-playlist-url",
        "/songList/0/mp-hls-playlist-url",
        "/data/0/attributes/extendedAssetUrls/enhancedHls",
    ] {
        if let Some(s) = v.pointer(ptr).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_string());
        }
    }
    if let Some(assets) = v.pointer("/songList/0/assets").and_then(Value::as_array) {
        for asset in assets {
            if let Some(s) = asset.get("URL").and_then(Value::as_str)
                && s.to_ascii_lowercase().contains(".m3u8")
            {
                return Some(s.trim().to_string());
            }
        }
    }
    None
}

fn extract_challenge_id(v: &Value) -> Option<String> {
    v.get("challenge_id")
        .and_then(Value::as_str)
        .or_else(|| {
            v.get("challenge")
                .and_then(|c| c.get("challenge_id").or_else(|| c.get("id")))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    async fn read_http_json_request(sock: &mut TcpStream) -> (String, Value) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end = loop {
            let n = sock.read(&mut chunk).await.expect("read request");
            assert!(n > 0, "unexpected EOF while reading HTTP headers");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| val.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buf.len() < header_end + content_length {
            let n = sock.read(&mut chunk).await.expect("read body");
            assert!(n > 0, "unexpected EOF while reading HTTP body");
            buf.extend_from_slice(&chunk[..n]);
        }
        let body = &buf[header_end..header_end + content_length];
        let json: Value = serde_json::from_slice(body).expect("parse request JSON");
        (head, json)
    }

    #[test]
    fn loopback_validator_allows_only_loopback_hosts() {
        assert!(validate_loopback_url("http://127.0.0.1:8080").is_ok());
        assert!(validate_loopback_url("http://127.0.0.1:10021").is_ok());
        assert!(validate_loopback_url("http://127.0.1.2:8080").is_ok());
        assert!(validate_loopback_url("http://[::1]:10021").is_ok());
        assert!(validate_loopback_url("http://localhost:10021").is_ok());
        assert!(validate_loopback_url("https://LOCALHOST:10021").is_ok());

        for bad in [
            "http://0.0.0.0:10021",
            "http://[::]:10021",
            "http://192.168.1.50:10021",
            "http://10.0.0.5:10021",
            "https://example.com:10021",
            "ftp://127.0.0.1:10021",
            "http://user:pass@127.0.0.1:8080",
            "http://user@localhost:8080",
            "not-a-url",
        ] {
            assert!(
                matches!(
                    validate_loopback_url(bad),
                    Err(WrapperError::NonLoopbackUrl(_))
                ),
                "expected reject for {bad}"
            );
        }
    }

    #[test]
    fn info_validation_enforces_temari_client_side_v1() {
        let valid = WrapperInfo {
            version: "1.0.1".to_string(),
            protocol_version: 1,
            context_format: "temari".to_string(),
            decryption: "client_side".to_string(),
            profile: Some("apple-music-1109-x86_64".to_string()),
            arch: Some("x86_64".to_string()),
        };
        assert!(validate_wrapper_info(&valid).is_ok());

        let mut bad_ver = valid.clone();
        bad_ver.version = "2.0.0".to_string();
        assert!(matches!(
            validate_wrapper_info(&bad_ver),
            Err(WrapperError::IncompatibleProtocol(_))
        ));

        let mut bad_dec = valid;
        bad_dec.decryption = "server_side".to_string();
        assert!(matches!(
            validate_wrapper_info(&bad_dec),
            Err(WrapperError::IncompatibleProtocol(_))
        ));

        // 对齐 Wrapper v2 1.0.1 实际返回的 `architecture` 字段，同时兼容旧 `arch` 字段
        let from_v101: WrapperInfo = serde_json::from_str(
            r#"{"version":"1.0.1","protocol_version":1,"context_format":"temari","decryption":"client_side","profile":"apple-music-1109-x86_64","architecture":"x86_64","linux_architecture":"x86_64"}"#,
        )
        .expect("wrapper-v2 1.0.1 info json");
        assert_eq!(from_v101.arch.as_deref(), Some("x86_64"));
        assert!(validate_wrapper_info(&from_v101).is_ok());

        let from_legacy: WrapperInfo = serde_json::from_str(
            r#"{"version":"1.0.1","protocol_version":1,"context_format":"temari","decryption":"client_side","arch":"arm64-v8a"}"#,
        )
        .expect("legacy arch field");
        assert_eq!(from_legacy.arch.as_deref(), Some("arm64-v8a"));
    }

    #[tokio::test]
    async fn priority_scheduler_lets_p0_overtake_queued_p1_and_p2() {
        let sched = Arc::new(WrapperPriorityScheduler::new());
        let order = Arc::new(tokio::sync::Mutex::new(Vec::<&'static str>::new()));

        let hold = sched.acquire(WrapperPriority::P2BackgroundPrefetch).await;

        let s2 = Arc::clone(&sched);
        let o2 = Arc::clone(&order);
        let t_p2 = tokio::spawn(async move {
            let l = s2.acquire(WrapperPriority::P2BackgroundPrefetch).await;
            o2.lock().await.push("P2");
            l.release();
        });

        let s1 = Arc::clone(&sched);
        let o1 = Arc::clone(&order);
        let t_p1 = tokio::spawn(async move {
            let l = s1.acquire(WrapperPriority::P1UpcomingTrack).await;
            o1.lock().await.push("P1");
            l.release();
        });

        tokio::time::sleep(Duration::from_millis(15)).await;

        let s0 = Arc::clone(&sched);
        let o0 = Arc::clone(&order);
        let t_p0 = tokio::spawn(async move {
            let l = s0.acquire(WrapperPriority::P0Realtime).await;
            o0.lock().await.push("P0");
            l.release();
        });

        tokio::time::sleep(Duration::from_millis(15)).await;
        hold.release();

        let _ = tokio::join!(t_p2, t_p1, t_p0);
        let recorded = order.lock().await.clone();
        assert_eq!(recorded, vec!["P0", "P1", "P2"]);
    }

    #[tokio::test]
    async fn login_and_challenge_submit_send_exact_wrapper_v2_json_keys() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = tokio::spawn(async move {
            // 1. POST /session/login
            let (mut sock, _) = listener.accept().await.expect("accept login");
            let (head, json) = read_http_json_request(&mut sock).await;
            assert!(
                head.starts_with("POST /session/login "),
                "unexpected request line: {head}"
            );
            let obj = json.as_object().expect("login body must be JSON object");
            let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, vec!["password", "username"]);
            assert!(!obj.contains_key("apple_id"));
            assert_eq!(obj["username"], "user@example.com");
            assert_eq!(obj["password"], "s3cr3t! ");

            let resp_body = r#"{"challenge_id":"ch-202","kind":"two_factor"}"#;
            let resp = format!(
                "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write login");

            // 2. POST /session/challenge
            let (mut sock, _) = listener.accept().await.expect("accept challenge");
            let (head, json) = read_http_json_request(&mut sock).await;
            assert!(
                head.starts_with("POST /session/challenge "),
                "unexpected request line: {head}"
            );
            let obj = json
                .as_object()
                .expect("challenge body must be JSON object");
            let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, vec!["challenge_id", "code"]);
            assert_eq!(obj["challenge_id"], "ch-202");
            assert_eq!(obj["code"], "123456");

            let resp_body = r#"{"ok":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            sock.write_all(resp.as_bytes())
                .await
                .expect("write challenge");
        });

        let client =
            WrapperClient::new(&format!("http://{addr}"), Client::new()).expect("loopback");
        match client
            .login(" user@example.com ", "s3cr3t! ")
            .await
            .expect("login")
        {
            LoginOutcome::TwoFactorRequired(handle) => {
                assert_eq!(handle.challenge_id, "ch-202");
                assert_eq!(handle.kind, "two_factor");
                handle.submit_code(" 123456 ").await.expect("submit 2fa");
            }
            LoginOutcome::Authenticated => panic!("expected 2FA"),
        }
        server.await.expect("server task");
    }

    #[tokio::test]
    async fn two_factor_cancel_sends_empty_code_to_unlock_worker() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let saw_cancel = Arc::new(AtomicBool::new(false));
        let saw_clone = Arc::clone(&saw_cancel);

        tokio::spawn(async move {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let (head, json) = read_http_json_request(&mut sock).await;
                let resp = if idx == 0 {
                    assert!(head.starts_with("POST /session/login "));
                    let obj = json.as_object().expect("login object");
                    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
                    keys.sort_unstable();
                    assert_eq!(keys, vec!["password", "username"]);

                    let body = r#"{"challenge_id":"ch-42","kind":"two_factor"}"#;
                    format!(
                        "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    assert!(head.starts_with("POST /session/challenge "));
                    let obj = json.as_object().expect("challenge object");
                    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
                    keys.sort_unstable();
                    assert_eq!(keys, vec!["challenge_id", "code"]);
                    if obj["challenge_id"] == "ch-42" && obj["code"] == "" {
                        saw_clone.store(true, Ordering::Release);
                    }
                    let body = r#"{"cancelled":true}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                sock.write_all(resp.as_bytes()).await.expect("write");
            }
        });

        let client =
            WrapperClient::new(&format!("http://{addr}"), Client::new()).expect("loopback");
        match client.login("user@example.com", "pw").await.expect("login") {
            LoginOutcome::TwoFactorRequired(handle) => {
                assert_eq!(handle.challenge_id, "ch-42");
                handle.cancel().await.expect("cancel");
            }
            LoginOutcome::Authenticated => panic!("expected 2FA"),
        }
        assert!(saw_cancel.load(Ordering::Acquire));
    }

    #[test]
    fn extract_challenge_id_handles_top_level_nested_and_missing() {
        assert_eq!(
            extract_challenge_id(&serde_json::json!({"challenge_id": "ch-1"})).as_deref(),
            Some("ch-1")
        );
        assert_eq!(
            extract_challenge_id(&serde_json::json!({"challenge": {"id": "ch-2"}})).as_deref(),
            Some("ch-2")
        );
        assert_eq!(
            extract_challenge_id(&serde_json::json!({"challenge": {"challenge_id": "ch-3"}}))
                .as_deref(),
            Some("ch-3")
        );
        assert_eq!(extract_challenge_id(&serde_json::json!({})), None);
        assert_eq!(
            extract_challenge_id(&serde_json::json!({"challenge_id": "   "})),
            None
        );
    }

    #[test]
    fn session_status_checks_state_authenticated_and_two_factor_pending() {
        let auth: WrapperSessionStatus =
            serde_json::from_str(r#"{"state":"authenticated"}"#).expect("parse auth");
        assert!(auth.is_authenticated());
        assert!(!auth.is_two_factor_pending());
        assert!(!auth.is_session_expired());

        let logged_out: WrapperSessionStatus =
            serde_json::from_str(r#"{"operations":0,"state":"logged_out","storefront":""}"#)
                .expect("parse logged_out");
        assert!(!logged_out.is_authenticated());
        assert!(!logged_out.is_two_factor_pending());
        assert!(!logged_out.is_session_expired());

        let expired: WrapperSessionStatus =
            serde_json::from_str(r#"{"state":"expired"}"#).expect("parse expired");
        assert!(!expired.is_authenticated());
        assert!(!expired.is_two_factor_pending());
        assert!(expired.is_session_expired());

        let unauth: WrapperSessionStatus =
            serde_json::from_str(r#"{"state":"unauthenticated","authenticated":true}"#)
                .expect("parse unauth");
        assert!(!unauth.is_authenticated());
        assert!(!unauth.is_two_factor_pending());
        assert!(!unauth.is_session_expired());

        let two_fa: WrapperSessionStatus =
            serde_json::from_str(r#"{"state":"awaiting_challenge","challenge_id":"ch-1"}"#)
                .expect("parse 2fa");
        assert!(!two_fa.is_authenticated());
        assert!(two_fa.is_two_factor_pending());
        assert!(!two_fa.is_session_expired());
    }

    #[test]
    fn extract_enhanced_hls_prefers_hls_playlist_url_and_ignores_m4p_assets() {
        let primary = serde_json::json!({
            "songList": [{
                "hls-playlist-url": "https://cdn.example.com/hls/master.m3u8",
                "assets": [{ "URL": "https://cdn.example.com/audio/track.m4p" }]
            }]
        });
        assert_eq!(
            extract_enhanced_hls_from_playback(&primary).as_deref(),
            Some("https://cdn.example.com/hls/master.m3u8")
        );

        let mp_fallback = serde_json::json!({
            "songList": [{
                "mp-hls-playlist-url": "https://cdn.example.com/hls/mp_master.m3u8",
                "assets": [{ "URL": "https://cdn.example.com/audio/track.m4p" }]
            }]
        });
        assert_eq!(
            extract_enhanced_hls_from_playback(&mp_fallback).as_deref(),
            Some("https://cdn.example.com/hls/mp_master.m3u8")
        );

        let m3u8_asset = serde_json::json!({
            "songList": [{
                "assets": [
                    { "URL": "https://cdn.example.com/audio/track.m4p" },
                    { "URL": "https://cdn.example.com/hls/asset.m3u8" }
                ]
            }]
        });
        assert_eq!(
            extract_enhanced_hls_from_playback(&m3u8_asset).as_deref(),
            Some("https://cdn.example.com/hls/asset.m3u8")
        );

        let m4p_only = serde_json::json!({
            "songList": [{
                "assets": [{ "URL": "https://cdn.example.com/audio/track.m4p" }]
            }]
        });
        assert_eq!(extract_enhanced_hls_from_playback(&m4p_only), None);
    }

    #[tokio::test]
    async fn wrapper_client_does_not_follow_redirects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let _ = read_http_json_request(&mut sock).await;
            let body = r#"{"redirect":"forbidden"}"#;
            let resp = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://example.com/steal\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        });

        let client =
            WrapperClient::new(&format!("http://{addr}"), Client::new()).expect("loopback");
        let err = match client.login("user@example.com", "secret-pw").await {
            Ok(_) => panic!("expected 307 rejection without following redirect"),
            Err(e) => e,
        };
        assert!(
            matches!(err, WrapperError::ApiStatus { status: 307, .. }),
            "expected ApiStatus 307, got {err:?}"
        );
        server.await.expect("server");
    }

    async fn read_http_request_head(sock: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 512];
        loop {
            let n = sock.read(&mut chunk).await.expect("read request");
            assert!(n > 0, "unexpected EOF reading HTTP request");
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn get_playback_retries_transient_502_and_recovers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_srv = Arc::clone(&attempts);

        let server = tokio::spawn(async move {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let head = read_http_request_head(&mut sock).await;
                assert!(head.starts_with("GET /playback?adam_id=12345 "));
                attempts_srv.fetch_add(1, Ordering::SeqCst);
                let resp = if idx == 0 {
                    let body = r#"{"error":"upstream_bad_gateway","retryable":true,"restart_required":false}"#;
                    format!(
                        "HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    let body = r#"{"enhanced_hls_url":"https://cdn.example.com/master.m3u8"}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                sock.write_all(resp.as_bytes()).await.expect("write");
            }
        });

        let client =
            WrapperClient::new(&format!("http://{addr}"), Client::new()).expect("loopback");
        let pb = client
            .get_playback("12345", WrapperPriority::P0Realtime)
            .await
            .expect("should recover on second attempt");
        assert_eq!(
            pb.enhanced_hls_url.as_deref(),
            Some("https://cdn.example.com/master.m3u8")
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        server.await.expect("server");
    }

    #[tokio::test]
    async fn get_context_retries_retryable_json_and_recovers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_srv = Arc::clone(&attempts);

        let server = tokio::spawn(async move {
            for idx in 0..3 {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let head = read_http_request_head(&mut sock).await;
                assert!(head.starts_with("GET /context?"));
                attempts_srv.fetch_add(1, Ordering::SeqCst);
                let resp = if idx < 2 {
                    let body = r#"{"error":{"code":"upstream_timeout","retryable":true,"restart_required":false}}"#;
                    format!(
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    let body = r#"{"ctx":"ok","state":"ok"}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                sock.write_all(resp.as_bytes()).await.expect("write");
            }
        });

        let client =
            WrapperClient::new(&format!("http://{addr}"), Client::new()).expect("loopback");
        let ctx = client
            .get_context("12345", "skd://key", WrapperPriority::P0Realtime)
            .await
            .expect("should recover on third attempt");
        assert!(ctx.contains("\"ctx\":\"ok\""));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server.await.expect("server");
    }

    #[tokio::test]
    async fn get_playback_does_not_short_retry_when_restart_required() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_srv = Arc::clone(&attempts);

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let _ = read_http_request_head(&mut sock).await;
            attempts_srv.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"error":"playback_lease_unavailable","retryable":true,"restart_required":true}"#;
            let resp = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        });

        let client =
            WrapperClient::new(&format!("http://{addr}"), Client::new()).expect("loopback");
        let err = client
            .get_playback("12345", WrapperPriority::P0Realtime)
            .await
            .expect_err("must surface lease error immediately");
        assert!(matches!(err, WrapperError::PlaybackLeaseUnavailable(_)));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        server.await.expect("server");
    }
}
