//! Phase C 动态专辑封面与动态歌手封面（AMP `editorialVideo`）解析与低开销变体选择。
//!
//! 本模块负责将 Apple Music API 返回的 `attributes.editorialVideo` 转换为结构化模型，
//! 并从 HLS Master Playlist 中筛选低开销循环视频变体；在无动态资源或低功耗/减动画
//! 场景下优雅回退至静态封面。

use std::collections::HashSet;

use serde_json::Value;
use url::Url;

use crate::stream::normalize_cdn_cache_key;

/// 动态封面槽位类型（区分专辑方形封面与艺人 Hero 封面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionArtworkSlot {
    /// 专辑详情页优先方形封面，最后回退至 3:4 竖幅。
    AlbumSquare,
    /// 艺人页 Hero 沿用原槽位名，依次选择横幅、方形、旧版竖幅。
    ArtistTall,
}

impl MotionArtworkSlot {
    /// 按优先级返回 AMP `editorialVideo` 对象中的候选键名。
    pub const fn candidate_keys(self) -> &'static [&'static str] {
        match self {
            Self::AlbumSquare => &[
                "motionDetailSquare",
                "motionSquareVideo1x1",
                "motionTallVideo3x4",
            ],
            Self::ArtistTall => &[
                "motionArtistWide16x9",
                "motionArtistFullscreen16x9",
                "motionArtistSingular16x9",
                "motionArtistSquare1x1",
                "motionTall",
                "motionDetailTall",
                "motionDetailTall3x4",
            ],
        }
    }
}

/// 动态封面静态预览帧元数据（供加载中占位或低功耗模式回退）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MotionPreviewFrame {
    pub url_template: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bg_color: Option<String>,
    pub text_color1: Option<String>,
}

impl MotionPreviewFrame {
    /// 将 `{w}` / `{h}` / `{f}` 模板占位符替换为指定尺寸的静态封面 URL。
    pub fn render_url(&self, width: u32, height: u32) -> String {
        self.url_template
            .replace("{w}", &width.to_string())
            .replace("{h}", &height.to_string())
            .replace("{f}", "jpg")
    }
}

/// 从 AMP `editorialVideo` 提取出的单个动态封面资产。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorialVideoAsset {
    pub slot: MotionArtworkSlot,
    pub variant_key: String,
    pub video_hls_url: String,
    pub preview_frame: Option<MotionPreviewFrame>,
}

/// 专辑与艺人页通用的动态封面集合。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorialVideoSet {
    pub album_square: Option<EditorialVideoAsset>,
    pub artist_tall: Option<EditorialVideoAsset>,
}

impl EditorialVideoSet {
    /// 从 AMP 资源节点的 `attributes` 对象（或直接传入 `editorialVideo` 对象）提取动态封面。
    pub fn from_amp_attributes(attributes: &Value) -> Self {
        let ev = attributes.get("editorialVideo").unwrap_or(attributes);
        Self {
            album_square: extract_editorial_video(ev, MotionArtworkSlot::AlbumSquare),
            artist_tall: extract_editorial_video(ev, MotionArtworkSlot::ArtistTall),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.album_square.is_none() && self.artist_tall.is_none()
    }
}

/// 按槽位优先级解析 `editorialVideo` JSON 对象。
pub fn extract_editorial_video(
    editorial_video: &Value,
    slot: MotionArtworkSlot,
) -> Option<EditorialVideoAsset> {
    let map = editorial_video.as_object()?;
    for key in slot.candidate_keys() {
        let Some(entry) = map.get(*key).and_then(Value::as_object) else {
            continue;
        };
        let Some(video_url) = entry
            .get("video")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty())
        else {
            continue;
        };
        let preview_frame = entry.get("previewFrame").and_then(parse_preview_frame);
        return Some(EditorialVideoAsset {
            slot,
            variant_key: (*key).to_owned(),
            video_hls_url: video_url.to_owned(),
            preview_frame,
        });
    }
    None
}

fn parse_preview_frame(value: &Value) -> Option<MotionPreviewFrame> {
    let obj = value.as_object()?;
    let url_template = obj
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty())?
        .to_owned();
    let width = obj
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let height = obj
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let bg_color = obj
        .get("bgColor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let text_color1 = obj
        .get("textColor1")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Some(MotionPreviewFrame {
        url_template,
        width,
        height,
        bg_color,
        text_color1,
    })
}

/// 调用方从本机 FFmpeg 探测的可用视频解码器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MotionCodecs {
    pub av1: bool,
    pub vp9: bool,
    pub hevc: bool,
    pub h264: bool,
}

/// 动态封面播放策略（用于在低功耗、系统减少动画或用户关闭开关时回退静态图）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MotionArtworkPolicy {
    pub enabled: bool,
    pub reduced_motion: bool,
    pub low_power_mode: bool,
    /// 目标控件物理长边（已分桶）。
    pub target_px: u32,
    /// 仅当显示器和纹理管线均支持 HDR 时开启。
    pub hdr: bool,
    pub supported: MotionCodecs,
    pub max_bandwidth_bps: u64,
}

impl Default for MotionArtworkPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            reduced_motion: false,
            low_power_mode: false,
            target_px: 1080,
            hdr: false,
            supported: MotionCodecs {
                av1: true,
                vp9: true,
                hevc: true,
                h264: true,
            },
            max_bandwidth_bps: 6_000_000,
        }
    }
}

impl MotionArtworkPolicy {
    /// 是否允许播放动态封面；任一降级条件满足时回退静态封面。
    pub const fn should_play_motion(self) -> bool {
        self.enabled && !self.reduced_motion && !self.low_power_mode
    }
}

/// HLS Master Playlist 中的单条视频流变体描述。
#[derive(Debug, Clone, PartialEq)]
pub struct HlsVideoVariant {
    pub uri: String,
    pub bandwidth: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub codecs: Option<String>,
    pub frame_rate: Option<f64>,
    pub video_range: Option<String>,
}

/// 同尺寸的视频按压缩效率排序；未声明 CODECS 时由解码器检查实际编码。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CodecRank {
    Av1,
    Vp9,
    Hevc,
    H264,
    Unknown,
}

impl HlsVideoVariant {
    fn is_sdr(&self) -> bool {
        self.video_range
            .as_deref()
            .is_none_or(|r| r.eq_ignore_ascii_case("SDR"))
    }

    fn codec_tags(&self) -> impl Iterator<Item = &str> {
        self.codecs
            .iter()
            .flat_map(|codecs| codecs.split(','))
            .filter_map(|codec| codec.trim().split(['.', '/']).next())
    }

    fn is_dolby_vision(&self) -> bool {
        // 即使同时列出 HEVC 基础层，也不尝试 Dolby Vision。
        self.codec_tags()
            .any(|tag| tag.eq_ignore_ascii_case("dvh1") || tag.eq_ignore_ascii_case("dvhe"))
    }

    fn codec_rank(&self, supported: MotionCodecs) -> Option<CodecRank> {
        if self.codecs.is_none() {
            return Some(CodecRank::Unknown);
        }
        self.codec_tags()
            .find_map(|tag| match tag.to_ascii_lowercase().as_str() {
                "av01" if supported.av1 => Some(CodecRank::Av1),
                "vp09" if supported.vp9 => Some(CodecRank::Vp9),
                "hvc1" | "hev1" if supported.hevc => Some(CodecRank::Hevc),
                "avc1" | "avc3" if supported.h264 => Some(CodecRank::H264),
                _ => None,
            })
    }
}

/// 解析动态封面 HLS Master Playlist 中的所有 `#EXT-X-STREAM-INF` 视频变体。
pub fn parse_motion_hls_master(master_url: &str, playlist: &str) -> Vec<HlsVideoVariant> {
    let base = Url::parse(master_url).ok();
    let mut variants = Vec::new();
    let mut pending_attrs: Option<String> = None;

    for raw_line in playlist.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending_attrs = Some(rest.to_owned());
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some(attrs_raw) = pending_attrs.take() {
            let resolved_uri = resolve_uri(base.as_ref(), line);
            let attrs = parse_hls_attribute_list(&attrs_raw);
            let bandwidth = attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("AVERAGE-BANDWIDTH"))
                .or_else(|| {
                    attrs
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("BANDWIDTH"))
                })
                .and_then(|(_, v)| v.parse::<u64>().ok())
                .unwrap_or(0);
            let (width, height) = attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("RESOLUTION"))
                .and_then(|(_, v)| parse_resolution(v))
                .map_or((None, None), |(w, h)| (Some(w), Some(h)));
            let codecs = attrs
                .iter()
                .filter(|(k, _)| {
                    k.eq_ignore_ascii_case("CODECS")
                        || k.eq_ignore_ascii_case("SUPPLEMENTAL-CODECS")
                })
                .map(|(_, v)| v.clone())
                .reduce(|base, extra| format!("{base},{extra}"));
            let frame_rate = attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("FRAME-RATE"))
                .and_then(|(_, v)| v.parse::<f64>().ok());
            let video_range = attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("VIDEO-RANGE"))
                .map(|(_, v)| v.clone());

            variants.push(HlsVideoVariant {
                uri: resolved_uri,
                bandwidth,
                width,
                height,
                codecs,
                frame_rate,
                video_range,
            });
        }
    }

    variants
}

/// 先选覆盖控件的最小长边（允许小 10%），若全都不够则从最高清开始。
/// 缺 RESOLUTION 的候选最后按码率从低到高尝试，重复的变体不占重试名额。
pub fn rank_motion_video_variants(
    variants: &[HlsVideoVariant],
    policy: MotionArtworkPolicy,
) -> Vec<HlsVideoVariant> {
    if !policy.should_play_motion() {
        return Vec::new();
    }
    // 检查整条 Master，不能因 SDR 编码不支持或超预算而误选 HDR。
    let allow_hdr = policy.hdr || !variants.iter().any(|v| v.is_sdr() && !v.is_dolby_vision());
    let mut candidates: Vec<_> = variants
        .iter()
        .filter(|v| {
            !v.is_dolby_vision()
                && (allow_hdr || v.is_sdr())
                && v.bandwidth <= policy.max_bandwidth_bps
        })
        .filter_map(|v| {
            let edge = v.width.zip(v.height).map(|(w, h)| w.max(h));
            Some((v, edge, v.codec_rank(policy.supported)?))
        })
        .collect();
    let target = policy.target_px;
    let minimum = if candidates
        .iter()
        .any(|(_, edge, _)| edge.is_some_and(|px| px >= target))
    {
        target - target / 10
    } else {
        target
    };
    candidates.sort_by_key(|(v, edge, codec)| {
        let bitrate = if v.bandwidth == 0 {
            u64::MAX
        } else {
            v.bandwidth
        };
        match edge {
            Some(px) if *px >= minimum => (0, u64::from(*px), *codec, bitrate),
            Some(px) => (1, u64::from(u32::MAX - *px), *codec, bitrate),
            None => (2, bitrate, *codec, bitrate),
        }
    });
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|(v, _, _)| seen.insert(normalize_cdn_cache_key(&v.uri, None)))
        .map(|(v, _, _)| v.clone())
        .collect()
}

fn resolve_uri(base: Option<&Url>, raw: &str) -> String {
    if let Ok(abs) = Url::parse(raw) {
        return abs.to_string();
    }
    if let Some(base_url) = base
        && let Ok(joined) = base_url.join(raw)
    {
        return joined.to_string();
    }
    raw.to_owned()
}

fn parse_resolution(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// 解析 HLS 属性列表（支持带引号值中的逗号，例如 `CODECS="avc1.640028,mp4a.40.2"`）。
pub(crate) fn parse_hls_attribute_list(input: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut chars = input.char_indices().peekable();

    while let Some(&(start, _)) = chars.peek() {
        let mut eq_idx = None;
        while let Some(&(idx, ch)) = chars.peek() {
            chars.next();
            if ch == '=' {
                eq_idx = Some(idx);
                break;
            }
            if ch == ',' {
                break;
            }
        }
        let Some(eq) = eq_idx else {
            continue;
        };
        let key = input[start..eq].trim();
        if key.is_empty() {
            continue;
        }

        while let Some(&(_, ch)) = chars.peek() {
            if ch.is_whitespace() {
                chars.next();
            } else {
                break;
            }
        }

        let value = if let Some(&(_, '"')) = chars.peek() {
            chars.next();
            let val_start = chars.peek().map_or(input.len(), |&(i, _)| i);
            let mut val_end = input.len();
            while let Some(&(idx, ch)) = chars.peek() {
                chars.next();
                if ch == '"' {
                    val_end = idx;
                    break;
                }
            }
            while let Some(&(_, ch)) = chars.peek() {
                chars.next();
                if ch == ',' {
                    break;
                }
            }
            input[val_start..val_end].to_owned()
        } else {
            let val_start = chars.peek().map_or(input.len(), |&(i, _)| i);
            let mut val_end = input.len();
            while let Some(&(idx, ch)) = chars.peek() {
                chars.next();
                if ch == ',' {
                    val_end = idx;
                    break;
                }
            }
            input[val_start..val_end].trim().to_owned()
        };

        out.push((key.to_owned(), value));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn editorial_video_prioritizes_view_aspect_ratio_and_skips_empty_candidates() {
        for (slot, keys) in [
            (
                MotionArtworkSlot::ArtistTall,
                &[
                    "motionArtistWide16x9",
                    "motionArtistFullscreen16x9",
                    "motionArtistSingular16x9",
                    "motionArtistSquare1x1",
                    "motionTall",
                    "motionDetailTall",
                    "motionDetailTall3x4",
                ][..],
            ),
            (
                MotionArtworkSlot::AlbumSquare,
                &[
                    "motionDetailSquare",
                    "motionSquareVideo1x1",
                    "motionTallVideo3x4",
                ][..],
            ),
        ] {
            let mut video = json!({});
            for &key in keys {
                video[key] = json!({"video": format!("https://example.com/{key}.m3u8")});
            }
            for &key in keys {
                let selected = extract_editorial_video(&video, slot).unwrap();
                assert_eq!(selected.variant_key, key);
                video[key]["video"] = json!("  ");
            }
            assert!(extract_editorial_video(&video, slot).is_none());
        }
    }

    #[test]
    fn prefers_motion_detail_square_and_falls_back_to_1x1() {
        let both = json!({
            "editorialVideo": {
                "motionSquareVideo1x1": {
                    "video": "https://mvod.itunes.apple.com/square1x1.m3u8"
                },
                "motionDetailSquare": {
                    "video": "https://mvod.itunes.apple.com/detail_square.m3u8",
                    "previewFrame": {
                        "url": "https://is1-ssl.mzstatic.com/image/{w}x{h}bb.{f}",
                        "width": 1080,
                        "height": 1080,
                        "bgColor": "121212"
                    }
                }
            }
        });

        let parsed = EditorialVideoSet::from_amp_attributes(&both);
        let album = parsed.album_square.expect("album_square should exist");
        assert_eq!(album.variant_key, "motionDetailSquare");
        assert_eq!(
            album.video_hls_url,
            "https://mvod.itunes.apple.com/detail_square.m3u8"
        );
        let frame = album.preview_frame.expect("preview frame should exist");
        assert_eq!(
            frame.render_url(600, 600),
            "https://is1-ssl.mzstatic.com/image/600x600bb.jpg"
        );

        let fallback_only = json!({
            "editorialVideo": {
                "motionSquareVideo1x1": {
                    "video": "https://mvod.itunes.apple.com/square1x1.m3u8"
                }
            }
        });
        let parsed_fb = EditorialVideoSet::from_amp_attributes(&fallback_only);
        assert_eq!(
            parsed_fb.album_square.unwrap().variant_key,
            "motionSquareVideo1x1"
        );
    }

    #[test]
    fn extracts_artist_tall_editorial_video() {
        let attrs = json!({
            "editorialVideo": {
                "motionTall": {
                    "video": "https://mvod.itunes.apple.com/artist_tall.m3u8"
                }
            }
        });
        let parsed = EditorialVideoSet::from_amp_attributes(&attrs);
        assert!(parsed.album_square.is_none());
        let artist = parsed.artist_tall.expect("artist_tall should exist");
        assert_eq!(artist.variant_key, "motionTall");
        assert_eq!(
            artist.video_hls_url,
            "https://mvod.itunes.apple.com/artist_tall.m3u8"
        );
    }

    #[test]
    fn parses_master_playlist_and_selects_sdr_avc_within_budget() {
        let master_url = "https://mvod.itunes.apple.com/assets/master.m3u8";
        let m3u8 = "\
#EXTM3U
#EXT-X-VERSION:6
#EXT-X-STREAM-INF:BANDWIDTH=12000000,AVERAGE-BANDWIDTH=10500000,RESOLUTION=2160x2160,CODECS=\"hvc1.2.4.L123.B0\",VIDEO-RANGE=PQ
4k_hdr/prog.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4200000,AVERAGE-BANDWIDTH=3800000,RESOLUTION=1080x1080,CODECS=\"avc1.640028\",FRAME-RATE=30.000,VIDEO-RANGE=SDR
1080p_sdr/prog.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1800000,AVERAGE-BANDWIDTH=1500000,RESOLUTION=720x720,CODECS=\"avc1.64001f\",FRAME-RATE=30.000,VIDEO-RANGE=SDR
720p_sdr/prog.m3u8
";
        let variants = parse_motion_hls_master(master_url, m3u8);
        assert_eq!(variants.len(), 3);
        assert_eq!(
            variants[1].uri,
            "https://mvod.itunes.apple.com/assets/1080p_sdr/prog.m3u8"
        );

        let ranked = rank_motion_video_variants(&variants, MotionArtworkPolicy::default());
        assert_eq!(ranked, variants[1..]);

        let low_power = MotionArtworkPolicy {
            low_power_mode: true,
            ..MotionArtworkPolicy::default()
        };
        assert!(rank_motion_video_variants(&variants, low_power).is_empty());
    }

    fn variants(entries: &[&str]) -> Vec<HlsVideoVariant> {
        let mut playlist = String::from("#EXTM3U\n");
        for (i, attrs) in entries.iter().enumerate() {
            playlist.push_str(&format!("#EXT-X-STREAM-INF:{attrs}\n{i}.m3u8\n"));
        }
        parse_motion_hls_master("https://example.com/master.m3u8", &playlist)
    }

    #[test]
    fn ranks_supported_sdr_codecs_by_efficiency_and_excludes_dolby_vision() {
        let streams = variants(&[
            r#"RESOLUTION=720x720,CODECS="AVC1.42,mp4a.40.2""#,
            r#"RESOLUTION=720x720,CODECS="mp4a.40.2,hvc1.1",VIDEO-RANGE=SDR"#,
            r#"RESOLUTION=720x720,CODECS="vp09.00""#,
            r#"RESOLUTION=720x720,CODECS="av01.0""#,
            r#"RESOLUTION=720x720,CODECS="dvh1.05""#,
            r#"RESOLUTION=720x720,CODECS="hvc1.2",SUPPLEMENTAL-CODECS="DVHE.08/db4h""#,
            r#"RESOLUTION=720x720,CODECS="mp4a.40.2""#,
        ]);
        let mut policy = MotionArtworkPolicy::default();
        let ranked = rank_motion_video_variants(&streams, policy);
        assert_eq!(
            ranked,
            streams[..4].iter().rev().cloned().collect::<Vec<_>>()
        );
        policy.supported.av1 = false;
        policy.supported.vp9 = false;
        policy.supported.hevc = false;
        assert_eq!(rank_motion_video_variants(&streams, policy), streams[..1]);
    }

    #[test]
    fn uses_hdr_only_with_a_capable_pipeline_or_an_hdr_only_master() {
        let streams = variants(&[
            r#"RESOLUTION=1080x1080,CODECS="hev1.2",VIDEO-RANGE=PQ"#,
            r#"RESOLUTION=720x720,CODECS="avc3.1",VIDEO-RANGE=HLG"#,
            r#"RESOLUTION=480x480,CODECS="avc1.1""#,
        ]);
        let policy = MotionArtworkPolicy::default();
        assert_eq!(rank_motion_video_variants(&streams, policy), streams[2..]);
        assert_eq!(
            rank_motion_video_variants(&streams[..2], policy),
            streams[..2]
        );
        assert_eq!(
            rank_motion_video_variants(
                &streams,
                MotionArtworkPolicy {
                    hdr: true,
                    ..policy
                }
            ),
            streams
        );
        let mut no_avc = policy;
        no_avc.supported.h264 = false;
        assert!(rank_motion_video_variants(&streams, no_avc).is_empty());
    }

    #[test]
    fn uses_physical_long_edge_with_tolerance_and_highest_available_below_target() {
        let streams = variants(&[
            "RESOLUTION=971x500",
            "RESOLUTION=500x972",
            "RESOLUTION=1024x576",
            "RESOLUTION=1280x720",
            "RESOLUTION=1080x1080,BANDWIDTH=6000001",
        ]);
        let policy = MotionArtworkPolicy::default();
        let ranked = rank_motion_video_variants(&streams, policy);
        assert_eq!(ranked.len(), 4);
        assert_eq!(ranked[0], streams[1]);
        let ranked = rank_motion_video_variants(&streams[..3], policy);
        assert_eq!(ranked[0], streams[2]);
    }

    #[test]
    fn missing_resolution_uses_lowest_bitrate_and_skips_duplicate_signed_uris() {
        let mut streams = variants(&[
            r#"BANDWIDTH=2000,CODECS="hvc1""#,
            r#"BANDWIDTH=1000,CODECS="avc1""#,
            r#"BANDWIDTH=3000,CODECS="avc3""#,
        ]);
        streams[2].uri = format!("{}?expires=123", streams[1].uri);
        let ranked = rank_motion_video_variants(&streams, MotionArtworkPolicy::default());
        assert_eq!(ranked, [streams[1].clone(), streams[0].clone()]);
    }
}
