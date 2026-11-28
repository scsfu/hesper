//! 播放模式（顺序/列表循环/单曲循环/随机/∞ 自动播放）与待播队列/历史记录状态机。

use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};

/// 用于通用队列引擎去重与匹配曲目的最小接口。
pub trait QueueTrackId {
    fn track_id(&self) -> &str;
}

/// 播放器队列模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackMode {
    /// 顺序播放（播完队尾停止）。
    #[default]
    Sequential,
    /// 列表循环。
    RepeatAll,
    /// 单曲循环。
    RepeatOne,
    /// 随机播放。
    Shuffle,
    /// `∞` 自动播放（到达队尾自动拉取相关推荐/电台曲目续播）。
    Autoplay,
}

impl PlaybackMode {
    /// 在 5 种播放模式间循环切换：`Sequential -> RepeatAll -> RepeatOne -> Shuffle -> Autoplay -> Sequential`。
    pub fn next_mode(self) -> Self {
        match self {
            Self::Sequential => Self::RepeatAll,
            Self::RepeatAll => Self::RepeatOne,
            Self::RepeatOne => Self::Shuffle,
            Self::Shuffle => Self::Autoplay,
            Self::Autoplay => Self::Sequential,
        }
    }

    /// 供 UI 显示的模式名称。
    pub fn display_label(self) -> &'static str {
        match self {
            Self::Sequential => "Sequential",
            Self::RepeatAll => "Repeat All",
            Self::RepeatOne => "Repeat One",
            Self::Shuffle => "Shuffle",
            Self::Autoplay => "∞ Autoplay",
        }
    }

    /// 映射至 MPRIS2 `org.mpris.MediaPlayer2.Player.LoopStatus`。
    pub fn mpris_loop_status(self) -> &'static str {
        match self {
            Self::RepeatAll => "Playlist",
            Self::RepeatOne => "Track",
            Self::Sequential | Self::Shuffle | Self::Autoplay => "None",
        }
    }

    /// 映射至 MPRIS2 `org.mpris.MediaPlayer2.Player.Shuffle`。
    pub fn mpris_shuffle(self) -> bool {
        matches!(self, Self::Shuffle)
    }

    /// 根据外部 MPRIS2 `LoopStatus` 属性写入推导新的播放模式。
    pub fn from_mpris_loop_status(current: Self, status: &str) -> Self {
        match status {
            "Playlist" => Self::RepeatAll,
            "Track" => Self::RepeatOne,
            "None" => match current {
                Self::RepeatAll | Self::RepeatOne => Self::Sequential,
                other => other,
            },
            _ => current,
        }
    }

    /// 根据外部 MPRIS2 `Shuffle` 属性写入推导新的播放模式。
    pub fn from_mpris_shuffle(current: Self, shuffle: bool) -> Self {
        if shuffle {
            Self::Shuffle
        } else if current == Self::Shuffle {
            Self::Sequential
        } else {
            current
        }
    }
}

/// 队列步进或自然播完后的状态转移决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueAdvance {
    /// 切换或重播队列中指定索引的曲目。
    PlayIndex(usize),
    /// 到达队列末尾且当前模式不应续播，停止播放。
    Stop,
    /// `Autoplay` 模式下到达队尾，需要按种子曲目拉取相关推荐续播。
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

const DEFAULT_MAX_HISTORY: usize = 200;

/// 维护待播队列、播放模式、Fisher-Yates 洗牌序与最近播放历史的通用队列引擎。
#[derive(Debug, Clone)]
pub struct PlaybackQueueEngine<T> {
    queue: Vec<T>,
    current_index: Option<usize>,
    mode: PlaybackMode,
    shuffle_order: Vec<usize>,
    shuffle_cursor: Option<usize>,
    history: Vec<T>,
    max_history: usize,
}

impl<T> Default for PlaybackQueueEngine<T>
where
    T: Clone + QueueTrackId,
{
    fn default() -> Self {
        Self::new(PlaybackMode::default())
    }
}

impl<T> PlaybackQueueEngine<T>
where
    T: Clone + QueueTrackId,
{
    pub fn new(mode: PlaybackMode) -> Self {
        Self {
            queue: Vec::new(),
            current_index: None,
            mode,
            shuffle_order: Vec::new(),
            shuffle_cursor: None,
            history: Vec::new(),
            max_history: DEFAULT_MAX_HISTORY,
        }
    }

    pub fn mode(&self) -> PlaybackMode {
        self.mode
    }

    pub fn queue(&self) -> &[T] {
        &self.queue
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

    /// 切换播放模式；切入 `Shuffle` 时基于当前曲目构建 Fisher-Yates 洗牌序。
    pub fn set_mode(&mut self, mode: PlaybackMode) {
        self.mode = mode;
        if mode == PlaybackMode::Shuffle {
            self.rebuild_shuffle_order(self.current_index);
        }
    }

    /// 替换整条待播队列并选中初始播放索引。
    pub fn replace_queue(&mut self, tracks: Vec<T>, start_index: Option<usize>) {
        self.queue = tracks;
        self.current_index = start_index.filter(|&i| i < self.queue.len());
        if self.mode == PlaybackMode::Shuffle {
            self.rebuild_shuffle_order(self.current_index);
        } else {
            self.shuffle_order.clear();
            self.shuffle_cursor = None;
        }
    }

    /// 在队列尾部追加单首曲目。
    pub fn push(&mut self, track: T) {
        let new_idx = self.queue.len();
        self.queue.push(track);
        if self.mode == PlaybackMode::Shuffle {
            self.insert_into_shuffle(new_idx);
        }
    }

    /// 批量追加多首曲目（返回实际新增数量）。
    pub fn extend(&mut self, tracks: impl IntoIterator<Item = T>) -> usize {
        let before = self.queue.len();
        self.queue.extend(tracks);
        let after = self.queue.len();
        if self.mode == PlaybackMode::Shuffle && after > before {
            for idx in before..after {
                self.insert_into_shuffle(idx);
            }
        }
        after - before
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

    /// 清空待播队列（保留历史记录）。
    pub fn clear(&mut self) {
        self.queue.clear();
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
        if self.mode == PlaybackMode::Shuffle {
            if let Some(pos) = self.shuffle_order.iter().position(|&q| q == idx) {
                self.shuffle_cursor = Some(pos);
            } else {
                self.rebuild_shuffle_order(Some(idx));
            }
        }
        self.queue.get(idx)
    }

    /// 将曲目记录到历史列表头部（若队头已是同 `track_id` 则跳过连续重复，最多保留 200 条）。
    pub fn record_history(&mut self, track: T) {
        if self
            .history
            .first()
            .is_some_and(|head| head.track_id() == track.track_id())
        {
            return;
        }
        self.history.insert(0, track);
        if self.history.len() > self.max_history {
            self.history.truncate(self.max_history);
        }
    }

    pub fn remove_history_at(&mut self, idx: usize) -> Option<T> {
        if idx < self.history.len() {
            Some(self.history.remove(idx))
        } else {
            None
        }
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    /// 从待播队列移除指定位置并安全维护 `current_index` 与 `shuffle_order`。
    pub fn remove_at(&mut self, idx: usize) -> RemoveQueueOutcome {
        if idx >= self.queue.len() {
            return RemoveQueueOutcome::OutOfBounds;
        }
        self.queue.remove(idx);

        if self.queue.is_empty() {
            self.current_index = None;
            self.shuffle_order.clear();
            self.shuffle_cursor = None;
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

        if self.mode == PlaybackMode::Shuffle {
            self.update_shuffle_after_remove(idx);
        }

        outcome
    }

    /// 自然播完当前曲目时的下一首决策（遵守单曲循环、列表循环、随机与 `∞` 自动播放）。
    pub fn advance_on_complete(&mut self) -> QueueAdvance {
        if self.queue.is_empty() {
            return if self.mode == PlaybackMode::Autoplay {
                QueueAdvance::NeedAutoplay {
                    seed_track_id: self.history.first().map(|t| t.track_id().to_string()),
                }
            } else {
                QueueAdvance::Stop
            };
        }

        match self.mode {
            PlaybackMode::RepeatOne => {
                let idx = self.current_index.unwrap_or(0).min(self.queue.len() - 1);
                self.current_index = Some(idx);
                QueueAdvance::PlayIndex(idx)
            }
            PlaybackMode::Sequential => {
                let next = self.current_index.map(|i| i + 1).unwrap_or(0);
                if next < self.queue.len() {
                    self.current_index = Some(next);
                    QueueAdvance::PlayIndex(next)
                } else {
                    QueueAdvance::Stop
                }
            }
            PlaybackMode::RepeatAll => {
                let next = self
                    .current_index
                    .map(|i| (i + 1) % self.queue.len())
                    .unwrap_or(0);
                self.current_index = Some(next);
                QueueAdvance::PlayIndex(next)
            }
            PlaybackMode::Shuffle => self.advance_shuffle_next(),
            PlaybackMode::Autoplay => {
                let next = self.current_index.map(|i| i + 1).unwrap_or(0);
                if next < self.queue.len() {
                    self.current_index = Some(next);
                    QueueAdvance::PlayIndex(next)
                } else {
                    let seed = self
                        .current_track()
                        .or_else(|| self.queue.last())
                        .or_else(|| self.history.first())
                        .map(|t| t.track_id().to_string());
                    QueueAdvance::NeedAutoplay {
                        seed_track_id: seed,
                    }
                }
            }
        }
    }

    /// 用户手动点击「下一首」（即使当前处于 `RepeatOne` 也切向下一首）。
    pub fn step_next(&mut self) -> QueueAdvance {
        if self.queue.is_empty() {
            return if self.mode == PlaybackMode::Autoplay {
                QueueAdvance::NeedAutoplay {
                    seed_track_id: self.history.first().map(|t| t.track_id().to_string()),
                }
            } else {
                QueueAdvance::Stop
            };
        }

        match self.mode {
            PlaybackMode::Shuffle => self.advance_shuffle_next(),
            PlaybackMode::RepeatAll | PlaybackMode::RepeatOne => {
                let next = self
                    .current_index
                    .map(|i| (i + 1) % self.queue.len())
                    .unwrap_or(0);
                self.current_index = Some(next);
                QueueAdvance::PlayIndex(next)
            }
            PlaybackMode::Sequential => {
                let next = self.current_index.map(|i| i + 1).unwrap_or(0);
                if next < self.queue.len() {
                    self.current_index = Some(next);
                    QueueAdvance::PlayIndex(next)
                } else {
                    QueueAdvance::Stop
                }
            }
            PlaybackMode::Autoplay => {
                let next = self.current_index.map(|i| i + 1).unwrap_or(0);
                if next < self.queue.len() {
                    self.current_index = Some(next);
                    QueueAdvance::PlayIndex(next)
                } else {
                    let seed = self
                        .current_track()
                        .or_else(|| self.queue.last())
                        .or_else(|| self.history.first())
                        .map(|t| t.track_id().to_string());
                    QueueAdvance::NeedAutoplay {
                        seed_track_id: seed,
                    }
                }
            }
        }
    }

    /// 用户手动点击「上一首」。
    pub fn step_previous(&mut self) -> QueueAdvance {
        if self.queue.is_empty() {
            return QueueAdvance::Stop;
        }

        match self.mode {
            PlaybackMode::Shuffle => {
                self.ensure_shuffle_valid();
                if self.shuffle_order.is_empty() {
                    return QueueAdvance::Stop;
                }
                let prev_cursor = match self.shuffle_cursor {
                    Some(c) if c > 0 => c - 1,
                    Some(_) => self.shuffle_order.len() - 1,
                    None => 0,
                };
                self.shuffle_cursor = Some(prev_cursor);
                let idx = self.shuffle_order[prev_cursor];
                self.current_index = Some(idx);
                QueueAdvance::PlayIndex(idx)
            }
            PlaybackMode::RepeatAll | PlaybackMode::RepeatOne => {
                let len = self.queue.len();
                let prev = match self.current_index {
                    Some(0) => len - 1,
                    Some(i) => i - 1,
                    None => 0,
                };
                self.current_index = Some(prev);
                QueueAdvance::PlayIndex(prev)
            }
            PlaybackMode::Sequential | PlaybackMode::Autoplay => {
                let prev = self.current_index.map(|i| i.saturating_sub(1)).unwrap_or(0);
                self.current_index = Some(prev);
                QueueAdvance::PlayIndex(prev)
            }
        }
    }

    /// 预判下一首索引（供 P1 后台预热缓冲；不会改动任何内部游标）。
    pub fn peek_next_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        match self.mode {
            PlaybackMode::RepeatOne => self.current_index.or(Some(0)),
            PlaybackMode::Sequential | PlaybackMode::Autoplay => {
                let next = self.current_index.map(|i| i + 1).unwrap_or(0);
                (next < self.queue.len()).then_some(next)
            }
            PlaybackMode::RepeatAll => self
                .current_index
                .map(|i| (i + 1) % self.queue.len())
                .or(Some(0)),
            PlaybackMode::Shuffle => {
                if self.shuffle_order.len() != self.queue.len() {
                    return None;
                }
                let next_c = self.shuffle_cursor.map(|c| c + 1).unwrap_or(0);
                self.shuffle_order.get(next_c).copied()
            }
        }
    }

    pub fn can_go_next(&self) -> bool {
        if self.queue.is_empty() {
            return false;
        }
        match self.mode {
            PlaybackMode::Sequential => self
                .current_index
                .map(|i| i + 1 < self.queue.len())
                .unwrap_or(true),
            PlaybackMode::RepeatAll
            | PlaybackMode::RepeatOne
            | PlaybackMode::Shuffle
            | PlaybackMode::Autoplay => true,
        }
    }

    pub fn can_go_previous(&self) -> bool {
        if self.queue.is_empty() {
            return false;
        }
        match self.mode {
            PlaybackMode::Sequential | PlaybackMode::Autoplay => {
                self.current_index.is_some_and(|i| i > 0)
            }
            PlaybackMode::RepeatAll | PlaybackMode::RepeatOne | PlaybackMode::Shuffle => {
                self.queue.len() > 1 || self.current_index.is_some()
            }
        }
    }

    /// 当处于 `∞` 自动播放且当前位于最后一首时返回 `true`，提示后台静默提前拉取推荐。
    pub fn is_at_tail_for_autoplay(&self) -> bool {
        self.mode == PlaybackMode::Autoplay
            && !self.queue.is_empty()
            && self.current_index == Some(self.queue.len() - 1)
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

    fn advance_shuffle_next(&mut self) -> QueueAdvance {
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
            QueueAdvance::PlayIndex(idx)
        } else {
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
    fn cycles_five_modes_and_maps_mpris() {
        let mut m = PlaybackMode::Sequential;
        assert_eq!(m.mpris_loop_status(), "None");
        assert!(!m.mpris_shuffle());

        m = m.next_mode();
        assert_eq!(m, PlaybackMode::RepeatAll);
        assert_eq!(m.mpris_loop_status(), "Playlist");

        m = m.next_mode();
        assert_eq!(m, PlaybackMode::RepeatOne);
        assert_eq!(m.mpris_loop_status(), "Track");

        m = m.next_mode();
        assert_eq!(m, PlaybackMode::Shuffle);
        assert_eq!(m.mpris_loop_status(), "None");
        assert!(m.mpris_shuffle());

        m = m.next_mode();
        assert_eq!(m, PlaybackMode::Autoplay);
        assert_eq!(m.mpris_loop_status(), "None");
        assert!(!m.mpris_shuffle());

        assert_eq!(m.next_mode(), PlaybackMode::Sequential);

        assert_eq!(
            PlaybackMode::from_mpris_loop_status(PlaybackMode::Sequential, "Track"),
            PlaybackMode::RepeatOne
        );
        assert_eq!(
            PlaybackMode::from_mpris_loop_status(PlaybackMode::RepeatOne, "None"),
            PlaybackMode::Sequential
        );
        assert_eq!(
            PlaybackMode::from_mpris_shuffle(PlaybackMode::Autoplay, true),
            PlaybackMode::Shuffle
        );
        assert_eq!(
            PlaybackMode::from_mpris_shuffle(PlaybackMode::Shuffle, false),
            PlaybackMode::Sequential
        );
    }

    #[test]
    fn sequential_repeat_all_repeat_one_and_autoplay_advance_correctly() {
        let mut eng = PlaybackQueueEngine::new(PlaybackMode::Sequential);
        eng.replace_queue(tracks(&["a", "b"]), Some(0));
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(1));
        assert_eq!(eng.advance_on_complete(), QueueAdvance::Stop);

        eng.set_mode(PlaybackMode::RepeatAll);
        eng.select_index(1);
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(0));
        assert_eq!(eng.step_previous(), QueueAdvance::PlayIndex(1));

        eng.set_mode(PlaybackMode::RepeatOne);
        eng.select_index(1);
        assert_eq!(eng.advance_on_complete(), QueueAdvance::PlayIndex(1));
        assert_eq!(eng.step_next(), QueueAdvance::PlayIndex(0));

        eng.set_mode(PlaybackMode::Autoplay);
        eng.select_index(1);
        assert!(eng.is_at_tail_for_autoplay());
        assert_eq!(
            eng.advance_on_complete(),
            QueueAdvance::NeedAutoplay {
                seed_track_id: Some("b".to_string())
            }
        );
    }

    #[test]
    fn shuffle_keeps_anchor_avoids_immediate_repeat_and_steps_back() {
        let mut eng = PlaybackQueueEngine::new(PlaybackMode::Sequential);
        eng.replace_queue(tracks(&["a", "b", "c", "d"]), Some(2));
        eng.set_mode(PlaybackMode::Shuffle);
        assert_eq!(eng.current_index(), Some(2));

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

        // 下一轮洗牌首曲不得与上轮最后一首直接撞车
        let QueueAdvance::PlayIndex(next_round) = eng.step_next() else {
            panic!("expected PlayIndex");
        };
        assert_ne!(next_round, last_round1);

        // 回退再前进可往返
        let back = eng.step_previous();
        assert!(matches!(back, QueueAdvance::PlayIndex(_)));
    }

    #[test]
    fn removing_items_and_recording_history_maintain_consistency() {
        let mut eng = PlaybackQueueEngine::new(PlaybackMode::Sequential);
        eng.replace_queue(tracks(&["a", "b", "c"]), Some(1));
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
        assert_eq!(eng.history().len(), 105);
        assert_eq!(eng.history()[0].track_id(), "t104");
        assert!(eng.remove_history_at(0).is_some());
        assert_eq!(eng.history()[0].track_id(), "t103");
        eng.clear_history();
        assert!(eng.history().is_empty());
    }
}
