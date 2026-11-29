//! 模块化底部 M3 Tonal 播放控制栏 (`resources/ui/player_bar.blp`)。

use std::cell::{Cell, RefCell};

use am_core::{
    BitPerfectBadge, PlaybackControlState, PlaybackError, PlaybackSnapshot, PlaybackState,
    RepeatMode,
};
use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{CompositeTemplate, gdk, glib, prelude::*};

use crate::artwork::HesperArtworkFrame;
use crate::badges::{
    BadgeDetails, BadgeTone, describe_badge, describe_playback_error, format_compact_badge_label,
};
use crate::seek::SeekScaleController;
use crate::window::UiAction;

/// 格式化毫秒为 `M:SS` 或 `H:MM:SS`。
pub fn format_duration_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

pub fn repeat_mode_icon_name(repeat: RepeatMode) -> &'static str {
    match repeat {
        RepeatMode::Off | RepeatMode::All => "media-playlist-repeat-symbolic",
        RepeatMode::One => "media-playlist-repeat-song-symbolic",
    }
}

pub fn repeat_mode_tooltip(repeat: RepeatMode) -> &'static str {
    match repeat {
        RepeatMode::Off => "Repeat: Off (click for Repeat All)",
        RepeatMode::All => "Repeat: All (click for Repeat One)",
        RepeatMode::One => "Repeat: One (click to turn Off)",
    }
}

/// 底栏单颗模式键循环逻辑：「顺序 (`Off`) → 列表循环 (`All`) → 单曲循环 (`One`) → 随机 (`Shuffle`)」。
/// 绝不修改独立的 `∞ Autoplay` 状态。
pub fn quick_mode_next_state(cur: PlaybackControlState) -> (bool, RepeatMode) {
    if cur.shuffle {
        (false, RepeatMode::Off)
    } else {
        match cur.repeat {
            RepeatMode::Off => (false, RepeatMode::All),
            RepeatMode::All => (false, RepeatMode::One),
            RepeatMode::One => (true, RepeatMode::Off),
        }
    }
}

/// 返回底栏单颗模式键对应的符号图标名、提示文本与激活态标记。
pub fn quick_mode_icon_and_tooltip(c: PlaybackControlState) -> (&'static str, &'static str, bool) {
    if c.shuffle {
        (
            "media-playlist-shuffle-symbolic",
            "Shuffle (click for Sequential)",
            true,
        )
    } else {
        match c.repeat {
            RepeatMode::Off => (
                "media-playlist-consecutive-symbolic",
                "Sequential (click for Repeat All)",
                false,
            ),
            RepeatMode::All => (
                "media-playlist-repeat-symbolic",
                "Repeat All (click for Repeat One)",
                true,
            ),
            RepeatMode::One => (
                "media-playlist-repeat-song-symbolic",
                "Repeat One (click for Shuffle)",
                true,
            ),
        }
    }
}

pub(crate) fn volume_icon_name(volume: f32) -> &'static str {
    if volume <= 0.005 {
        "audio-volume-muted-symbolic"
    } else if volume < 0.34 {
        "audio-volume-low-symbolic"
    } else if volume < 0.67 {
        "audio-volume-medium-symbolic"
    } else {
        "audio-volume-high-symbolic"
    }
}

pub(crate) fn dot_css_class(tone: BadgeTone) -> &'static str {
    match tone {
        BadgeTone::Green => "hesper-dot-green",
        BadgeTone::Yellow => "hesper-dot-yellow",
        BadgeTone::Error => "hesper-dot-error",
        BadgeTone::Neutral => "hesper-dot-neutral",
    }
}

pub(crate) fn quality_btn_css_class(tone: BadgeTone) -> &'static str {
    match tone {
        BadgeTone::Green => "hesper-quality-green",
        BadgeTone::Yellow => "hesper-quality-yellow",
        BadgeTone::Error => "hesper-quality-error",
        BadgeTone::Neutral => "hesper-quality-neutral",
    }
}

mod imp {
    use super::*;

    #[derive(CompositeTemplate)]
    #[template(resource = "/io/github/hesper/Hesper/ui/player_bar.ui")]
    pub struct HesperPlayerBar {
        #[template_child]
        pub main_row_box: TemplateChild<gtk::CenterBox>,
        #[template_child]
        pub controls_right_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub open_lyrics_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub artwork_frame: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub track_meta_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub track_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub track_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub prev_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub play_pause_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub next_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub position_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub seek_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        pub seek_adjustment: TemplateChild<gtk::Adjustment>,
        #[template_child]
        pub duration_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub quality_menu_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub quality_popover: TemplateChild<gtk::Popover>,
        #[template_child]
        pub quality_dot: TemplateChild<gtk::Box>,
        #[template_child]
        pub badge_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub quality_headline_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub quality_explanation_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub strict_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub badge_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub mode_cycle_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub queue_drawer_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub volume_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub mute_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub volume_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        pub volume_adjustment: TemplateChild<gtk::Adjustment>,

        pub action_tx: RefCell<Option<async_channel::Sender<UiAction>>>,
        pub suppress_signals: Cell<bool>,
        pub(crate) seek_controller: SeekScaleController,
        pub current_track_id: RefCell<Option<String>>,
        pub last_nonzero_volume: Cell<f32>,
        pub controls: Cell<PlaybackControlState>,
    }

    impl Default for HesperPlayerBar {
        fn default() -> Self {
            Self {
                main_row_box: Default::default(),
                controls_right_box: Default::default(),
                open_lyrics_button: Default::default(),
                artwork_frame: Default::default(),
                track_meta_box: Default::default(),
                track_title_label: Default::default(),
                track_subtitle_label: Default::default(),
                prev_button: Default::default(),
                play_pause_button: Default::default(),
                next_button: Default::default(),
                position_label: Default::default(),
                seek_scale: Default::default(),
                seek_adjustment: Default::default(),
                duration_label: Default::default(),
                quality_menu_button: Default::default(),
                quality_popover: Default::default(),
                quality_dot: Default::default(),
                badge_label: Default::default(),
                quality_headline_label: Default::default(),
                quality_explanation_label: Default::default(),
                strict_switch: Default::default(),
                badge_button: Default::default(),
                mode_cycle_button: Default::default(),
                queue_drawer_button: Default::default(),
                volume_box: Default::default(),
                mute_button: Default::default(),
                volume_scale: Default::default(),
                volume_adjustment: Default::default(),
                action_tx: RefCell::new(None),
                suppress_signals: Cell::new(false),
                seek_controller: SeekScaleController::new(),
                current_track_id: RefCell::new(None),
                last_nonzero_volume: Cell::new(1.0),
                controls: Cell::new(PlaybackControlState::default()),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperPlayerBar {
        const NAME: &'static str = "HesperPlayerBar";
        type Type = super::HesperPlayerBar;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            HesperArtworkFrame::ensure_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for HesperPlayerBar {
        fn constructed(&self) {
            self.parent_constructed();
            self.artwork_frame.set_fixed_size(52);
            self.obj().wire_signals();
        }

        fn dispose(&self) {
            self.seek_controller.cancel_pending_timer();
            self.dispose_template();
        }
    }

    impl WidgetImpl for HesperPlayerBar {}
    impl BoxImpl for HesperPlayerBar {}
}

glib::wrapper! {
    /// 底部三栏紧凑 M3 Tonal 播放控制栏组件。
    pub struct HesperPlayerBar(ObjectSubclass<imp::HesperPlayerBar>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl Default for HesperPlayerBar {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl HesperPlayerBar {
    pub fn new() -> Self {
        Self::default()
    }

    /// 绑定 `UiAction` 发送端（供 `HesperWindow` 注入）。
    pub fn set_action_sender(&self, tx: async_channel::Sender<UiAction>) {
        *self.imp().action_tx.borrow_mut() = Some(tx);
    }

    fn emit_action(&self, action: UiAction) {
        if let Some(tx) = self.imp().action_tx.borrow().as_ref() {
            let _ = tx.try_send(action);
        }
    }

    fn wire_signals(&self) {
        let imp = self.imp();

        let bar_weak = self.downgrade();
        imp.open_lyrics_button.connect_clicked(move |_| {
            if let Some(bar) = bar_weak.upgrade() {
                bar.emit_action(UiAction::ToggleLyricsPage);
            }
        });

        let bar_weak = self.downgrade();
        imp.mode_cycle_button.connect_clicked(move |_| {
            if let Some(bar) = bar_weak.upgrade() {
                let cur = bar.imp().controls.get();
                let (next_shuffle, next_repeat) = quick_mode_next_state(cur);
                if next_shuffle != cur.shuffle {
                    bar.emit_action(UiAction::SetShuffle(next_shuffle));
                }
                if next_repeat != cur.repeat {
                    bar.emit_action(UiAction::SetRepeatMode(next_repeat));
                }
            }
        });

        let bar_weak = self.downgrade();
        imp.play_pause_button.connect_clicked(move |_| {
            if let Some(bar) = bar_weak.upgrade() {
                bar.emit_action(UiAction::PlayPause);
            }
        });

        let bar_weak = self.downgrade();
        imp.prev_button.connect_clicked(move |_| {
            if let Some(bar) = bar_weak.upgrade() {
                bar.emit_action(UiAction::Previous);
            }
        });

        let bar_weak = self.downgrade();
        imp.next_button.connect_clicked(move |_| {
            if let Some(bar) = bar_weak.upgrade() {
                bar.emit_action(UiAction::Next);
            }
        });

        let bar_weak = self.downgrade();
        imp.queue_drawer_button.connect_toggled(move |btn| {
            if let Some(bar) = bar_weak.upgrade()
                && !bar.imp().suppress_signals.get()
            {
                bar.emit_action(UiAction::ToggleQueueDrawer(btn.is_active()));
            }
        });

        let bar_weak = self.downgrade();
        imp.strict_switch.connect_active_notify(move |sw| {
            if let Some(bar) = bar_weak.upgrade() {
                let active = sw.is_active();
                bar.update_strict_visual(active);
                if !bar.imp().suppress_signals.get() {
                    bar.emit_action(UiAction::SetStrictBitPerfect(active));
                }
            }
        });

        let pop_weak = imp.quality_popover.downgrade();
        imp.badge_button.connect_clicked(move |_| {
            if let Some(pop) = pop_weak.upgrade() {
                pop.popdown();
            }
        });

        let bar_weak = self.downgrade();
        imp.volume_scale.connect_value_changed(move |scale| {
            if let Some(bar) = bar_weak.upgrade() {
                let vol = (scale.value() as f32).clamp(0.0, 1.0);
                if vol > 0.01 {
                    bar.imp().last_nonzero_volume.set(vol);
                }
                bar.update_volume_visuals(vol, bar.is_volume_locked());
                if !bar.imp().suppress_signals.get() {
                    bar.emit_action(UiAction::SetVolume(vol));
                }
            }
        });

        let bar_weak = self.downgrade();
        imp.mute_button.connect_clicked(move |_| {
            let Some(bar) = bar_weak.upgrade() else {
                return;
            };
            if bar.is_volume_locked() {
                return;
            }
            let current = bar.imp().volume_adjustment.value() as f32;
            let next = if current > 0.01 {
                bar.imp().last_nonzero_volume.set(current);
                0.0
            } else {
                bar.imp().last_nonzero_volume.get().clamp(0.1, 1.0)
            };
            bar.imp().volume_adjustment.set_value(f64::from(next));
        });

        let scroll_ctrl =
            gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let bar_weak = self.downgrade();
        scroll_ctrl.connect_scroll(move |_, _dx, dy| {
            let Some(bar) = bar_weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if bar.is_volume_locked() {
                return glib::Propagation::Stop;
            }
            let current = bar.imp().volume_adjustment.value();
            let next = (current - dy * 0.05).clamp(0.0, 1.0);
            bar.imp().volume_adjustment.set_value(next);
            glib::Propagation::Stop
        });
        imp.volume_box.add_controller(scroll_ctrl);

        let bar_weak_sup = self.downgrade();
        let bar_weak_commit = self.downgrade();
        imp.seek_controller.attach(
            &imp.seek_scale,
            &imp.position_label,
            move || {
                bar_weak_sup
                    .upgrade()
                    .is_some_and(|bar| bar.imp().suppress_signals.get())
            },
            move |target_ms| {
                if let Some(bar) = bar_weak_commit.upgrade() {
                    bar.emit_action(UiAction::SeekMs(target_ms));
                }
            },
        );
    }

    fn update_volume_visuals(&self, volume: f32, locked: bool) {
        let imp = self.imp();
        let pct = (volume.clamp(0.0, 1.0) * 100.0).round() as u32;
        if locked {
            imp.mute_button.set_icon_name("audio-volume-high-symbolic");
            imp.mute_button
                .set_tooltip_text(Some("Volume locked at 100% (Strict Bit-Perfect)"));
        } else {
            let icon = volume_icon_name(volume);
            imp.mute_button.set_icon_name(icon);
            imp.mute_button
                .set_tooltip_text(Some(&format!("Volume {pct}% (click to mute)")));
        }
    }

    fn update_strict_visual(&self, strict: bool) {
        let imp = self.imp();
        if strict {
            imp.quality_menu_button
                .add_css_class("hesper-strict-active");
            imp.volume_scale.set_sensitive(false);
            imp.mute_button.set_sensitive(false);
            let prev = imp.suppress_signals.replace(true);
            imp.volume_adjustment.set_value(1.0);
            imp.suppress_signals.set(prev);
            self.update_volume_visuals(1.0, true);
        } else {
            imp.quality_menu_button
                .remove_css_class("hesper-strict-active");
            imp.volume_scale.set_sensitive(true);
            imp.mute_button.set_sensitive(true);
            let current = imp.volume_adjustment.value() as f32;
            self.update_volume_visuals(current, false);
        }
    }

    /// 绑定实时 `BitPerfectBadge`。
    pub fn set_badge(&self, badge: &BitPerfectBadge) {
        let details = describe_badge(badge);
        let compact = format_compact_badge_label(badge, None);
        self.apply_badge_details(&details, &compact);
    }

    /// 在 `PlaybackState::Error` 时展示红色错误徽章（包括 `ClockMismatch`）。
    pub fn set_playback_error_badge(&self, err: &PlaybackError) {
        let details = describe_playback_error(err);
        let compact = format_compact_badge_label(&BitPerfectBadge::Inactive, Some(err));
        self.apply_badge_details(&details, &compact);
    }

    fn apply_badge_details(&self, details: &BadgeDetails, compact_label: &str) {
        let imp = self.imp();

        for tone in [
            BadgeTone::Green,
            BadgeTone::Yellow,
            BadgeTone::Error,
            BadgeTone::Neutral,
        ] {
            imp.quality_dot.remove_css_class(dot_css_class(tone));
            imp.quality_menu_button
                .remove_css_class(quality_btn_css_class(tone));
        }

        imp.quality_dot.add_css_class(dot_css_class(details.tone));
        imp.quality_menu_button
            .add_css_class(quality_btn_css_class(details.tone));

        imp.badge_label.set_label(compact_label);
        imp.quality_headline_label.set_label(&details.headline);
        imp.quality_explanation_label
            .set_label(&details.explanation);
        imp.quality_menu_button
            .set_tooltip_text(Some(&details.headline));
    }

    /// 将 `PlaybackSnapshot` 绑定到播放栏控件（Strict 模式自动锁音量至 100%）。
    pub fn bind_snapshot(&self, snap: &PlaybackSnapshot) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);

        let incoming_track_id = snap.current_track.as_ref().map(|t| t.track_id.clone());
        let track_changed = *imp.current_track_id.borrow() != incoming_track_id;
        if track_changed {
            *imp.current_track_id.borrow_mut() = incoming_track_id;
            imp.seek_controller.reset();
        }

        if let Some(track) = &snap.current_track {
            imp.track_title_label.set_label(&track.title);
            let subtitle = if track.album.is_empty() {
                track.artist.clone()
            } else {
                format!("{} — {}", track.artist, track.album)
            };
            imp.track_subtitle_label.set_label(&subtitle);
            imp.seek_controller.set_duration_ms(track.duration_ms);
            imp.seek_adjustment
                .set_upper(track.duration_ms.max(1) as f64);
            imp.duration_label
                .set_label(&format_duration_ms(track.duration_ms));
        } else {
            imp.track_title_label.set_label("Not Playing");
            imp.track_subtitle_label
                .set_label("Select a track or import cookies");
            imp.seek_controller.set_duration_ms(0);
            imp.seek_adjustment.set_upper(100.0);
            imp.seek_adjustment.set_value(0.0);
            imp.position_label.set_label("0:00");
            imp.duration_label.set_label("0:00");
        }

        let is_playing = matches!(snap.state, PlaybackState::Playing);
        if is_playing {
            imp.play_pause_button
                .set_icon_name("media-playback-pause-symbolic");
            imp.play_pause_button.remove_css_class("hesper-play-paused");
        } else {
            imp.play_pause_button
                .set_icon_name("media-playback-start-symbolic");
            imp.play_pause_button.add_css_class("hesper-play-paused");
        }

        imp.strict_switch.set_active(snap.strict_bit_perfect);
        if !snap.strict_bit_perfect {
            let clamped = snap.volume.clamp(0.0, 1.0);
            if clamped > 0.01 {
                imp.last_nonzero_volume.set(clamped);
            }
            imp.volume_adjustment.set_value(f64::from(clamped));
        }
        self.update_strict_visual(snap.strict_bit_perfect);

        if let PlaybackState::Error(err) = &snap.state {
            self.set_playback_error_badge(err);
        } else {
            self.set_badge(&snap.badge);
        }

        imp.suppress_signals.set(prev);
    }

    /// 同步播放模式状态到底栏单颗循环按钮（与抽屉内独立 Shuffle / Repeat 双向同步）。
    pub fn set_playback_controls(&self, controls: PlaybackControlState) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.controls.set(controls);

        let (icon, tooltip, active) = quick_mode_icon_and_tooltip(controls);
        imp.mode_cycle_button.set_icon_name(icon);
        imp.mode_cycle_button.set_tooltip_text(Some(tooltip));
        if active {
            imp.mode_cycle_button.add_css_class("hesper-mode-active");
        } else {
            imp.mode_cycle_button.remove_css_class("hesper-mode-active");
        }

        imp.suppress_signals.set(prev);
    }

    /// 刷新当前播放进度条与时间标签（由 UI 时钟周期调用，拖拽及松手收敛窗口内不覆盖本地预览）。
    pub fn set_position_ms(&self, position_ms: u64, duration_ms: u64) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        let upper = duration_ms.max(1);
        imp.seek_adjustment.set_upper(upper as f64);
        imp.duration_label
            .set_label(&format_duration_ms(duration_ms));
        if let Some(accepted_ms) = imp
            .seek_controller
            .accept_clock_position(position_ms, duration_ms)
        {
            imp.seek_adjustment.set_value(accepted_ms as f64);
            imp.position_label
                .set_label(&format_duration_ms(accepted_ms));
        }
        imp.suppress_signals.set(prev);
    }

    /// 更新锁死 52×52 封面缩略图预览。
    pub fn set_artwork_texture(&self, texture: Option<&gdk::Texture>) {
        self.imp().artwork_frame.set_texture(texture);
    }

    /// 同步右侧播放列表抽屉开关按钮状态。
    pub fn set_queue_drawer_open(&self, open: bool) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.queue_drawer_button.set_active(open);
        imp.suppress_signals.set(prev);
    }

    /// 窄屏（半屏平铺）紧凑模式切换：收起内联音量滑块并收紧左右边距。
    pub fn set_compact(&self, compact: bool) {
        let imp = self.imp();
        imp.volume_scale.set_visible(!compact);
        let margin = if compact { 8 } else { 14 };
        imp.main_row_box.set_margin_start(margin);
        imp.main_row_box.set_margin_end(margin);
        imp.controls_right_box
            .set_spacing(if compact { 2 } else { 4 });
    }

    pub fn badge_button(&self) -> &gtk::Button {
        &self.imp().badge_button
    }

    pub fn play_pause_button(&self) -> &gtk::Button {
        &self.imp().play_pause_button
    }

    pub fn open_lyrics_button(&self) -> &gtk::Button {
        &self.imp().open_lyrics_button
    }

    pub fn artwork_frame(&self) -> &HesperArtworkFrame {
        &self.imp().artwork_frame
    }

    pub fn track_meta_box(&self) -> &gtk::Box {
        &self.imp().track_meta_box
    }

    pub fn track_title_label(&self) -> &gtk::Label {
        &self.imp().track_title_label
    }

    pub fn track_subtitle_label(&self) -> &gtk::Label {
        &self.imp().track_subtitle_label
    }

    pub fn position_label(&self) -> &gtk::Label {
        &self.imp().position_label
    }

    pub fn mode_cycle_button(&self) -> &gtk::Button {
        &self.imp().mode_cycle_button
    }

    pub fn queue_drawer_button(&self) -> &gtk::ToggleButton {
        &self.imp().queue_drawer_button
    }

    pub fn seek_scale(&self) -> &gtk::Scale {
        &self.imp().seek_scale
    }

    pub fn volume_scale(&self) -> &gtk::Scale {
        &self.imp().volume_scale
    }

    pub fn strict_switch(&self) -> &gtk::Switch {
        &self.imp().strict_switch
    }

    pub fn quality_menu_button(&self) -> &gtk::MenuButton {
        &self.imp().quality_menu_button
    }

    pub fn compact_badge_text(&self) -> String {
        self.imp().badge_label.label().to_string()
    }

    pub fn is_volume_locked(&self) -> bool {
        !self.imp().volume_scale.is_sensitive()
    }

    pub fn volume_value(&self) -> f64 {
        self.imp().volume_adjustment.value()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_mm_ss_and_hh_mm_ss_durations() {
        assert_eq!(format_duration_ms(0), "0:00");
        assert_eq!(format_duration_ms(65_000), "1:05");
        assert_eq!(format_duration_ms(3_661_000), "1:01:01");
    }

    #[test]
    fn maps_all_repeat_modes_to_icons_and_tooltips() {
        for repeat in [RepeatMode::Off, RepeatMode::All, RepeatMode::One] {
            assert!(!repeat_mode_icon_name(repeat).is_empty());
            assert!(!repeat_mode_tooltip(repeat).is_empty());
        }
    }

    #[test]
    fn quick_mode_cycles_sequential_all_one_shuffle_without_touching_autoplay() {
        let mut c = PlaybackControlState {
            shuffle: false,
            repeat: RepeatMode::Off,
            autoplay: true,
        };
        assert!(!quick_mode_icon_and_tooltip(c).2);

        let (sh, rp) = quick_mode_next_state(c);
        c.shuffle = sh;
        c.repeat = rp;
        assert_eq!(
            (c.shuffle, c.repeat, c.autoplay),
            (false, RepeatMode::All, true)
        );
        assert_eq!(
            quick_mode_icon_and_tooltip(c).0,
            "media-playlist-repeat-symbolic"
        );

        let (sh, rp) = quick_mode_next_state(c);
        c.shuffle = sh;
        c.repeat = rp;
        assert_eq!(
            (c.shuffle, c.repeat, c.autoplay),
            (false, RepeatMode::One, true)
        );
        assert_eq!(
            quick_mode_icon_and_tooltip(c).0,
            "media-playlist-repeat-song-symbolic"
        );

        let (sh, rp) = quick_mode_next_state(c);
        c.shuffle = sh;
        c.repeat = rp;
        assert_eq!(
            (c.shuffle, c.repeat, c.autoplay),
            (true, RepeatMode::Off, true)
        );
        assert_eq!(
            quick_mode_icon_and_tooltip(c).0,
            "media-playlist-shuffle-symbolic"
        );

        let (sh, rp) = quick_mode_next_state(c);
        c.shuffle = sh;
        c.repeat = rp;
        assert_eq!(
            (c.shuffle, c.repeat, c.autoplay),
            (false, RepeatMode::Off, true)
        );
        assert_eq!(
            quick_mode_icon_and_tooltip(c).0,
            "media-playlist-consecutive-symbolic"
        );
    }
}
