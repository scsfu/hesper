//! Apple Music 官方三独立播控（Shuffle / Repeat / ∞ Autoplay）与待播队列/历史记录状态机。

use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};

/// 用于通用队列引擎去重与匹配曲目的最小接口。
pub trait QueueTrackId {
    fn track_id(&self) -> &str;
}

/// 独立循环模式（关闭 → 列表循环 → 单曲循环）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    /// 关闭循环（队尾停止或由独立的 `∞` Autoplay 接续）。
    #[default]
    Off,
    /// 列表循环。
    All,
    /// 单曲循环。
    One,
}

impl RepeatMode {
    /// 三态循环切换：`Off -> All -> One -> Off`。
    pub fn next_mode(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    /// 供 UI 显示的模式名称。
    pub fn display_label(self) -> &'static str {
        match self {
            Self::Off => "Repeat Off",
            Self::All => "Repeat All",
            Self::One => "Repeat One",
        }
    }

    /// 映射至 MPRIS2 `org.mpris.MediaPlayer2.Player.LoopStatus`。
    pub fn mpris_loop_status(self) -> &'static str {
        match self {
            Self::Off => "None",
            Self::All => "Playlist",
            Self::One => "Track",
        }
    }

    /// 从 MPRIS2 `LoopStatus` 字符串解析循环模式。
    pub fn from_mpris_loop_status(status: &str) -> Option<Self> {
        match status {
            "None" => Some(Self::Off),
            "Playlist" => Some(Self::All),
            "Track" => Some(Self::One),
            _ => None,
        }
    }
}

/// Apple Music 官方三项独立播控状态（互不排斥，可自由组合并独立持久化）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackControlState {
    /// 随机播放开关。
    pub shuffle: bool,
    /// 循环模式（Off / All / One）。
    pub repeat: RepeatMode,
    /// `∞` 自动播放开关（独立常开/常关）。
    pub autoplay: bool,
}

impl PlaybackControlState {
    pub fn toggle_shuffle(&mut self) -> bool {
        self.shuffle = !self.shuffle;
        self.shuffle
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        self.repeat = self.repeat.next_mode();
        self.repeat
    }

    pub fn toggle_autoplay(&mut self) -> bool {
        self.autoplay = !self.autoplay;
        self.autoplay
    }

    /// 摘要标签，供抽屉副标题展示。
    pub fn summary_label(&self) -> String {
        let mut parts = Vec::with_capacity(3);
        if self.shuffle {
            parts.push("Shuffle");
        }
        match self.repeat {
            RepeatMode::Off => {}
            RepeatMode::All => parts.push("Repeat All"),
            RepeatMode::One => parts.push("Repeat One"),
        }
        if self.autoplay {
            parts.push("∞ Autoplay");
        }
        if parts.is_empty() {
            "Standard".to_string()
        } else {
            parts.join(" · ")
        }
    }
}

/// 待播队列上下文来源（用于在抽屉头部展示 `来自 <歌单/专辑/电台>`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueSource {
    #[default]
    None,
    Playlist(String),
    Album(String),
    LibrarySongs,
    SearchSingle,
    Station {
        id: String,
        name: String,
    },
    Artist(String),
    Chart(String),
}

impl QueueSource {
    /// 返回队列头部来源提示文案；单曲点播或空队列返回 `None`。
    pub fn display_header(&self) -> Option<String> {
        match self {
            Self::Playlist(name) | Self::Album(name) | Self::Artist(name) | Self::Chart(name)
                if !name.trim().is_empty() =>
            {
                Some(format!("来自 {}", name.trim()))
            }
            Self::Station { name, .. } if !name.trim().is_empty() => {
                Some(format!("来自电台 {}", name.trim()))
            }
            Self::Station { .. } => Some("来自电台".to_string()),
            Self::LibrarySongs => Some("来自 资料库歌曲".to_string()),
            Self::None
            | Self::SearchSingle
            | Self::Playlist(_)
            | Self::Album(_)
            | Self::Artist(_)
            | Self::Chart(_) => None,
        }
    }
}

/// 队列条目的来源类型：用户/合集入队 vs `∞` 自动播放预填。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueEntryOrigin {
    #[default]
    Manual,
    Autoplay,
}

/// 队列步进或自然播完后的状态转移决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueAdvance {
    /// 切换或重播队列中指定索引的曲目。
    PlayIndex(usize),
    /// 到达队列末尾且当前控制状态不应续播，停止播放。
    Stop,
    /// `∞` 自动播放开启且非循环模式下到达队尾，需要按种子曲目拉取相关推荐续播。
    NeedAutoplay { seed_track_id: Option<String> },
}

/// 从待播队列移除曲目后的影响结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveQueueOutcome {
    /// 索引越界，未发生变更。
    OutOfBounds,
    /// 移除了非当前正在播放的曲目（`current_index` 已自动保持指向原曲目）。
    RemovedOther,
    /// 移除了当前正在播放的曲目，且队列仍有下一首可无缝接续。
    RemovedCurrentAdvance(usize),
    /// 移除了当前正在播放的曲目，且已无剩余可播位置，应停播。
    RemovedCurrentEmpty,
}

pub(crate) const MAX_PLAYBACK_HISTORY: usize = 50;

/// 维护待播队列、来源标记、三独立播控状态、Fisher-Yates 洗牌序与最近播放历史的通用队列引擎。
#[derive(Debug, Clone)]
pub struct PlaybackQueueEngine<T> {
    queue: Vec<T>,
    origins: Vec<QueueEntryOrigin>,
    source: QueueSource,
    current_index: Option<usize>,
    controls: PlaybackControlState,
    shuffle_order: Vec<usize>,
    shuffle_cursor: Option<usize>,
    history: Vec<T>,
}

impl<T> Default for PlaybackQueueEngine<T>
where
    T: Clone + QueueTrackId,
{
    fn default() -> Self {
        Self::new(PlaybackControlState::default())
    }
}

impl<T> PlaybackQueueEngine<T>
where
    T: Clone + QueueTrackId,
{
    pub fn new(controls: PlaybackControlState) -> Self {
        Self {
            queue: Vec::new(),
            origins: Vec::new(),
            source: QueueSource::None,
            current_index: None,
            controls,
            shuffle_order: Vec::new(),
            shuffle_cursor: None,
            history: Vec::new(),
        }
    }

    pub fn controls(&self) -> PlaybackControlState {
        self.controls
    }

    pub fn source(&self) -> &QueueSource {
        &self.source
    }

    pub fn origin_at(&self, idx: usize) -> QueueEntryOrigin {
        self.origins.get(idx).copied().unwrap_or_default()
    }

    pub fn queue(&self) -> &[T] {
        &self.queue
    }

    pub fn shuffle_order(&self) -> &[usize] {
        &self.shuffle_order
    }

    pub fn history(&self) -> &[T] {
        &self.history
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn current_track(&self) -> Option<&T> {
        self.current_index.and_then(|i| self.queue.get(i))
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// 整体设置三独立播控状态（保持状态一致性，不互相覆盖）。
    pub fn set_controls(&mut self, controls: PlaybackControlState) {
        let shuffle_changed = self.controls.shuffle != controls.shuffle;
        self.controls = controls;
        if shuffle_changed {
            if controls.shuffle {
                self.rebuild_shuffle_order(self.current_index);
            } else {
                self.shuffle_order.clear();
                self.shuffle_cursor = None;
            }
        }
        if !controls.autoplay {
            self.trim_unplayed_autoplay();
        }
    }

    /// 独立切换随机播放开关。
    pub fn set_shuffle(&mut self, enabled: bool) {
        if self.controls.shuffle == enabled {
            return;
        }
        self.controls.shuffle = enabled;
        if enabled {
            self.rebuild_shuffle_order(self.current_index);
        } else {
            self.shuffle_order.clear();
            self.shuffle_cursor = None;
        }
    }

    /// 独立切换循环模式。
    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        self.controls.repeat = repeat;
    }

    /// 独立开关 `∞` 自动播放；关闭时移除尚未播放的自动填充曲目，返回移除数量。
    pub fn set_autoplay(&mut self, enabled: bool) -> usize {
        self.controls.autoplay = enabled;
        if !enabled {
            self.trim_unplayed_autoplay()
        } else {
            0
        }
    }

    /// 使用来源上下文与完整曲目列表替换队列并选中初始播放索引。
    pub fn replace_queue_with_source(
        &mut self,
        tracks: Vec<T>,
        start_index: Option<usize>,
        source: QueueSource,
    ) {
        self.origins = vec![QueueEntryOrigin::Manual; tracks.len()];
        self.queue = tracks;
        self.source = source;
        self.current_index = start_index.filter(|&i| i < self.queue.len());
        if self.controls.shuffle {
            self.rebuild_shuffle_order(self.current_index);
        } else {
            self.shuffle_order.clear();
            self.shuffle_cursor = None;
        }
    }

    /// Restore queue contents, entry origins and the previous shuffled playback order.
    pub fn restore_queue(
        &mut self,
        entries: Vec<(T, QueueEntryOrigin)>,
        current_index: Option<usize>,
        source: QueueSource,
        shuffle_order: Vec<usize>,
    ) {
        let (tracks, origins) = entries.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        self.replace_queue_with_source(tracks, current_index, source);
        self.origins = origins;
        if !self.controls.shuffle || shuffle_order.len() != self.queue.len() {
            return;
        }
        let mut seen = vec![false; self.queue.len()];
        if shuffle_order.iter().all(|&index| {
            seen.get_mut(index)
                .is_some_and(|entry| !std::mem::replace(entry, true))
        }) {
            self.shuffle_cursor = self
                .current_index
                .and_then(|current| shuffle_order.iter().position(|&index| index == current));
            self.shuffle_order = shuffle_order;
        }
    }

    /// 替换队列并保留原有无标签来源（兼容旧调用）。
    pub fn replace_queue(&mut self, tracks: Vec<T>, start_index: Option<usize>) {
        self.replace_queue_with_source(tracks, start_index, QueueSource::None);
    }

    /// 在搜索结果内点播单曲时仅将该单曲入队。
    pub fn replace_single_track(&mut self, track: T, source: QueueSource) {
        self.replace_queue_with_source(vec![track], Some(0), source);
    }

    /// 在队列尾部追加单首手动曲目。
    pub fn push(&mut self, track: T) {
        let new_idx = self.queue.len();
        self.queue.push(track);
        self.origins.push(QueueEntryOrigin::Manual);
        if self.controls.shuffle {
            self.insert_into_shuffle(new_idx);
        }
    }

    /// Place a manual track first in Up Next, keeping the current track unchanged.
    pub fn push_next(&mut self, track: T) {
        let queue_index = self.current_index.map_or(0, |index| index + 1);
        if self.controls.shuffle {
            self.ensure_shuffle_valid();
            for index in &mut self.shuffle_order {
                if *index >= queue_index {
                    *index += 1;
                }
            }
            let next = self.shuffle_cursor.map_or(0, |index| index + 1);
            self.shuffle_order.insert(next, queue_index);
        }
        self.queue.insert(queue_index, track);
        self.origins.insert(queue_index, QueueEntryOrigin::Manual);
    }

    /// 批量追加多首手动曲目（返回实际新增数量）。
    pub fn extend(&mut self, tracks: impl IntoIterator<Item = T>) -> usize {
        let before = self.queue.len();
        self.queue.extend(tracks);
        let after = self.queue.len();
        self.origins.resize(after, QueueEntryOrigin::Manual);
        if self.controls.shuffle && after > before {
            for idx in before..after {
                self.insert_into_shuffle(idx);
            }
        }
        after - before
    }

    /// 批量追加 `∞` 自动播放推荐曲目（标记为 `QueueEntryOrigin::Autoplay`）。
    pub fn extend_autoplay(&mut self, tracks: impl IntoIterator<Item = T>) -> usize {
        let before = self.queue.len();
        self.queue.extend(tracks);
        let after = self.queue.len();
        self.origins.resize(after, QueueEntryOrigin::Autoplay);
        if self.controls.shuffle && after > before {
            for idx in before..after {
                self.insert_into_shuffle(idx);
            }
        }
        after - before
    }

    /// 移除尚未播放到的 `∞` 自动播放曲目（保留当前正在播放条目与历史）。
    pub fn trim_unplayed_autoplay(&mut self) -> usize {
        if self.queue.is_empty() {
            return 0;
        }

        let upcoming_set: Vec<usize> =
            if self.controls.shuffle && self.shuffle_order.len() == self.queue.len() {
                let start = self.shuffle_cursor.map(|c| c + 1).unwrap_or(0);
                self.shuffle_order.get(start..).unwrap_or(&[]).to_vec()
            } else {
                let start = self.current_index.map(|i| i + 1).unwrap_or(0);
                (start..self.queue.len()).collect()
            };

        let mut remove_indices: Vec<usize> = upcoming_set
            .into_iter()
            .filter(|&idx| {
                Some(idx) != self.current_index
                    && self.origins.get(idx).copied() == Some(QueueEntryOrigin::Autoplay)
            })
            .collect();

        if remove_indices.is_empty() {
            return 0;
        }
        remove_indices.sort_unstable();
        remove_indices.dedup();
        let removed_count = remove_indices.len();

        for &idx in remove_indices.iter().rev() {
            self.remove_at(idx);
        }
        removed_count
    }

    /// 若曲目已在队列中则聚焦并返回其索引，否则追加到队尾并聚焦。
    pub fn enqueue_or_focus(&mut self, track: T) -> usize {
        let tid = track.track_id();
        if let Some(pos) = self.queue.iter().position(|t| t.track_id() == tid) {
            self.select_index(pos);
            pos
        } else {
            let idx = self.queue.len();
            self.push(track);
            self.select_index(idx);
            idx
        }
    }

    /// 清空待播队列与来源标题（保留历史记录）。
    pub fn clear(&mut self) {
        self.queue.clear();
        self.origins.clear();
        self.source = QueueSource::None;
        self.current_index = None;
        self.shuffle_order.clear();
        self.shuffle_cursor = None;
    }

    /// 选中队列中的指定索引并同步洗牌游标。
    pub fn select_index(&mut self, idx: usize) -> Option<&T> {
        if idx >= self.queue.len() {
            return None;
        }
        self.current_index = Some(idx);
        if self.controls.shuffle {
            self.ensure_shuffle_valid();
            if let Some(pos) = self.shuffle_order.iter().position(|&q| q == idx) {
                self.shuffle_cursor = Some(pos);
            } else {
                self.rebuild_shuffle_order(Some(idx));
            }
        }
        self.queue.get(idx)
    }

    /// Double-click / activate an entry in Up Next: skip earlier upcoming entries
    /// and jump directly to `idx` while keeping all remaining tracks after `idx` intact.
    pub fn play_queue_index(&mut self, idx: usize) -> Option<&T> {
        self.select_index(idx)
    }

    /// Double-click / activate a track from Playback History: skip the current track
    /// (preserving it in history) and insert `track` at the current playback position
    /// so the remaining Up Next tracks continue seamlessly after `track`.
    pub fn replay_history_track(&mut self, track: T) -> usize {
        if let Some(cur_idx) = self.current_index
            && self
                .queue
                .get(cur_idx)
                .is_some_and(|cur| cur.track_id() == track.track_id())
        {
            return cur_idx;
        }
        let inserted_idx = self.current_index.map_or(0, |index| index + 1);
        self.push_next(track);
        self.select_index(inserted_idx);
        inserted_idx
    }

    /// 将曲目记录到历史列表头部（若历史中已存在同 `track_id` 则置顶去重，最多保留 50 条）。
    pub fn record_history(&mut self, track: T) {
        let id = track.track_id().to_owned();
        self.history.retain(|existing| existing.track_id() != id);
        self.history.insert(0, track);
        self.history.truncate(MAX_PLAYBACK_HISTORY);
    }

    pub fn remove_history_at(&mut self, idx: usize) -> Option<T> {
        if idx < self.history.len() {
            let removed = self.history.remove(idx);
            self.history
                .dedup_by(|next, prev| next.track_id() == prev.track_id());
            Some(removed)
        } else {
            None
        }
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    /// 从待播队列移除指定位置并安全维护 `current_index`、`origins` 与 `shuffle_order`。
    pub fn remove_at(&mut self, idx: usize) -> RemoveQueueOutcome {
        if idx >= self.queue.len() {
            return RemoveQueueOutcome::OutOfBounds;
        }
        self.queue.remove(idx);
        if idx < self.origins.len() {
            self.origins.remove(idx);
        }

        if self.queue.is_empty() {
            self.current_index = None;
            self.shuffle_order.clear();
            self.shuffle_cursor = None;
            self.source = QueueSource::None;
            return RemoveQueueOutcome::RemovedCurrentEmpty;
        }

        let prev_cur = self.current_index;
        let outcome = match prev_cur {
            Some(cur) if cur == idx => {
                if idx < self.queue.len() {
                    self.current_index = Some(idx);
                    RemoveQueueOutcome::RemovedCurrentAdvance(idx)
                } else {
                    self.current_index = None;
                    RemoveQueueOutcome::RemovedCurrentEmpty
                }
            }
            Some(cur) if cur > idx => {
                self.current_index = Some(cur - 1);
                RemoveQueueOutcome::RemovedOther
            }
            _ => RemoveQueueOutcome::RemovedOther,
        };

        if self.controls.shuffle {
            self.update_shuffle_after_remove(idx);
        }

        outcome
    }

    /// Move an upcoming queue entry (manual or autoplay) to `to_idx`.
    /// - Reordering within manual Up Next keeps `Manual`.
    /// - Reordering within autoplay recommendations keeps `Autoplay`.
    /// - Dragging an autoplay entry up into the manual Up Next region promotes it to `Manual`.
    /// - Active/past entries, shuffled playback, and demoting manual tracks into autoplay are rejected.
    pub fn move_at(&mut self, from_idx: usize, to_idx: usize) -> bool {
        self.move_at_inner(from_idx, to_idx, false)
    }

    /// Move an upcoming autoplay entry to `to_idx` and explicitly promote it to `Manual`
    /// (used when dropping an autoplay row onto the autoplay divider or directly below the active track).
    pub fn promote_autoplay_at(&mut self, from_idx: usize, to_idx: usize) -> bool {
        self.move_at_inner(from_idx, to_idx, true)
    }

    fn move_at_inner(&mut self, from_idx: usize, to_idx: usize, force_promote: bool) -> bool {
        if from_idx >= self.queue.len()
            || to_idx >= self.queue.len()
            || self.controls.shuffle
            || self
                .current_index
                .is_some_and(|current| from_idx <= current || to_idx <= current)
        {
            return false;
        }

        let from_origin = self.origins.get(from_idx).copied().unwrap_or_default();
        let min_upcoming = self.current_index.map_or(0, |c| c + 1);
        let first_autoplay = self
            .origins
            .iter()
            .enumerate()
            .skip(min_upcoming)
            .find_map(|(idx, &origin)| (origin == QueueEntryOrigin::Autoplay).then_some(idx));

        let new_origin = match from_origin {
            QueueEntryOrigin::Manual => {
                if force_promote || from_idx == to_idx {
                    return false;
                }
                // Keep manual Up Next entries contiguous ahead of autoplay recommendations.
                if let Some(boundary) = first_autoplay
                    && to_idx >= boundary
                {
                    return false;
                }
                QueueEntryOrigin::Manual
            }
            QueueEntryOrigin::Autoplay => {
                if force_promote {
                    // Promote into the manual zone (must land at or before the autoplay boundary).
                    if let Some(boundary) = first_autoplay
                        && to_idx > boundary
                    {
                        return false;
                    }
                    QueueEntryOrigin::Manual
                } else {
                    if from_idx == to_idx {
                        return false;
                    }
                    if let Some(boundary) = first_autoplay
                        && to_idx < boundary
                    {
                        QueueEntryOrigin::Manual
                    } else {
                        QueueEntryOrigin::Autoplay
                    }
                }
            }
        };

        if from_idx != to_idx {
            let track = self.queue.remove(from_idx);
            self.queue.insert(to_idx, track);
            self.origins.remove(from_idx);
            self.origins.insert(to_idx, new_origin);
        } else if let Some(slot) = self.origins.get_mut(from_idx) {
            *slot = new_origin;
        }
        true
    }

    /// 计算当前位置之后的剩余待播曲目数（尊重 `Shuffle` 游标）。
    pub fn remaining_up_next_count(&self) -> usize {
        if self.queue.is_empty() {
            return 0;
        }
        if self.controls.shuffle && self.shuffle_order.len() == self.queue.len() {
            match self.shuffle_cursor {
                Some(c) => self.shuffle_order.len().saturating_sub(c + 1),
                None => self.shuffle_order.len(),
            }
        } else {
            match self.current_index {
                Some(i) => self.queue.len().saturating_sub(i + 1),
                None => self.queue.len(),
            }
        }
    }

    /// 判断是否需要触发 `∞` 自动播放后台预填（例如搜索单曲开播时剩余为 0，或队列剩余 `<= threshold`）。
    pub fn needs_autoplay_prefill(&self, threshold: usize) -> bool {
        self.controls.autoplay
            && self.controls.repeat == RepeatMode::Off
            && !self.queue.is_empty()
            && self.remaining_up_next_count() <= threshold
    }

    /// 返回 Up Next 列表按实际播放顺序排列的队列索引（当前正在播放 + 后续待播）。
    pub fn ordered_display_indices(&self) -> Vec<usize> {
        if self.queue.is_empty() {
            return Vec::new();
        }
        if self.controls.shuffle && self.shuffle_order.len() == self.queue.len() {
            let start = self.shuffle_cursor.unwrap_or(0);
            self.shuffle_order[start.min(self.shuffle_order.len())..].to_vec()
        } else {
            let start = self.current_index.unwrap_or(0);
            (start..self.queue.len()).collect()
        }
    }

    /// 自然播完当前曲目时的下一首决策（三独立播控正交组合）。
    pub fn advance_on_complete(&mut self) -> QueueAdvance {
        if self.queue.is_empty() {
            return if self.controls.autoplay {
                QueueAdvance::NeedAutoplay {
                    seed_track_id: self.history.first().map(|t| t.track_id().to_string()),
                }
            } else {
                QueueAdvance::Stop
            };
        }

        if self.controls.repeat == RepeatMode::One {
            let idx = self.current_index.unwrap_or(0).min(self.queue.len() - 1);
            self.current_index = Some(idx);
            return QueueAdvance::PlayIndex(idx);
        }

        if self.controls.shuffle {
            return self.advance_shuffle_next(true);
        }

        let next = self.current_index.map(|i| i + 1).unwrap_or(0);
        if next < self.queue.len() {
            self.current_index = Some(next);
            QueueAdvance::PlayIndex(next)
        } else if self.controls.repeat == RepeatMode::All {
            self.current_index = Some(0);
            QueueAdvance::PlayIndex(0)
        } else if self.controls.autoplay {
            QueueAdvance::NeedAutoplay {
                seed_track_id: self.tail_seed_track_id(),
            }
        } else {
            QueueAdvance::Stop
        }
    }

    /// 用户手动点击「下一首」（即使当前处于 `RepeatMode::One` 也切向下一首）。
    pub fn step_next(&mut self) -> QueueAdvance {
        if self.queue.is_empty() {
            return if self.controls.autoplay {
                QueueAdvance::NeedAutoplay {
                    seed_track_id: self.history.first().map(|t| t.track_id().to_string()),
                }
            } else {
                QueueAdvance::Stop
            };
        }

        if self.controls.shuffle {
            return self.advance_shuffle_next(false);
        }

        let next = self.current_index.map(|i| i + 1).unwrap_or(0);
        if next < self.queue.len() {
            self.current_index = Some(next);
            QueueAdvance::PlayIndex(next)
        } else if self.controls.repeat != RepeatMode::Off {
            self.current_index = Some(0);
            QueueAdvance::PlayIndex(0)
        } else if self.controls.autoplay {
            QueueAdvance::NeedAutoplay {
                seed_track_id: self.tail_seed_track_id(),
            }
        } else {
            QueueAdvance::Stop
        }
    }

    /// 用户手动点击「上一首」。
    pub fn step_previous(&mut self) -> QueueAdvance {
        if self.queue.is_empty() {
            return QueueAdvance::Stop;
        }

        if self.controls.shuffle {
            self.ensure_shuffle_valid();
            if self.shuffle_order.is_empty() {
                return QueueAdvance::Stop;
            }
            let prev_cursor = match self.shuffle_cursor {
                Some(c) if c > 0 => c - 1,
                Some(_) if self.controls.repeat != RepeatMode::Off => self.shuffle_order.len() - 1,
                Some(_) | None => 0,
            };
            self.shuffle_cursor = Some(prev_cursor);
            let idx = self.shuffle_order[prev_cursor];
            self.current_index = Some(idx);
            return QueueAdvance::PlayIndex(idx);
        }

        let len = self.queue.len();
        let prev = match self.current_index {
            Some(0) if self.controls.repeat != RepeatMode::Off => len - 1,
            Some(0) => 0,
            Some(i) => i - 1,
            None => 0,
        };
        self.current_index = Some(prev);
        QueueAdvance::PlayIndex(prev)
    }

    /// 预判下一首索引（供 P1 后台预热缓冲；不会改动任何内部游标）。
    pub fn peek_next_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        if self.controls.repeat == RepeatMode::One {
            return self.current_index.or(Some(0));
        }
        if self.controls.shuffle {
            if self.shuffle_order.len() != self.queue.len() {
                return None;
            }
            let next_c = self.shuffle_cursor.map(|c| c + 1).unwrap_or(0);
            if next_c < self.shuffle_order.len() {
                return self.shuffle_order.get(next_c).copied();
            }
            return (self.controls.repeat == RepeatMode::All)
                .then(|| self.shuffle_order.first().copied())
                .flatten();
        }
        let next = self.current_index.map(|i| i + 1).unwrap_or(0);
        if next < self.queue.len() {
            Some(next)
        } else if self.controls.repeat == RepeatMode::All {
            Some(0)
        } else {
            None
        }
    }

    pub fn can_go_next(&self) -> bool {
        if self.queue.is_empty() {
            return self.controls.autoplay && !self.history.is_empty();
        }
        if self.controls.repeat != RepeatMode::Off || self.controls.autoplay {
            return true;
        }
        self.remaining_up_next_count() > 0 || self.current_index.is_none()
    }

    pub fn can_go_previous(&self) -> bool {
        if self.queue.is_empty() {
            return false;
        }
        if self.controls.repeat != RepeatMode::Off {
            return self.queue.len() > 1 || self.current_index.is_some();
        }
        if self.controls.shuffle {
            return self.shuffle_cursor.is_some_and(|c| c > 0);
        }
        self.current_index.is_some_and(|i| i > 0)
    }

    fn tail_seed_track_id(&self) -> Option<String> {
        self.current_track()
            .or_else(|| self.queue.last())
            .or_else(|| self.history.first())
            .map(|t| t.track_id().to_string())
    }

    fn rebuild_shuffle_order(&mut self, anchor_idx: Option<usize>) {
        let len = self.queue.len();
        if len == 0 {
            self.shuffle_order.clear();
            self.shuffle_cursor = None;
            return;
        }
        let mut indices: Vec<usize> = (0..len).collect();
        let mut rng = rand::rng();
        if let Some(anchor) = anchor_idx.filter(|&i| i < len) {
            indices.retain(|&i| i != anchor);
            indices.shuffle(&mut rng);
            self.shuffle_order.clear();
            self.shuffle_order.push(anchor);
            self.shuffle_order.extend(indices);
            self.shuffle_cursor = Some(0);
        } else {
            indices.shuffle(&mut rng);
            self.shuffle_order = indices;
            self.shuffle_cursor = None;
        }
    }

    fn ensure_shuffle_valid(&mut self) {
        if self.shuffle_order.len() != self.queue.len()
            || self.shuffle_order.iter().any(|&i| i >= self.queue.len())
        {
            self.rebuild_shuffle_order(self.current_index);
        }
    }

    fn insert_into_shuffle(&mut self, new_idx: usize) {
        if self.shuffle_order.len() + 1 != self.queue.len() {
            self.rebuild_shuffle_order(self.current_index);
            return;
        }
        self.shuffle_order.push(new_idx);
    }

    fn update_shuffle_after_remove(&mut self, removed_idx: usize) {
        let mut new_order = Vec::with_capacity(self.queue.len());
        let old_cursor = self.shuffle_cursor;
        let mut next_cursor = None;
        for (pos, &val) in self.shuffle_order.iter().enumerate() {
            if val == removed_idx {
                if old_cursor == Some(pos) {
                    next_cursor = Some(new_order.len());
                }
                continue;
            }
            let mapped = if val > removed_idx { val - 1 } else { val };
            if old_cursor == Some(pos) {
                next_cursor = Some(new_order.len());
            }
            new_order.push(mapped);
        }
        if new_order.len() != self.queue.len() {
            self.rebuild_shuffle_order(self.current_index);
            return;
        }
        self.shuffle_order = new_order;
        self.shuffle_cursor = next_cursor
            .map(|c| c.min(self.shuffle_order.len().saturating_sub(1)))
            .or_else(|| {
                self.current_index
                    .and_then(|cur| self.shuffle_order.iter().position(|&v| v == cur))
            });
    }

    fn advance_shuffle_next(&mut self, respect_repeat_off_stop: bool) -> QueueAdvance {
        self.ensure_shuffle_valid();
        if self.shuffle_order.is_empty() {
            return QueueAdvance::Stop;
        }
        let next_cursor = match self.shuffle_cursor {
            Some(c) => c + 1,
            None => 0,
        };
        if next_cursor < self.shuffle_order.len() {
            self.shuffle_cursor = Some(next_cursor);
            let idx = self.shuffle_order[next_cursor];
            self.current_index = Some(idx);
            return QueueAdvance::PlayIndex(idx);
        }

        let wraps = if respect_repeat_off_stop {
            self.controls.repeat == RepeatMode::All
        } else {
            self.controls.repeat != RepeatMode::Off
        };
        if wraps {
            // 新一轮洗牌：当队列长度 > 1 时确保首曲不与刚播完曲目重复
            let last_idx = self.current_index;
            let mut indices: Vec<usize> = (0..self.queue.len()).collect();
            let mut rng = rand::rng();
            indices.shuffle(&mut rng);
            if indices.len() > 1
                && let Some(prev) = last_idx
                && indices[0] == prev
            {
                indices.swap(0, 1);
            }
            self.shuffle_order = indices;
            self.shuffle_cursor = Some(0);
            let idx = self.shuffle_order[0];
            self.current_index = Some(idx);
            QueueAdvance::PlayIndex(idx)
        } else if self.controls.autoplay {
            QueueAdvance::NeedAutoplay {
                seed_track_id: self.tail_seed_track_id(),
            }
        } else {
            QueueAdvance::Stop
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct DummyTrack(String);

    impl QueueTrackId for DummyTrack {
        fn track_id(&self) -> &str {
            &self.0
        }
    }

    fn tracks(ids: &[&str]) -> Vec<DummyTrack> {
        ids.iter().map(|s| DummyTrack((*s).to_string())).collect()
    }

    #[test]
    fn independent_controls_map_mpris_and_cycle_repeat() {
        let mut ctrl = PlaybackControlState::default();
        assert!(!ctrl.shuffle);
        assert_eq!(ctrl.repeat, RepeatMode::Off);
        assert!(!ctrl.autoplay);
        assert_eq!(ctrl.repeat.mpris_loop_status(), "None");

        assert_eq!(ctrl.cycle_repeat(), RepeatMode::All);
        assert_eq!(ctrl.repeat.mpris_loop_status(), "Playlist");

        ctrl.toggle_shuffle();
        ctrl.toggle_autoplay();
        // 三项独立开关绝不互相覆盖
        assert!(ctrl.shuffle);
        assert_eq!(ctrl.repeat, RepeatMode::All);
        assert!(ctrl.autoplay);

        assert_eq!(ctrl.cycle_repeat(), RepeatMode::One);
        assert_eq!(ctrl.repeat.mpris_loop_status(), "Track");
        assert!(ctrl.shuffle);
        assert!(ctrl.autoplay);

        assert_eq!(ctrl.cycle_repeat(), RepeatMode::Off);
        assert_eq!(
            RepeatMode::from_mpris_loop_status("Playlist"),
            Some(RepeatMode::All)
        );
        assert_eq!(
            RepeatMode::from_mpris_loop_status("Track"),
            Some(RepeatMode::One)
        );
        assert_eq!(
            RepeatMode::from_mpris_loop_status("None"),
            Some(RepeatMode::Off)
        );
        assert_eq!(RepeatMode::from_mpris_loop_status("Bad"), None);
    }

    #[test]
    fn play_next_preserves_the_current_track_in_both_queue_orders() {
        for shuffle in [false, true] {
            let mut queue = PlaybackQueueEngine::new(PlaybackControlState {
                shuffle,
                ..Default::default()
            });
            queue.replace_queue(tracks(&["a", "b", "c"]), Some(1));
            queue.push_next(DummyTrack("inserted".into()));
            assert_eq!(queue.current_track().unwrap().track_id(), "b");
            assert_eq!(queue.step_next(), QueueAdvance::PlayIndex(2));
            assert_eq!(queue.current_track().unwrap().track_id(), "inserted");
            assert_eq!(queue.origin_at(2), QueueEntryOrigin::Manual);

            queue.replace_queue(tracks(&["a", "b"]), None);
            queue.push_next(DummyTrack("first".into()));
            assert_eq!(queue.step_next(), QueueAdvance::PlayIndex(0));
            assert_eq!(queue.current_track().unwrap().track_id(), "first");
        }
    }

    #[test]
    fn moving_upcoming_manual_entries_preserves_active_track_and_origin_boundaries() {
        let mut queue = PlaybackQueueEngine::default();
        queue.replace_queue(tracks(&["active", "one", "two", "three"]), Some(0));
        assert!(queue.move_at(3, 1));
        assert_eq!(
            queue
                .queue()
                .iter()
                .map(|track| track.track_id())
                .collect::<Vec<_>>(),
            ["active", "three", "one", "two"]
        );
        assert_eq!(queue.current_index(), Some(0));
        assert_eq!(queue.current_track().unwrap().track_id(), "active");

        queue.extend_autoplay(tracks(&["auto-one", "auto-two"]));
        // Demoting a manual entry into autoplay is still rejected.
        assert!(!queue.move_at(1, 4));
        // Reordering within autoplay succeeds and keeps Autoplay origin.
        assert!(queue.move_at(4, 5));
        assert_eq!(queue.queue()[4].track_id(), "auto-two");
        assert_eq!(queue.queue()[5].track_id(), "auto-one");
        assert_eq!(queue.origin_at(4), QueueEntryOrigin::Autoplay);
        assert_eq!(queue.origin_at(5), QueueEntryOrigin::Autoplay);
        // Dragging an autoplay entry up into manual Up Next promotes it to Manual.
        assert!(queue.move_at(5, 2));
        assert_eq!(queue.queue()[2].track_id(), "auto-one");
        assert_eq!(queue.origin_at(2), QueueEntryOrigin::Manual);
        assert_eq!(queue.origin_at(5), QueueEntryOrigin::Autoplay);
        // Promoting the first remaining autoplay entry in-place into Up Next succeeds.
        assert!(queue.promote_autoplay_at(5, 5));
        assert_eq!(queue.origin_at(5), QueueEntryOrigin::Manual);
        // Manual-to-manual reorder continues to work.
        assert!(queue.move_at(2, 3));
    }

    #[test]
    fn queue_reordering_rejects_active_or_shuffled_positions() {
        let mut queue = PlaybackQueueEngine::default();
        queue.replace_queue(tracks(&["previous", "active", "one", "two"]), Some(1));
        assert!(!queue.move_at(0, 2));
        assert!(!queue.move_at(2, 1));
        assert!(!queue.move_at(2, 9));

        queue.set_shuffle(true);
        assert!(!queue.move_at(2, 3));
    }

    #[test]
    fn sequential_repeat_all_repeat_one_and_autoplay_advance_correctly() {
        let mut eng = PlaybackQueueEngine::new(PlaybackControlState::default());
        eng.replace_queue_with_source(
            tracks(&["a", "b"]),
            Some(0),
            QueueSource::Album("Test Album".to_string()),
        );
        assert_eq!(
            eng.source().display_header().as_deref(),
            Some("来自 Test Album")
        );
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(1));
        assert_eq!(eng.advance_on_complete(), QueueAdvance::Stop);

        eng.set_repeat(RepeatMode::All);
        eng.select_index(1);
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(0));
        assert_eq!(eng.step_previous(), QueueAdvance::PlayIndex(1));

        eng.set_repeat(RepeatMode::One);
        eng.select_index(1);
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(1));
        assert_eq!(eng.step_next(), QueueAdvance::PlayIndex(0));

        eng.set_repeat(RepeatMode::Off);
        eng.set_autoplay(true);
        eng.select_index(1);
        assert!(eng.needs_autoplay_prefill(3));
        assert_eq!(
            eng.advance_on_complete(),
            QueueAdvance::NeedAutoplay {
                seed_track_id: Some("b".to_string())
            }
        );
    }

    #[test]
    fn shuffle_and_repeat_all_and_autoplay_trim_work_independently() {
        let mut eng = PlaybackQueueEngine::new(PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::All,
            autoplay: true,
        });
        eng.replace_queue_with_source(
            tracks(&["a", "b", "c", "d"]),
            Some(2),
            QueueSource::Playlist("Favorites".to_string()),
        );
        assert_eq!(
            eng.source().display_header().as_deref(),
            Some("来自 Favorites")
        );
        assert_eq!(eng.current_index(), Some(2));
        assert_eq!(eng.ordered_display_indices().len(), 4);
        assert_eq!(eng.ordered_display_indices()[0], 2);

        // Repeat != Off 时不自动触发推荐拉取，防止无限追加与循环冲突
        assert!(!eng.needs_autoplay_prefill(3));

        let mut seen = vec![2];
        for _ in 0..3 {
            match eng.step_next() {
                QueueAdvance::PlayIndex(idx) => seen.push(idx),
                other => panic!("expected PlayIndex, got {other:?}"),
            }
        }
        let last_round1 = *seen.last().unwrap();
        seen.sort();
        assert_eq!(seen, vec![0, 1, 2, 3]);

        // Repeat All 开启下，下一轮洗牌首曲不得与上轮最后一首直接撞车
        let QueueAdvance::PlayIndex(next_round) = eng.step_next() else {
            panic!("expected PlayIndex");
        };
        assert_ne!(next_round, last_round1);

        // 关闭 Repeat 后，追加自动播放曲目并在关闭 ∞ 时安全裁剪未播部分
        eng.set_repeat(RepeatMode::Off);
        let added = eng.extend_autoplay(tracks(&["ap1", "ap2"]));
        assert_eq!(added, 2);
        assert_eq!(eng.len(), 6);
        assert_eq!(eng.origin_at(4), QueueEntryOrigin::Autoplay);

        let trimmed = eng.set_autoplay(false);
        assert_eq!(trimmed, 2);
        assert_eq!(eng.len(), 4);
    }

    #[test]
    fn restore_preserves_current_entry_and_shuffled_up_next() {
        let mut queue = PlaybackQueueEngine::new(PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::Off,
            autoplay: true,
        });
        let entries = vec![
            (DummyTrack("a".into()), QueueEntryOrigin::Manual),
            (DummyTrack("b".into()), QueueEntryOrigin::Autoplay),
            (DummyTrack("c".into()), QueueEntryOrigin::Manual),
        ];
        queue.restore_queue(
            entries.clone(),
            Some(2),
            QueueSource::Album("Album".into()),
            vec![0, 2, 1],
        );
        assert_eq!(queue.current_track().unwrap().track_id(), "c");
        assert_eq!(queue.origin_at(1), QueueEntryOrigin::Autoplay);
        assert_eq!(queue.ordered_display_indices(), vec![2, 1]);
        assert_eq!(queue.step_next(), QueueAdvance::PlayIndex(1));

        queue.restore_queue(entries, Some(2), QueueSource::None, vec![0, 0, 2]);
        let mut order = queue.shuffle_order().to_vec();
        order.sort_unstable();
        assert_eq!(order, vec![0, 1, 2]);
        assert_eq!(queue.current_index(), Some(2));
    }

    #[test]
    fn search_single_track_and_queue_removal_and_history_maintain_consistency() {
        let mut eng = PlaybackQueueEngine::new(PlaybackControlState {
            shuffle: false,
            repeat: RepeatMode::Off,
            autoplay: true,
        });
        eng.replace_single_track(DummyTrack("s1".to_string()), QueueSource::SearchSingle);
        assert_eq!(eng.len(), 1);
        assert_eq!(eng.source().display_header(), None);
        assert!(eng.needs_autoplay_prefill(3));

        eng.replace_queue(tracks(&["a", "b", "c"]), Some(1));
        assert_eq!(eng.ordered_display_indices(), vec![1, 2]);
        assert_eq!(eng.remove_at(0), RemoveQueueOutcome::RemovedOther);
        assert_eq!(eng.current_index(), Some(0));
        assert_eq!(eng.current_track().unwrap().track_id(), "b");

        assert_eq!(
            eng.remove_at(0),
            RemoveQueueOutcome::RemovedCurrentAdvance(0)
        );
        assert_eq!(eng.current_track().unwrap().track_id(), "c");

        assert_eq!(eng.remove_at(0), RemoveQueueOutcome::RemovedCurrentEmpty);
        assert!(eng.is_empty());

        for i in 0..210 {
            let id = format!("t{}", i / 2);
            eng.record_history(DummyTrack(id));
        }
        assert_eq!(eng.history().len(), MAX_PLAYBACK_HISTORY);
        assert_eq!(eng.history()[0].track_id(), "t104");
        assert!(eng.remove_history_at(0).is_some());
        assert_eq!(eng.history()[0].track_id(), "t103");
        eng.clear_history();
        assert!(eng.history().is_empty());

        for id in ["a", "b", "c", "a"] {
            eng.record_history(DummyTrack(id.into()));
        }
        assert_eq!(eng.history().len(), 3);
        assert_eq!(eng.history()[0].track_id(), "a");
        assert_eq!(eng.history()[1].track_id(), "c");
        assert_eq!(eng.history()[2].track_id(), "b");
        assert_eq!(eng.remove_history_at(1).unwrap().track_id(), "c");
        assert_eq!(eng.history().len(), 2);
        assert_eq!(eng.history()[0].track_id(), "a");
        assert_eq!(eng.history()[1].track_id(), "b");
    }

    #[test]
    fn queue_source_display_header_and_serde_cover_phase_c_variants() {
        let station = QueueSource::Station {
            id: "ra.686227433".to_string(),
            name: "Pop Radio".to_string(),
        };
        assert_eq!(
            station.display_header().as_deref(),
            Some("来自电台 Pop Radio")
        );
        let empty_station = QueueSource::Station {
            id: "ra.1".to_string(),
            name: "   ".to_string(),
        };
        assert_eq!(empty_station.display_header().as_deref(), Some("来自电台"));

        let artist = QueueSource::Artist("Artist One".to_string());
        assert_eq!(artist.display_header().as_deref(), Some("来自 Artist One"));
        assert_eq!(QueueSource::Artist(" ".to_string()).display_header(), None);

        let chart = QueueSource::Chart("Top 100".to_string());
        assert_eq!(chart.display_header().as_deref(), Some("来自 Top 100"));
        assert_eq!(QueueSource::Chart(String::new()).display_header(), None);

        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Wrapper {
            source: QueueSource,
        }
        let wrapped = Wrapper {
            source: station.clone(),
        };
        let encoded = toml::to_string(&wrapped).expect("serialize QueueSource");
        let decoded: Wrapper = toml::from_str(&encoded).expect("deserialize QueueSource");
        assert_eq!(decoded.source, station);
    }

    #[test]
    fn shuffle_and_repeat_all_or_one_coexist_orthogonally() {
        let mut eng = PlaybackQueueEngine::new(PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::One,
            autoplay: false,
        });
        eng.replace_queue(tracks(&["t1", "t2", "t3"]), Some(1));
        assert!(eng.controls().shuffle);
        assert_eq!(eng.controls().repeat, RepeatMode::One);
        assert_eq!(eng.controls().repeat.mpris_loop_status(), "Track");

        // RepeatMode::One + Shuffle: natural completion stays on current track
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(1));
        // Manual step_next still advances along the shuffled order
        let QueueAdvance::PlayIndex(next_idx) = eng.step_next() else {
            panic!("expected PlayIndex");
        };
        assert_ne!(next_idx, 1);

        // Switching to RepeatMode::All preserves shuffle == true
        eng.set_repeat(RepeatMode::All);
        assert!(eng.controls().shuffle);
        assert_eq!(eng.controls().repeat, RepeatMode::All);
        assert_eq!(eng.controls().repeat.mpris_loop_status(), "Playlist");
    }

    #[test]
    fn play_queue_index_skips_preceding_and_keeps_following_in_sequential_and_shuffle() {
        // Sequential mode with manual + autoplay tracks
        let mut eng = PlaybackQueueEngine::new(PlaybackControlState {
            shuffle: false,
            repeat: RepeatMode::Off,
            autoplay: true,
        });
        eng.replace_queue(tracks(&["a", "b", "c"]), Some(0));
        eng.extend_autoplay(tracks(&["ap1", "ap2"]));
        assert_eq!(eng.ordered_display_indices(), vec![0, 1, 2, 3, 4]);

        let picked = eng.play_queue_index(2).expect("valid queue index");
        assert_eq!(picked.track_id(), "c");
        assert_eq!(eng.current_index(), Some(2));
        // "a" and "b" are skipped; "c", "ap1", "ap2" stay in order with autoplay origins preserved
        assert_eq!(eng.ordered_display_indices(), vec![2, 3, 4]);
        assert_eq!(eng.origin_at(3), QueueEntryOrigin::Autoplay);
        assert_eq!(eng.origin_at(4), QueueEntryOrigin::Autoplay);
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(3));
        assert_eq!(eng.current_track().unwrap().track_id(), "ap1");
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(4));
        assert_eq!(eng.current_track().unwrap().track_id(), "ap2");
        assert_eq!(eng.play_queue_index(99), None);

        // Shuffle mode: jumping to an upcoming shuffled track syncs shuffle_cursor and preserves tail
        let mut shuf = PlaybackQueueEngine::new(PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::Off,
            autoplay: true,
        });
        shuf.restore_queue(
            vec![
                (DummyTrack("a".into()), QueueEntryOrigin::Manual),
                (DummyTrack("b".into()), QueueEntryOrigin::Manual),
                (DummyTrack("c".into()), QueueEntryOrigin::Manual),
                (DummyTrack("ap1".into()), QueueEntryOrigin::Autoplay),
            ],
            Some(0),
            QueueSource::Playlist("Mix".into()),
            vec![0, 2, 1, 3],
        );
        assert_eq!(shuf.ordered_display_indices(), vec![0, 2, 1, 3]);
        assert_eq!(shuf.play_queue_index(1).unwrap().track_id(), "b");
        assert_eq!(shuf.current_index(), Some(1));
        assert_eq!(shuf.ordered_display_indices(), vec![1, 3]);
        assert_eq!(shuf.step_next(), QueueAdvance::PlayIndex(3));
        assert_eq!(shuf.current_track().unwrap().track_id(), "ap1");
    }

    #[test]
    fn replay_history_track_inserts_at_current_and_preserves_up_next_tail() {
        // Sequential mode: playing "b" with ["c", "d"] up next; replay "h" skips "b" and keeps ["c", "d"]
        let mut eng = PlaybackQueueEngine::new(PlaybackControlState::default());
        eng.replace_queue(tracks(&["a", "b", "c", "d"]), Some(1));
        eng.record_history(DummyTrack("a".into()));
        eng.record_history(DummyTrack("b".into()));

        let idx = eng.replay_history_track(DummyTrack("h".into()));
        assert_eq!(eng.current_index(), Some(idx));
        assert_eq!(eng.current_track().unwrap().track_id(), "h");
        let upcoming_ids: Vec<&str> = eng
            .ordered_display_indices()
            .into_iter()
            .map(|i| eng.queue()[i].track_id())
            .collect();
        assert_eq!(upcoming_ids, vec!["h", "c", "d"]);
        // Old current track "b" remains in history
        assert_eq!(eng.history()[0].track_id(), "b");
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(idx + 1));
        assert_eq!(eng.current_track().unwrap().track_id(), "c");
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(idx + 2));
        assert_eq!(eng.current_track().unwrap().track_id(), "d");

        // Replaying the already-current track does not duplicate it
        eng.replay_history_track(DummyTrack("d".into()));
        assert_eq!(eng.ordered_display_indices().len(), 1);

        // Shuffle mode: preserves exact remaining shuffled order after replayed history track
        let mut shuf = PlaybackQueueEngine::new(PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::Off,
            autoplay: false,
        });
        shuf.restore_queue(
            vec![
                (DummyTrack("a".into()), QueueEntryOrigin::Manual),
                (DummyTrack("b".into()), QueueEntryOrigin::Manual),
                (DummyTrack("c".into()), QueueEntryOrigin::Manual),
                (DummyTrack("d".into()), QueueEntryOrigin::Manual),
            ],
            Some(1),
            QueueSource::Album("Album".into()),
            vec![1, 3, 0, 2],
        );
        shuf.replay_history_track(DummyTrack("h".into()));
        let shuf_upcoming: Vec<&str> = shuf
            .ordered_display_indices()
            .into_iter()
            .map(|i| shuf.queue()[i].track_id())
            .collect();
        assert_eq!(shuf_upcoming, vec!["h", "d", "a", "c"]);
        assert_eq!(shuf.current_track().unwrap().track_id(), "h");
        let QueueAdvance::PlayIndex(next_i) = shuf.step_next() else {
            panic!("expected PlayIndex");
        };
        assert_eq!(shuf.queue()[next_i].track_id(), "d");

        // Empty queue boundary case (normal + shuffle)
        for shuffle in [false, true] {
            let mut empty = PlaybackQueueEngine::new(PlaybackControlState {
                shuffle,
                ..Default::default()
            });
            let idx = empty.replay_history_track(DummyTrack("h".into()));
            assert_eq!(idx, 0);
            assert_eq!(empty.current_index(), Some(0));
            assert_eq!(empty.current_track().unwrap().track_id(), "h");
            assert_eq!(empty.ordered_display_indices(), vec![0]);
        }
    }
}
