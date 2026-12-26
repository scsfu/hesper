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

// Use the existing RFC 3339 parser for calendar validation and fractions.
// HLS also uses compact UTC offsets such as -0500.
fn program_time_ns(raw: &str) -> Option<i128> {
    use toml::value::{Datetime, Offset};

    let normalized;
    let raw = if let Some((base, zone)) = raw.split_at_checked(raw.len().checked_sub(5)?)
        && zone.starts_with(['+', '-'])
        && zone.is_ascii()
    {
        normalized = format!("{}{}:{}", base, &zone[..3], &zone[3..]);
        &normalized
    } else {
        raw
    };
    let dt = raw.parse::<Datetime>().ok()?;
    let date = dt.date?;
    let time = dt.time?;
    let offset = match dt.offset? {
        Offset::Z => 0,
        Offset::Custom { minutes } => i128::from(minutes),
    };

    // Count days from March 1 of year zero, so leap days end a year.
    let month = (i128::from(date.month) + 9) % 12;
    let year = i128::from(date.year) - i128::from(date.month <= 2);
    let days = 365 * year + year.div_euclid(4) - year.div_euclid(100)
        + year.div_euclid(400)
        + (153 * month + 2) / 5
        + i128::from(date.day)
        - 1;
    let minutes = (days * 24 + i128::from(time.hour)) * 60 + i128::from(time.minute) - offset;
    Some(
        (minutes * 60 + i128::from(time.second?)) * 1_000_000_000
            + i128::from(time.nanosecond.unwrap_or_default()),
    )
}

impl LiveHlsWindow {
    /// Resolve announcements against the full window before trimming to the live edge.
    /// A range that starts inside a segment waits until the next segment boundary.
    pub fn apply_date_ranges(&mut self, ranges: Vec<Vec<(String, String)>>) {
        let mut schedule = std::collections::BTreeMap::new();
        for attrs in ranges {
            let field = |name| {
                attrs
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.as_str())
            };
            let Some(start) = field("START-DATE").and_then(program_time_ns) else {
                continue;
            };
            let end = field("END-DATE").and_then(program_time_ns).or_else(|| {
                let duration =
                    Duration::try_from_secs_f64(field("DURATION")?.parse().ok()?).ok()?;
                Some(start + duration.as_nanos() as i128)
            });
            schedule.insert(start, (end, Arc::from(attrs)));
        }
        if schedule.is_empty() {
            return;
        }

        let mut position = None;
        for segment in &mut self.segments {
            if let Some(anchor) = &segment.program_date_time {
                position = program_time_ns(anchor);
            } else if segment.discontinuity {
                position = None;
            }
            let Some(now) = position else { continue };
            if let Some((_, (end, attrs))) = schedule.range(..=now).next_back()
                && end.is_none_or(|end| now < end)
            {
                segment.date_range = Arc::clone(attrs);
            }
            position = Duration::try_from_secs_f64(segment.duration_secs)
                .ok()
                .map(|duration| now + duration.as_nanos() as i128);
        }
    }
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
