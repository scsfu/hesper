//! Phase C Apple Music 电台直播流（Live Radio Streams）解析与滑动窗口追踪。
//!
//! 本模块提供：
//! - AMP 电台元数据（`isLive`、台标、HLS 入口与当前播报节目/曲目）解析；
//! - 无固定总时长的 Live HLS 滑动窗口清单解析（识别缺失 `#EXT-X-ENDLIST` 的直播流）；
//! - 跨刷新周期的分片去重与符合 RFC 8216 §6.3.4 的安全轮询间隔计算。

pub use am_core::radio::{LiveHlsSegment, LiveHlsWindow, LiveSegmentTracker};
use std::time::Duration;

use serde_json::Value;
use url::Url;

/// 电台流播放类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadioStreamKind {
    /// 连续直播电台（如 Apple Music 1 / Hits / Country，无固定总时长）。
    LiveLinear,
    /// 点播/算法电台（离散曲目队列）。
    OnDemandStation,
}

/// AMP 电台站点元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRadioStation {
    pub id: String,
    pub name: String,
    pub tagline: Option<String>,
    pub artwork_url: Option<String>,
    pub is_live: bool,
    pub stream_kind: RadioStreamKind,
    pub hls_stream_url: Option<String>,
}

/// 直播电台当前播报节目/曲目元数据（用于定期轮询刷新）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRadioNowPlaying {
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub show_name: Option<String>,
    pub artwork_url: Option<String>,
    pub poll_after: Duration,
}

/// 从 AMP `/v1/catalog/{storefront}/stations/{id}` 单条资源 JSON 解析电台站点元数据。
pub fn parse_amp_station_resource(resource: &Value) -> Option<LiveRadioStation> {
    let id = resource
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let attrs = resource.get("attributes")?.as_object()?;
    let name = attrs
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let is_live = attrs
        .get("isLive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let tagline = attrs
        .get("editorialNotes")
        .and_then(Value::as_object)
        .and_then(|n| n.get("tagline").or_else(|| n.get("short")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let artwork_url = attrs
        .get("artwork")
        .and_then(|a| a.get("url"))
        .and_then(Value::as_str)
        .map(|u| {
            u.replace("{w}", "600")
                .replace("{h}", "600")
                .replace("{f}", "jpg")
        });
    let hls_stream_url = attrs
        .get("playParams")
        .and_then(|p| p.get("streamUrl").or_else(|| p.get("hlsUrl")))
        .or_else(|| attrs.get("hlsUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(ToOwned::to_owned);

    Some(LiveRadioStation {
        id,
        name,
        tagline,
        artwork_url,
        is_live,
        stream_kind: if is_live {
            RadioStreamKind::LiveLinear
        } else {
            RadioStreamKind::OnDemandStation
        },
        hls_stream_url,
    })
}

/// 解析电台当前播报曲目/节目响应（兼容 `data[0]` 单曲、节目或 `meta` 刷新周期）。
pub fn parse_live_radio_now_playing(payload: &Value) -> Option<LiveRadioNowPlaying> {
    let first = payload
        .get("data")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .unwrap_or(payload);
    let attrs = first.get("attributes").unwrap_or(first).as_object()?;

    let title = attrs
        .get("name")
        .or_else(|| attrs.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let artist = attrs
        .get("artistName")
        .or_else(|| attrs.get("hostName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let album = attrs
        .get("albumName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let show_name = attrs
        .get("showName")
        .or_else(|| attrs.get("editorialNotes").and_then(|n| n.get("name")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let artwork_url = attrs
        .get("artwork")
        .and_then(|a| a.get("url"))
        .and_then(Value::as_str)
        .map(|u| {
            u.replace("{w}", "600")
                .replace("{h}", "600")
                .replace("{f}", "jpg")
        });

    let poll_secs = payload
        .get("meta")
        .and_then(|m| {
            m.get("pollAfterSeconds")
                .or_else(|| m.get("refreshIntervalSeconds"))
        })
        .and_then(Value::as_u64)
        .unwrap_or(15)
        .clamp(5, 120);

    Some(LiveRadioNowPlaying {
        title,
        artist,
        album,
        show_name,
        artwork_url,
        poll_after: Duration::from_secs(poll_secs),
    })
}

/// 解析 Live HLS 媒体播放列表，识别是否为持续直播流（不含 `#EXT-X-ENDLIST`）。
pub fn parse_live_hls_playlist(playlist_url: &str, body: &str) -> LiveHlsWindow {
    let base = Url::parse(playlist_url).ok();
    let mut media_sequence: u64 = 0;
    let mut target_duration_secs: u64 = 6;
    let mut saw_endlist = false;
    let mut init_segment_uri: Option<String> = None;
    let mut segments = Vec::new();

    let mut encrypted = false;
    let mut next_title = None;
    let mut active_range: std::sync::Arc<[(String, String)]> = Default::default();
    let mut next_duration: Option<f64> = None;
    let mut next_discontinuity = false;
    let mut next_pdt: Option<String> = None;
    let mut seq_cursor: u64 = 0;
    let mut seq_initialized = false;

    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if let Ok(parsed) = val.trim().parse::<u64>() {
                media_sequence = parsed;
                if !seq_initialized {
                    seq_cursor = parsed;
                    seq_initialized = true;
                }
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            if let Ok(parsed) = val.trim().parse::<u64>() {
                target_duration_secs = parsed.max(1);
            }
            continue;
        }
        if line == "#EXT-X-ENDLIST" {
            saw_endlist = true;
            continue;
        }
        if line == "#EXT-X-DISCONTINUITY" {
            next_discontinuity = true;
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                next_pdt = Some(trimmed.to_owned());
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-KEY:") {
            encrypted = !crate::editorial_video::parse_hls_attribute_list(val)
                .iter()
                .any(|(k, v)| k == "METHOD" && v == "NONE");
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-DATERANGE:") {
            let attrs = crate::editorial_video::parse_hls_attribute_list(val);
            if attrs.iter().any(|(k, _)| k.starts_with("X-")) {
                active_range = attrs.into();
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = crate::editorial_video::parse_hls_attribute_list(val);
            if let Some((_, raw_uri)) = attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("URI")) {
                init_segment_uri = Some(resolve_uri(base.as_ref(), raw_uri));
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXTINF:") {
            let (dur_part, title) = val.split_once(',').unwrap_or((val, ""));
            next_title = (!title.trim().is_empty()).then(|| title.trim().to_owned());
            let dur_part = dur_part.trim();
            next_duration = dur_part.parse::<f64>().ok();
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        if let Some(duration_secs) = next_duration.take() {
            let uri = resolve_uri(base.as_ref(), line);
            segments.push(LiveHlsSegment {
                media_sequence: seq_cursor,
                uri,
                duration_secs,
                discontinuity: next_discontinuity,
                encrypted,
                init_segment_uri: init_segment_uri.clone(),
                extinf_title: next_title.take(),
                date_range: active_range.clone(),
                program_date_time: next_pdt.take(),
            });
            next_discontinuity = false;
            seq_cursor = seq_cursor.saturating_add(1);
        }
    }

    LiveHlsWindow {
        media_sequence,
        target_duration_secs,
        is_live: !saw_endlist,
        init_segment_uri,
        segments,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_live_radio_station_and_now_playing() {
        let station_json = json!({
            "id": "ra.978194965",
            "type": "stations",
            "attributes": {
                "name": "Apple Music 1",
                "isLive": true,
                "editorialNotes": {
                    "tagline": "The new music that matters."
                },
                "artwork": {
                    "url": "https://is1-ssl.mzstatic.com/image/{w}x{h}.{f}"
                },
                "playParams": {
                    "id": "ra.978194965",
                    "kind": "radioStation",
                    "streamUrl": "https://itsliveradiob1.apple.com/live.m3u8"
                }
            }
        });

        let station = parse_amp_station_resource(&station_json).expect("station should parse");
        assert_eq!(station.id, "ra.978194965");
        assert!(station.is_live);
        assert_eq!(station.stream_kind, RadioStreamKind::LiveLinear);
        assert_eq!(
            station.hls_stream_url.as_deref(),
            Some("https://itsliveradiob1.apple.com/live.m3u8")
        );

        let now_playing_json = json!({
            "data": [{
                "attributes": {
                    "name": "Starboy",
                    "artistName": "The Weeknd",
                    "albumName": "Starboy",
                    "showName": "The Zane Lowe Show"
                }
            }],
            "meta": {
                "pollAfterSeconds": 20
            }
        });
        let np = parse_live_radio_now_playing(&now_playing_json).expect("now playing should parse");
        assert_eq!(np.title, "Starboy");
        assert_eq!(np.artist.as_deref(), Some("The Weeknd"));
        assert_eq!(np.show_name.as_deref(), Some("The Zane Lowe Show"));
        assert_eq!(np.poll_after, Duration::from_secs(20));
    }

    #[test]
    fn live_edge_retains_daterange_and_respects_key_changes_and_rotating_urls() {
        let base = "https://radio.example/media/index.m3u8";
        let body = r#"#EXTM3U
#EXT-X-MEDIA-SEQUENCE:8
#EXT-X-DATERANGE:ID="show",X-TITLE="Hello, world",X-ARTIST="DJ"
#EXTINF:4,
first.aac
#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://example"
#EXTINF:4,
second.aac
#EXT-X-KEY:METHOD=NONE
#EXTINF:4,Artist - Track, live
third.aac
#EXTINF:4,
shared.aac"#;
        let mut tracker = LiveSegmentTracker::default();
        let (fresh, _) = tracker.ingest_window(&parse_live_hls_playlist(base, body));
        assert_eq!(fresh[0].date_range[1].1, "Hello, world");
        assert!(fresh[0].encrypted && !fresh[1].encrypted);
        assert_eq!(
            fresh[1].extinf_title.as_deref(),
            Some("Artist - Track, live")
        );
        let rotated = body.replace("shared.aac", "shared.aac?new");
        assert!(
            tracker
                .ingest_window(&parse_live_hls_playlist(base, &rotated))
                .0
                .is_empty()
        );
        let next = format!("{body}\n#EXTINF:4,\nshared.aac");
        let (fresh, _) = tracker.ingest_window(&parse_live_hls_playlist(base, &next));
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].media_sequence, 12);
    }

    #[test]
    fn tracks_live_hls_sliding_window_and_deduplicates_segments() {
        let url = "https://itsliveradiob1.apple.com/streams/live.m3u8";
        let m3u8_v1 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:100
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:6.000,
seg100.m4s
#EXTINF:6.000,
seg101.m4s
#EXTINF:6.000,
seg102.m4s
#EXTINF:6.000,
seg103.m4s
";
        let win1 = parse_live_hls_playlist(url, m3u8_v1);
        assert!(win1.is_live);
        assert_eq!(
            win1.init_segment_uri.as_deref(),
            Some("https://itsliveradiob1.apple.com/streams/init.mp4")
        );
        assert_eq!(win1.segments.len(), 4);

        let mut tracker = LiveSegmentTracker::new(32);
        let (fresh1, poll1) = tracker.ingest_window(&win1);
        // 首次接入贴近直播边缘，取末尾 3 个分片（101, 102, 103）
        assert_eq!(
            fresh1.iter().map(|s| s.media_sequence).collect::<Vec<_>>(),
            vec![101, 102, 103]
        );
        assert_eq!(poll1, Duration::from_secs(6));

        // 相同窗口重复拉取：无新分片，轮询间隔回退到 target_duration / 2 = 3s
        let (fresh_dup, poll_dup) = tracker.ingest_window(&win1);
        assert!(fresh_dup.is_empty());
        assert_eq!(poll_dup, Duration::from_secs(3));

        // 窗口向前滑动 1 个分片（104）
        let m3u8_v2 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:101
#EXTINF:6.000,
seg101.m4s
#EXTINF:6.000,
seg102.m4s
#EXTINF:6.000,
seg103.m4s
#EXT-X-DISCONTINUITY
#EXTINF:6.000,
seg104.m4s
";
        let win2 = parse_live_hls_playlist(url, m3u8_v2);
        let (fresh2, poll2) = tracker.ingest_window(&win2);
        assert_eq!(fresh2.len(), 1);
        assert_eq!(fresh2[0].media_sequence, 104);
        assert!(fresh2[0].discontinuity);
        assert_eq!(poll2, Duration::from_secs(6));
    }
}
