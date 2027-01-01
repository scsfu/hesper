//! 播放进度条拖拽防抖状态机与 GTK4 `GtkScale` 绑定辅助。
//!
//! 设计目标：
//! 1. 指针拖拽过程中仅更新本地预览时间戳与滑块位置，绝不连发 `UiAction::SeekMs`。
//! 2. 仅在松手（pointer release / touch end）或键盘/非拖拽跳转防抖收敛后发出一次 `UiAction::SeekMs`。
//! 3. 拖拽期间及松手后短暂收敛窗口内忽略后台旧时钟刷新，防止滑块被拉回旧位置；真实时钟追上或超时后平滑恢复跟踪。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use am_core::clock::MAX_EXTRAPOLATION_DELTA_NS;
use am_core::{AudioClockReader, AudioClockSnapshot};
use gtk4 as gtk;
use gtk4::{gdk, glib, prelude::*};

use crate::player_bar::format_duration_ms;

/// 配合 `GdkFrameClock` 实现 240Hz 亚毫秒平滑外推的无锁时钟采样器（对齐 `am-lyrics` 时钟域桥接）。
#[derive(Debug, Default)]
pub struct SmoothClockSampler {
    last_snap_key: (u64, i64, u64),
    snap_observed_mono_ns: u64,
}

impl SmoothClockSampler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.last_snap_key = (0, 0, 0);
        self.snap_observed_mono_ns = 0;
    }

    /// 按当前 VSync 帧时刻外推播放进度，返回 `(position_ms_f64, position_ms_u64, is_playing)`。
    pub fn sample(
        &mut self,
        reader: &dyn AudioClockReader,
        frame_time_ns: u64,
    ) -> Option<(f64, u64, bool)> {
        let snap: AudioClockSnapshot = reader.read_snapshot();
        if snap.generation == 0 || snap.pw_rate_denom == 0 || snap.sample_rate_hz == 0 {
            return None;
        }

        let snap_key = (snap.generation, snap.pw_now_ns, snap.pw_ticks);
        if snap_key != self.last_snap_key {
            self.last_snap_key = snap_key;
            self.snap_observed_mono_ns = frame_time_ns;
        }

        let effective_now_pw_ns = if snap.pw_now_ns > 0 {
            let pw_ns = snap.pw_now_ns as u64;
            if frame_time_ns >= pw_ns && frame_time_ns - pw_ns < 5_000_000_000 {
                frame_time_ns
            } else {
                pw_ns.saturating_add(frame_time_ns.saturating_sub(self.snap_observed_mono_ns))
            }
        } else {
            frame_time_ns
        };

        let played_ticks = (snap.pw_ticks as i128 - snap.pw_base_ticks as i128).max(0);
        let played_ns = played_ticks * (snap.pw_rate_num.max(1) as i128) * 1_000_000_000
            / (snap.pw_rate_denom as i128);

        let delta_ns = if snap.is_playing {
            (effective_now_pw_ns as i128 - snap.pw_now_ns as i128)
                .clamp(0, MAX_EXTRAPOLATION_DELTA_NS)
        } else {
            0
        };

        let buffered_ns =
            (snap.pw_buffered_frames as i128) * 1_000_000_000 / (snap.sample_rate_hz as i128);

        let audible_pts_ns = (snap.logical_base_pts_ns as i128 + played_ns + delta_ns
            - snap.pw_delay_ns as i128
            - buffered_ns)
            .max(0);

        let pos_f64 = (audible_pts_ns as f64) / 1_000_000.0;
        let pos_u64 = (audible_pts_ns / 1_000_000) as u64;
        Some((pos_f64, pos_u64, snap.is_playing))
    }
}

/// 键盘方向键 / 翻页 / 非拖拽点击收敛防抖延迟（毫秒）。
pub const SEEK_KEYBOARD_DEBOUNCE_MS: u64 = 120;

/// 发出 `SeekMs` 后等待后台音频时钟重锚定的最长保护窗口（毫秒）。
pub const SEEK_SETTLE_HOLD_MS: u64 = 1_200;

/// 后台时钟上报位置进入该误差范围（毫秒）即认为已完成定位，立即恢复正常跟踪。
pub const SEEK_SETTLE_TOLERANCE_MS: u64 = 1_500;

/// 进度条交互事件决策结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekDecision {
    /// 无需派发外部动作。
    None,
    /// 拖拽预览：仅更新本地时间戳，禁止发 `SeekMs`。
    PreviewOnly { preview_ms: u64 },
    /// 键盘/非拖拽跳转：更新本地预览并重置防抖计时器，收敛后再发一次 `SeekMs`。
    ScheduleDebounce { preview_ms: u64, delay_ms: u64 },
    /// 松手或防抖收敛：立即发出且仅发出一次 `SeekMs`。
    CommitSeek { target_ms: u64 },
}

/// 进度条拖拽/防抖纯状态机（与 GTK 事件循环解耦，便于单测全覆盖）。
#[derive(Debug, Clone)]
pub struct SeekDebounceState {
    is_dragging: bool,
    preview_ms: Option<u64>,
    pending_debounce: bool,
    settled_seek: Option<(u64, Instant)>,
    duration_ms: u64,
}

impl Default for SeekDebounceState {
    fn default() -> Self {
        Self::new()
    }
}

impl SeekDebounceState {
    pub fn new() -> Self {
        Self {
            is_dragging: false,
            preview_ms: None,
            pending_debounce: false,
            settled_seek: None,
            duration_ms: 0,
        }
    }

    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    pub fn set_duration_ms(&mut self, duration_ms: u64) {
        self.duration_ms = duration_ms;
    }

    pub fn is_dragging(&self) -> bool {
        self.is_dragging
    }

    pub fn is_scrubbing_or_pending(&self) -> bool {
        self.is_dragging || self.pending_debounce || self.preview_ms.is_some()
    }

    pub fn preview_ms(&self) -> Option<u64> {
        self.preview_ms
    }

    /// 切换曲目或清空曲目时重置拖拽与收敛保护状态。
    pub fn reset(&mut self) {
        self.is_dragging = false;
        self.preview_ms = None;
        self.pending_debounce = false;
        self.settled_seek = None;
    }

    /// 指针按下 / 触摸开始：进入拖拽态，暂停后台刷新并取消尚未触发的键盘防抖。
    pub fn on_pointer_press(&mut self) {
        self.is_dragging = true;
        self.pending_debounce = false;
    }

    /// `GtkScale::change-value` 触发：拖拽态只预览，非拖拽态走短防抖收敛。
    pub fn on_change_value(&mut self, raw_value_ms: f64) -> SeekDecision {
        let upper = self.duration_ms.max(1) as f64;
        let clamped = raw_value_ms.clamp(0.0, upper).round() as u64;
        self.preview_ms = Some(clamped);
        self.settled_seek = None;

        if self.is_dragging {
            self.pending_debounce = false;
            SeekDecision::PreviewOnly {
                preview_ms: clamped,
            }
        } else {
            self.pending_debounce = true;
            SeekDecision::ScheduleDebounce {
                preview_ms: clamped,
                delay_ms: SEEK_KEYBOARD_DEBOUNCE_MS,
            }
        }
    }

    /// 指针松手 / 触摸结束：若期间修改过预览位置，仅此时提交一次 `SeekMs`。
    pub fn on_pointer_release(&mut self, now: Instant) -> SeekDecision {
        if !self.is_dragging {
            return SeekDecision::None;
        }
        self.is_dragging = false;
        self.pending_debounce = false;
        if let Some(target_ms) = self.preview_ms.take() {
            self.settled_seek = Some((target_ms, now));
            SeekDecision::CommitSeek { target_ms }
        } else {
            SeekDecision::None
        }
    }

    /// 指针/触摸被系统打断取消：退出拖拽态并放弃未提交预览，下一拍恢复真实时钟。
    pub fn on_pointer_cancel(&mut self) {
        self.is_dragging = false;
        self.preview_ms = None;
        self.pending_debounce = false;
    }

    /// 键盘/非拖拽防抖定时器到期：提交最后收敛位置。
    pub fn on_debounce_timeout(&mut self, now: Instant) -> SeekDecision {
        if self.is_dragging {
            return SeekDecision::None;
        }
        self.pending_debounce = false;
        if let Some(target_ms) = self.preview_ms.take() {
            self.settled_seek = Some((target_ms, now));
            SeekDecision::CommitSeek { target_ms }
        } else {
            SeekDecision::None
        }
    }

    fn check_clock_gate(&mut self, clamped_ms: u64, duration_ms: u64, now: Instant) -> bool {
        self.duration_ms = duration_ms;

        if self.is_scrubbing_or_pending() {
            return false;
        }

        if let Some((target_ms, committed_at)) = self.settled_seek {
            let caught_up = clamped_ms.abs_diff(target_ms) <= SEEK_SETTLE_TOLERANCE_MS;
            let expired = now.saturating_duration_since(committed_at)
                >= Duration::from_millis(SEEK_SETTLE_HOLD_MS);
            if caught_up || expired {
                self.settled_seek = None;
                return true;
            }
            return false;
        }

        true
    }

    /// 过滤后台定时进度刷新：
    /// - 拖拽中或防抖等待中返回 `None`，避免滑块被拉回旧值；
    /// - 刚松手后若后台仍在上报旧时间戳，保持新位置直到时钟追上或超时；
    /// - 正常播放或追上后返回 `Some(clamped_ms)` 平滑跟踪真实时钟。
    pub fn accept_clock_position(
        &mut self,
        position_ms: u64,
        duration_ms: u64,
        now: Instant,
    ) -> Option<u64> {
        let upper = duration_ms.max(1);
        let clamped = position_ms.min(upper);
        self.check_clock_gate(clamped, duration_ms, now)
            .then_some(clamped)
    }

    /// 供 `GdkFrameClock` 亚毫秒进度推进使用的浮点位置准入判定（保留小数毫秒供 `GtkAdjustment` 丝滑插值）。
    pub fn accept_clock_position_f64(
        &mut self,
        position_ms: f64,
        duration_ms: u64,
        now: Instant,
    ) -> Option<f64> {
        let upper = duration_ms.max(1) as f64;
        let clamped = if position_ms.is_finite() {
            position_ms.clamp(0.0, upper)
        } else {
            0.0
        };
        self.check_clock_gate(clamped.round() as u64, duration_ms, now)
            .then_some(clamped)
    }
}

type DragStateCallback = Box<dyn Fn(bool)>;

/// 挂接在具体 `GtkScale` 上的防抖控制器（内部维护状态机、整秒标签缓存与单发 GLib 计时器句柄）。
pub(crate) struct SeekScaleController {
    state: Rc<RefCell<SeekDebounceState>>,
    debounce_source: Rc<Cell<Option<glib::SourceId>>>,
    drag_cb: Rc<RefCell<Option<DragStateCallback>>>,
    last_pos_sec: Rc<Cell<Option<u64>>>,
    last_dur_sec: Rc<Cell<Option<u64>>>,
}

impl Default for SeekScaleController {
    fn default() -> Self {
        Self::new()
    }
}

impl SeekScaleController {
    pub fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(SeekDebounceState::new())),
            debounce_source: Rc::new(Cell::new(None)),
            drag_cb: Rc::new(RefCell::new(None)),
            last_pos_sec: Rc::new(Cell::new(None)),
            last_dur_sec: Rc::new(Cell::new(None)),
        }
    }

    pub fn cancel_pending_timer(&self) {
        if let Some(source_id) = self.debounce_source.take() {
            source_id.remove();
        }
    }

    pub fn reset(&self) {
        self.cancel_pending_timer();
        if self.state.borrow().is_dragging()
            && let Some(cb) = self.drag_cb.borrow().as_ref()
        {
            cb(false);
        }
        self.state.borrow_mut().reset();
        self.last_pos_sec.set(None);
        self.last_dur_sec.set(None);
    }

    /// Live stations have no timeline. Clear any old position, including a previous
    /// drag preview, before the next on-demand track makes the labels visible.
    pub fn bind_track(
        &self,
        track: Option<&am_core::TrackMetadata>,
        scale: &gtk::Scale,
        position: &gtk::Label,
        duration: &gtk::Label,
    ) -> u64 {
        let live = track.is_some_and(am_core::TrackMetadata::is_live);
        let duration_ms = track.filter(|_| !live).map_or(0, |t| t.duration_ms);
        self.state.borrow_mut().set_duration_ms(duration_ms);
        scale.set_sensitive(!live);
        let adjustment = scale.adjustment();
        adjustment.set_upper(if track.is_none() {
            100.0
        } else {
            duration_ms.max(1) as f64
        });
        if live || track.is_none() {
            adjustment.set_value(0.0);
            self.sync_position_label_if_changed(position, 0);
        }
        self.sync_duration_label_if_changed(duration, duration_ms);
        duration_ms
    }

    pub fn set_drag_state_callback<F: Fn(bool) + 'static>(&self, cb: F) {
        *self.drag_cb.borrow_mut() = Some(Box::new(cb));
    }

    pub fn accept_clock_position(&self, position_ms: u64, duration_ms: u64) -> Option<u64> {
        self.state
            .borrow_mut()
            .accept_clock_position(position_ms, duration_ms, Instant::now())
    }

    pub fn accept_clock_position_f64(&self, position_ms: f64, duration_ms: u64) -> Option<f64> {
        self.state
            .borrow_mut()
            .accept_clock_position_f64(position_ms, duration_ms, Instant::now())
    }

    pub(crate) fn sync_scale_position(scale: &gtk::Scale, position_ms: f64, duration_ms: u64) {
        // GtkRange queues allocation on every adjustment change. Keep the
        // fractional clock for labels and scrubbing, but only allocate when
        // the thumb moves on screen or reaches an endpoint.
        let width = f64::from(scale.width()) * f64::from(scale.scale_factor());
        let adjustment = scale.adjustment();
        let pixels = |ms: f64| (ms * width / duration_ms.max(1) as f64).round();
        if position_ms == 0.0
            || position_ms >= duration_ms as f64
            || pixels(adjustment.value()) != pixels(position_ms)
        {
            adjustment.set_value(position_ms);
        }
    }

    /// 仅在整秒变化时刷新左侧时间文本，避免 240Hz 帧循环触发 Pango 重排。
    pub fn sync_position_label_if_changed(&self, lbl: &gtk::Label, position_ms: u64) {
        let sec = position_ms / 1000;
        if self.last_pos_sec.get() != Some(sec) {
            self.last_pos_sec.set(Some(sec));
            lbl.set_label(&format_duration_ms(position_ms));
        }
    }

    /// 仅在整秒变化时刷新右侧总时长文本。
    pub fn sync_duration_label_if_changed(&self, lbl: &gtk::Label, duration_ms: u64) {
        let sec = duration_ms / 1000;
        if self.last_dur_sec.get() != Some(sec) {
            self.last_dur_sec.set(Some(sec));
            lbl.set_label(&format_duration_ms(duration_ms));
        }
    }

    #[cfg(test)]
    pub fn state_rc(&self) -> Rc<RefCell<SeekDebounceState>> {
        Rc::clone(&self.state)
    }

    /// 绑定指针/触摸捕获与 `change-value` 防抖到指定 `GtkScale`。
    pub fn attach<F>(
        &self,
        scale: &gtk::Scale,
        position_label: &gtk::Label,
        is_suppressed: impl Fn() -> bool + 'static,
        on_commit: F,
    ) where
        F: Fn(u64) + 'static,
    {
        let on_commit = Rc::new(on_commit);

        // 捕获阶段监听指针按下/松手与触摸起止，不抢占 GtkRange 内部手势状态。
        let legacy = gtk::EventControllerLegacy::new();
        legacy.set_propagation_phase(gtk::PropagationPhase::Capture);

        let state_ev = Rc::clone(&self.state);
        let timer_ev = Rc::clone(&self.debounce_source);
        let commit_ev = Rc::clone(&on_commit);
        let drag_cb_ev = Rc::clone(&self.drag_cb);
        legacy.connect_event(move |_, event| {
            match event.event_type() {
                gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                    if let Some(source_id) = timer_ev.take() {
                        source_id.remove();
                    }
                    state_ev.borrow_mut().on_pointer_press();
                    if let Some(cb) = drag_cb_ev.borrow().as_ref() {
                        cb(true);
                    }
                }
                gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd => {
                    if let Some(source_id) = timer_ev.take() {
                        source_id.remove();
                    }
                    let decision = state_ev.borrow_mut().on_pointer_release(Instant::now());
                    if let SeekDecision::CommitSeek { target_ms } = decision {
                        commit_ev(target_ms);
                    }
                    if let Some(cb) = drag_cb_ev.borrow().as_ref() {
                        cb(false);
                    }
                }
                gdk::EventType::TouchCancel | gdk::EventType::GrabBroken => {
                    if let Some(source_id) = timer_ev.take() {
                        source_id.remove();
                    }
                    state_ev.borrow_mut().on_pointer_cancel();
                    if let Some(cb) = drag_cb_ev.borrow().as_ref() {
                        cb(false);
                    }
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
        scale.add_controller(legacy);

        let state_chg = Rc::clone(&self.state);
        let timer_chg = Rc::clone(&self.debounce_source);
        let commit_chg = Rc::clone(&on_commit);
        let pos_lbl_weak = position_label.downgrade();
        let last_pos_sec_chg = Rc::clone(&self.last_pos_sec);
        scale.connect_change_value(move |scale, _scroll, value| {
            if !scale.get_sensitive() {
                return glib::Propagation::Stop;
            }
            if is_suppressed() {
                return glib::Propagation::Proceed;
            }
            let decision = state_chg.borrow_mut().on_change_value(value);
            match decision {
                SeekDecision::PreviewOnly { preview_ms } => {
                    last_pos_sec_chg.set(Some(preview_ms / 1000));
                    if let Some(lbl) = pos_lbl_weak.upgrade() {
                        lbl.set_label(&format_duration_ms(preview_ms));
                    }
                }
                SeekDecision::ScheduleDebounce {
                    preview_ms,
                    delay_ms,
                } => {
                    last_pos_sec_chg.set(Some(preview_ms / 1000));
                    if let Some(lbl) = pos_lbl_weak.upgrade() {
                        lbl.set_label(&format_duration_ms(preview_ms));
                    }
                    if let Some(prev_id) = timer_chg.take() {
                        prev_id.remove();
                    }
                    let state_to = Rc::clone(&state_chg);
                    let timer_to = Rc::clone(&timer_chg);
                    let commit_to = Rc::clone(&commit_chg);
                    let source_id =
                        glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
                            timer_to.set(None);
                            let dec = state_to.borrow_mut().on_debounce_timeout(Instant::now());
                            if let SeekDecision::CommitSeek { target_ms } = dec {
                                commit_to(target_ms);
                            }
                        });
                    timer_chg.set(Some(source_id));
                }
                SeekDecision::CommitSeek { target_ms } => {
                    last_pos_sec_chg.set(Some(target_ms / 1000));
                    if let Some(lbl) = pos_lbl_weak.upgrade() {
                        lbl.set_label(&format_duration_ms(target_ms));
                    }
                    commit_chg(target_ms);
                }
                SeekDecision::None => {}
            }
            glib::Propagation::Proceed
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_scrub_emits_zero_seeks_while_dragging_and_one_on_release() {
        let mut st = SeekDebounceState::new();
        st.set_duration_ms(240_000);
        let t0 = Instant::now();

        st.on_pointer_press();
        assert!(st.is_dragging());

        // 连续拖动 20 次只返回 PreviewOnly，绝不触发 CommitSeek
        for step in 1..=20u64 {
            let val = (step * 5_000) as f64;
            assert_eq!(
                st.on_change_value(val),
                SeekDecision::PreviewOnly {
                    preview_ms: step * 5_000
                }
            );
            // 拖动期间后台定时时钟刷新必须被屏蔽，绝不拉回旧值
            assert_eq!(st.accept_clock_position(12_000, 240_000, t0), None);
        }

        // 松手瞬间只提交一次最终位置（100_000 ms）
        assert_eq!(
            st.on_pointer_release(t0),
            SeekDecision::CommitSeek { target_ms: 100_000 }
        );
        assert!(!st.is_dragging());

        // 重复松手不会二次提交
        assert_eq!(st.on_pointer_release(t0), SeekDecision::None);
    }

    #[test]
    fn post_release_holds_against_stale_ticks_then_resumes_real_clock() {
        let mut st = SeekDebounceState::new();
        st.set_duration_ms(300_000);
        let t0 = Instant::now();

        st.on_pointer_press();
        let _ = st.on_change_value(180_000.0);
        assert_eq!(
            st.on_pointer_release(t0),
            SeekDecision::CommitSeek { target_ms: 180_000 }
        );

        // 松手后 100ms 后台仍回报旧位置 20s -> 拦截，不弹回
        assert_eq!(
            st.accept_clock_position(20_000, 300_000, t0 + Duration::from_millis(100)),
            None
        );

        // 后台流切到新位置附近（180_400ms）-> 立即平滑恢复跟踪真实时钟
        assert_eq!(
            st.accept_clock_position(180_400, 300_000, t0 + Duration::from_millis(180)),
            Some(180_400)
        );
        assert_eq!(
            st.accept_clock_position(181_000, 300_000, t0 + Duration::from_millis(780)),
            Some(181_000)
        );
    }

    #[test]
    fn post_release_hold_expires_safely_if_backend_clamps_elsewhere() {
        let mut st = SeekDebounceState::new();
        st.set_duration_ms(200_000);
        let t0 = Instant::now();

        st.on_pointer_press();
        let _ = st.on_change_value(150_000.0);
        let _ = st.on_pointer_release(t0);

        // 保护期内继续屏蔽
        assert_eq!(
            st.accept_clock_position(10_000, 200_000, t0 + Duration::from_millis(500)),
            None
        );
        // 超过保护期后自动解锁恢复，绝不永久卡死
        assert_eq!(
            st.accept_clock_position(
                10_500,
                200_000,
                t0 + Duration::from_millis(SEEK_SETTLE_HOLD_MS + 50),
            ),
            Some(10_500)
        );
    }

    #[test]
    fn keyboard_and_non_drag_changes_debounce_into_single_seek() {
        let mut st = SeekDebounceState::new();
        st.set_duration_ms(200_000);
        let t0 = Instant::now();

        assert_eq!(
            st.on_change_value(30_000.0),
            SeekDecision::ScheduleDebounce {
                preview_ms: 30_000,
                delay_ms: SEEK_KEYBOARD_DEBOUNCE_MS,
            }
        );
        assert_eq!(
            st.on_change_value(35_000.0),
            SeekDecision::ScheduleDebounce {
                preview_ms: 35_000,
                delay_ms: SEEK_KEYBOARD_DEBOUNCE_MS,
            }
        );
        assert_eq!(
            st.on_change_value(40_000.0),
            SeekDecision::ScheduleDebounce {
                preview_ms: 40_000,
                delay_ms: SEEK_KEYBOARD_DEBOUNCE_MS,
            }
        );

        // 防抖等待期间屏蔽后台旧刷新
        assert_eq!(st.accept_clock_position(5_000, 200_000, t0), None);

        // 定时器收敛后仅提交最终值 40_000 ms
        assert_eq!(
            st.on_debounce_timeout(t0),
            SeekDecision::CommitSeek { target_ms: 40_000 }
        );
        // 二次触发无副作用
        assert_eq!(st.on_debounce_timeout(t0), SeekDecision::None);
    }

    #[test]
    fn press_without_move_emits_no_seek_and_reset_clears_hold() {
        let mut st = SeekDebounceState::new();
        st.set_duration_ms(180_000);
        let t0 = Instant::now();

        st.on_pointer_press();
        assert_eq!(st.on_pointer_release(t0), SeekDecision::None);

        // 切歌 reset 立即释放保护窗
        st.on_pointer_press();
        let _ = st.on_change_value(90_000.0);
        let _ = st.on_pointer_release(t0);
        assert_eq!(st.accept_clock_position(0, 180_000, t0), None);

        st.reset();
        assert_eq!(st.accept_clock_position(0, 210_000, t0), Some(0));
    }

    #[test]
    fn progress_adjustment_changes_only_for_visible_motion_and_endpoints() {
        crate::run_gtk_test(|| {
            let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 180000.0, 1.0);
            scale.allocate(400, 36, -1, None);
            let changes = Rc::new(Cell::new(0));
            let count = changes.clone();
            scale.connect_value_changed(move |_| count.set(count.get() + 1));
            for frame in 0..240 {
                SeekScaleController::sync_scale_position(
                    &scale,
                    f64::from(frame) * 1000.0 / 240.0,
                    180000,
                );
            }
            eprintln!("progress writes per 240 samples: {}", changes.get());
            assert!((1..=4 * scale.scale_factor()).contains(&changes.get()));
            SeekScaleController::sync_scale_position(&scale, 180000.0, 180000);
            assert_eq!(scale.value(), 180000.0);
            SeekScaleController::sync_scale_position(&scale, 0.0, 180000);
            assert_eq!(scale.value(), 0.0);
        });
    }

    #[test]
    fn smooth_clock_sampler_advances_fractionally_and_freezes_when_paused() {
        let store = am_core::AtomicClockStore::new();
        let mut sampler = SmoothClockSampler::new();

        // 模拟 PipeWire 与宿主单调钟偏移 > 5s 的独立 epoch
        store.publish(AudioClockSnapshot {
            generation: 1,
            logical_base_pts_ns: 10_000_000_000,
            pw_base_ticks: 0,
            pw_now_ns: 60_000_000_000,
            pw_delay_ns: 0,
            pw_ticks: 0,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: true,
        });

        let mono0 = 1_000_000_000u64;
        let step = 4_166_667u64;
        let (f0, _, play0) = sampler.sample(&store, mono0).expect("f0");
        let (f1, _, _) = sampler.sample(&store, mono0 + step).expect("f1");
        let (f2, _, _) = sampler.sample(&store, mono0 + step * 2).expect("f2");
        assert!(play0);
        assert!((f0 - 10_000.0).abs() < 1e-4);
        assert!((f1 - 10_004.166_667).abs() < 0.01);
        assert!((f2 - 10_008.333_334).abs() < 0.01);

        // 暂停冻结期间进度不外推
        store.publish(AudioClockSnapshot {
            generation: 2,
            logical_base_pts_ns: 10_020_000_000,
            pw_base_ticks: 0,
            pw_now_ns: 60_020_000_000,
            pw_delay_ns: 0,
            pw_ticks: 0,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: false,
        });
        let (p0, _, is_play0) = sampler.sample(&store, mono0 + 50_000_000).expect("p0");
        let (p1, _, is_play1) = sampler.sample(&store, mono0 + 150_000_000).expect("p1");
        assert!(!is_play0 && !is_play1);
        assert!((p0 - 10_020.0).abs() < 1e-4);
        assert!((p1 - 10_020.0).abs() < 1e-4);
    }

    #[test]
    fn f64_clock_acceptance_preserves_fractional_ms_and_honors_drag_hold() {
        let mut st = SeekDebounceState::new();
        st.set_duration_ms(180_000);
        let t0 = Instant::now();

        let accepted = st
            .accept_clock_position_f64(12_345.67, 180_000, t0)
            .expect("accepted");
        assert!((accepted - 12_345.67).abs() < 1e-6);

        st.on_pointer_press();
        assert_eq!(st.accept_clock_position_f64(12_350.0, 180_000, t0), None);
        let _ = st.on_change_value(90_000.0);
        let _ = st.on_pointer_release(t0);

        // 收敛窗内旧时钟被拦截，新位置追上后恢复浮点精度
        assert_eq!(
            st.accept_clock_position_f64(12_360.0, 180_000, t0 + Duration::from_millis(80)),
            None
        );
        let resumed = st
            .accept_clock_position_f64(90_123.45, 180_000, t0 + Duration::from_millis(120))
            .expect("resumed");
        assert!((resumed - 90_123.45).abs() < 1e-6);
    }
}
