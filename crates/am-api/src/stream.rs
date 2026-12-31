//! 在线 HLS 流解析、Fragment-Level Range Seeking、256 MiB Prefetch 隔离与租约重开（M1b CP2）。

use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use am_core::PlaybackError;
use bytes::Bytes;
use parking_lot::Mutex as SyncMutex;
use reqwest::Client;
use tokio::sync::{Mutex, Notify};
use url::Url;

use crate::amp::{
    AmpClient, AudioCodecKind, CatalogSong, HlsAudioVariant, attr_value, parse_enhanced_hls_master,
    parse_m3u8_attr_list, select_best_audio_variant, select_best_audio_variant_for_priority,
};
use crate::auth::{AuthSessionManager, SecretStorage};
use crate::decrypt::{
    CmafInitContext, DecryptError, FragmentPatchOptions, TemariTrackContext,
    decrypt_cmaf_fragment_cancellable, inspect_moof_timing_ticks, parse_and_patch_init_segment,
};
use crate::wrapper::{WrapperClient, WrapperError, WrapperPriority};

/// 在线片段缓存全局上限（参考 `gamdl`: 256 MiB）。
pub const MAX_BUFFERED_BYTES: usize = 256 * 1024 * 1024;
/// Prefetch 让行主播放 CDN 读取的最长防饥饿上限。
pub const PLAYBACK_YIELD_CAP: Duration = Duration::from_secs(120);
/// 主播放流并发 lookahead 上限。
pub const MAX_PLAYBACK_LOOKAHEAD: usize = 2;

pub use am_core::backend::OnlineQualityTier;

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
    Http(reqwest::Error),
    #[error("HLS / URL 解析失败: {0}")]
    InvalidPlaylist(String),
    #[error("未找到可用的 PCM / AAC 音频变体")]
    NoSupportedVariant,
    #[error("流读取已取消")]
    Cancelled,
}

impl From<reqwest::Error> for StreamError {
    fn from(value: reqwest::Error) -> Self {
        Self::Http(value.without_url())
    }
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

/// 生成已解密明文分片的全局缓存键（与密文键共享同一 `256 MiB` 预算池，且命名空间隔离）。
pub fn decrypted_cdn_cache_key(raw_url: &str, byte_range: Option<&MediaByteRange>) -> String {
    format!("dec::{}", normalize_cdn_cache_key(raw_url, byte_range))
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
                running_offset = parsed.offset.checked_add(parsed.length).ok_or_else(|| {
                    StreamError::InvalidPlaylist("HLS byte range overflow".into())
                })?;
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
    /// Master playlist 解析出的全部可用音频变体（用于底部弹窗的当前曲目临时音质切换器）。
    pub available_variants: Vec<HlsAudioVariant>,
    pub quality_tier: OnlineQualityTier,
    pub playlist: ParsedMediaPlaylist,
    pub init_raw: Vec<u8>,
    pub init_ctx: CmafInitContext,
}

impl ResolvedOnlineTrackPlan {
    /// 返回当前已选中的音质档位。
    pub fn active_quality_priority(&self) -> am_core::AudioQualityPriority {
        self.quality_tier.priority()
    }

    /// 检查当前曲目在 HLS Master Playlist 中是否存在目标音质档位的原生流。
    pub fn best_variant_for_tier(
        &self,
        tier: am_core::AudioQualityPriority,
    ) -> Option<&HlsAudioVariant> {
        let pool: &[HlsAudioVariant] = if self.available_variants.is_empty() {
            std::slice::from_ref(&self.variant)
        } else {
            &self.available_variants
        };
        match tier {
            am_core::AudioQualityPriority::DolbyAtmos => pool
                .iter()
                .filter(|v| v.codec_kind == AudioCodecKind::AtmosEac3)
                .max_by_key(|v| (v.channels, v.sample_rate_hz)),
            am_core::AudioQualityPriority::HiResLossless => pool
                .iter()
                .filter(|v| v.codec_kind == AudioCodecKind::Alac && v.sample_rate_hz > 48_000)
                .max_by_key(|v| (v.sample_rate_hz, v.bit_depth)),
            am_core::AudioQualityPriority::Lossless48k => pool
                .iter()
                .filter(|v| v.codec_kind == AudioCodecKind::Alac && v.sample_rate_hz <= 48_000)
                .max_by_key(|v| (v.sample_rate_hz, v.bit_depth)),
            am_core::AudioQualityPriority::HighQualityAac => {
                pool.iter().find(|v| v.codec_kind == AudioCodecKind::Aac256)
            }
        }
    }
}

pub(crate) fn variant_tier(chosen: &HlsAudioVariant) -> Result<OnlineQualityTier, StreamError> {
    Ok(match chosen.codec_kind {
        AudioCodecKind::Alac if chosen.sample_rate_hz > 48_000 => OnlineQualityTier::HiResAlac {
            sample_rate_hz: chosen.sample_rate_hz,
            bit_depth: chosen.bit_depth,
        },
        AudioCodecKind::Alac => OnlineQualityTier::LosslessAlac {
            sample_rate_hz: chosen.sample_rate_hz,
            bit_depth: chosen.bit_depth,
        },
        AudioCodecKind::Aac256 => OnlineQualityTier::Aac256Fallback,
        AudioCodecKind::AtmosEac3 => OnlineQualityTier::DolbyAtmosEac3 {
            channels: chosen.channels.max(6),
        },
        AudioCodecKind::Unknown => {
            return Err(StreamError::NoSupportedVariant);
        }
    })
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
    resolve_online_track_plan_with_options(
        adam_id,
        storefront,
        prefer_hires,
        false,
        http,
        amp,
        wrapper,
        priority,
    )
    .await
}

/// 按 `AudioQualityPriority` 解析在线曲目流媒体方案。
#[allow(clippy::too_many_arguments)]
pub async fn resolve_online_track_plan_with_priority<S: SecretStorage>(
    adam_id: &str,
    storefront: &str,
    quality_priority: am_core::AudioQualityPriority,
    http: &Client,
    amp: Option<&AmpClient<S>>,
    wrapper: &WrapperClient,
    priority: WrapperPriority,
) -> Result<ResolvedOnlineTrackPlan, StreamError> {
    resolve_online_track_plan_inner(
        adam_id,
        storefront,
        Some(quality_priority),
        true,
        false,
        http,
        amp,
        wrapper,
        priority,
    )
    .await
}

/// 支持 M3 `allow_atmos` 开关的在线曲目解析入口。
#[allow(clippy::too_many_arguments)]
pub async fn resolve_online_track_plan_with_options<S: SecretStorage>(
    adam_id: &str,
    storefront: &str,
    prefer_hires: bool,
    allow_atmos: bool,
    http: &Client,
    amp: Option<&AmpClient<S>>,
    wrapper: &WrapperClient,
    priority: WrapperPriority,
) -> Result<ResolvedOnlineTrackPlan, StreamError> {
    resolve_online_track_plan_inner(
        adam_id,
        storefront,
        None,
        prefer_hires,
        allow_atmos,
        http,
        amp,
        wrapper,
        priority,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn resolve_online_track_plan_inner<S: SecretStorage>(
    adam_id: &str,
    storefront: &str,
    quality_priority: Option<am_core::AudioQualityPriority>,
    prefer_hires: bool,
    allow_atmos: bool,
    http: &Client,
    amp: Option<&AmpClient<S>>,
    wrapper: &WrapperClient,
    priority: WrapperPriority,
) -> Result<ResolvedOnlineTrackPlan, StreamError> {
    let t0 = Instant::now();
    let pb = match wrapper.get_playback(adam_id, priority).await {
        Ok(pb) => pb,
        Err(err) if err.is_recoverable_session_error() => {
            tracing::warn!(
                adam_id,
                error = %err,
                "Wrapper v2 /playback 返回认证/租约异常，尝试 /session/restore 后重试一次"
            );
            wrapper.restore_session(WrapperPriority::P0Realtime).await?;
            wrapper.get_playback(adam_id, priority).await?
        }
        Err(err) => return Err(StreamError::Wrapper(err)),
    };
    let t1_playback_ms = t0.elapsed().as_millis() as u64;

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

    let t_m3u8_start = Instant::now();
    let master_m3u8 = http
        .get(&master_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let variants = parse_enhanced_hls_master(&master_m3u8, &master_url);
    let chosen = match quality_priority {
        Some(q) => select_best_audio_variant_for_priority(&variants, q),
        None => select_best_audio_variant(&variants, prefer_hires, allow_atmos),
    }
    .ok_or(StreamError::NoSupportedVariant)?
    .clone();

    let quality_tier = variant_tier(&chosen)?;

    let media_m3u8 = http
        .get(&chosen.uri)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let playlist = parse_hls_media_playlist(&media_m3u8, &chosen.uri)?;
    let t2_m3u8_ms = t_m3u8_start.elapsed().as_millis() as u64;

    let t_init_start = Instant::now();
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
    let t2_init_ms = t_init_start.elapsed().as_millis() as u64;

    tracing::debug!(
        adam_id,
        ?priority,
        ?quality_tier,
        segments = playlist.segments.len(),
        t1_playback_ms,
        t2_m3u8_ms,
        t2_init_ms,
        t0_to_plan_ready_ms = t0.elapsed().as_millis() as u64,
        "[timing] resolve_online_track_plan t0->t1(/playback)->t2(m3u8+init)"
    );

    Ok(ResolvedOnlineTrackPlan {
        adam_id: adam_id.to_string(),
        song,
        variant: chosen,
        available_variants: variants,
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

/// 支持取消令牌的流式分片下载：在请求头与每个 Body 分块读取期间均可立即打断在途 HTTP 传输。
async fn fetch_range_bytes_cancellable(
    http: &Client,
    url: &str,
    range: Option<&MediaByteRange>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, StreamError> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(StreamError::Cancelled);
    }
    let mut req = http.get(url);
    if let Some(r) = range {
        req = req.header(
            reqwest::header::RANGE,
            format!("bytes={}-{}", r.offset, r.offset + r.length - 1),
        );
    }
    let resp = match cancel {
        Some(tok) => tokio::select! {
            biased;
            _ = wait_until_cancelled(tok) => return Err(StreamError::Cancelled),
            r = req.send() => r.map_err(StreamError::from)?,
        },
        None => req.send().await.map_err(StreamError::from)?,
    };
    let mut resp = resp.error_for_status().map_err(StreamError::from)?;
    let capacity = range
        .map(|r| r.length as usize)
        .or_else(|| resp.content_length().map(|n| n as usize))
        .unwrap_or(0)
        .min(16 * 1024 * 1024);
    let mut out = Vec::with_capacity(capacity);
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(StreamError::Cancelled);
        }
        let next_chunk = match cancel {
            Some(tok) => tokio::select! {
                biased;
                _ = wait_until_cancelled(tok) => return Err(StreamError::Cancelled),
                c = resp.chunk() => c.map_err(StreamError::from)?,
            },
            None => resp.chunk().await.map_err(StreamError::from)?,
        };
        match next_chunk {
            Some(bytes) => out.extend_from_slice(&bytes),
            None => break,
        }
    }
    Ok(out)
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
    decrypt_fragment_with_lease_recovery_cancellable(
        raw_encrypted_fragment,
        init,
        adam_id,
        key_uri,
        cached_temari,
        wrapper,
        priority,
        patch_opts,
        None,
    )
    .await
    .map(|(bytes, _, _)| bytes)
}

/// 支持取消令牌的片段级解密包装：
/// - `GET /context` 与 `POST /session/restore` 均支持被 `cancel` 即时中断；
/// - `Temari` 并行解密运行在 `spawn_blocking` 中（零客户端全局锁、不阻塞 Tokio 异步线程），批次边界实时检查 `cancel`；
/// - 返回 `(decrypted_bytes, t3_context_ms, t4_decrypt_ms)` 供脱敏耗时埋点使用。
#[allow(clippy::too_many_arguments)]
pub async fn decrypt_fragment_with_lease_recovery_cancellable(
    raw_encrypted_fragment: &[u8],
    init: &CmafInitContext,
    adam_id: &str,
    key_uri: Option<&str>,
    cached_temari: &Mutex<Option<TemariTrackContext>>,
    wrapper: &WrapperClient,
    priority: WrapperPriority,
    patch_opts: FragmentPatchOptions,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<(Vec<u8>, u64, u64), StreamError> {
    if cancel.as_deref().is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(StreamError::Cancelled);
    }
    if patch_opts.unencrypted {
        let t_dec = Instant::now();
        let raw_owned = raw_encrypted_fragment.to_vec();
        let init_owned = init.clone();
        let cancel_bg = cancel.clone();
        let dec = tokio::task::spawn_blocking(move || {
            decrypt_cmaf_fragment_cancellable(
                &raw_owned,
                &init_owned,
                None,
                patch_opts,
                cancel_bg.as_deref(),
            )
        })
        .await
        .map_err(|e| StreamError::InvalidPlaylist(format!("解密任务异常: {e}")))?;
        return match dec {
            Ok(d) => Ok((d.bytes, 0, t_dec.elapsed().as_millis() as u64)),
            Err(DecryptError::Cancelled) => Err(StreamError::Cancelled),
            Err(e) => Err(StreamError::Decrypt(e)),
        };
    }

    let mut total_context_ms = 0u64;
    let mut total_decrypt_ms = 0u64;

    for attempt in 0..2 {
        if cancel.as_deref().is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(StreamError::Cancelled);
        }
        let existing_ctx = { cached_temari.lock().await.clone() };
        let ctx_ref = match existing_ctx {
            Some(c) => Some(c),
            None => match key_uri {
                Some(uri) if !patch_opts.force_prefetch_key_for_index_1 => {
                    let t_ctx = Instant::now();
                    let ctx_res = match cancel.as_deref() {
                        Some(tok) => tokio::select! {
                            biased;
                            _ = wait_until_cancelled(tok) => return Err(StreamError::Cancelled),
                            r = wrapper.get_context(adam_id, uri, priority) => r,
                        },
                        None => wrapper.get_context(adam_id, uri, priority).await,
                    };
                    total_context_ms =
                        total_context_ms.saturating_add(t_ctx.elapsed().as_millis() as u64);
                    match ctx_res {
                        Ok(json) => {
                            let ctx = TemariTrackContext::from_context_json(&json)?;
                            *cached_temari.lock().await = Some(ctx.clone());
                            Some(ctx)
                        }
                        Err(ref err) if err.is_recoverable_session_error() && attempt == 0 => {
                            tracing::warn!(
                                adam_id,
                                error = %err,
                                "Wrapper v2 租约或会话失效，尝试 /session/restore 后重取上下文"
                            );
                            let restore_res = match cancel.as_deref() {
                                Some(tok) => tokio::select! {
                                    biased;
                                    _ = wait_until_cancelled(tok) => return Err(StreamError::Cancelled),
                                    r = wrapper.restore_session(WrapperPriority::P0Realtime) => r,
                                },
                                None => wrapper.restore_session(WrapperPriority::P0Realtime).await,
                            };
                            restore_res?;
                            *cached_temari.lock().await = None;
                            continue;
                        }
                        Err(e) => return Err(StreamError::Wrapper(e)),
                    }
                }
                _ => None,
            },
        };

        let t_dec = Instant::now();
        let raw_owned = raw_encrypted_fragment.to_vec();
        let init_owned = init.clone();
        let ctx_owned = ctx_ref.clone();
        let cancel_bg = cancel.clone();
        let dec_res = tokio::task::spawn_blocking(move || {
            decrypt_cmaf_fragment_cancellable(
                &raw_owned,
                &init_owned,
                ctx_owned.as_ref(),
                patch_opts,
                cancel_bg.as_deref(),
            )
        })
        .await
        .map_err(|e| StreamError::InvalidPlaylist(format!("解密任务异常: {e}")))?;
        total_decrypt_ms = total_decrypt_ms.saturating_add(t_dec.elapsed().as_millis() as u64);

        match dec_res {
            Ok(dec) => return Ok((dec.bytes, total_context_ms, total_decrypt_ms)),
            Err(DecryptError::Cancelled) => return Err(StreamError::Cancelled),
            Err(DecryptError::CiphertextUnchanged) if attempt == 0 => {
                tracing::warn!(
                    adam_id,
                    "Temari 解密校验密文未变，尝试恢复租约并原地重解当前分片"
                );
                let restore_res = match cancel.as_deref() {
                    Some(tok) => tokio::select! {
                        biased;
                        _ = wait_until_cancelled(tok) => return Err(StreamError::Cancelled),
                        r = wrapper.restore_session(WrapperPriority::P0Realtime) => r,
                    },
                    None => wrapper.restore_session(WrapperPriority::P0Realtime).await,
                };
                restore_res?;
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

    fn remove(&mut self, key: &str) -> bool {
        if let Some(old) = self.map.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.len());
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            true
        } else {
            false
        }
    }

    fn insert(&mut self, key: String, bytes: Bytes) {
        let incoming = bytes.len();
        if incoming > self.max_bytes {
            return;
        }
        self.remove(&key);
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

    fn get(&mut self, key: &str) -> Option<Bytes> {
        let hit = self.map.get(key).cloned()?;
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.to_string());
        }
        Some(hit)
    }
}

struct InFlightGuard<'a, K: Eq + std::hash::Hash + Clone> {
    map: &'a SyncMutex<HashMap<K, Arc<Notify>>>,
    key: K,
    notify: Arc<Notify>,
}

impl<K: Eq + std::hash::Hash + Clone> Drop for InFlightGuard<'_, K> {
    fn drop(&mut self) {
        self.map.lock().remove(&self.key);
        self.notify.notify_waiters();
    }
}

const PREFETCH_PLAN_TTL: Duration = Duration::from_secs(10 * 60);
const PREFETCH_PLAN_MAX_ENTRIES: usize = 8;
const PREFETCH_TEMARI_MAX_ENTRIES: usize = 16;

type PlanCacheMap = HashMap<(String, u8), (Instant, Arc<ResolvedOnlineTrackPlan>)>;
type TemariCacheMap = HashMap<(String, String), (Instant, TemariTrackContext)>;

/// 协调主播放流 CDN 读取优先让行 (`awaitPlaybackIdle`)、256 MiB 缓冲上限、方案/Temari/明文分片缓存及 P1/P2 预取隔离。
pub struct PrefetchCoordinator {
    active_playback_reads: AtomicUsize,
    playback_idle_notify: Notify,
    cache: Mutex<BudgetCacheInner>,
    plan_cache: Mutex<PlanCacheMap>,
    temari_cache: Mutex<TemariCacheMap>,
    in_flight_http: SyncMutex<HashMap<String, Arc<Notify>>>,
    in_flight_temari: SyncMutex<HashMap<(String, String), Arc<Notify>>>,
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
            in_flight_http: SyncMutex::new(HashMap::new()),
            in_flight_temari: SyncMutex::new(HashMap::new()),
            yield_cap,
        }
    }

    pub async fn cached_plan(
        &self,
        adam_id: &str,
        prefer_hires: bool,
    ) -> Option<Arc<ResolvedOnlineTrackPlan>> {
        let priority = if prefer_hires {
            am_core::AudioQualityPriority::HiResLossless
        } else {
            am_core::AudioQualityPriority::Lossless48k
        };
        self.cached_plan_for_priority(adam_id, priority).await
    }

    pub async fn cached_plan_for_priority(
        &self,
        adam_id: &str,
        quality_priority: am_core::AudioQualityPriority,
    ) -> Option<Arc<ResolvedOnlineTrackPlan>> {
        let mut guard = self.plan_cache.lock().await;
        let key = (adam_id.to_string(), quality_priority.as_u8());
        if let Some((stored_at, plan)) = guard.get(&key) {
            if stored_at.elapsed() < PREFETCH_PLAN_TTL {
                tracing::debug!(
                    adam_id,
                    ?quality_priority,
                    plan_cache_hit = true,
                    "[timing] PrefetchCoordinator cached_plan hit (0ms)"
                );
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
        let priority = if prefer_hires {
            am_core::AudioQualityPriority::HiResLossless
        } else {
            am_core::AudioQualityPriority::Lossless48k
        };
        self.store_plan_for_priority(adam_id, priority, plan).await;
    }

    pub async fn store_plan_for_priority(
        &self,
        adam_id: &str,
        quality_priority: am_core::AudioQualityPriority,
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
        guard.insert(
            (adam_id.to_string(), quality_priority.as_u8()),
            (Instant::now(), plan),
        );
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

    /// 将已解密的 CMAF 明文分片存入同一 `256 MiB` LRU 预算池，并自动回收同分片的原始密文避免内存翻倍。
    pub async fn decrypted_cache_put(
        &self,
        raw_url: &str,
        range: Option<&MediaByteRange>,
        bytes: Bytes,
    ) {
        let raw_key = normalize_cdn_cache_key(raw_url, range);
        let dec_key = decrypted_cdn_cache_key(raw_url, range);
        let mut guard = self.cache.lock().await;
        guard.remove(&raw_key);
        guard.insert(dec_key, bytes);
    }

    /// 读取已缓存的 CMAF 明文分片（命中即触发 LRU 保活，支持 Seek 零重复下载与零重复解密）。
    pub async fn decrypted_cache_get(
        &self,
        raw_url: &str,
        range: Option<&MediaByteRange>,
    ) -> Option<Bytes> {
        let dec_key = decrypted_cdn_cache_key(raw_url, range);
        self.cache.lock().await.get(&dec_key)
    }

    pub async fn buffered_bytes(&self) -> usize {
        self.cache.lock().await.total_bytes
    }

    /// 单飞（Singleflight）拉取或复用分片原始字节：防止 Lookahead 与前台播放同时重复下载同一分片，且支持取消中断。
    async fn fetch_or_coalesce_raw_segment(
        &self,
        http: &Client,
        raw_url: &str,
        range: Option<&MediaByteRange>,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Bytes, bool), StreamError> {
        let key = normalize_cdn_cache_key(raw_url, range);
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(StreamError::Cancelled);
            }
            if let Some(hit) = self.cache.lock().await.get(&key) {
                return Ok((hit, true));
            }
            let existing_waiter = {
                let mut inflight = self.in_flight_http.lock();
                if let Some(n) = inflight.get(&key) {
                    Some(Arc::clone(n))
                } else {
                    let n = Arc::new(Notify::new());
                    inflight.insert(key.clone(), Arc::clone(&n));
                    None
                }
            };

            if let Some(notify) = existing_waiter {
                match cancel {
                    Some(tok) => tokio::select! {
                        biased;
                        _ = wait_until_cancelled(tok) => return Err(StreamError::Cancelled),
                        _ = notify.notified() => continue,
                    },
                    None => {
                        notify.notified().await;
                        continue;
                    }
                }
            }

            let notify = {
                self.in_flight_http
                    .lock()
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| Arc::new(Notify::new()))
            };
            let _guard = InFlightGuard {
                map: &self.in_flight_http,
                key: key.clone(),
                notify,
            };

            // 双检缓存防止窗口期重复下载
            if let Some(hit) = self.cache.lock().await.get(&key) {
                return Ok((hit, true));
            }

            let raw = fetch_range_bytes_cancellable(http, raw_url, range, cancel).await?;
            let bytes = Bytes::from(raw);
            self.cache.lock().await.insert(key, bytes.clone());
            return Ok((bytes, false));
        }
    }

    /// 单飞拉取或复用 `TemariTrackContext`（避免 Lookahead/Prefetch 与前台播放重复向单线程 C++ Wrapper 发送 `/context`）。
    async fn fetch_or_coalesce_temari(
        &self,
        wrapper: &WrapperClient,
        adam_id: &str,
        key_uri: &str,
        priority: WrapperPriority,
        cancel: Option<&AtomicBool>,
    ) -> Result<(TemariTrackContext, bool, u64), StreamError> {
        let inflight_key = (adam_id.to_string(), key_uri.to_string());
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(StreamError::Cancelled);
            }
            if let Some(hit) = self.cached_temari(adam_id, key_uri).await {
                return Ok((hit, true, 0));
            }
            let existing_waiter = {
                let mut inflight = self.in_flight_temari.lock();
                if let Some(n) = inflight.get(&inflight_key) {
                    Some(Arc::clone(n))
                } else {
                    let n = Arc::new(Notify::new());
                    inflight.insert(inflight_key.clone(), Arc::clone(&n));
                    None
                }
            };

            if let Some(notify) = existing_waiter {
                match cancel {
                    Some(tok) => tokio::select! {
                        biased;
                        _ = wait_until_cancelled(tok) => return Err(StreamError::Cancelled),
                        _ = notify.notified() => continue,
                    },
                    None => {
                        notify.notified().await;
                        continue;
                    }
                }
            }

            let notify = {
                self.in_flight_temari
                    .lock()
                    .get(&inflight_key)
                    .cloned()
                    .unwrap_or_else(|| Arc::new(Notify::new()))
            };
            let _guard = InFlightGuard {
                map: &self.in_flight_temari,
                key: inflight_key.clone(),
                notify,
            };

            if let Some(hit) = self.cached_temari(adam_id, key_uri).await {
                return Ok((hit, true, 0));
            }

            let t_ctx = Instant::now();
            let json = match cancel {
                Some(tok) => tokio::select! {
                    biased;
                    _ = wait_until_cancelled(tok) => return Err(StreamError::Cancelled),
                    r = wrapper.get_context(adam_id, key_uri, priority) => r?,
                },
                None => wrapper.get_context(adam_id, key_uri, priority).await?,
            };
            let elapsed_ms = t_ctx.elapsed().as_millis() as u64;
            let ctx = TemariTrackContext::from_context_json(&json)?;
            self.store_temari(adam_id, key_uri, ctx.clone()).await;
            return Ok((ctx, false, elapsed_ms));
        }
    }

    /// 预热下一首曲目：冻结态自动跳过；剩余 `<15s` 使用 `P1`，否则 `P2`（绝不抢占 `P0` 锁）。
    ///
    /// 真正提前备好 `ResolvedOnlineTrackPlan` + `TemariTrackContext` + 首片（及次片）明文至 `256 MiB` 缓存池，
    /// 使切歌瞬间实现 0ms 方案命中、0ms 密钥命中与首片零等待开播。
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
        let quality = if prefer_hires {
            am_core::AudioQualityPriority::HiResLossless
        } else {
            am_core::AudioQualityPriority::Lossless48k
        };
        self.prefetch_upcoming_track_with_priority(
            auth,
            http,
            amp,
            wrapper,
            adam_id,
            storefront,
            quality,
            remaining_ms,
        )
        .await
    }

    /// Quality-aware prefetch used by `PlaybackBackend`; the selected tier is
    /// part of the cache key, so Atmos/AAC entries never alias ALAC entries.
    #[allow(clippy::too_many_arguments)]
    pub async fn prefetch_upcoming_track_with_priority<S: SecretStorage>(
        &self,
        auth: &AuthSessionManager<S>,
        http: &Client,
        amp: Option<&AmpClient<S>>,
        wrapper: &WrapperClient,
        adam_id: &str,
        storefront: &str,
        quality: am_core::AudioQualityPriority,
        remaining_ms: u64,
    ) -> Option<ResolvedOnlineTrackPlan> {
        if !auth.is_prefetch_allowed().await {
            return None;
        }
        let t0 = Instant::now();
        self.await_playback_idle().await;
        let priority = if remaining_ms < 15_000 {
            WrapperPriority::P1UpcomingTrack
        } else {
            WrapperPriority::P2BackgroundPrefetch
        };
        let (plan, plan_cache_hit) =
            if let Some(hit) = self.cached_plan_for_priority(adam_id, quality).await {
                (hit, true)
            } else {
                let resolved = resolve_online_track_plan_with_priority(
                    adam_id,
                    storefront,
                    quality,
                    http,
                    amp,
                    wrapper,
                    priority,
                )
                .await
                .ok()?;
                let arc_plan = Arc::new(resolved);
                self.store_plan_for_priority(adam_id, quality, Arc::clone(&arc_plan))
                    .await;
                (arc_plan, false)
            };

        // 1. 缓存 init 段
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

        // 2. 提前获取首个非 P000000000 的 Temari 上下文（让行 P0 主播放）
        let mut temari_ready = false;
        let mut prefetched_temari: Option<TemariTrackContext> = None;
        for seg in plan.playlist.segments.iter().take(3) {
            if let KeyDirective::FairPlaySkd(ref uri) = seg.key
                && !uri.contains("/P000000000/")
            {
                self.await_playback_idle().await;
                if let Ok((ctx, _, _)) = self
                    .fetch_or_coalesce_temari(wrapper, adam_id, uri, priority, None)
                    .await
                {
                    temari_ready = true;
                    prefetched_temari = Some(ctx);
                }
                break;
            }
        }

        // 3. 预拉并预解密前两片（首片优先备好明文，切歌直接命中零延迟起播）
        let mut predecrypted_count = 0usize;
        for seg in plan.playlist.segments.iter().take(2) {
            if self
                .decrypted_cache_get(&seg.uri, seg.byte_range.as_ref())
                .await
                .is_some()
            {
                predecrypted_count += 1;
                continue;
            }
            self.await_playback_idle().await;
            let raw = match self
                .fetch_or_coalesce_raw_segment(http, &seg.uri, seg.byte_range.as_ref(), None)
                .await
            {
                Ok((bytes, _)) => bytes,
                Err(_) => continue,
            };

            let (key_uri, force_prefetch, unencrypted) =
                resolve_segment_key_flags(seg, &plan.init_ctx);
            let ctx_for_seg = if unencrypted || force_prefetch {
                None
            } else if let Some(uri) = key_uri {
                match self.cached_temari(adam_id, uri).await {
                    Some(c) => Some(c),
                    None => prefetched_temari.clone(),
                }
            } else {
                None
            };
            if !unencrypted && !force_prefetch && ctx_for_seg.is_none() {
                continue;
            }

            let init_ctx = plan.init_ctx.clone();
            let raw_vec = raw.to_vec();
            let dec_res = tokio::task::spawn_blocking(move || {
                decrypt_cmaf_fragment_cancellable(
                    &raw_vec,
                    &init_ctx,
                    ctx_for_seg.as_ref(),
                    FragmentPatchOptions {
                        override_sequence_number: None,
                        force_prefetch_key_for_index_1: force_prefetch,
                        unencrypted,
                    },
                    None,
                )
            })
            .await;

            if let Ok(Ok(dec)) = dec_res {
                self.decrypted_cache_put(&seg.uri, seg.byte_range.as_ref(), Bytes::from(dec.bytes))
                    .await;
                predecrypted_count += 1;
            }
        }

        tracing::debug!(
            adam_id,
            ?priority,
            plan_cache_hit,
            temari_ready,
            predecrypted_count,
            elapsed_ms = t0.elapsed().as_millis() as u64,
            "[timing] prefetch_upcoming_track completed"
        );

        Some((*plan).clone())
    }
}

fn resolve_segment_key_flags<'a>(
    seg: &'a HlsMediaSegment,
    init_ctx: &CmafInitContext,
) -> (Option<&'a str>, bool, bool) {
    match &seg.key {
        KeyDirective::None => (None, false, true),
        KeyDirective::PrefetchSegment0 => (None, true, false),
        KeyDirective::FairPlaySkd(u) => {
            let is_prefetch = u.contains("/P000000000/")
                || (seg.index == 0 && init_ctx.has_dual_encrypted_descriptions());
            (Some(u.as_str()), is_prefetch, false)
        }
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
/// - 零拷贝复用 `PrefetchCoordinator` 256 MiB 池内的已解密 `Bytes` 分片；
/// - `SeekFrom::End` 显式返回 `Unsupported`，严禁 FFmpeg 打开/Seek 时拉取并解密整首后续分片；
/// - 取消或 Drop 时立即 `abort()` 全部在途 Lookahead 后台任务，消除残余 CPU/带宽占用。
pub struct OnlineFragmentReader {
    runtime: tokio::runtime::Handle,
    http: Client,
    wrapper: WrapperClient,
    prefetch: Arc<PrefetchCoordinator>,
    plan: ResolvedOnlineTrackPlan,
    temari_cache: Arc<Mutex<Option<TemariTrackContext>>>,
    start_seg_idx: usize,
    /// 零拷贝分片视图：chunks[0] 永远为 `patched_init_bytes`，后续为已解密 CMAF 分片 `Bytes`。
    chunks: Vec<Bytes>,
    /// 每个 chunk 在虚拟字节流中的起始偏移（单调递增，与 `chunks` 等长）。
    chunk_offsets: Vec<u64>,
    total_len: u64,
    next_to_fetch_idx: usize,
    lookahead_spawned_up_to: usize,
    lookahead_handles: Vec<tokio::task::AbortHandle>,
    pos: u64,
    cancel: Arc<AtomicBool>,
    opened_at: Instant,
    first_segment_logged: bool,
    fetched_segments: usize,
    decrypted_cache_hits: usize,
}

impl Drop for OnlineFragmentReader {
    fn drop(&mut self) {
        self.abort_lookahead_tasks();
    }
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
        let init_bytes = Bytes::from(plan.init_ctx.patched_init_bytes.clone());
        let total_len = init_bytes.len() as u64;
        let mut reader = Self {
            runtime,
            http,
            wrapper,
            prefetch,
            plan,
            temari_cache: Arc::new(Mutex::new(None)),
            start_seg_idx,
            chunks: vec![init_bytes],
            chunk_offsets: vec![0],
            total_len,
            next_to_fetch_idx: start_seg_idx,
            lookahead_spawned_up_to: start_seg_idx,
            lookahead_handles: Vec::new(),
            pos: 0,
            cancel,
            opened_at: Instant::now(),
            first_segment_logged: false,
            fetched_segments: 0,
            decrypted_cache_hits: 0,
        };
        // 起播 (start_seg_idx == 0) 预拉前 2 片；Seek (start_seg_idx > 0) 仅精准预拉目标单片，避免拖进度浪费带宽与 CPU
        let initial_window = if start_seg_idx == 0 {
            MAX_PLAYBACK_LOOKAHEAD
        } else {
            1
        };
        reader.spawn_lookahead_tasks_with_window(initial_window);
        (reader, actual_start_ms)
    }

    pub fn start_segment_index(&self) -> usize {
        self.start_seg_idx
    }

    /// 返回当前读取器迄今按需加载到解码视图中的分片数量（供诊断与回归测试核验）。
    pub fn fetched_segment_count(&self) -> usize {
        self.fetched_segments
    }

    /// 返回当前读取器直接命中已解密明文缓存池的分片数量（零重复解密）。
    pub fn decrypted_cache_hit_count(&self) -> usize {
        self.decrypted_cache_hits
    }

    fn abort_lookahead_tasks(&mut self) {
        for handle in self.lookahead_handles.drain(..) {
            handle.abort();
        }
    }

    /// 并行预拉当前位置之后的至多 `window` 个 CDN 分片（带单飞去重与取消中断），并预热首个非 P000000000 的 Temari 上下文。
    fn spawn_lookahead_tasks_with_window(&mut self, window: usize) {
        if self.cancel.load(Ordering::Acquire) {
            self.abort_lookahead_tasks();
            return;
        }
        // 清理已完成的旧任务句柄
        self.lookahead_handles.retain(|h| !h.is_finished());

        let upper = self
            .next_to_fetch_idx
            .saturating_add(window)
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
            let handle = self.runtime.spawn(async move {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                // 已命中明文缓存则无需再次拉取密文
                if prefetch
                    .decrypted_cache_get(&seg.uri, seg.byte_range.as_ref())
                    .await
                    .is_none()
                {
                    let _ = prefetch
                        .fetch_or_coalesce_raw_segment(
                            &http,
                            &seg.uri,
                            seg.byte_range.as_ref(),
                            Some(&cancel),
                        )
                        .await;
                }
                if !cancel.load(Ordering::Acquire)
                    && let KeyDirective::FairPlaySkd(ref uri) = seg.key
                {
                    let is_prefetch = uri.contains("/P000000000/") || (seg.index == 0 && has_dual);
                    if !is_prefetch {
                        let _ = prefetch
                            .fetch_or_coalesce_temari(
                                &wrapper,
                                &adam_id,
                                uri,
                                WrapperPriority::P0Realtime,
                                Some(&cancel),
                            )
                            .await;
                    }
                }
            });
            self.lookahead_handles.push(handle.abort_handle());
        }
        self.lookahead_spawned_up_to = upper;
    }

    fn push_chunk(&mut self, bytes: Bytes) {
        if bytes.is_empty() {
            return;
        }
        let len = bytes.len() as u64;
        self.chunk_offsets.push(self.total_len);
        self.chunks.push(bytes);
        self.total_len = self.total_len.saturating_add(len);
    }

    fn read_from_chunks(&mut self, buf: &mut [u8]) -> usize {
        if self.pos >= self.total_len || buf.is_empty() {
            return 0;
        }
        let chunk_idx = match self.chunk_offsets.binary_search(&self.pos) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let chunk_start = self.chunk_offsets[chunk_idx];
        let chunk = &self.chunks[chunk_idx];
        let offset_in_chunk = (self.pos - chunk_start) as usize;
        if offset_in_chunk >= chunk.len() {
            return 0;
        }
        let n = (chunk.len() - offset_in_chunk).min(buf.len());
        buf[..n].copy_from_slice(&chunk[offset_in_chunk..offset_in_chunk + n]);
        self.pos = self.pos.saturating_add(n as u64);
        n
    }

    fn fetch_next_segment_blocking(&mut self) -> io::Result<bool> {
        if self.cancel.load(Ordering::Acquire) {
            self.abort_lookahead_tasks();
            return Err(io::Error::other("cancelled"));
        }
        if self.next_to_fetch_idx >= self.plan.playlist.segments.len() {
            return Ok(false);
        }

        let seg = self.plan.playlist.segments[self.next_to_fetch_idx].clone();
        let seg_idx = seg.index;
        let is_first_for_reader = !self.first_segment_logged;
        self.next_to_fetch_idx += 1;

        let cancel = Arc::clone(&self.cancel);
        let http = self.http.clone();
        let wrapper = self.wrapper.clone();
        let prefetch = Arc::clone(&self.prefetch);
        let init_ctx = self.plan.init_ctx.clone();
        let adam_id = self.plan.adam_id.clone();
        let temari_cache = Arc::clone(&self.temari_cache);

        let fetch_start = Instant::now();
        let outcome = self.runtime.block_on(async move {
            if cancel.load(Ordering::Acquire) {
                return Err(StreamError::Cancelled);
            }

            // 1. 优先命中 256 MiB 池内的已解密明文分片：Seek 区间秒跳，零 HTTP、零重复解密！
            if let Some(dec_hit) = prefetch
                .decrypted_cache_get(&seg.uri, seg.byte_range.as_ref())
                .await
            {
                return Ok((dec_hit, true, true, true, 0u64, 0u64, 0u64));
            }

            let _pb_guard = prefetch.begin_playback_read();
            let t_fetch = Instant::now();
            let (raw, raw_cache_hit) = prefetch
                .fetch_or_coalesce_raw_segment(
                    &http,
                    &seg.uri,
                    seg.byte_range.as_ref(),
                    Some(&cancel),
                )
                .await?;
            let t4_fetch_ms = t_fetch.elapsed().as_millis() as u64;

            let (key_uri, force_prefetch, unencrypted) = resolve_segment_key_flags(&seg, &init_ctx);
            let mut temari_cache_hit = unencrypted || force_prefetch;
            let mut t3_context_ms = 0u64;

            if let Some(uri) = key_uri
                && !force_prefetch
                && !unencrypted
                && temari_cache.lock().await.is_none()
            {
                match prefetch
                    .fetch_or_coalesce_temari(
                        &wrapper,
                        &adam_id,
                        uri,
                        WrapperPriority::P0Realtime,
                        Some(&cancel),
                    )
                    .await
                {
                    Ok((shared_ctx, hit, ctx_ms)) => {
                        temari_cache_hit = hit;
                        t3_context_ms = ctx_ms;
                        *temari_cache.lock().await = Some(shared_ctx);
                    }
                    Err(StreamError::Cancelled) => return Err(StreamError::Cancelled),
                    Err(StreamError::Wrapper(WrapperError::PlaybackLeaseUnavailable(_))) => {
                        // 交由下方 decrypt_fragment_with_lease_recovery_cancellable 走 /session/restore 恢复
                    }
                    Err(e) => return Err(e),
                }
            } else if !unencrypted && !force_prefetch {
                temari_cache_hit = true;
            }

            let res = decrypt_fragment_with_lease_recovery_cancellable(
                &raw,
                &init_ctx,
                &adam_id,
                key_uri,
                &temari_cache,
                &wrapper,
                WrapperPriority::P0Realtime,
                FragmentPatchOptions {
                    override_sequence_number: None,
                    force_prefetch_key_for_index_1: force_prefetch,
                    unencrypted,
                },
                Some(Arc::clone(&cancel)),
            )
            .await;

            match res {
                Ok((bytes, recovery_ctx_ms, t4_decrypt_ms)) => {
                    t3_context_ms = t3_context_ms.saturating_add(recovery_ctx_ms);
                    if let Some(uri) = key_uri
                        && !force_prefetch
                        && !unencrypted
                        && let Some(ctx) = temari_cache.lock().await.clone()
                    {
                        prefetch.store_temari(&adam_id, uri, ctx).await;
                    }
                    let dec_bytes = Bytes::from(bytes);
                    prefetch
                        .decrypted_cache_put(&seg.uri, seg.byte_range.as_ref(), dec_bytes.clone())
                        .await;
                    Ok((
                        dec_bytes,
                        false,
                        raw_cache_hit,
                        temari_cache_hit,
                        t3_context_ms,
                        t4_fetch_ms,
                        t4_decrypt_ms,
                    ))
                }
                Err(StreamError::Cancelled) => Err(StreamError::Cancelled),
                Err(err) => {
                    prefetch.invalidate_temari(&adam_id).await;
                    Err(err)
                }
            }
        });

        match outcome {
            Ok((
                bytes,
                decrypted_hit,
                raw_hit,
                temari_hit,
                t3_context_ms,
                t4_fetch_ms,
                t4_decrypt_ms,
            )) => {
                let byte_len = bytes.len();
                self.push_chunk(bytes);
                self.fetched_segments += 1;
                if decrypted_hit {
                    self.decrypted_cache_hits += 1;
                }
                if is_first_for_reader {
                    self.first_segment_logged = true;
                    tracing::debug!(
                        adam_id = %self.plan.adam_id,
                        seg_index = seg_idx,
                        start_seg_idx = self.start_seg_idx,
                        decrypted_cache_hit = decrypted_hit,
                        raw_cache_hit = raw_hit,
                        temari_cache_hit = temari_hit,
                        t3_context_ms,
                        t4_fetch_ms,
                        t4_decrypt_ms,
                        t4_total_ms = fetch_start.elapsed().as_millis() as u64,
                        since_reader_open_ms = self.opened_at.elapsed().as_millis() as u64,
                        bytes = byte_len,
                        "[timing] OnlineFragmentReader first segment t3(/context)->t4(fetch+decrypt)"
                    );
                }
                // 首片交付后再正常展开后续 lookahead 窗口（Seek 首片不提前拉次片，首片就绪后流式平滑预拉）
                if (self.fetched_segments >= 1 && self.start_seg_idx == 0)
                    || self.fetched_segments >= 2
                {
                    self.spawn_lookahead_tasks_with_window(MAX_PLAYBACK_LOOKAHEAD);
                }
                Ok(true)
            }
            Err(StreamError::Cancelled) => {
                self.abort_lookahead_tasks();
                Err(io::Error::other("cancelled"))
            }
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
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

impl Read for OnlineFragmentReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                self.abort_lookahead_tasks();
                return Err(io::Error::other("cancelled"));
            }
            if self.pos < self.total_len {
                let n = self.read_from_chunks(buf);
                if n > 0 {
                    return Ok(n);
                }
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
            self.abort_lookahead_tasks();
            return Err(io::Error::other("cancelled"));
        }
        let target: i64 = match pos {
            SeekFrom::Start(p) => i64::try_from(p)
                .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "seek offset overflow"))?,
            SeekFrom::Current(delta) => (self.pos as i64).saturating_add(delta),
            // 严禁在 SeekFrom::End / AVSEEK_SIZE 时拉取并解密整首剩余分片！
            // 明确返回 Unsupported 使 FFmpeg mov demuxer 按流式 fMP4 模式仅读取当前分片。
            SeekFrom::End(_) => {
                return Err(io::Error::new(
                    ErrorKind::Unsupported,
                    "online fragmented stream length is unknown",
                ));
            }
        };
        if target < 0 {
            return Err(io::Error::new(ErrorKind::InvalidInput, "negative seek"));
        }
        let target_u64 = target as u64;
        while target_u64 > self.total_len && self.fetch_next_segment_blocking()? {}
        self.pos = target_u64.min(self.total_len);
        Ok(self.pos)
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
            available_variants: Vec::new(),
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

        let wrapper = WrapperClient::new("http://127.0.0.1:8080", Client::new()).expect("wrapper");
        use crate::auth::{AuthSessionManager, DeveloperTokenProvider, KeyringStore};
        use am_core::backend::{PlaybackBackend, ResolvePurpose, TrackRequest};
        let http = Client::new();
        let provider = DeveloperTokenProvider::from_config(http.clone(), &Default::default());
        let auth = Arc::new(AuthSessionManager::new(
            Arc::new(provider),
            Arc::new(KeyringStore::new()),
        ));
        let amp = Arc::new(AmpClient::new(http.clone(), auth));
        let adapter =
            crate::backend::WrapperBackend::new(http.clone(), amp.clone(), wrapper.clone());
        assert!(adapter.matches_session(&wrapper.clone(), &amp));
        let replacement = WrapperClient::new("http://127.0.0.1:8080", http).unwrap();
        assert!(!adapter.matches_session(&replacement, &amp));
        let coord = adapter.test_cache();
        coord.store_plan("777", true, Arc::clone(&plan)).await;
        assert!(coord.cached_plan("777", true).await.is_some());
        assert!(coord.cached_plan("777", false).await.is_none());

        let backend: Arc<dyn PlaybackBackend> = Arc::new(adapter);
        let request = TrackRequest {
            id: "777",
            storefront: "us",
            quality: am_core::AudioQualityPriority::HiResLossless,
        };
        let restored = backend
            .resolve(request, ResolvePurpose::Restore)
            .await
            .unwrap();
        assert_eq!(
            restored.quality_tier.priority(),
            am_core::AudioQualityPriority::Lossless48k
        );
        assert_eq!(restored.variants, [plan.quality_tier]);
        let exact = (restored.input_at)(4000);
        assert_eq!(exact.start_pts_ms, 4000);
        assert_eq!(exact.post_open_seek_ms, None);
        let inside = (restored.input_at)(4500);
        assert_eq!(inside.start_pts_ms, 4000);
        assert_eq!(inside.post_open_seek_ms, Some(4500));
        let playback = backend
            .resolve(request, ResolvePurpose::Playback)
            .await
            .unwrap();
        let start = (playback.input_at)(0);
        assert_eq!(start.start_pts_ms, 0);
        assert_eq!(start.post_open_seek_ms, None);
        assert_eq!(hits.load(Ordering::Acquire), 0);
        let cancel = Arc::new(AtomicBool::new(false));
        let _reader = (start.open)(cancel).unwrap();

        tokio::time::timeout(Duration::from_secs(3), async {
            for index in 0..2 {
                let url = format!("{base}/seg{index}.m4a");
                while coord.cache_get(&url, None).await.is_none() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        })
        .await
        .expect("lookahead completed");
        assert!(hits.load(Ordering::Acquire) >= 2);

        backend.invalidate("777").await;
        assert!(coord.cached_plan("777", true).await.is_none());
    }

    fn build_test_encrypted_cmaf_fragment(seq: u32, tfdt_ticks: u64, payload_seed: u8) -> Vec<u8> {
        fn mk(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            out.extend_from_slice(&kind);
            out.extend_from_slice(payload);
            out
        }
        let mut mfhd_p = vec![0u8; 4];
        mfhd_p.extend_from_slice(&seq.to_be_bytes());
        let mfhd = mk(*b"mfhd", &mfhd_p);

        let mut tfhd_p = vec![0, 0, 0, 0x02];
        tfhd_p.extend_from_slice(&1u32.to_be_bytes()); // track_id=1
        tfhd_p.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index=1
        let tfhd = mk(*b"tfhd", &tfhd_p);

        let mut tfdt_p = vec![1u8, 0, 0, 0];
        tfdt_p.extend_from_slice(&tfdt_ticks.to_be_bytes());
        let tfdt = mk(*b"tfdt", &tfdt_p);

        let mut trun_p = vec![0, 0, 0x02, 0];
        trun_p.extend_from_slice(&1u32.to_be_bytes());
        trun_p.extend_from_slice(&32u32.to_be_bytes());
        let trun = mk(*b"trun", &trun_p);

        let mut senc_p = vec![0, 0, 0, 0];
        senc_p.extend_from_slice(&1u32.to_be_bytes());
        senc_p.extend_from_slice(&[0x33u8; 16]);
        let senc = mk(*b"senc", &senc_p);

        let mut traf_p = Vec::new();
        traf_p.extend_from_slice(&tfhd);
        traf_p.extend_from_slice(&tfdt);
        traf_p.extend_from_slice(&trun);
        traf_p.extend_from_slice(&senc);
        let mut moof_p = mfhd;
        moof_p.extend_from_slice(&mk(*b"traf", &traf_p));
        let ciphertext = vec![payload_seed; 32];
        let mut frag = mk(*b"moof", &moof_p);
        frag.extend_from_slice(&mk(*b"mdat", &ciphertext));
        frag
    }

    fn build_test_encrypted_init_ctx() -> CmafInitContext {
        use crate::decrypt::SampleDescriptionInfo;
        CmafInitContext {
            patched_init_bytes: b"INIT_HEADER_BYTES".to_vec(),
            track_timescale: 44_100,
            default_sample_description_index: 1,
            default_sample_duration: 1_024,
            default_sample_size: 32,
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
        }
    }

    #[tokio::test]
    async fn seek_opens_only_single_target_segment_and_reuses_decrypted_cache_zero_repeat_decrypt()
    {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;

        let frags: Vec<Vec<u8>> = (0..5u32)
            .map(|i| {
                build_test_encrypted_cmaf_fragment(i + 1, (i as u64) * 220_500, 0x40 + i as u8)
            })
            .collect();
        let frag_len = frags[2].len();

        let seg_hits: Arc<Vec<AtomicUsize>> =
            Arc::new((0..5).map(|_| AtomicUsize::new(0)).collect());
        let context_hits = Arc::new(AtomicUsize::new(0));
        let seg_hits_srv = Arc::clone(&seg_hits);
        let ctx_hits_srv = Arc::clone(&context_hits);
        let frags_srv = frags.clone();

        let ctx_b64 = STANDARD.encode(vec![0u8; 0x8000]);
        let state_b64 = STANDARD.encode(vec![0u8; 0x2000]);
        let temari_json = format!(
            r#"{{"ctx":"{ctx_b64}","state":"{state_b64}","rcx":"0x0","rax":"0x0","rdx":"0x0","r9":"0x0","rbp":"0x0"}}"#
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base = format!("http://{addr}");

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits = Arc::clone(&seg_hits_srv);
                let ctx_h = Arc::clone(&ctx_hits_srv);
                let frags_c = frags_srv.clone();
                let tj = temari_json.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    if path.starts_with("/context?") {
                        ctx_h.fetch_add(1, Ordering::AcqRel);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{tj}",
                            tj.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else if let Some(idx_str) = path
                        .strip_prefix("/seg")
                        .and_then(|s| s.strip_suffix(".m4a"))
                        && let Ok(idx) = idx_str.parse::<usize>()
                        && idx < frags_c.len()
                    {
                        hits[idx].fetch_add(1, Ordering::AcqRel);
                        let body = &frags_c[idx];
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(body).await;
                    } else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                });
            }
        });

        let init_ctx = build_test_encrypted_init_ctx();
        let init_len = init_ctx.patched_init_bytes.len();
        let segments: Vec<HlsMediaSegment> = (0..5)
            .map(|i| HlsMediaSegment {
                index: i,
                uri: format!("{base}/seg{i}.m4a"),
                byte_range: None,
                duration_ms: 5_000,
                start_ms: (i as u64) * 5_000,
                key: KeyDirective::FairPlaySkd("skd://key-track-555".to_string()),
            })
            .collect();
        let plan = ResolvedOnlineTrackPlan {
            adam_id: "555".to_string(),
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
            available_variants: Vec::new(),
            quality_tier: OnlineQualityTier::LosslessAlac {
                sample_rate_hz: 44_100,
                bit_depth: 16,
            },
            playlist: ParsedMediaPlaylist {
                init_uri: Some(format!("{base}/init.mp4")),
                init_byte_range: None,
                total_duration_ms: 25_000,
                segments,
            },
            init_raw: b"INIT_HEADER_BYTES".to_vec(),
            init_ctx,
        };

        let coord = Arc::new(PrefetchCoordinator::default());
        let wrapper = WrapperClient::new(&base, Client::new()).expect("wrapper");
        let rt = tokio::runtime::Handle::current();

        // 第 1 次 Seek 到 12_000ms（精准落入第 2 号分片 10s..15s）
        let plan1 = plan.clone();
        let coord1 = Arc::clone(&coord);
        let wrapper1 = wrapper.clone();
        let rt1 = rt.clone();
        let first_seg2_bytes = tokio::task::spawn_blocking(move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let (mut reader, start_ms) = OnlineFragmentReader::open_at_ms(
                rt1,
                Client::new(),
                wrapper1,
                coord1,
                plan1,
                12_000,
                cancel,
            );
            assert_eq!(reader.start_segment_index(), 2);
            assert_eq!(start_ms, 10_000);

            // SeekFrom::End 必须立即返回 Unsupported，严禁拉取后续分片 3、4！
            let end_err = reader
                .seek(SeekFrom::End(0))
                .expect_err("SeekFrom::End must return Unsupported");
            assert_eq!(end_err.kind(), ErrorKind::Unsupported);

            // 读取 init + 单片 seg2
            let mut buf = vec![0u8; init_len + frag_len];
            reader.read_exact(&mut buf).expect("read init + seg2");
            assert_eq!(reader.fetched_segment_count(), 1);
            assert_eq!(reader.decrypted_cache_hit_count(), 0);
            buf[init_len..].to_vec()
        })
        .await
        .expect("join 1");

        // 严格核验：仅拉取了 seg2，绝未触碰 seg0/seg1/seg3/seg4！
        assert_eq!(seg_hits[0].load(Ordering::Acquire), 0);
        assert_eq!(seg_hits[1].load(Ordering::Acquire), 0);
        assert_eq!(seg_hits[2].load(Ordering::Acquire), 1);
        assert_eq!(seg_hits[3].load(Ordering::Acquire), 0);
        assert_eq!(seg_hits[4].load(Ordering::Acquire), 0);
        assert_eq!(context_hits.load(Ordering::Acquire), 1);
        assert!(!first_seg2_bytes.windows(4).any(|w| w == b"senc"));
        assert!(
            coord
                .decrypted_cache_get(&format!("{base}/seg2.m4a"), None)
                .await
                .is_some()
        );
        // 解密入池后应自动回收同分片的原始密文，避免 256 MiB 缓冲双倍占用
        assert!(
            coord
                .cache_get(&format!("{base}/seg2.m4a"), None)
                .await
                .is_none()
        );

        // 第 2 次 Seek 回同一分片区间（11_500ms）：必须 0 次 HTTP、0 次 /context、直接命中明文缓存（零重复解密）
        let plan2 = plan.clone();
        let coord2 = Arc::clone(&coord);
        let wrapper2 = wrapper.clone();
        let rt2 = rt.clone();
        let second_seg2_bytes = tokio::task::spawn_blocking(move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let (mut reader, start_ms) = OnlineFragmentReader::open_at_ms(
                rt2,
                Client::new(),
                wrapper2,
                coord2,
                plan2,
                11_500,
                cancel,
            );
            assert_eq!(start_ms, 10_000);
            let mut buf = vec![0u8; init_len + frag_len];
            reader.read_exact(&mut buf).expect("read cached seg2");
            assert_eq!(reader.fetched_segment_count(), 1);
            assert_eq!(reader.decrypted_cache_hit_count(), 1);
            buf[init_len..].to_vec()
        })
        .await
        .expect("join 2");

        assert_eq!(second_seg2_bytes, first_seg2_bytes);
        assert_eq!(seg_hits[2].load(Ordering::Acquire), 1);
        assert_eq!(context_hits.load(Ordering::Acquire), 1);
    }

    #[tokio::test]
    async fn cancel_token_immediately_interrupts_inflight_http_body_and_wrapper_context() {
        // 1. 测试在途 HTTP Body 卡住时 cancel_token 立即打断拉流
        let http_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
        let http_addr = http_listener.local_addr().expect("addr");
        let http_base = format!("http://{http_addr}");
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = http_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    // 返回 200 头与 4 MiB Content-Length，发送 16 字节后挂起 10 秒模拟慢速大包
                    let hdr =
                        "HTTP/1.1 200 OK\r\nContent-Length: 4194304\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&[0xAAu8; 16]).await;
                    tokio::time::sleep(Duration::from_secs(10)).await;
                });
            }
        });

        let init_ctx = build_test_encrypted_init_ctx();
        let init_len = init_ctx.patched_init_bytes.len();
        let plan = ResolvedOnlineTrackPlan {
            adam_id: "888".to_string(),
            song: None,
            variant: HlsAudioVariant {
                group_id: "alac".to_string(),
                name: "ALAC".to_string(),
                codec_kind: AudioCodecKind::Alac,
                sample_rate_hz: 44_100,
                bit_depth: 16,
                channels: 2,
                uri: format!("{http_base}/media.m3u8"),
            },
            available_variants: Vec::new(),
            quality_tier: OnlineQualityTier::LosslessAlac {
                sample_rate_hz: 44_100,
                bit_depth: 16,
            },
            playlist: ParsedMediaPlaylist {
                init_uri: Some(format!("{http_base}/init.mp4")),
                init_byte_range: None,
                total_duration_ms: 5_000,
                segments: vec![HlsMediaSegment {
                    index: 0,
                    uri: format!("{http_base}/slow_seg0.m4a"),
                    byte_range: None,
                    duration_ms: 5_000,
                    start_ms: 0,
                    key: KeyDirective::None,
                }],
            },
            init_raw: b"INIT_HEADER_BYTES".to_vec(),
            init_ctx: init_ctx.clone(),
        };

        let coord = Arc::new(PrefetchCoordinator::default());
        let wrapper = WrapperClient::new(&http_base, Client::new()).expect("wrapper");
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);
        let rt = tokio::runtime::Handle::current();

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            cancel_trigger.store(true, Ordering::Release);
        });

        let t0 = Instant::now();
        let read_res = tokio::task::spawn_blocking(move || {
            let (mut reader, _) = OnlineFragmentReader::open_at_ms(
                rt,
                Client::new(),
                wrapper,
                coord,
                plan,
                0,
                cancel,
            );
            let mut skip_init = vec![0u8; init_len];
            reader.read_exact(&mut skip_init)?;
            let mut body_buf = [0u8; 64];
            reader.read(&mut body_buf)
        })
        .await
        .expect("join reader");

        let elapsed = t0.elapsed();
        assert!(
            matches!(read_res, Err(ref e) if e.kind() == ErrorKind::Other && e.to_string().contains("cancelled")),
            "expected Other(cancelled) on cancel, got {read_res:?}"
        );
        assert!(
            elapsed < Duration::from_millis(400),
            "cancel took too long ({elapsed:?}), leaked HTTP stall"
        );

        // 2. 测试在途 Wrapper /context 阻塞时 cancel_token 立即打断解密链路
        let ctx_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ctx");
        let ctx_addr = ctx_listener.local_addr().expect("addr");
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = ctx_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });
        let slow_wrapper =
            WrapperClient::new(&format!("http://{ctx_addr}"), Client::new()).expect("wrapper");
        let frag = build_test_encrypted_cmaf_fragment(1, 0, 0x77);
        let cached_temari = Mutex::new(None);
        let cancel2 = Arc::new(AtomicBool::new(false));
        let cancel2_trigger = Arc::clone(&cancel2);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(35)).await;
            cancel2_trigger.store(true, Ordering::Release);
        });

        let t1 = Instant::now();
        let dec_res = decrypt_fragment_with_lease_recovery_cancellable(
            &frag,
            &init_ctx,
            "888",
            Some("skd://slow-key"),
            &cached_temari,
            &slow_wrapper,
            WrapperPriority::P0Realtime,
            FragmentPatchOptions::default(),
            Some(cancel2),
        )
        .await;
        assert!(matches!(dec_res, Err(StreamError::Cancelled)));
        assert!(
            t1.elapsed() < Duration::from_millis(400),
            "context cancel took too long ({:?})",
            t1.elapsed()
        );
    }

    #[tokio::test]
    async fn prefetch_upcoming_track_predecrypts_first_segment_for_zero_wait_track_switch() {
        use crate::auth::{AuthError, DeveloperTokenProvider, SecretStorage, SecretString};
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;

        #[derive(Default)]
        struct PrefetchStore;
        impl SecretStorage for PrefetchStore {
            async fn save_media_user_token(&self, _: &SecretString) -> Result<(), AuthError> {
                Ok(())
            }
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(Some(SecretString::new("fake_mut".to_string())))
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                Ok(())
            }
        }

        // 构造合法 init（含 enca + sinf/alac）与两个加密分片
        fn mk(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            out.extend_from_slice(&kind);
            out.extend_from_slice(payload);
            out
        }
        let mut tenc_p = vec![0, 0, 0, 0, 0, 0, 1, 16];
        tenc_p.extend_from_slice(&[0x11u8; 16]);
        let sinf = mk(
            *b"sinf",
            &[mk(*b"frma", b"alac"), mk(*b"schi", &mk(*b"tenc", &tenc_p))].concat(),
        );
        let mut entry_p = vec![0u8; 28];
        entry_p[16..18].copy_from_slice(&2u16.to_be_bytes());
        entry_p[18..20].copy_from_slice(&16u16.to_be_bytes());
        entry_p.extend_from_slice(&sinf);
        let entry = mk(*b"enca", &entry_p);
        let mut stsd_p = vec![0u8; 4];
        stsd_p.extend_from_slice(&1u32.to_be_bytes());
        stsd_p.extend_from_slice(&entry);
        let stbl = mk(*b"stbl", &mk(*b"stsd", &stsd_p));
        let minf = mk(*b"minf", &stbl);
        let mut mdhd_p = vec![0u8; 24];
        mdhd_p[12..16].copy_from_slice(&44_100u32.to_be_bytes());
        let mdia = mk(*b"mdia", &[mk(*b"mdhd", &mdhd_p), minf].concat());
        let mut tkhd_p = vec![0u8; 84];
        tkhd_p[12..16].copy_from_slice(&1u32.to_be_bytes());
        let trak = mk(*b"trak", &[mk(*b"tkhd", &tkhd_p), mdia].concat());
        let mut mvhd_p = vec![0u8; 96];
        mvhd_p[12..16].copy_from_slice(&1_000u32.to_be_bytes());
        let moov = mk(*b"moov", &[mk(*b"mvhd", &mvhd_p), trak].concat());
        let raw_init = [mk(*b"ftyp", b"cmf2\0\0\0\0cmf2isom"), moov].concat();

        let seg0 = build_test_encrypted_cmaf_fragment(1, 0, 0x51);
        let seg1 = build_test_encrypted_cmaf_fragment(2, 220_500, 0x62);
        let seg0_len = seg0.len();

        let ctx_b64 = STANDARD.encode(vec![0u8; 0x8000]);
        let state_b64 = STANDARD.encode(vec![0u8; 0x2000]);
        let temari_json = format!(
            r#"{{"ctx":"{ctx_b64}","state":"{state_b64}","rcx":"0x0","rax":"0x0","rdx":"0x0","r9":"0x0","rbp":"0x0"}}"#
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base = format!("http://{addr}");
        let total_http_requests = Arc::new(AtomicUsize::new(0));
        let req_cnt_srv = Arc::clone(&total_http_requests);

        let base_srv = base.clone();
        let init_srv = raw_init.clone();
        let seg0_srv = seg0.clone();
        let seg1_srv = seg1.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let cnt = Arc::clone(&req_cnt_srv);
                let b = base_srv.clone();
                let init_b = init_srv.clone();
                let s0 = seg0_srv.clone();
                let s1 = seg1_srv.clone();
                let tj = temari_json.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    cnt.fetch_add(1, Ordering::AcqRel);

                    let (ct, body): (&str, Vec<u8>) = if path.starts_with("/playback?") {
                        (
                            "application/json",
                            format!(r#"{{"enhanced_hls_url":"{b}/master.m3u8"}}"#).into_bytes(),
                        )
                    } else if path == "/master.m3u8" {
                        (
                            "application/vnd.apple.mpegurl",
                            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio-alac-stereo-44100-16\",NAME=\"ALAC\",CHANNELS=\"2\",URI=\"media.m3u8\"\n"
                                .as_bytes()
                                .to_vec(),
                        )
                    } else if path == "/media.m3u8" {
                        (
                            "application/vnd.apple.mpegurl",
                            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://next-key\"\n#EXTINF:5.000,\nseg0.m4a\n#EXTINF:5.000,\nseg1.m4a\n"
                                .as_bytes()
                                .to_vec(),
                        )
                    } else if path == "/init.mp4" {
                        ("video/mp4", init_b)
                    } else if path == "/seg0.m4a" {
                        ("audio/mp4", s0)
                    } else if path == "/seg1.m4a" {
                        ("audio/mp4", s1)
                    } else if path.starts_with("/context?") {
                        ("application/json", tj.into_bytes())
                    } else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    };

                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });

        let http = Client::new();
        let dev = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            base.clone(),
            Some("fake.dev.jwt".to_string()),
            None,
        ));
        let auth = Arc::new(AuthSessionManager::new(dev, Arc::new(PrefetchStore)));
        let wrapper = WrapperClient::new(&base, http.clone()).expect("wrapper");
        let coord = Arc::new(PrefetchCoordinator::default());

        let prefetched = coord
            .prefetch_upcoming_track(&auth, &http, None, &wrapper, "999", "us", true, 10_000)
            .await
            .expect("prefetch upcoming track");
        assert!(coord.cached_plan("999", true).await.is_some());
        assert!(coord.cached_temari("999", "skd://next-key").await.is_some());
        assert!(
            coord
                .decrypted_cache_get(&format!("{base}/seg0.m4a"), None)
                .await
                .is_some(),
            "first segment must be pre-decrypted in 256 MiB cache"
        );
        assert!(
            coord
                .decrypted_cache_get(&format!("{base}/seg1.m4a"), None)
                .await
                .is_some(),
            "second segment must also be pre-decrypted when key is ready"
        );

        let requests_before_switch = total_http_requests.load(Ordering::Acquire);
        let init_len = prefetched.init_ctx.patched_init_bytes.len();
        let coord_c = Arc::clone(&coord);
        let rt = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let (mut reader, start_ms) =
                OnlineFragmentReader::open_at_ms(rt, http, wrapper, coord_c, prefetched, 0, cancel);
            assert_eq!(start_ms, 0);
            let mut buf = vec![0u8; init_len + seg0_len];
            reader
                .read_exact(&mut buf)
                .expect("instant read from predecrypted cache");
            assert_eq!(reader.decrypted_cache_hit_count(), 1);
        })
        .await
        .expect("join switch");

        // 切歌首片起播必须 0 次额外 HTTP/Wrapper 请求！
        assert_eq!(
            total_http_requests.load(Ordering::Acquire),
            requests_before_switch
        );
    }

    #[tokio::test]
    async fn online_fragment_reader_backward_seek_to_zero_and_rewind_after_eof_preserves_integrity()
    {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;

        let frags: Vec<Vec<u8>> = (0..4u32)
            .map(|i| {
                build_test_encrypted_cmaf_fragment(i + 1, (i as u64) * 220_500, 0x20 + i as u8)
            })
            .collect();
        let frag_len = frags[0].len();

        let ctx_b64 = STANDARD.encode(vec![0u8; 0x8000]);
        let state_b64 = STANDARD.encode(vec![0u8; 0x2000]);
        let temari_json = format!(
            r#"{{"ctx":"{ctx_b64}","state":"{state_b64}","rcx":"0x0","rax":"0x0","rdx":"0x0","r9":"0x0","rbp":"0x0"}}"#
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base = format!("http://{addr}");
        let frags_srv = frags.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let frags_c = frags_srv.clone();
                let tj = temari_json.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    if path.starts_with("/context?") {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{tj}",
                            tj.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else if let Some(idx_str) = path
                        .strip_prefix("/seg")
                        .and_then(|s| s.strip_suffix(".m4a"))
                        && let Ok(idx) = idx_str.parse::<usize>()
                        && idx < frags_c.len()
                    {
                        let body = &frags_c[idx];
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(body).await;
                    } else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                });
            }
        });

        let init_ctx = build_test_encrypted_init_ctx();
        let init_len = init_ctx.patched_init_bytes.len();
        let segments: Vec<HlsMediaSegment> = (0..4)
            .map(|i| HlsMediaSegment {
                index: i,
                uri: format!("{base}/seg{i}.m4a"),
                byte_range: None,
                duration_ms: 5_000,
                start_ms: (i as u64) * 5_000,
                key: KeyDirective::FairPlaySkd("skd://key-track-666".to_string()),
            })
            .collect();
        let plan = ResolvedOnlineTrackPlan {
            adam_id: "666".to_string(),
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
            available_variants: Vec::new(),
            quality_tier: OnlineQualityTier::LosslessAlac {
                sample_rate_hz: 44_100,
                bit_depth: 16,
            },
            playlist: ParsedMediaPlaylist {
                init_uri: Some(format!("{base}/init.mp4")),
                init_byte_range: None,
                total_duration_ms: 20_000,
                segments,
            },
            init_raw: b"INIT_HEADER_BYTES".to_vec(),
            init_ctx,
        };

        let coord = Arc::new(PrefetchCoordinator::default());
        let wrapper = WrapperClient::new(&base, Client::new()).expect("wrapper");
        let rt = tokio::runtime::Handle::current();

        // 1. 从 0ms 读完整首曲目到 EOF，验证 SeekFrom::Start(0) 回退后能重新读出完全一致的 init + 全部明文分片
        let expected_full = {
            let plan_c = plan.clone();
            let coord_c = Arc::clone(&coord);
            let wrapper_c = wrapper.clone();
            let rt_c = rt.clone();
            tokio::task::spawn_blocking(move || {
                let cancel = Arc::new(AtomicBool::new(false));
                let (mut reader, start_ms) = OnlineFragmentReader::open_at_ms(
                    rt_c,
                    Client::new(),
                    wrapper_c,
                    coord_c,
                    plan_c,
                    0,
                    cancel,
                );
                assert_eq!(start_ms, 0);
                let mut first_pass = Vec::new();
                reader.read_to_end(&mut first_pass).expect("read to eof");
                assert_eq!(first_pass.len(), init_len + 4 * frag_len);
                // EOF 后 SeekFrom::Start(0) 必须清除 EOF 位置并读出逐字节一致的数据
                assert_eq!(reader.seek(SeekFrom::Start(0)).expect("rewind to 0"), 0);
                let mut second_pass = Vec::new();
                reader
                    .read_to_end(&mut second_pass)
                    .expect("read again after rewind");
                assert_eq!(second_pass, first_pass);
                first_pass
            })
            .await
            .expect("join full pass")
        };

        // 2. 模拟在线播放器连续前后大幅 Seek：12_000ms -> 0ms -> 200ms -> 16_000ms -> 0ms
        for (target_ms, expected_seg_idx) in
            [(12_000u64, 2usize), (0, 0), (200, 0), (16_000, 3), (0, 0)]
        {
            let plan_c = plan.clone();
            let coord_c = Arc::clone(&coord);
            let wrapper_c = wrapper.clone();
            let rt_c = rt.clone();
            let expected_slice = expected_full[init_len + expected_seg_idx * frag_len
                ..init_len + (expected_seg_idx + 1) * frag_len]
                .to_vec();
            let expected_init = expected_full[..init_len].to_vec();

            tokio::task::spawn_blocking(move || {
                let cancel = Arc::new(AtomicBool::new(false));
                let (mut reader, actual_start_ms) = OnlineFragmentReader::open_at_ms(
                    rt_c,
                    Client::new(),
                    wrapper_c,
                    coord_c,
                    plan_c,
                    target_ms,
                    cancel,
                );
                assert_eq!(reader.start_segment_index(), expected_seg_idx);
                assert_eq!(actual_start_ms, (expected_seg_idx as u64) * 5_000);

                let mut buf = vec![0u8; init_len + frag_len];
                reader
                    .read_exact(&mut buf)
                    .unwrap_or_else(|e| panic!("read_exact at {target_ms}ms failed: {e}"));
                assert_eq!(&buf[..init_len], expected_init.as_slice());
                assert_eq!(&buf[init_len..], expected_slice.as_slice());
                assert_eq!(
                    reader.decrypted_cache_hit_count(),
                    1,
                    "cached segment at {target_ms}ms must reuse decrypted cache"
                );
            })
            .await
            .expect("join seek pass");
        }
    }

    #[tokio::test]
    async fn resolve_track_plan_self_heals_playback_403_via_session_restore() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");
        let restored = Arc::new(AtomicBool::new(false));
        let playback_calls = Arc::new(AtomicUsize::new(0));
        let restore_calls = Arc::new(AtomicUsize::new(0));

        let make_box = |kind: [u8; 4], payload: &[u8]| -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            out.extend_from_slice(&kind);
            out.extend_from_slice(payload);
            out
        };
        let mut mvhd_payload = vec![0u8; 100];
        mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let ftyp = make_box(*b"ftyp", b"isom\0\0\0\x01isommp41");
        let moov = make_box(*b"moov", &make_box(*b"mvhd", &mvhd_payload));
        let mut init_bytes = Vec::new();
        init_bytes.extend_from_slice(&ftyp);
        init_bytes.extend_from_slice(&moov);
        let master_m3u8 = format!(
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio-alac-stereo-44100-16\",NAME=\"Lossless\",URI=\"{base_url}/media.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=1000000,CODECS=\"alac\",AUDIO=\"audio-alac-stereo-44100-16\"\n{base_url}/media.m3u8\n"
        );
        let media_m3u8 = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXT-X-MAP:URI=\"{base_url}/init.mp4\"\n#EXTINF:5.0,\n{base_url}/seg0.m4s\n#EXT-X-ENDLIST\n"
        );

        let restored_s = Arc::clone(&restored);
        let playback_calls_s = Arc::clone(&playback_calls);
        let restore_calls_s = Arc::clone(&restore_calls);
        let base_url_s = base_url.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let restored_c = Arc::clone(&restored_s);
                let pb_c = Arc::clone(&playback_calls_s);
                let rs_c = Arc::clone(&restore_calls_s);
                let init_c = init_bytes.clone();
                let master_c = master_m3u8.clone();
                let media_c = media_m3u8.clone();
                let base_c = base_url_s.clone();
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
                    let method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");

                    let (status, ct, body): (u16, &str, Vec<u8>) = if method == "GET"
                        && path.starts_with("/playback")
                    {
                        pb_c.fetch_add(1, Ordering::SeqCst);
                        if !restored_c.load(Ordering::SeqCst) {
                            (
                                403,
                                "application/json",
                                br#"{"error":{"code":"authentication_required","retryable":false,"restart_required":false}}"#.to_vec(),
                            )
                        } else {
                            (
                                200,
                                "application/json",
                                format!(r#"{{"enhanced_hls_url":"{base_c}/master.m3u8"}}"#)
                                    .into_bytes(),
                            )
                        }
                    } else if method == "POST" && path == "/session/restore" {
                        rs_c.fetch_add(1, Ordering::SeqCst);
                        restored_c.store(true, Ordering::SeqCst);
                        (
                            200,
                            "application/json",
                            br#"{"operations":0,"state":"authenticated","storefront":"us"}"#
                                .to_vec(),
                        )
                    } else if method == "GET" && path == "/master.m3u8" {
                        (200, "application/vnd.apple.mpegurl", master_c.into_bytes())
                    } else if method == "GET" && path == "/media.m3u8" {
                        (200, "application/vnd.apple.mpegurl", media_c.into_bytes())
                    } else if method == "GET" && path == "/init.mp4" {
                        (200, "audio/mp4", init_c)
                    } else {
                        (404, "text/plain", b"not found".to_vec())
                    };
                    let header = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });

        let http = Client::builder().no_proxy().build().expect("http");
        let wrapper = WrapperClient::new(&base_url, http.clone()).expect("wrapper");
        let plan = resolve_online_track_plan_with_priority::<crate::auth::KeyringStore>(
            "12345",
            "us",
            am_core::AudioQualityPriority::Lossless48k,
            &http,
            None,
            &wrapper,
            WrapperPriority::P0Realtime,
        )
        .await
        .expect("playback 403 must self-heal via POST /session/restore and retry");

        server.abort();
        assert_eq!(plan.adam_id, "12345");
        assert_eq!(restore_calls.load(Ordering::SeqCst), 1);
        assert_eq!(playback_calls.load(Ordering::SeqCst), 2);
    }
}
