//! 模块化底部 M3 Tonal 播放控制栏 (`resources/ui/player_bar.blp`)。

use std::cell::{Cell, RefCell};

use am_core::{BitPerfectBadge, PlaybackError, PlaybackSnapshot, PlaybackState};
use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{CompositeTemplate, gdk, glib, prelude::*};

use crate::badges::{BadgeDetails, BadgeTone, describe_badge, describe_playback_error};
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

mod imp {
    use super::*;

    #[derive(Default, CompositeTemplate)]
    #[template(resource = "/io/github/hesper/Hesper/ui/player_bar.ui")]
    pub struct HesperPlayerBar {
        #[template_child]
        pub artwork_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub cover_picture: TemplateChild<gtk::Picture>,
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
        pub badge_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub badge_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub strict_toggle: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub volume_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        pub volume_adjustment: TemplateChild<gtk::Adjustment>,
        #[template_child]
        pub lyrics_toggle_button: TemplateChild<gtk::ToggleButton>,

        pub action_tx: RefCell<Option<async_channel::Sender<UiAction>>>,
        pub suppress_signals: Cell<bool>,
        pub duration_ms: Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperPlayerBar {
        const NAME: &'static str = "HesperPlayerBar";
        type Type = super::HesperPlayerBar;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for HesperPlayerBar {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().wire_signals();
        }
    }

    impl WidgetImpl for HesperPlayerBar {}
    impl BoxImpl for HesperPlayerBar {}
}

glib::wrapper! {
    /// 底部 M3 Tonal 播放控制栏组件。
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
        imp.strict_toggle.connect_toggled(move |btn| {
            if let Some(bar) = bar_weak.upgrade() {
                let active = btn.is_active();
                bar.update_strict_visual(active);
                if !bar.imp().suppress_signals.get() {
                    bar.emit_action(UiAction::SetStrictBitPerfect(active));
                }
            }
        });

        let bar_weak = self.downgrade();
        imp.volume_scale.connect_value_changed(move |scale| {
            if let Some(bar) = bar_weak.upgrade()
                && !bar.imp().suppress_signals.get()
            {
                let vol = (scale.value() as f32).clamp(0.0, 1.0);
                bar.emit_action(UiAction::SetVolume(vol));
            }
        });

        let bar_weak = self.downgrade();
        imp.seek_scale
            .connect_change_value(move |_, _scroll, value| {
                if let Some(bar) = bar_weak.upgrade()
                    && !bar.imp().suppress_signals.get()
                {
                    let duration = bar.imp().duration_ms.get();
                    let clamped = value.clamp(0.0, duration.max(1) as f64) as u64;
                    bar.imp()
                        .position_label
                        .set_label(&format_duration_ms(clamped));
                    bar.emit_action(UiAction::SeekMs(clamped));
                }
                glib::Propagation::Proceed
            });
    }

    fn update_strict_visual(&self, strict: bool) {
        let imp = self.imp();
        if strict {
            imp.strict_toggle.add_css_class("hesper-strict-active");
            imp.volume_scale.set_sensitive(false);
            let prev = imp.suppress_signals.replace(true);
            imp.volume_adjustment.set_value(1.0);
            imp.suppress_signals.set(prev);
        } else {
            imp.strict_toggle.remove_css_class("hesper-strict-active");
            imp.volume_scale.set_sensitive(true);
        }
    }

    /// 绑定实时 `BitPerfectBadge`。
    pub fn set_badge(&self, badge: &BitPerfectBadge) {
        let details = describe_badge(badge);
        self.apply_badge_details(&details);
    }

    /// 在 `PlaybackState::Error` 时展示红色错误徽章（包括 `ClockMismatch`）。
    pub fn set_playback_error_badge(&self, err: &PlaybackError) {
        let details = describe_playback_error(err);
        self.apply_badge_details(&details);
    }

    fn apply_badge_details(&self, details: &BadgeDetails) {
        let label = &self.imp().badge_label;
        for tone in [
            BadgeTone::Green,
            BadgeTone::Yellow,
            BadgeTone::Error,
            BadgeTone::Neutral,
        ] {
            if let Some(cls) = tone.css_class() {
                label.remove_css_class(cls);
            }
        }
        if let Some(cls) = details.tone.css_class() {
            label.add_css_class(cls);
        }
        label.set_label(&details.pill_text);
        self.imp()
            .badge_button
            .set_tooltip_text(Some(&details.headline));
    }

    /// 将 `PlaybackSnapshot` 绑定到播放栏控件（Strict 模式自动锁音量至 100%）。
    pub fn bind_snapshot(&self, snap: &PlaybackSnapshot) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);

        if let Some(track) = &snap.current_track {
            imp.track_title_label.set_label(&track.title);
            let subtitle = if track.album.is_empty() {
                track.artist.clone()
            } else {
                format!("{} — {}", track.artist, track.album)
            };
            imp.track_subtitle_label.set_label(&subtitle);
            imp.duration_ms.set(track.duration_ms);
            imp.seek_adjustment
                .set_upper(track.duration_ms.max(1) as f64);
            imp.duration_label
                .set_label(&format_duration_ms(track.duration_ms));
        } else {
            imp.track_title_label.set_label("Not Playing");
            imp.track_subtitle_label
                .set_label("Select a track or import Apple Music cookies");
            imp.duration_ms.set(0);
            imp.seek_adjustment.set_upper(100.0);
            imp.seek_adjustment.set_value(0.0);
            imp.position_label.set_label("0:00");
            imp.duration_label.set_label("0:00");
        }

        let is_playing = matches!(snap.state, PlaybackState::Playing);
        imp.play_pause_button.set_icon_name(if is_playing {
            "media-playback-pause-symbolic"
        } else {
            "media-playback-start-symbolic"
        });

        imp.strict_toggle.set_active(snap.strict_bit_perfect);
        self.update_strict_visual(snap.strict_bit_perfect);

        if !snap.strict_bit_perfect {
            imp.volume_adjustment
                .set_value(f64::from(snap.volume.clamp(0.0, 1.0)));
        }

        if let PlaybackState::Error(err) = &snap.state {
            self.set_playback_error_badge(err);
        } else {
            self.set_badge(&snap.badge);
        }

        imp.suppress_signals.set(prev);
    }

    /// 刷新当前播放进度条与时间标签（由 UI 时钟周期调用，不触发 Seek 回环）。
    pub fn set_position_ms(&self, position_ms: u64, duration_ms: u64) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        let upper = duration_ms.max(1);
        imp.duration_ms.set(duration_ms);
        imp.seek_adjustment.set_upper(upper as f64);
        imp.seek_adjustment.set_value(position_ms.min(upper) as f64);
        imp.position_label
            .set_label(&format_duration_ms(position_ms.min(upper)));
        imp.duration_label
            .set_label(&format_duration_ms(duration_ms));
        imp.suppress_signals.set(prev);
    }

    /// 更新封面纹理预览（在后台解码完成后由主线程传入 `Option<&gdk::Texture>`）。
    pub fn set_artwork_texture(&self, texture: Option<&gdk::Texture>) {
        let imp = self.imp();
        if let Some(tex) = texture {
            imp.cover_picture.set_paintable(Some(tex));
            imp.artwork_stack.set_visible_child_name("image");
        } else {
            imp.cover_picture.set_paintable(gdk::Paintable::NONE);
            imp.artwork_stack.set_visible_child_name("fallback");
        }
    }

    /// 同步歌词展开按钮状态。
    pub fn set_lyrics_open(&self, open: bool) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.lyrics_toggle_button.set_active(open);
        imp.suppress_signals.set(prev);
    }

    pub fn badge_button(&self) -> &gtk::Button {
        &self.imp().badge_button
    }

    pub fn lyrics_toggle_button(&self) -> &gtk::ToggleButton {
        &self.imp().lyrics_toggle_button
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
}
