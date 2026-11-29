//! 播放进度条拖拽防抖状态机与 GTK4 `GtkScale` 绑定辅助。
//!
//! 设计目标：
//! 1. 指针拖拽过程中仅更新本地预览时间戳与滑块位置，绝不连发 `UiAction::SeekMs`。
//! 2. 仅在松手（pointer release / touch end）或键盘/非拖拽跳转防抖收敛后发出一次 `UiAction::SeekMs`。
//! 3. 拖拽期间及松手后短暂收敛窗口内忽略后台旧时钟刷新，防止滑块被拉回旧位置；真实时钟追上或超时后平滑恢复跟踪。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4 as gtk;
use gtk4::{gdk, glib, prelude::*};

use crate::player_bar::format_duration_ms;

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
        self.duration_ms = duration_ms;
        let upper = duration_ms.max(1);
        let clamped = position_ms.min(upper);

        if self.is_scrubbing_or_pending() {
            return None;
        }

        if let Some((target_ms, committed_at)) = self.settled_seek {
            let caught_up = clamped.abs_diff(target_ms) <= SEEK_SETTLE_TOLERANCE_MS;
            let expired = now.saturating_duration_since(committed_at)
                >= Duration::from_millis(SEEK_SETTLE_HOLD_MS);
            if caught_up || expired {
                self.settled_seek = None;
                return Some(clamped);
            }
            return None;
        }

        Some(clamped)
    }
}

/// 挂接在具体 `GtkScale` 上的防抖控制器（内部维护状态机与单发 GLib 计时器句柄）。
pub(crate) struct SeekScaleController {
    state: Rc<RefCell<SeekDebounceState>>,
    debounce_source: Rc<Cell<Option<glib::SourceId>>>,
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
        }
    }

    pub fn cancel_pending_timer(&self) {
        if let Some(source_id) = self.debounce_source.take() {
            source_id.remove();
        }
    }

    pub fn reset(&self) {
        self.cancel_pending_timer();
        self.state.borrow_mut().reset();
    }

    pub fn set_duration_ms(&self, duration_ms: u64) {
        self.state.borrow_mut().set_duration_ms(duration_ms);
    }

    pub fn accept_clock_position(&self, position_ms: u64, duration_ms: u64) -> Option<u64> {
        self.state
            .borrow_mut()
            .accept_clock_position(position_ms, duration_ms, Instant::now())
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
        legacy.connect_event(move |_, event| {
            match event.event_type() {
                gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                    if let Some(source_id) = timer_ev.take() {
                        source_id.remove();
                    }
                    state_ev.borrow_mut().on_pointer_press();
                }
                gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd => {
                    if let Some(source_id) = timer_ev.take() {
                        source_id.remove();
                    }
                    let decision = state_ev.borrow_mut().on_pointer_release(Instant::now());
                    if let SeekDecision::CommitSeek { target_ms } = decision {
                        commit_ev(target_ms);
                    }
                }
                gdk::EventType::TouchCancel | gdk::EventType::GrabBroken => {
                    if let Some(source_id) = timer_ev.take() {
                        source_id.remove();
                    }
                    state_ev.borrow_mut().on_pointer_cancel();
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
        scale.connect_change_value(move |_, _scroll, value| {
            if is_suppressed() {
                return glib::Propagation::Proceed;
            }
            let decision = state_chg.borrow_mut().on_change_value(value);
            match decision {
                SeekDecision::PreviewOnly { preview_ms } => {
                    if let Some(lbl) = pos_lbl_weak.upgrade() {
                        lbl.set_label(&format_duration_ms(preview_ms));
                    }
                }
                SeekDecision::ScheduleDebounce {
                    preview_ms,
                    delay_ms,
                } => {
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
}
