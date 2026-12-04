//! AMLL 时间线优化、活跃/高亮行推导、间奏区间预计算与焦点状态机。
//!
//! 1:1 对齐 `/tmp/amll-ref/packages/core/src/utils/optimize-lyric.ts`、
//! `lyric-player/base/{timeline.ts, focus.ts, consts.ts}`。

use std::collections::BTreeSet;

use crate::ttml::{AgentRole, LyricLine, LyricSyllable, LyricsTimingMode, ParsedLyrics};

/// AMLL 间奏判定最小空隙时长（`base/timeline.ts:6`）。
pub const MIN_INTERLUDE_GAP_MS: u64 = 7_000;

/// 排版触发原因场景（`base/consts.ts:46-63`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutReason {
    PlaybackTick,
    Resize,
    InteractionStart,
    ContinuousScroll,
    DiscreteScroll,
    Seek,
    RebuildView,
    ConfigChange,
}

/// 对应各个 `LayoutReason` 的排版执行策略（`base/consts.ts:71-129`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutStrategy {
    pub disable_stagger: bool,
    pub reset_interlude: bool,
    pub snap_pos_y: bool,
}

impl LayoutReason {
    #[must_use]
    pub const fn strategy(self) -> LayoutStrategy {
        match self {
            Self::PlaybackTick => LayoutStrategy {
                disable_stagger: false,
                reset_interlude: false,
                snap_pos_y: false,
            },
            Self::ContinuousScroll => LayoutStrategy {
                disable_stagger: true,
                reset_interlude: false,
                snap_pos_y: true,
            },
            Self::DiscreteScroll | Self::InteractionStart | Self::Resize | Self::ConfigChange => {
                LayoutStrategy {
                    disable_stagger: true,
                    reset_interlude: false,
                    snap_pos_y: false,
                }
            }
            Self::Seek | Self::RebuildView => LayoutStrategy {
                disable_stagger: true,
                reset_interlude: true,
                snap_pos_y: false,
            },
        }
    }
}

/// 经过 AMLL 优化管道预处理后的单组歌词（主唱行 + 可选附属背景人声）。
#[derive(Debug, Clone)]
pub struct ProcessedLine {
    pub index: usize,
    pub key: Option<String>,
    /// 经提前入场优化后的有效激活起始毫秒（仅用于时间线切换与聚焦，不改变字级扫光时间戳）。
    pub display_start_ms: u64,
    /// 经无意重叠清洗与背景同步后的组结束毫秒。
    pub end_ms: u64,
    pub raw_start_ms: u64,
    pub raw_end_ms: u64,
    pub is_duet_right: bool,
    pub main_text: String,
    pub main_syllables: Vec<LyricSyllable>,
    pub bg_text: Option<String>,
    pub bg_syllables: Vec<LyricSyllable>,
    pub bg_start_ms: u64,
    pub bg_end_ms: u64,
    pub is_bg_first: bool,
    pub translation: Option<String>,
    pub transliteration: Option<String>,
}

/// 经过 `LyricDataManager` 管道规范化、重叠清洗与提前入场优化后的歌词数据集。
#[derive(Debug, Clone)]
pub struct ProcessedLyrics {
    pub timing_mode: LyricsTimingMode,
    pub is_non_dynamic: bool,
    pub is_unsynced: bool,
    pub has_duet_line: bool,
    pub lines: Vec<ProcessedLine>,
}

impl ProcessedLyrics {
    #[must_use]
    pub fn from_parsed(parsed: &ParsedLyrics) -> Self {
        let mut lines = Vec::with_capacity(parsed.lines.len());
        let has_duet_line = detect_has_duet(&parsed.lines);

        for (idx, raw) in parsed.lines.iter().enumerate() {
            lines.push(build_processed_line(idx, raw, has_duet_line));
        }

        let is_unsynced = parsed.timing_mode == LyricsTimingMode::Unsynced
            || (!lines.is_empty() && lines.iter().all(|l| l.raw_start_ms == 0 && l.end_ms == 0));

        let is_non_dynamic = !lines.is_empty()
            && (parsed.timing_mode != LyricsTimingMode::Word
                || lines.iter().all(|l| l.main_syllables.len() <= 1));

        if !is_unsynced {
            // 1. 按主歌词开始时间稳定排序（保持相对顺序）
            lines.sort_by_key(|l| (l.display_start_ms, l.index));
            for (new_idx, line) in lines.iter_mut().enumerate() {
                line.index = new_idx;
            }
            // 2. 清洗非刻意重叠（optimize-lyric.ts:149-189）
            clean_unintentional_overlaps(&mut lines);
            // 3. 尝试提前最多 600ms / 400ms 开始（optimize-lyric.ts:194-287）
            try_advance_start_time(&mut lines);
        }

        Self {
            timing_mode: parsed.timing_mode,
            is_non_dynamic,
            is_unsynced,
            has_duet_line,
            lines,
        }
    }

    #[must_use]
    pub fn time_bounds(&self) -> Vec<TimeBounds> {
        self.lines
            .iter()
            .map(|l| TimeBounds {
                start_ms: l.display_start_ms,
                end_ms: l.end_ms,
            })
            .collect()
    }
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

/// 仅当歌词中实际出现 ≥ 2 个不同主唱声部时启用对唱右对齐（绝不因未使用的 `<head>` agent 或单人 `v2` 右对齐）。
fn detect_has_duet(lines: &[LyricLine]) -> bool {
    let mut lead_agents: BTreeSet<String> = BTreeSet::new();
    for line in lines {
        if line.text.trim().is_empty()
            && line
                .background_text
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
        {
            continue;
        }
        let key = match (&line.agent_id, &line.agent_role) {
            (Some(id), _) if !id.trim().is_empty() => format!("id:{}", id.trim()),
            (_, AgentRole::Primary) => "role:primary".to_string(),
            (_, AgentRole::Secondary) => "role:secondary".to_string(),
            (_, AgentRole::Other(tag)) => format!("other:{tag}"),
        };
        lead_agents.insert(key);
        if lead_agents.len() >= 2 {
            return true;
        }
    }
    false
}

fn normalize_syllables(
    raw_syllables: &[LyricSyllable],
    fallback_text: &str,
    line_start_ms: u64,
    line_end_ms: u64,
) -> Vec<LyricSyllable> {
    if raw_syllables.is_empty() {
        let text = collapse_spaces(fallback_text);
        if text.is_empty() {
            return Vec::new();
        }
        return vec![LyricSyllable {
            text,
            begin_ms: line_start_ms,
            end_ms: line_end_ms.max(line_start_ms),
            is_background: false,
        }];
    }

    let mut out: Vec<LyricSyllable> = raw_syllables
        .iter()
        .map(|s| LyricSyllable {
            text: collapse_spaces(&s.text),
            begin_ms: s.begin_ms,
            end_ms: s.end_ms.max(s.begin_ms),
            is_background: s.is_background,
        })
        .collect();

    if out.len() == 1
        && out[0].begin_ms == 0
        && out[0].end_ms == 0
        && (line_start_ms != 0 || line_end_ms != 0)
    {
        out[0].begin_ms = line_start_ms;
        out[0].end_ms = line_end_ms.max(line_start_ms);
    }

    out
}

fn build_processed_line(index: usize, raw: &LyricLine, has_duet_line: bool) -> ProcessedLine {
    let mut main_syllables =
        normalize_syllables(&raw.syllables, &raw.text, raw.begin_ms, raw.end_ms);
    let main_text = if main_syllables.is_empty() {
        collapse_spaces(&raw.text)
    } else {
        main_syllables.iter().map(|s| s.text.as_str()).collect()
    };

    let bg_text = raw
        .background_text
        .as_deref()
        .map(collapse_spaces)
        .filter(|s| !s.trim().is_empty());

    let mut bg_syllables = if let Some(ref bt) = bg_text {
        normalize_syllables(&raw.background_syllables, bt, raw.begin_ms, raw.end_ms)
    } else {
        Vec::new()
    };

    let main_first_start = main_syllables
        .iter()
        .find(|s| !s.text.trim().is_empty())
        .map(|s| s.begin_ms)
        .unwrap_or(raw.begin_ms);
    let main_last_end = main_syllables
        .iter()
        .filter(|s| !s.text.trim().is_empty())
        .map(|s| s.end_ms)
        .max()
        .unwrap_or(raw.end_ms.max(raw.begin_ms));

    let bg_first_start = bg_syllables
        .iter()
        .find(|s| !s.text.trim().is_empty())
        .map(|s| s.begin_ms)
        .unwrap_or(raw.begin_ms);
    let bg_last_end = bg_syllables
        .iter()
        .filter(|s| !s.text.trim().is_empty())
        .map(|s| s.end_ms)
        .max()
        .unwrap_or(raw.end_ms.max(raw.begin_ms));

    let is_bg_first = bg_text.is_some() && bg_first_start < main_first_start;

    let (group_start, group_end) = if bg_text.is_some() {
        (
            raw.begin_ms.min(main_first_start).min(bg_first_start),
            raw.end_ms.max(main_last_end).max(bg_last_end),
        )
    } else if !main_syllables.is_empty() {
        (main_first_start, main_last_end.max(raw.end_ms))
    } else {
        (raw.begin_ms, raw.end_ms.max(raw.begin_ms))
    };

    // 确保所有单字时间不逆序
    for s in &mut main_syllables {
        s.end_ms = s.end_ms.max(s.begin_ms);
    }
    for s in &mut bg_syllables {
        s.end_ms = s.end_ms.max(s.begin_ms);
    }

    let translation = raw
        .translations
        .first()
        .map(|(_, t)| t.trim().to_string())
        .filter(|s| !s.is_empty());
    let transliteration = raw
        .transliterations
        .first()
        .map(|(_, t)| t.trim().to_string())
        .filter(|s| !s.is_empty());

    ProcessedLine {
        index,
        key: raw.key.clone(),
        display_start_ms: group_start,
        end_ms: group_end.max(group_start),
        raw_start_ms: main_first_start.min(group_start),
        raw_end_ms: group_end.max(group_start),
        is_duet_right: has_duet_line && raw.agent_role == AgentRole::Secondary,
        main_text,
        main_syllables,
        bg_text,
        bg_syllables,
        bg_start_ms: bg_first_start,
        bg_end_ms: bg_last_end.max(bg_first_start),
        is_bg_first,
        translation,
        transliteration,
    }
}

fn clean_unintentional_overlaps(lines: &mut [ProcessedLine]) {
    let len = lines.len();
    for i in 0..len.saturating_sub(1) {
        let end_i = lines[i].end_ms;
        for j in (i + 1)..len {
            let start_j = lines[j].display_start_ms;
            if end_i <= start_j {
                break;
            }
            let overlap = end_i - start_j;
            let next_dur = lines[j].end_ms.saturating_sub(start_j);
            let is_intentional =
                overlap >= 500 || (overlap > 100 && (overlap as f64) > (next_dur as f64) * 0.1);
            if !is_intentional {
                lines[i].end_ms = start_j.max(lines[i].display_start_ms);
                break;
            }
        }
    }
}

fn try_advance_start_time(lines: &mut [ProcessedLine]) {
    const DEFAULT_ADVANCE_MS: u64 = 600;
    const FALLBACK_ADVANCE_MS: u64 = 400;

    let mut prev_line_start: u64 = 0;
    let mut prev_line_end: u64 = 0;
    let mut prev_group_start: u64 = 0;
    let mut prev_group_end: u64 = 0;
    let mut has_prev = false;

    for line in lines.iter_mut() {
        let orig_start = line.display_start_ms;
        let orig_end = line.end_ms;

        let (advance, safe_boundary) = if has_prev {
            if orig_start >= prev_line_end {
                (DEFAULT_ADVANCE_MS, prev_group_end)
            } else {
                let overlap = prev_line_end - orig_start;
                let adv = if overlap < FALLBACK_ADVANCE_MS {
                    ((overlap as f64) * 0.7).round() as u64
                } else {
                    FALLBACK_ADVANCE_MS
                };
                (adv, prev_line_start)
            }
        } else {
            (DEFAULT_ADVANCE_MS, 0)
        };

        let target = orig_start.saturating_sub(advance);
        let new_start = target.max(safe_boundary);
        if new_start < line.display_start_ms {
            line.display_start_ms = new_start;
        }

        if has_prev {
            if orig_start < prev_group_end && orig_end > prev_group_start {
                prev_group_start = prev_group_start.min(orig_start);
                prev_group_end = prev_group_end.max(orig_end);
            } else {
                prev_group_start = orig_start;
                prev_group_end = orig_end;
            }
        } else {
            prev_group_start = orig_start;
            prev_group_end = orig_end;
        }

        prev_line_start = line.display_start_ms;
        prev_line_end = orig_end;
        has_prev = true;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeBounds {
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerInterlude {
    pub start_ms: u64,
    pub end_ms: u64,
    /// `-1` 表示首行前前奏，`0..N-1` 表示挂在该行之后。
    pub anchor_line_index: isize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TimelineSnapshot {
    pub current_time_ms: u64,
    pub playing_groups: BTreeSet<usize>,
    pub highlighted_groups: BTreeSet<usize>,
    pub scroll_to_index: usize,
    pub latest_highlighted_index: Option<usize>,
    pub is_end_of_song: bool,
    pub active_interlude: Option<PlayerInterlude>,
    pub is_focus_on_interlude: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TimelineDiff {
    pub has_changed: bool,
    pub is_time_jumped: bool,
    pub added_playing: Vec<usize>,
    pub removed_playing: Vec<usize>,
    pub added_highlighted: Vec<usize>,
    pub removed_highlighted: Vec<usize>,
    pub is_interlude_changed: bool,
    pub is_scroll_to_changed: bool,
    pub is_end_of_song_changed: bool,
}

/// AMLL `TimelineController`（`lyric-player/base/timeline.ts`）。
#[derive(Debug, Default)]
pub struct TimelineController {
    bounds: Vec<TimeBounds>,
    max_end_ms: u64,
    precalculated_interludes: Vec<PlayerInterlude>,
    playback_cursor: usize,
    interlude_cursor: usize,
    snapshot: TimelineSnapshot,
    next_playing: BTreeSet<usize>,
    next_highlighted: BTreeSet<usize>,
    expired_highlighted: Vec<usize>,
}

impl TimelineController {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_time_bounds(&mut self, bounds: Vec<TimeBounds>) {
        self.precalculated_interludes = calculate_interludes(&bounds);
        self.max_end_ms = bounds.iter().map(|b| b.end_ms).max().unwrap_or(0);
        self.bounds = bounds;
        self.reset();
    }

    #[must_use]
    pub fn snapshot(&self) -> &TimelineSnapshot {
        &self.snapshot
    }

    #[must_use]
    pub fn interludes(&self) -> &[PlayerInterlude] {
        &self.precalculated_interludes
    }

    pub fn reset(&mut self) {
        self.playback_cursor = 0;
        self.interlude_cursor = 0;
        self.snapshot = TimelineSnapshot::default();
        self.next_playing.clear();
        self.next_highlighted.clear();
        self.expired_highlighted.clear();
    }

    pub fn sync(&mut self, time_ms: u64, force_seek: bool) -> TimelineDiff {
        let mut diff = TimelineDiff::default();
        let prev_interlude = self.snapshot.active_interlude;
        let prev_focus_interlude = self.snapshot.is_focus_on_interlude;
        let prev_scroll_to = self.snapshot.scroll_to_index;
        let prev_end_of_song = self.snapshot.is_end_of_song;

        let is_time_retreating = time_ms < self.snapshot.current_time_ms;
        let is_jump = force_seek || is_time_retreating;

        let active_interlude = self.resolve_active_interlude(time_ms, is_jump);
        self.snapshot.active_interlude = active_interlude;

        let is_past_last_line = !self.bounds.is_empty() && time_ms >= self.max_end_ms;

        if is_jump {
            self.perform_seek(
                time_ms,
                active_interlude.is_some() || is_past_last_line,
                &mut diff,
            );
        } else {
            self.perform_playback(time_ms, &mut diff);
        }

        if active_interlude.is_some() && self.snapshot.playing_groups.is_empty() {
            self.flush_all_highlighted(&mut diff);
        }
        if is_past_last_line {
            self.flush_all_highlighted(&mut diff);
        }

        self.snapshot.is_focus_on_interlude =
            active_interlude.is_some() && self.snapshot.highlighted_groups.is_empty();

        let is_interlude_changed = prev_interlude != active_interlude;
        let is_focus_changed = prev_focus_interlude != self.snapshot.is_focus_on_interlude;
        let is_scroll_to_changed = prev_scroll_to != self.snapshot.scroll_to_index;
        let is_end_of_song_changed = is_past_last_line != prev_end_of_song;

        let has_changed = is_jump
            || !diff.added_playing.is_empty()
            || !diff.removed_playing.is_empty()
            || !diff.added_highlighted.is_empty()
            || !diff.removed_highlighted.is_empty()
            || is_interlude_changed
            || is_focus_changed
            || is_scroll_to_changed
            || is_end_of_song_changed;

        self.snapshot.current_time_ms = time_ms;
        self.snapshot.latest_highlighted_index =
            self.snapshot.highlighted_groups.iter().copied().max();
        self.snapshot.is_end_of_song = is_past_last_line;

        diff.has_changed = has_changed;
        diff.is_time_jumped = is_jump;
        diff.is_interlude_changed = is_interlude_changed;
        diff.is_scroll_to_changed = is_scroll_to_changed;
        diff.is_end_of_song_changed = is_end_of_song_changed;
        diff
    }

    fn perform_playback(&mut self, time_ms: u64, diff: &mut TimelineDiff) {
        let mut to_remove = Vec::new();
        for &id in &self.snapshot.playing_groups {
            let remove = match self.bounds.get(id) {
                Some(b) => time_ms < b.start_ms || b.end_ms <= time_ms,
                None => true,
            };
            if remove {
                to_remove.push(id);
            }
        }
        for id in to_remove {
            self.snapshot.playing_groups.remove(&id);
            diff.removed_playing.push(id);
        }

        let mut cursor = self.playback_cursor;
        let len = self.bounds.len();
        while cursor < len {
            let b = self.bounds[cursor];
            if b.start_ms > time_ms {
                break;
            }
            if b.start_ms <= time_ms
                && b.end_ms > time_ms
                && self.snapshot.playing_groups.insert(cursor)
            {
                diff.added_playing.push(cursor);
            }
            cursor += 1;
        }
        self.playback_cursor = cursor;

        self.expired_highlighted.clear();
        for &id in &self.snapshot.highlighted_groups {
            if !self.snapshot.playing_groups.contains(&id) {
                self.expired_highlighted.push(id);
            }
        }

        for &id in &diff.added_playing {
            self.snapshot.highlighted_groups.insert(id);
            diff.added_highlighted.push(id);
        }

        if !diff.added_playing.is_empty() {
            for &id in &self.expired_highlighted {
                self.snapshot.highlighted_groups.remove(&id);
                diff.removed_highlighted.push(id);
            }
            if let Some(&min_hl) = self.snapshot.highlighted_groups.iter().next() {
                self.snapshot.scroll_to_index = min_hl;
            }
        }
    }

    fn perform_seek(
        &mut self,
        time_ms: u64,
        drop_lingering_when_idle: bool,
        diff: &mut TimelineDiff,
    ) {
        self.next_playing.clear();
        self.next_highlighted.clear();

        let len = self.bounds.len();
        let mut left = 0usize;
        let mut right = len;
        while left < right {
            let mid = left + (right - left) / 2;
            if self.bounds[mid].start_ms > time_ms {
                right = mid;
            } else {
                left = mid + 1;
            }
        }
        let first_greater = left;

        let mut anchor_idx: Option<usize> = None;
        for i in (0..first_greater).rev() {
            if self.bounds[i].end_ms > self.bounds[i].start_ms {
                anchor_idx = Some(i);
                break;
            }
        }

        let Some(anchor) = anchor_idx else {
            self.playback_cursor = first_greater;
            self.snapshot.scroll_to_index = 0;
            self.commit_seek_diff(diff);
            return;
        };

        let anchor_start = self.bounds[anchor].start_ms;
        let mut min_playing: Option<usize> = None;
        let mut min_highlighted = 0usize;

        for i in (0..=anchor).rev() {
            let b = self.bounds[i];
            if b.end_ms <= anchor_start {
                continue;
            }
            if b.start_ms <= time_ms && b.end_ms > time_ms {
                self.next_playing.insert(i);
                min_playing = Some(i);
            }
            self.next_highlighted.insert(i);
            min_highlighted = i;
        }

        if drop_lingering_when_idle && self.next_playing.is_empty() {
            self.next_highlighted.clear();
        }

        self.playback_cursor = min_playing.unwrap_or(first_greater);
        self.snapshot.scroll_to_index = min_highlighted;
        self.commit_seek_diff(diff);
    }

    fn commit_seek_diff(&mut self, diff: &mut TimelineDiff) {
        let removed_p: Vec<usize> = self
            .snapshot
            .playing_groups
            .difference(&self.next_playing)
            .copied()
            .collect();
        for id in removed_p {
            self.snapshot.playing_groups.remove(&id);
            diff.removed_playing.push(id);
        }
        let added_p: Vec<usize> = self
            .next_playing
            .difference(&self.snapshot.playing_groups)
            .copied()
            .collect();
        for id in added_p {
            self.snapshot.playing_groups.insert(id);
            diff.added_playing.push(id);
        }

        let removed_h: Vec<usize> = self
            .snapshot
            .highlighted_groups
            .difference(&self.next_highlighted)
            .copied()
            .collect();
        for id in removed_h {
            self.snapshot.highlighted_groups.remove(&id);
            diff.removed_highlighted.push(id);
        }
        let added_h: Vec<usize> = self
            .next_highlighted
            .difference(&self.snapshot.highlighted_groups)
            .copied()
            .collect();
        for id in added_h {
            self.snapshot.highlighted_groups.insert(id);
            diff.added_highlighted.push(id);
        }
    }

    fn flush_all_highlighted(&mut self, diff: &mut TimelineDiff) {
        if self.snapshot.highlighted_groups.is_empty() {
            return;
        }
        for id in self.snapshot.highlighted_groups.iter().copied() {
            diff.removed_highlighted.push(id);
        }
        self.snapshot.highlighted_groups.clear();
    }

    fn resolve_active_interlude(&mut self, time_ms: u64, is_seek: bool) -> Option<PlayerInterlude> {
        if self.precalculated_interludes.is_empty() {
            return None;
        }

        if is_seek {
            let mut left = 0usize;
            let mut right = self.precalculated_interludes.len();
            while left < right {
                let mid = left + (right - left) / 2;
                if self.precalculated_interludes[mid].end_ms > time_ms {
                    right = mid;
                } else {
                    left = mid + 1;
                }
            }
            self.interlude_cursor = left;
            if let Some(&inter) = self.precalculated_interludes.get(left)
                && time_ms >= inter.start_ms
                && time_ms < inter.end_ms
            {
                return Some(inter);
            }
            return None;
        }

        while let Some(&inter) = self.precalculated_interludes.get(self.interlude_cursor) {
            if time_ms >= inter.start_ms && time_ms < inter.end_ms {
                return Some(inter);
            }
            if time_ms >= inter.end_ms {
                self.interlude_cursor += 1;
            } else {
                break;
            }
        }
        None
    }
}

/// AMLL 前缀最大结束时间并集扫描预计算全部 `>= 7000ms` 间奏区间。
#[must_use]
pub fn calculate_interludes(bounds: &[TimeBounds]) -> Vec<PlayerInterlude> {
    if bounds.is_empty() {
        return Vec::new();
    }
    let mut interludes = Vec::new();
    let mut max_end = 0u64;

    for i in -1isize..(bounds.len() as isize - 1) {
        if i >= 0 {
            max_end = max_end.max(bounds[i as usize].end_ms);
        }
        let next_start = bounds[(i + 1) as usize].start_ms;
        let gap_end = max_end.max(next_start);
        if gap_end.saturating_sub(max_end) >= MIN_INTERLUDE_GAP_MS {
            interludes.push(PlayerInterlude {
                start_ms: max_end,
                end_ms: gap_end,
                anchor_line_index: i,
            });
        }
    }
    interludes
}

/// 决定排版原点焦点的目标（`base/layout.ts:132-135`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocalTarget {
    Line(usize),
    Interlude { anchor_index: isize },
    Bottom,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FocusResolveFlags {
    pub is_auto_align_suspended: bool,
    pub has_bottom_content: bool,
    pub can_display_interlude: bool,
}

/// AMLL `FocusController`（`lyric-player/base/focus.ts`）。
#[derive(Debug, Clone, Copy)]
pub struct FocusController {
    target: FocalTarget,
}

impl Default for FocusController {
    fn default() -> Self {
        Self {
            target: FocalTarget::Line(0),
        }
    }
}

impl FocusController {
    pub fn reset(&mut self) {
        self.target = FocalTarget::Line(0);
    }

    pub fn resolve(
        &mut self,
        snapshot: &TimelineSnapshot,
        line_count: usize,
        flags: FocusResolveFlags,
    ) -> FocalTarget {
        let next = if flags.is_auto_align_suspended {
            self.resolve_suspended(snapshot, line_count, flags)
        } else {
            self.resolve_active(snapshot, line_count, flags)
        };
        self.target = next;
        next
    }

    fn resolve_suspended(
        &self,
        snapshot: &TimelineSnapshot,
        line_count: usize,
        flags: FocusResolveFlags,
    ) -> FocalTarget {
        match self.target {
            FocalTarget::Line(idx) => FocalTarget::Line(clamp_line_index(idx, line_count)),
            FocalTarget::Interlude { anchor_index } => {
                let active = snapshot.is_focus_on_interlude
                    && snapshot.active_interlude.is_some()
                    && flags.can_display_interlude;
                if !active {
                    let next = (anchor_index + 1).max(0) as usize;
                    FocalTarget::Line(clamp_line_index(next, line_count))
                } else {
                    FocalTarget::Interlude { anchor_index }
                }
            }
            FocalTarget::Bottom => FocalTarget::Bottom,
        }
    }

    fn resolve_active(
        &self,
        snapshot: &TimelineSnapshot,
        line_count: usize,
        flags: FocusResolveFlags,
    ) -> FocalTarget {
        if snapshot.is_focus_on_interlude
            && let Some(inter) = snapshot.active_interlude
        {
            if !flags.can_display_interlude {
                let next = (inter.anchor_line_index + 1).max(0) as usize;
                return FocalTarget::Line(clamp_line_index(next, line_count));
            }
            return FocalTarget::Interlude {
                anchor_index: inter.anchor_line_index,
            };
        }

        if snapshot.is_end_of_song {
            if flags.has_bottom_content {
                return FocalTarget::Bottom;
            }
            return FocalTarget::Line(clamp_line_index(line_count.saturating_sub(1), line_count));
        }

        FocalTarget::Line(clamp_line_index(snapshot.scroll_to_index, line_count))
    }
}

#[inline]
fn clamp_line_index(idx: usize, line_count: usize) -> usize {
    if line_count == 0 {
        0
    } else {
        idx.min(line_count - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_line(
        begin: u64,
        end: u64,
        text: &str,
        role: AgentRole,
        agent_id: Option<&str>,
    ) -> LyricLine {
        LyricLine {
            key: None,
            begin_ms: begin,
            end_ms: end,
            agent_id: agent_id.map(str::to_string),
            agent_role: role,
            song_part: None,
            text: text.to_string(),
            syllables: vec![LyricSyllable {
                text: text.to_string(),
                begin_ms: begin,
                end_ms: end,
                is_background: false,
            }],
            background_text: None,
            background_syllables: Vec::new(),
            translations: Vec::new(),
            transliterations: Vec::new(),
        }
    }

    #[test]
    fn interlude_threshold_strictly_7000ms_and_supports_intro() {
        let bounds = vec![
            TimeBounds {
                start_ms: 8_000,
                end_ms: 10_000,
            },
            TimeBounds {
                start_ms: 16_999,
                end_ms: 19_000,
            }, // 6999ms gap -> no interlude
            TimeBounds {
                start_ms: 26_000,
                end_ms: 29_000,
            }, // 7000ms gap -> interlude!
        ];
        let inters = calculate_interludes(&bounds);
        assert_eq!(inters.len(), 2);
        assert_eq!(
            inters[0],
            PlayerInterlude {
                start_ms: 0,
                end_ms: 8_000,
                anchor_line_index: -1
            }
        );
        assert_eq!(
            inters[1],
            PlayerInterlude {
                start_ms: 19_000,
                end_ms: 26_000,
                anchor_line_index: 1
            }
        );
    }

    #[test]
    fn lingering_highlight_persists_until_next_line_or_interlude() {
        let mut tl = TimelineController::new();
        tl.set_time_bounds(vec![
            TimeBounds {
                start_ms: 1_000,
                end_ms: 3_000,
            },
            TimeBounds {
                start_ms: 4_000,
                end_ms: 6_000,
            },
            TimeBounds {
                start_ms: 14_000,
                end_ms: 16_000,
            },
        ]);

        tl.sync(1_500, false);
        assert!(tl.snapshot().highlighted_groups.contains(&0));
        assert!(tl.snapshot().playing_groups.contains(&0));

        // 句间空隙 3.5s：0 已唱完但保持高亮可读
        tl.sync(3_500, false);
        assert!(tl.snapshot().highlighted_groups.contains(&0));
        assert!(tl.snapshot().playing_groups.is_empty());

        // 4.1s 第 1 行开始播放：第 0 行熄灭
        tl.sync(4_100, false);
        assert!(!tl.snapshot().highlighted_groups.contains(&0));
        assert!(tl.snapshot().highlighted_groups.contains(&1));

        // 7.0s 进入 >=7s 长间奏：清空高亮并聚焦间奏
        tl.sync(7_000, false);
        assert!(tl.snapshot().highlighted_groups.is_empty());
        assert!(tl.snapshot().is_focus_on_interlude);
    }

    #[test]
    fn optimize_pipeline_advances_start_and_cleans_unintentional_overlap() {
        let parsed = ParsedLyrics {
            timing_mode: LyricsTimingMode::Word,
            language: Some("en".to_string()),
            lines: vec![
                mk_line(1_000, 3_050, "First", AgentRole::Primary, Some("v1")),
                mk_line(3_000, 5_000, "Second", AgentRole::Primary, Some("v1")), // 50ms unintentional overlap
                mk_line(8_000, 10_000, "Third", AgentRole::Primary, Some("v1")),
            ],
        };
        let proc = ProcessedLyrics::from_parsed(&parsed);
        // 第 0 行提前 600ms -> 400ms；且 50ms 非刻意重叠应被截断到第 1 行原 start (3000ms)
        assert_eq!(proc.lines[0].display_start_ms, 400);
        assert_eq!(proc.lines[0].end_ms, 3_000);
        // 第 2 行有 3000ms 空隙 -> 提前 600ms
        assert_eq!(proc.lines[2].display_start_ms, 7_400);
        // 全部仅 v1，不能触发对唱右对齐
        assert!(!proc.has_duet_line);
        assert!(proc.lines.iter().all(|l| !l.is_duet_right));
    }

    #[test]
    fn duet_alignment_requires_two_distinct_lead_agents() {
        let solo_v2 = ParsedLyrics {
            timing_mode: LyricsTimingMode::Line,
            language: None,
            lines: vec![
                mk_line(1_000, 2_000, "Solo A", AgentRole::Secondary, Some("v2")),
                mk_line(2_500, 3_500, "Solo B", AgentRole::Secondary, Some("v2")),
            ],
        };
        let p_solo = ProcessedLyrics::from_parsed(&solo_v2);
        assert!(!p_solo.has_duet_line);
        assert!(!p_solo.lines[0].is_duet_right);

        let duet = ParsedLyrics {
            timing_mode: LyricsTimingMode::Line,
            language: None,
            lines: vec![
                mk_line(1_000, 2_000, "Lead", AgentRole::Primary, Some("v1")),
                mk_line(2_500, 3_500, "Guest", AgentRole::Secondary, Some("v2")),
            ],
        };
        let p_duet = ProcessedLyrics::from_parsed(&duet);
        assert!(p_duet.has_duet_line);
        assert!(!p_duet.lines[0].is_duet_right);
        assert!(p_duet.lines[1].is_duet_right);
    }
}
