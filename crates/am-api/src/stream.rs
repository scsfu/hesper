//! 在线 HLS 流解析、Fragment-Level Range Seeking、256 MiB Prefetch 隔离与租约重开（M1b CP2）。

use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use am_core::PlaybackError;
use bytes::Bytes;
use reqwest::Client;
use tokio::sync::{Mutex, Notify};
use url::Url;

use crate::amp::{
    AmpClient, AudioCodecKind, CatalogSong, HlsAudioVariant, attr_value, parse_enhanced_hls_master,
    parse_m3u8_attr_list, select_best_pcm_variant,
};
use crate::auth::{AuthSessionManager, SecretStorage};
use crate::decrypt::{
    CmafInitContext, DecryptError, FragmentPatchOptions, TemariTrackContext, decrypt_cmaf_fragment,
    inspect_moof_timing_ticks, parse_and_patch_init_segment,
};
use crate::wrapper::{WrapperClient, WrapperError, WrapperPriority};

/// 在线片段缓存全局上限（参考 `gamdl`: 256 MiB）。
pub const MAX_BUFFERED_BYTES: usize = 256 * 1024 * 1024;
/// Prefetch 让行主播放 CDN 读取的最长防饥饿上限。
pub const PLAYBACK_YIELD_CAP: Duration = Duration::from_secs(120);
/// 主播放流并发 lookahead 上限。
pub const MAX_PLAYBACK_LOOKAHEAD: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnlineQualityTier {
    HiResAlac {
        sample_rate_hz: u32,
        bit_depth: u8,
    },
    LosslessAlac {
        sample_rate_hz: u32,
        bit_depth: u8,
    },
    /// 无 ALAC 资源的旧曲目自动回退至 Enhanced HLS AAC 256 kbps（复用同一套 FairPlay 解密链路）。
    Aac256Fallback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyDirective {
    None,
    PrefetchSegment0,
    FairPlaySkd(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaByteRange {
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsMediaSegment {
    pub index: usize,
    pub uri: String,
    pub byte_range: Option<MediaByteRange>,
    pub duration_ms: u64,
    pub start_ms: u64,
    pub key: KeyDirective,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMediaPlaylist {
    pub init_uri: Option<String>,
    pub init_byte_range: Option<MediaByteRange>,
    pub total_duration_ms: u64,
    pub segments: Vec<HlsMediaSegment>,
}

#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error(transparent)]
    Wrapper(#[from] WrapperError),
    #[error(transparent)]
    Decrypt(#[from] DecryptError),
    #[error("HTTP 下载失败: {0}")]
    Http(#[from] reqwest::Error),
    #[error("HLS / URL 解析失败: {0}")]
    InvalidPlaylist(String),
    #[error("未找到可用的 PCM / AAC 音频变体")]
    NoSupportedVariant,
    #[error("流读取已取消")]
    Cancelled,
}

impl From<StreamError> for PlaybackError {
    fn from(value: StreamError) -> Self {
        match value {
            StreamError::Wrapper(e) => match e {
                WrapperError::AuthFailed(m) => PlaybackError::AuthExpired(m),
                other => PlaybackError::DrmFailure(other.to_string()),
            },
            StreamError::Decrypt(e) => PlaybackError::DrmFailure(e.to_string()),
            other => PlaybackError::AudioFailure(other.to_string()),
        }
    }
}

/// 剥离 CDN 动态查询参数（如 `accessKey`），并保留字节范围后缀，作为稳定的全局缓存键。
pub fn normalize_cdn_cache_key(raw_url: &str, byte_range: Option<&MediaByteRange>) -> String {
    let base = match Url::parse(raw_url) {
        Ok(mut u) => {
            u.set_query(None);
            u.set_fragment(None);
            u.to_string()
        }
        Err(_) => raw_url
            .split(&['?', '#'][..])
            .next()
            .unwrap_or(raw_url)
            .to_string(),
    };
    match byte_range {
        Some(r) => format!("{base}#bytes={}-{}", r.offset, r.offset + r.length),
        None => base,
    }
}

/// 解析 HLS Media Playlist（支持 `#EXT-X-MAP`、`#EXT-X-BYTERANGE` 隐式累加与 `#EXT-X-KEY` 切钥）。
pub fn parse_hls_media_playlist(
    m3u8: &str,
    base_url: &str,
) -> Result<ParsedMediaPlaylist, StreamError> {
    let base = Url::parse(base_url).ok();
    let resolve_uri = |raw: &str| -> String {
        match &base {
            Some(b) => b
                .join(raw)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| raw.to_string()),
            None => raw.to_string(),
        }
    };

    let mut init_uri = None;
    let mut init_byte_range = None;
    let mut current_key = KeyDirective::None;
    let mut next_seg_duration_ms: Option<u64> = None;
    let mut next_byte_range: Option<MediaByteRange> = None;
    let mut running_offset = 0u64;
    let mut cumulative_ms = 0u64;
    let mut segments = Vec::new();

    for raw_line in m3u8.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_m3u8_attr_list(rest);
            if let Some(u) = attr_value(&attrs, "URI") {
                init_uri = Some(resolve_uri(u));
            }
            if let Some(br) = attr_value(&attrs, "BYTERANGE") {
                init_byte_range = parse_byterange(br, 0);
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_m3u8_attr_list(rest);
            let method = attr_value(&attrs, "METHOD").unwrap_or("NONE");
            if method.eq_ignore_ascii_case("NONE") {
                current_key = KeyDirective::None;
            } else if let Some(uri) = attr_value(&attrs, "URI") {
                if uri.starts_with("skd://") {
                    current_key = KeyDirective::FairPlaySkd(uri.to_string());
                } else {
                    current_key = KeyDirective::PrefetchSegment0;
                }
            }
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let secs_str = rest.split(',').next().unwrap_or("0").trim();
            let secs: f64 = secs_str.parse().unwrap_or(0.0);
            next_seg_duration_ms = Some((secs * 1_000.0).round().max(0.0) as u64);
        } else if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            if let Some(parsed) = parse_byterange(rest.trim(), running_offset) {
                running_offset = parsed.offset + parsed.length;
                next_byte_range = Some(parsed);
            }
        } else if line.starts_with('#') {
            continue;
        } else {
            let dur = next_seg_duration_ms.take().unwrap_or(4_000);
            let byte_range = next_byte_range.take();
            let idx = segments.len();
            segments.push(HlsMediaSegment {
                index: idx,
                uri: resolve_uri(line),
                byte_range,
                duration_ms: dur,
                start_ms: cumulative_ms,
                key: current_key.clone(),
            });
            cumulative_ms = cumulative_ms.saturating_add(dur);
        }
    }

    if segments.is_empty() {
        return Err(StreamError::InvalidPlaylist(
            "Media Playlist 无有效音频分片".to_string(),
        ));
    }

    Ok(ParsedMediaPlaylist {
        init_uri,
        init_byte_range,
        total_duration_ms: cumulative_ms,
        segments,
    })
}

fn parse_byterange(spec: &str, default_offset: u64) -> Option<MediaByteRange> {
    if let Some((len_s, off_s)) = spec.split_once('@') {
        let length = len_s.trim().parse::<u64>().ok()?;
        let offset = off_s.trim().parse::<u64>().ok()?;
        Some(MediaByteRange { offset, length })
    } else {
        let length = spec.trim().parse::<u64>().ok()?;
        Some(MediaByteRange {
            offset: default_offset,
            length,
        })
    }
}

/// 16 KiB 滑动 Range 扫描单文件未分段 fMP4 的 `moof` + `mdat` 分片边界，供 Range Seeking 使用。
pub async fn probe_fmp4_fragments_via_range(
    http: &Client,
    url: &str,
    initial_offset: u64,
    target_decode_ticks: u64,
    max_probes: usize,
) -> Result<u64, StreamError> {
    let mut offset = initial_offset;
    for _ in 0..max_probes {
        let range_hdr = format!("bytes={offset}-{}", offset + 16 * 1024 - 1);
        let resp = http
            .get(url)
            .header(reqwest::header::RANGE, range_hdr)
            .send()
            .await?
            .error_for_status()?;
        let chunk = resp.bytes().await?;
        if chunk.len() < 8 {
            break;
        }
        let size32 = u32::from_be_bytes(chunk[0..4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = chunk[4..8].try_into().unwrap();
        if &kind == b"moof" && size32 as usize <= chunk.len() {
            if let Ok((bmdt, dur)) = inspect_moof_timing_ticks(&chunk[..size32 as usize])
                && bmdt + dur > target_decode_ticks
            {
                return Ok(offset);
            }
            // 读取紧邻的 mdat 头，跳过整个 moof+mdat 碎片
            if (size32 as usize) + 8 <= chunk.len() {
                let mdat_off = size32 as usize;
                let mdat_sz =
                    u32::from_be_bytes(chunk[mdat_off..mdat_off + 4].try_into().unwrap()) as u64;
                if mdat_sz >= 8 {
                    offset = offset.saturating_add(size32).saturating_add(mdat_sz);
                    continue;
                }
            }
        }
        break;
    }
    Ok(offset)
}

#[derive(Debug, Clone)]
pub struct ResolvedOnlineTrackPlan {
    pub adam_id: String,
    pub song: Option<CatalogSong>,
    pub variant: HlsAudioVariant,
    pub quality_tier: OnlineQualityTier,
    pub playlist: ParsedMediaPlaylist,
    pub init_raw: Vec<u8>,
    pub init_ctx: CmafInitContext,
}

/// 解析在线曲目下载/播放方案：
/// - 优先选择原生 ALAC（Hi-Res / Lossless）；
/// - 无 ALAC 资源的旧曲目自动回退至 Enhanced HLS **AAC 256 kbps**，复用同一 FairPlay 解密链路。
/// - 先直接请求回环 Wrapper v2 `/playback`，仅当其缺少 `enhancedHls` 时才按需补查 AMP 目录元数据，节省冷起播 RTT。
pub async fn resolve_online_track_plan<S: SecretStorage>(
    adam_id: &str,
    storefront: &str,
    prefer_hires: bool,
    http: &Client,
    amp: Option<&AmpClient<S>>,
    wrapper: &WrapperClient,
    priority: WrapperPriority,
) -> Result<ResolvedOnlineTrackPlan, StreamError> {
    let pb = wrapper.get_playback(adam_id, priority).await?;
    let mut song = None;
    let master_url = match pb.enhanced_hls_url {
        Some(url) => url,
        None => {
            if let Some(amp_client) = amp {
                song = amp_client
                    .fetch_catalog_song(storefront, adam_id)
                    .await
                    .ok();
            }
            song.as_ref()
                .and_then(|s| s.enhanced_hls_url.clone())
                .ok_or(StreamError::NoSupportedVariant)?
        }
    };

    let master_m3u8 = http
        .get(&master_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let variants = parse_enhanced_hls_master(&master_m3u8, &master_url);
    let chosen = select_best_pcm_variant(&variants, prefer_hires)
        .ok_or(StreamError::NoSupportedVariant)?
        .clone();

    let quality_tier = match chosen.codec_kind {
        AudioCodecKind::Alac if chosen.sample_rate_hz > 48_000 => OnlineQualityTier::HiResAlac {
            sample_rate_hz: chosen.sample_rate_hz,
            bit_depth: chosen.bit_depth,
        },
        AudioCodecKind::Alac => OnlineQualityTier::LosslessAlac {
            sample_rate_hz: chosen.sample_rate_hz,
            bit_depth: chosen.bit_depth,
        },
        AudioCodecKind::Aac256 => OnlineQualityTier::Aac256Fallback,
        AudioCodecKind::AtmosEac3 | AudioCodecKind::Unknown => {
            return Err(StreamError::NoSupportedVariant);
        }
    };

    let media_m3u8 = http
        .get(&chosen.uri)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let playlist = parse_hls_media_playlist(&media_m3u8, &chosen.uri)?;

    let init_url = playlist
        .init_uri
        .as_deref()
        .ok_or_else(|| StreamError::InvalidPlaylist("媒体播放列表缺少 EXT-X-MAP".to_string()))?;
    let init_raw = fetch_range_bytes(http, init_url, playlist.init_byte_range.as_ref()).await?;
    let duration_ms = song
        .as_ref()
        .map(|s| s.duration_ms)
        .filter(|&d| d > 0)
        .unwrap_or(playlist.total_duration_ms);
    let init_ctx = parse_and_patch_init_segment(&init_raw, duration_ms)?;

    Ok(ResolvedOnlineTrackPlan {
        adam_id: adam_id.to_string(),
        song,
        variant: chosen,
        quality_tier,
        playlist,
        init_raw,
        init_ctx,
    })
}

async fn fetch_range_bytes(
    http: &Client,
    url: &str,
    range: Option<&MediaByteRange>,
) -> Result<Vec<u8>, reqwest::Error> {
    let mut req = http.get(url);
    if let Some(r) = range {
        req = req.header(
            reqwest::header::RANGE,
            format!("bytes={}-{}", r.offset, r.offset + r.length - 1),
        );
    }
    Ok(req
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?
        .to_vec())
}

/// 片段级解密包装（带 `playback_lease_unavailable` / 密文未变自动 `POST /session/restore` 重开重解）。
#[allow(clippy::too_many_arguments)]
pub async fn decrypt_fragment_with_lease_recovery(
    raw_encrypted_fragment: &[u8],
    init: &CmafInitContext,
    adam_id: &str,
    key_uri: Option<&str>,
    cached_temari: &Mutex<Option<TemariTrackContext>>,
    wrapper: &WrapperClient,
    priority: WrapperPriority,
    patch_opts: FragmentPatchOptions,
) -> Result<Vec<u8>, StreamError> {
    if patch_opts.unencrypted {
        return Ok(decrypt_cmaf_fragment(raw_encrypted_fragment, init, None, patch_opts)?.bytes);
    }

    for attempt in 0..2 {
        let existing_ctx = { cached_temari.lock().await.clone() };
        let ctx_ref = match existing_ctx {
            Some(c) => Some(c),
            None => match key_uri {
                Some(uri) if !patch_opts.force_prefetch_key_for_index_1 => {
                    match wrapper.get_context(adam_id, uri, priority).await {
                        Ok(json) => {
                            let ctx = TemariTrackContext::from_context_json(&json)?;
                            *cached_temari.lock().await = Some(ctx.clone());
                            Some(ctx)
                        }
                        Err(WrapperError::PlaybackLeaseUnavailable(_)) if attempt == 0 => {
                            tracing::warn!(
                                adam_id,
                                "Wrapper v2 租约失效，尝试 /session/restore 后重取上下文"
                            );
                            wrapper.restore_session(WrapperPriority::P0Realtime).await?;
                            *cached_temari.lock().await = None;
                            continue;
                        }
                        Err(e) => return Err(StreamError::Wrapper(e)),
                    }
                }
                _ => None,
            },
        };

        match decrypt_cmaf_fragment(raw_encrypted_fragment, init, ctx_ref.as_ref(), patch_opts) {
            Ok(dec) => return Ok(dec.bytes),
            Err(DecryptError::CiphertextUnchanged) if attempt == 0 => {
                tracing::warn!(
                    adam_id,
                    "Temari 解密校验密文未变，尝试恢复租约并原地重解当前分片"
                );
                wrapper.restore_session(WrapperPriority::P0Realtime).await?;
                *cached_temari.lock().await = None;
                continue;
            }
            Err(e) => return Err(StreamError::Decrypt(e)),
        }
    }

    Err(StreamError::Decrypt(DecryptError::CiphertextUnchanged))
}

struct BudgetCacheInner {
    max_bytes: usize,
    total_bytes: usize,
    order: VecDeque<String>,
    map: HashMap<String, Bytes>,
}

impl BudgetCacheInner {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            total_bytes: 0,
            order: VecDeque::new(),
            map: HashMap::new(),
        }
    }

    fn insert(&mut self, key: String, bytes: Bytes) {
        let incoming = bytes.len();
        if incoming > self.max_bytes {
            return;
        }
        if let Some(old) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.len());
        }
        while self.total_bytes.saturating_add(incoming) > self.max_bytes {
            let Some(evict_key) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.map.remove(&evict_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.len());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(incoming);
        self.order.push_back(key.clone());
        self.map.insert(key, bytes);
    }

    fn get(&self, key: &str) -> Option<Bytes> {
        self.map.get(key).cloned()
    }
}

const PREFETCH_PLAN_TTL: Duration = Duration::from_secs(10 * 60);
const PREFETCH_PLAN_MAX_ENTRIES: usize = 8;
const PREFETCH_TEMARI_MAX_ENTRIES: usize = 16;

type PlanCacheMap = HashMap<(String, bool), (Instant, Arc<ResolvedOnlineTrackPlan>)>;
type TemariCacheMap = HashMap<(String, String), (Instant, TemariTrackContext)>;

/// 协调主播放流 CDN 读取优先让行 (`awaitPlaybackIdle`)、256 MiB 缓冲上限、方案/Temari 缓存及 P1/P2 预取隔离。
pub struct PrefetchCoordinator {
    active_playback_reads: AtomicUsize,
    playback_idle_notify: Notify,
    cache: Mutex<BudgetCacheInner>,
    plan_cache: Mutex<PlanCacheMap>,
    temari_cache: Mutex<TemariCacheMap>,
    yield_cap: Duration,
}

impl Default for PrefetchCoordinator {
    fn default() -> Self {
        Self::new(MAX_BUFFERED_BYTES, PLAYBACK_YIELD_CAP)
    }
}

impl PrefetchCoordinator {
    pub fn new(max_buffered_bytes: usize, yield_cap: Duration) -> Self {
        Self {
            active_playback_reads: AtomicUsize::new(0),
            playback_idle_notify: Notify::new(),
            cache: Mutex::new(BudgetCacheInner::new(max_buffered_bytes)),
            plan_cache: Mutex::new(HashMap::new()),
            temari_cache: Mutex::new(HashMap::new()),
            yield_cap,
        }
    }

    pub async fn cached_plan(
        &self,
        adam_id: &str,
        prefer_hires: bool,
    ) -> Option<Arc<ResolvedOnlineTrackPlan>> {
        let mut guard = self.plan_cache.lock().await;
        let key = (adam_id.to_string(), prefer_hires);
        if let Some((stored_at, plan)) = guard.get(&key) {
            if stored_at.elapsed() < PREFETCH_PLAN_TTL {
                return Some(Arc::clone(plan));
            }
            guard.remove(&key);
        }
        None
    }

    pub async fn store_plan(
        &self,
        adam_id: &str,
        prefer_hires: bool,
        plan: Arc<ResolvedOnlineTrackPlan>,
    ) {
        let mut guard = self.plan_cache.lock().await;
        guard.retain(|_, (t, _)| t.elapsed() < PREFETCH_PLAN_TTL);
        while guard.len() >= PREFETCH_PLAN_MAX_ENTRIES {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            } else {
                break;
            }
        }
        guard.insert((adam_id.to_string(), prefer_hires), (Instant::now(), plan));
    }

    pub async fn invalidate_plan(&self, adam_id: &str) {
        let mut guard = self.plan_cache.lock().await;
        guard.retain(|(id, _), _| id != adam_id);
    }

    pub async fn cached_temari(&self, adam_id: &str, key_uri: &str) -> Option<TemariTrackContext> {
        let mut guard = self.temari_cache.lock().await;
        let key = (adam_id.to_string(), key_uri.to_string());
        if let Some((stored_at, ctx)) = guard.get(&key) {
            if stored_at.elapsed() < PREFETCH_PLAN_TTL {
                return Some(ctx.clone());
            }
            guard.remove(&key);
        }
        None
    }

    pub async fn store_temari(&self, adam_id: &str, key_uri: &str, ctx: TemariTrackContext) {
        let mut guard = self.temari_cache.lock().await;
        guard.retain(|_, (t, _)| t.elapsed() < PREFETCH_PLAN_TTL);
        while guard.len() >= PREFETCH_TEMARI_MAX_ENTRIES {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            } else {
                break;
            }
        }
        guard.insert(
            (adam_id.to_string(), key_uri.to_string()),
            (Instant::now(), ctx),
        );
    }

    pub async fn invalidate_temari(&self, adam_id: &str) {
        let mut guard = self.temari_cache.lock().await;
        guard.retain(|(id, _), _| id != adam_id);
    }

    pub fn begin_playback_read(&self) -> PlaybackReadGuard<'_> {
        self.active_playback_reads.fetch_add(1, Ordering::AcqRel);
        PlaybackReadGuard { coord: self }
    }

    pub fn active_playback_reads(&self) -> usize {
        self.active_playback_reads.load(Ordering::Acquire)
    }

    /// 当主播放流正在读写 CDN 时，Prefetch 挂起让行（受 `yield_cap` 上限约束防饥饿）。
    pub async fn await_playback_idle(&self) {
        let deadline = tokio::time::Instant::now() + self.yield_cap;
        while self.active_playback_reads.load(Ordering::Acquire) > 0 {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let _ = tokio::time::timeout(
                deadline.saturating_duration_since(now),
                self.playback_idle_notify.notified(),
            )
            .await;
        }
    }

    pub async fn cache_put(&self, raw_url: &str, range: Option<&MediaByteRange>, bytes: Bytes) {
        let key = normalize_cdn_cache_key(raw_url, range);
        self.cache.lock().await.insert(key, bytes);
    }

    pub async fn cache_get(&self, raw_url: &str, range: Option<&MediaByteRange>) -> Option<Bytes> {
        let key = normalize_cdn_cache_key(raw_url, range);
        self.cache.lock().await.get(&key)
    }

    pub async fn buffered_bytes(&self) -> usize {
        self.cache.lock().await.total_bytes
    }

    /// 预热下一首曲目：冻结态自动跳过；剩余 `<15s` 使用 `P1`，否则仅 `P2` 预取目录/Init（不抢占 `P0` 锁）。
    #[allow(clippy::too_many_arguments)]
    pub async fn prefetch_upcoming_track<S: SecretStorage>(
        &self,
        auth: &AuthSessionManager<S>,
        http: &Client,
        amp: Option<&AmpClient<S>>,
        wrapper: &WrapperClient,
        adam_id: &str,
        storefront: &str,
        prefer_hires: bool,
        remaining_ms: u64,
    ) -> Option<ResolvedOnlineTrackPlan> {
        if !auth.is_prefetch_allowed().await {
            return None;
        }
        self.await_playback_idle().await;
        let priority = if remaining_ms < 15_000 {
            WrapperPriority::P1UpcomingTrack
        } else {
            WrapperPriority::P2BackgroundPrefetch
        };
        let plan = if let Some(hit) = self.cached_plan(adam_id, prefer_hires).await {
            hit
        } else {
            let resolved = resolve_online_track_plan(
                adam_id,
                storefront,
                prefer_hires,
                http,
                amp,
                wrapper,
                priority,
            )
            .await
            .ok()?;
            let arc_plan = Arc::new(resolved);
            self.store_plan(adam_id, prefer_hires, Arc::clone(&arc_plan))
                .await;
            arc_plan
        };

        // 缓存 init、前两片密文与首把 Temari 密钥上下文（受 MAX_BUFFERED_BYTES 与 P1/P2 让行约束）
        if let Some(ref init_uri) = plan.playlist.init_uri
            && self
                .cache_get(init_uri, plan.playlist.init_byte_range.as_ref())
                .await
                .is_none()
        {
            self.cache_put(
                init_uri,
                plan.playlist.init_byte_range.as_ref(),
                Bytes::from(plan.init_raw.clone()),
            )
            .await;
        }
        for seg in plan.playlist.segments.iter().take(2) {
            if self.active_playback_reads.load(Ordering::Acquire) > 0 {
                break;
            }
            if self
                .cache_get(&seg.uri, seg.byte_range.as_ref())
                .await
                .is_none()
                && let Ok(bytes) = fetch_range_bytes(http, &seg.uri, seg.byte_range.as_ref()).await
            {
                self.cache_put(&seg.uri, seg.byte_range.as_ref(), Bytes::from(bytes))
                    .await;
            }
        }
        if self.active_playback_reads.load(Ordering::Acquire) == 0 {
            for seg in plan.playlist.segments.iter().take(3) {
                if let KeyDirective::FairPlaySkd(ref uri) = seg.key
                    && !uri.contains("/P000000000/")
                {
                    if self.cached_temari(adam_id, uri).await.is_none()
                        && let Ok(json) = wrapper.get_context(adam_id, uri, priority).await
                        && let Ok(ctx) = TemariTrackContext::from_context_json(&json)
                    {
                        self.store_temari(adam_id, uri, ctx).await;
                    }
                    break;
                }
            }
        }

        Some((*plan).clone())
    }
}

pub struct PlaybackReadGuard<'a> {
    coord: &'a PrefetchCoordinator,
}

impl Drop for PlaybackReadGuard<'_> {
    fn drop(&mut self) {
        if self
            .coord
            .active_playback_reads
            .fetch_sub(1, Ordering::AcqRel)
            == 1
        {
            self.coord.playback_idle_notify.notify_waiters();
        }
    }
}

/// 严格阻塞式按分片在线解码流读取器（桥接 `FfmpegDecoder::open_reader` + `AtomicBool` 中断）。
///
/// - 绝不返回 `WouldBlock` / `TimedOut`；
/// - 仅保留 patched `moov` + `[start_seg .. end]` 已按需拉取并解密后的字节视图，天然完成 Fragment-Level Seeking。
pub struct OnlineFragmentReader {
    runtime: tokio::runtime::Handle,
    http: Client,
    wrapper: WrapperClient,
    prefetch: Arc<PrefetchCoordinator>,
    plan: ResolvedOnlineTrackPlan,
    temari_cache: Arc<Mutex<Option<TemariTrackContext>>>,
    start_seg_idx: usize,
    /// 已拼装到可读缓冲区中的字节（下标 0 永远从 `patched_init_bytes` 开始）
    buffer: Vec<u8>,
    next_to_fetch_idx: usize,
    lookahead_spawned_up_to: usize,
    seq_counter: u32,
    pos: usize,
    cancel: Arc<AtomicBool>,
}

impl OnlineFragmentReader {
    pub fn open_at_ms(
        runtime: tokio::runtime::Handle,
        http: Client,
        wrapper: WrapperClient,
        prefetch: Arc<PrefetchCoordinator>,
        plan: ResolvedOnlineTrackPlan,
        target_ms: u64,
        cancel: Arc<AtomicBool>,
    ) -> (Self, u64) {
        let start_seg_idx = locate_segment_for_ms(&plan.playlist.segments, target_ms);
        let actual_start_ms = plan
            .playlist
            .segments
            .get(start_seg_idx)
            .map(|s| s.start_ms)
            .unwrap_or(0);
        let init_buf = plan.init_ctx.patched_init_bytes.clone();
        let mut reader = Self {
            runtime,
            http,
            wrapper,
            prefetch,
            plan,
            temari_cache: Arc::new(Mutex::new(None)),
            start_seg_idx,
            buffer: init_buf,
            next_to_fetch_idx: start_seg_idx,
            lookahead_spawned_up_to: start_seg_idx,
            seq_counter: 1,
            pos: 0,
            cancel,
        };
        reader.spawn_lookahead_tasks();
        (reader, actual_start_ms)
    }

    pub fn start_segment_index(&self) -> usize {
        self.start_seg_idx
    }

    /// 并行预拉当前位置之后的至多 `MAX_PLAYBACK_LOOKAHEAD` 个 CDN 分片，并顺便预热首个非 P000000000 的 Temari 上下文。
    fn spawn_lookahead_tasks(&mut self) {
        if self.cancel.load(Ordering::Acquire) {
            return;
        }
        let upper = self
            .next_to_fetch_idx
            .saturating_add(MAX_PLAYBACK_LOOKAHEAD)
            .min(self.plan.playlist.segments.len());
        if self.lookahead_spawned_up_to >= upper {
            return;
        }
        for idx in self.lookahead_spawned_up_to..upper {
            let seg = self.plan.playlist.segments[idx].clone();
            let http = self.http.clone();
            let prefetch = Arc::clone(&self.prefetch);
            let cancel = Arc::clone(&self.cancel);
            let wrapper = self.wrapper.clone();
            let adam_id = self.plan.adam_id.clone();
            let has_dual = self.plan.init_ctx.has_dual_encrypted_descriptions();
            self.runtime.spawn(async move {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                if prefetch
                    .cache_get(&seg.uri, seg.byte_range.as_ref())
                    .await
                    .is_none()
                    && let Ok(bytes) =
                        fetch_range_bytes(&http, &seg.uri, seg.byte_range.as_ref()).await
                {
                    prefetch
                        .cache_put(&seg.uri, seg.byte_range.as_ref(), Bytes::from(bytes))
                        .await;
                }
                if !cancel.load(Ordering::Acquire)
                    && let KeyDirective::FairPlaySkd(ref uri) = seg.key
                {
                    let is_prefetch = uri.contains("/P000000000/") || (seg.index == 0 && has_dual);
                    if !is_prefetch
                        && prefetch.cached_temari(&adam_id, uri).await.is_none()
                        && let Ok(json) = wrapper
                            .get_context(&adam_id, uri, WrapperPriority::P0Realtime)
                            .await
                        && let Ok(ctx) = TemariTrackContext::from_context_json(&json)
                    {
                        prefetch.store_temari(&adam_id, uri, ctx).await;
                    }
                }
            });
        }
        self.lookahead_spawned_up_to = upper;
    }

    fn fetch_next_segment_blocking(&mut self) -> io::Result<bool> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(ErrorKind::Interrupted, "cancelled"));
        }
        if self.next_to_fetch_idx >= self.plan.playlist.segments.len() {
            return Ok(false);
        }

        self.spawn_lookahead_tasks();
        let seg = self.plan.playlist.segments[self.next_to_fetch_idx].clone();
        let seg_idx = seg.index;
        let seq = self.seq_counter;
        self.seq_counter = self.seq_counter.saturating_add(1);
        self.next_to_fetch_idx += 1;
        self.spawn_lookahead_tasks();

        let cancel = Arc::clone(&self.cancel);
        let http = self.http.clone();
        let wrapper = self.wrapper.clone();
        let prefetch = Arc::clone(&self.prefetch);
        let init_ctx = self.plan.init_ctx.clone();
        let adam_id = self.plan.adam_id.clone();
        let temari_cache = Arc::clone(&self.temari_cache);

        let dec_bytes = self.runtime.block_on(async move {
            let _pb_guard = prefetch.begin_playback_read();
            let raw = if let Some(hit) = prefetch.cache_get(&seg.uri, seg.byte_range.as_ref()).await
            {
                hit.to_vec()
            } else {
                let mut req = http.get(&seg.uri);
                if let Some(ref r) = seg.byte_range {
                    req = req.header(
                        reqwest::header::RANGE,
                        format!("bytes={}-{}", r.offset, r.offset + r.length - 1),
                    );
                }
                let resp = tokio::select! {
                    r = req.send() => r.map_err(StreamError::Http)?,
                    _ = wait_until_cancelled(&cancel) => return Err(StreamError::Cancelled),
                };
                let bytes = resp.error_for_status()?.bytes().await?.to_vec();
                prefetch
                    .cache_put(
                        &seg.uri,
                        seg.byte_range.as_ref(),
                        Bytes::from(bytes.clone()),
                    )
                    .await;
                bytes
            };

            let (key_uri, force_prefetch, unencrypted) = match &seg.key {
                KeyDirective::None => (None, false, true),
                KeyDirective::PrefetchSegment0 => (None, true, false),
                KeyDirective::FairPlaySkd(u) => {
                    let is_prefetch = u.contains("/P000000000/")
                        || (seg.index == 0 && init_ctx.has_dual_encrypted_descriptions());
                    (Some(u.as_str()), is_prefetch, false)
                }
            };
            if let Some(uri) = key_uri
                && !force_prefetch
                && !unencrypted
                && temari_cache.lock().await.is_none()
                && let Some(shared_ctx) = prefetch.cached_temari(&adam_id, uri).await
            {
                *temari_cache.lock().await = Some(shared_ctx);
            }
            let res = decrypt_fragment_with_lease_recovery(
                &raw,
                &init_ctx,
                &adam_id,
                key_uri,
                &temari_cache,
                &wrapper,
                WrapperPriority::P0Realtime,
                FragmentPatchOptions {
                    override_sequence_number: Some(seq),
                    force_prefetch_key_for_index_1: force_prefetch,
                    unencrypted,
                },
            )
            .await;
            match res {
                Ok(bytes) => {
                    if let Some(uri) = key_uri
                        && !force_prefetch
                        && !unencrypted
                        && let Some(ctx) = temari_cache.lock().await.clone()
                    {
                        prefetch.store_temari(&adam_id, uri, ctx).await;
                    }
                    Ok(bytes)
                }
                Err(err) => {
                    prefetch.invalidate_temari(&adam_id).await;
                    Err(err)
                }
            }
        });

        match dec_bytes {
            Ok(bytes) => {
                self.buffer.extend_from_slice(&bytes);
                Ok(true)
            }
            Err(StreamError::Cancelled) => Err(io::Error::new(ErrorKind::Interrupted, "cancelled")),
            Err(e) => {
                tracing::error!(
                    adam_id = %self.plan.adam_id,
                    seg_index = seg_idx,
                    error = %e,
                    "在线分片拉取或解密失败"
                );
                Err(io::Error::other(e.to_string()))
            }
        }
    }
}

async fn wait_until_cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

impl Read for OnlineFragmentReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(io::Error::new(ErrorKind::Interrupted, "cancelled"));
            }
            if self.pos < self.buffer.len() {
                let n = (self.buffer.len() - self.pos).min(buf.len());
                buf[..n].copy_from_slice(&self.buffer[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            if !self.fetch_next_segment_blocking()? {
                return Ok(0);
            }
        }
    }
}

impl Seek for OnlineFragmentReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(ErrorKind::Interrupted, "cancelled"));
        }
        let target: i64 = match pos {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::Current(delta) => (self.pos as i64).saturating_add(delta),
            SeekFrom::End(delta) => {
                while self.fetch_next_segment_blocking()? {}
                (self.buffer.len() as i64).saturating_add(delta)
            }
        };
        if target < 0 {
            return Err(io::Error::new(ErrorKind::InvalidInput, "negative seek"));
        }
        let target_usize = target as usize;
        while target_usize > self.buffer.len() && self.fetch_next_segment_blocking()? {}
        self.pos = target_usize.min(self.buffer.len());
        Ok(self.pos as u64)
    }
}

pub fn locate_segment_for_ms(segments: &[HlsMediaSegment], target_ms: u64) -> usize {
    for (idx, seg) in segments.iter().enumerate() {
        if target_ms < seg.start_ms.saturating_add(seg.duration_ms) {
            return idx;
        }
    }
    segments.len().saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wrapper::WrapperClient;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn normalizes_cdn_cache_keys_and_enforces_256mib_budget() {
        let k1 = normalize_cdn_cache_key(
            "https://aod.itunes.apple.com/track/1.m4a?accessKey=secret1&foo=bar",
            Some(&MediaByteRange {
                offset: 1024,
                length: 2048,
            }),
        );
        let k2 = normalize_cdn_cache_key(
            "https://aod.itunes.apple.com/track/1.m4a?accessKey=rotated_secret",
            Some(&MediaByteRange {
                offset: 1024,
                length: 2048,
            }),
        );
        assert_eq!(k1, k2);
        assert!(!k1.contains("accessKey"));
        assert!(k1.ends_with("#bytes=1024-3072"));
    }

    #[test]
    fn parses_hls_media_playlist_with_byterange_and_locate_seek() {
        let m3u8 = r#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MAP:URI="seg.m4a",BYTERANGE="720@0"
#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://12345"
#EXTINF:5.000,
#EXT-X-BYTERANGE:1000@720
seg.m4a
#EXTINF:5.000,
#EXT-X-BYTERANGE:1500
seg.m4a
#EXTINF:5.000,
#EXT-X-BYTERANGE:2000
seg.m4a
"#;
        let parsed = parse_hls_media_playlist(m3u8, "https://cdn.example.com/p/alac.m3u8")
            .expect("parse playlist");
        assert_eq!(
            parsed.init_uri.as_deref(),
            Some("https://cdn.example.com/p/seg.m4a")
        );
        assert_eq!(
            parsed.init_byte_range,
            Some(MediaByteRange {
                offset: 0,
                length: 720
            })
        );
        assert_eq!(parsed.segments.len(), 3);
        assert_eq!(parsed.segments[1].byte_range.as_ref().unwrap().offset, 1720);
        assert_eq!(parsed.segments[2].byte_range.as_ref().unwrap().offset, 3220);
        assert_eq!(parsed.segments[2].start_ms, 10_000);

        // Fragment-level seek: 11_000ms 应直接跳至第 2 号分片（跳过 0 和 1 号分片）
        assert_eq!(locate_segment_for_ms(&parsed.segments, 11_000), 2);
    }

    #[tokio::test]
    async fn prefetch_coordinator_yields_during_playback_and_caps_buffer() {
        let coord = Arc::new(PrefetchCoordinator::new(100, Duration::from_secs(2)));
        coord
            .cache_put(
                "https://cdn.example.com/a",
                None,
                Bytes::from(vec![1u8; 60]),
            )
            .await;
        coord
            .cache_put(
                "https://cdn.example.com/b",
                None,
                Bytes::from(vec![2u8; 60]),
            )
            .await;
        // 超过 100 字节上限时淘汰最旧分片 a
        assert_eq!(coord.buffered_bytes().await, 60);
        assert!(
            coord
                .cache_get("https://cdn.example.com/a", None)
                .await
                .is_none()
        );
        assert!(
            coord
                .cache_get("https://cdn.example.com/b", None)
                .await
                .is_some()
        );

        // await_playback_idle 必须在主播放读写释放后才唤醒
        let guard = coord.begin_playback_read();
        let finished = Arc::new(AtomicBool::new(false));
        let finished_c = Arc::clone(&finished);
        let coord_c = Arc::clone(&coord);
        let waiter = tokio::spawn(async move {
            coord_c.await_playback_idle().await;
            finished_c.store(true, Ordering::Release);
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!finished.load(Ordering::Acquire));
        drop(guard);
        waiter.await.expect("waiter");
        assert!(finished.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn lease_unavailable_triggers_session_restore_and_redecrypts() {
        use crate::decrypt::SampleDescriptionInfo;
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let context_calls = Arc::new(AtomicUsize::new(0));
        let restore_calls = Arc::new(AtomicUsize::new(0));
        let context_calls_c = Arc::clone(&context_calls);
        let restore_calls_c = Arc::clone(&restore_calls);

        let ctx_b64 = STANDARD.encode(vec![0u8; 0x8000]);
        let state_b64 = STANDARD.encode(vec![0u8; 0x2000]);
        let temari_json = format!(
            r#"{{"ctx":"{ctx_b64}","state":"{state_b64}","rcx":"0x0","rax":"0x0","rdx":"0x0","r9":"0x0","rbp":"0x0"}}"#
        );

        tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("POST /session/restore") {
                    restore_calls_c.fetch_add(1, Ordering::AcqRel);
                    let b = r#"{"ok":true}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                        b.len()
                    )
                } else if req.contains("GET /context") {
                    let call_idx = context_calls_c.fetch_add(1, Ordering::AcqRel);
                    if call_idx == 0 {
                        let b = r#"{"error":"playback_lease_unavailable","restart_required":true}"#;
                        format!(
                            "HTTP/1.1 409 Conflict\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                            b.len()
                        )
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{temari_json}",
                            temari_json.len()
                        )
                    }
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let init = CmafInitContext {
            patched_init_bytes: Vec::new(),
            track_timescale: 44_100,
            default_sample_description_index: 1,
            default_sample_duration: 1_024,
            default_sample_size: 16,
            default_sample_flags: 0,
            sample_descriptions: vec![SampleDescriptionInfo {
                index_1_based: 1,
                coding_4cc: *b"enca",
                original_4cc: *b"alac",
                is_encrypted: true,
                crypt_byte_block: 0,
                skip_byte_block: 0,
                per_sample_iv_size: 16,
                constant_iv: Vec::new(),
                kid: [0x11u8; 16],
            }],
        };

        // 构建最小合法 moof (mfhd + tfhd + trun + senc) + mdat (1 个 16B 非零密文样本)
        fn mk(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            out.extend_from_slice(&kind);
            out.extend_from_slice(payload);
            out
        }
        let mfhd = mk(*b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
        let mut tfhd_p = vec![0, 0, 0, 0];
        tfhd_p.extend_from_slice(&1u32.to_be_bytes());
        let tfhd = mk(*b"tfhd", &tfhd_p);
        let mut trun_p = vec![0, 0, 0x02, 0];
        trun_p.extend_from_slice(&1u32.to_be_bytes());
        trun_p.extend_from_slice(&16u32.to_be_bytes());
        let trun = mk(*b"trun", &trun_p);
        let mut senc_p = vec![0, 0, 0, 0];
        senc_p.extend_from_slice(&1u32.to_be_bytes());
        senc_p.extend_from_slice(&[0x33u8; 16]);
        let senc = mk(*b"senc", &senc_p);
        let mut traf_p = Vec::new();
        traf_p.extend_from_slice(&tfhd);
        traf_p.extend_from_slice(&trun);
        traf_p.extend_from_slice(&senc);
        let mut moof_p = mfhd;
        moof_p.extend_from_slice(&mk(*b"traf", &traf_p));
        let ciphertext_sample = [
            0x41u8, 0x7a, 0x19, 0xc4, 0x82, 0x55, 0x3b, 0xef, 0x09, 0x2d, 0x6f, 0x91, 0xa8, 0x12,
            0x7c, 0x5e,
        ];
        let mut raw_frag = mk(*b"moof", &moof_p);
        raw_frag.extend_from_slice(&mk(*b"mdat", &ciphertext_sample));

        let client = WrapperClient::new(&format!("http://{addr}"), Client::new()).expect("wrapper");
        let cached_temari = Mutex::new(None);
        let recovered = decrypt_fragment_with_lease_recovery(
            &raw_frag,
            &init,
            "123",
            Some("skd://123"),
            &cached_temari,
            &client,
            WrapperPriority::P0Realtime,
            FragmentPatchOptions::default(),
        )
        .await
        .expect("lease recovery must restore session and redecrypt");

        assert_eq!(restore_calls.load(Ordering::Acquire), 1);
        assert_eq!(context_calls.load(Ordering::Acquire), 2);
        assert_eq!(recovered.len(), raw_frag.len());
        assert!(!recovered.windows(4).any(|w| w == b"senc"));
        assert_ne!(&recovered[recovered.len() - 16..], &ciphertext_sample);
    }

    #[tokio::test]
    async fn prefetch_coordinator_caches_and_invalidates_plans_and_reader_spawns_lookahead() {
        use crate::decrypt::SampleDescriptionInfo;

        let coord = Arc::new(PrefetchCoordinator::default());
        let init_ctx = CmafInitContext {
            patched_init_bytes: b"initbytes".to_vec(),
            track_timescale: 44_100,
            default_sample_description_index: 1,
            default_sample_duration: 1_024,
            default_sample_size: 16,
            default_sample_flags: 0,
            sample_descriptions: vec![SampleDescriptionInfo {
                index_1_based: 1,
                coding_4cc: *b"mp4a",
                original_4cc: *b"mp4a",
                is_encrypted: false,
                crypt_byte_block: 0,
                skip_byte_block: 0,
                per_sample_iv_size: 0,
                constant_iv: Vec::new(),
                kid: [0u8; 16],
            }],
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let h = Arc::clone(&hits_srv);
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    h.fetch_add(1, Ordering::AcqRel);
                    let resp =
                        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nABCD";
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let base = format!("http://{addr}");
        let plan = Arc::new(ResolvedOnlineTrackPlan {
            adam_id: "777".to_string(),
            song: None,
            variant: HlsAudioVariant {
                group_id: "alac".to_string(),
                name: "ALAC".to_string(),
                codec_kind: AudioCodecKind::Alac,
                sample_rate_hz: 44_100,
                bit_depth: 16,
                channels: 2,
                uri: format!("{base}/media.m3u8"),
            },
            quality_tier: OnlineQualityTier::LosslessAlac {
                sample_rate_hz: 44_100,
                bit_depth: 16,
            },
            playlist: ParsedMediaPlaylist {
                init_uri: Some(format!("{base}/init.mp4")),
                init_byte_range: None,
                total_duration_ms: 8_000,
                segments: vec![
                    HlsMediaSegment {
                        index: 0,
                        uri: format!("{base}/seg0.m4a"),
                        byte_range: None,
                        duration_ms: 4_000,
                        start_ms: 0,
                        key: KeyDirective::None,
                    },
                    HlsMediaSegment {
                        index: 1,
                        uri: format!("{base}/seg1.m4a"),
                        byte_range: None,
                        duration_ms: 4_000,
                        start_ms: 4_000,
                        key: KeyDirective::None,
                    },
                ],
            },
            init_raw: b"initbytes".to_vec(),
            init_ctx,
        });

        coord.store_plan("777", true, Arc::clone(&plan)).await;
        assert!(coord.cached_plan("777", true).await.is_some());
        assert!(coord.cached_plan("777", false).await.is_none());

        let wrapper = WrapperClient::new("http://127.0.0.1:8080", Client::new()).expect("wrapper");
        let cancel = Arc::new(AtomicBool::new(false));
        let (_reader, start_ms) = OnlineFragmentReader::open_at_ms(
            tokio::runtime::Handle::current(),
            Client::new(),
            wrapper,
            Arc::clone(&coord),
            (*plan).clone(),
            0,
            cancel,
        );
        assert_eq!(start_ms, 0);

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(hits.load(Ordering::Acquire) >= 2);
        assert!(
            coord
                .cache_get(&format!("{base}/seg0.m4a"), None)
                .await
                .is_some()
        );
        assert!(
            coord
                .cache_get(&format!("{base}/seg1.m4a"), None)
                .await
                .is_some()
        );

        coord.invalidate_plan("777").await;
        assert!(coord.cached_plan("777", true).await.is_none());
    }
}
