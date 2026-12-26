//! Live HLS transport state shared by the playlist parser and audio reader.
use std::{sync::Arc, time::Duration};

/// Keep station identity stable across song changes, without storing playback URLs.
pub fn live_track_id(station_id: &str) -> String {
    format!("live:{station_id}")
}

pub fn live_station_id(track_id: &str) -> Option<&str> {
    track_id.strip_prefix("live:").filter(|id| !id.is_empty())
}

pub fn is_live_track_id(track_id: &str) -> bool {
    live_station_id(track_id).is_some()
}

/// Live HLS 单个媒体分片。
#[derive(Debug, Clone, PartialEq)]
pub struct LiveHlsSegment {
    pub media_sequence: u64,
    pub uri: String,
    pub duration_secs: f64,
    pub discontinuity: bool,
    pub init_segment_uri: Option<String>,
    pub encrypted: bool,
    pub extinf_title: Option<String>,
    pub date_range: Arc<[(String, String)]>,
    pub program_date_time: Option<String>,
}

/// Live HLS 滑动窗口媒体清单快照。
#[derive(Debug, Clone, PartialEq)]
pub struct LiveHlsWindow {
    pub media_sequence: u64,
    pub target_duration_secs: u64,
    pub is_live: bool,
    pub init_segment_uri: Option<String>,
    pub segments: Vec<LiveHlsSegment>,
}

/// Media sequence numbers identify a segment even when a CDN rotates its URL
/// or reuses the same URL for a later broadcast.
#[derive(Debug, Default)]
pub struct LiveSegmentTracker {
    last_sequence: Option<u64>,
}

impl LiveSegmentTracker {
    pub fn new(_max_recent: usize) -> Self {
        Self::default()
    }

    /// 吸收最新一次拉取的 `LiveHlsWindow`，返回尚未入队的新分片列表与建议的下次刷新等待时长。
    ///
    /// 首次接入直播窗口时，默认从末尾最多 3 个分片切入以贴近直播边缘（Live Edge）。
    pub fn ingest_window(&mut self, window: &LiveHlsWindow) -> (Vec<LiveHlsSegment>, Duration) {
        let candidates: &[LiveHlsSegment] =
            if self.last_sequence.is_none() && window.is_live && window.segments.len() > 3 {
                &window.segments[window.segments.len() - 3..]
            } else {
                &window.segments
            };

        let mut fresh = Vec::new();
        for seg in candidates {
            let seq_new = self
                .last_sequence
                .is_none_or(|last| seg.media_sequence > last);
            if seq_new {
                self.last_sequence = Some(seg.media_sequence);
                fresh.push(seg.clone());
            }
        }

        // RFC 8216 §6.3.4：有新分片按 target_duration 刷新，无变化按 target_duration / 2 重试
        let target = Duration::from_secs(window.target_duration_secs.clamp(1, 60));
        let delay = if fresh.is_empty() { target / 2 } else { target };
        (fresh, delay)
    }
}
