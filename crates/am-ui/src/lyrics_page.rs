//! SPlayer-Next 风格全屏沉浸歌词页 (`resources/ui/lyrics_page.blp`)。

use std::cell::{Cell, OnceCell, RefCell};

use am_core::{DynamicPalette, PlaybackControlState, PlaybackSnapshot, PlaybackState, RepeatMode};
use am_lyrics::{FluidBackgroundView, LyricsView};
use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{CompositeTemplate, gdk, glib, prelude::*};
use libadwaita as adw;

use crate::artwork::HesperArtworkFrame;
use crate::badges::{BadgeTone, describe_badge, describe_playback_error};
use crate::player_bar::{
    dot_css_class, format_duration_ms, quality_btn_css_class, repeat_mode_icon_name,
    repeat_mode_tooltip, volume_icon_name,
};
use crate::window::UiAction;

mod imp {
    use super::*;

    #[derive(CompositeTemplate)]
    #[template(resource = "/io/github/hesper/Hesper/ui/lyrics_page.ui")]
    pub struct HesperLyricsPage {
        #[template_child]
        pub root_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub foreground_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub collapse_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub lyrics_settings_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub lyrics_settings_popover: TemplateChild<gtk::Popover>,
        #[template_child]
        pub offset_value_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub offset_minus_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub offset_reset_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub offset_plus_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub blend_mode_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub translations_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub drawer_toggle_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub body_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub left_column: TemplateChild<gtk::Box>,
        #[template_child]
        pub left_clamp: TemplateChild<adw::Clamp>,
        #[template_child]
        pub left_inner_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub meta_header_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub cover_frame: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub meta_text_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub quality_badge_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub quality_dot: TemplateChild<gtk::Box>,
        #[template_child]
        pub quality_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub seek_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        pub seek_adjustment: TemplateChild<gtk::Adjustment>,
        #[template_child]
        pub position_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub duration_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub shuffle_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub prev_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub play_pause_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub next_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub repeat_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub volume_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub mute_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub volume_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        pub volume_adjustment: TemplateChild<gtk::Adjustment>,
        #[template_child]
        pub lyrics_slot: TemplateChild<gtk::Box>,

        pub fluid_bg: OnceCell<FluidBackgroundView>,
        pub action_tx: RefCell<Option<async_channel::Sender<UiAction>>>,
        pub suppress_signals: Cell<bool>,
        pub duration_ms: Cell<u64>,
        pub last_nonzero_volume: Cell<f32>,
        pub narrow: Cell<bool>,
        pub last_cover_side: Cell<i32>,
        pub pending_cover_resize: Cell<bool>,
    }

    impl Default for HesperLyricsPage {
        fn default() -> Self {
            Self {
                root_overlay: Default::default(),
                foreground_box: Default::default(),
                collapse_button: Default::default(),
                lyrics_settings_button: Default::default(),
                lyrics_settings_popover: Default::default(),
                offset_value_label: Default::default(),
                offset_minus_btn: Default::default(),
                offset_reset_btn: Default::default(),
                offset_plus_btn: Default::default(),
                blend_mode_switch: Default::default(),
                translations_switch: Default::default(),
                drawer_toggle_button: Default::default(),
                body_box: Default::default(),
                left_column: Default::default(),
                left_clamp: Default::default(),
                left_inner_box: Default::default(),
                meta_header_box: Default::default(),
                cover_frame: Default::default(),
                meta_text_box: Default::default(),
                title_label: Default::default(),
                subtitle_label: Default::default(),
                quality_badge_button: Default::default(),
                quality_dot: Default::default(),
                quality_label: Default::default(),
                seek_scale: Default::default(),
                seek_adjustment: Default::default(),
                position_label: Default::default(),
                duration_label: Default::default(),
                shuffle_button: Default::default(),
                prev_button: Default::default(),
                play_pause_button: Default::default(),
                next_button: Default::default(),
                repeat_button: Default::default(),
                volume_row: Default::default(),
                mute_button: Default::default(),
                volume_scale: Default::default(),
                volume_adjustment: Default::default(),
                lyrics_slot: Default::default(),
                fluid_bg: OnceCell::new(),
                action_tx: RefCell::new(None),
                suppress_signals: Cell::new(false),
                duration_ms: Cell::new(0),
                last_nonzero_volume: Cell::new(1.0),
                narrow: Cell::new(false),
                last_cover_side: Cell::new(0),
                pending_cover_resize: Cell::new(false),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperLyricsPage {
        const NAME: &'static str = "HesperLyricsPage";
        type Type = super::HesperLyricsPage;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            HesperArtworkFrame::ensure_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for HesperLyricsPage {
        fn constructed(&self) {
            self.parent_constructed();
            let fluid_bg = FluidBackgroundView::new();
            self.root_overlay.set_child(Some(&fluid_bg));
            let _ = self.fluid_bg.set(fluid_bg);

            self.cover_frame.set_responsive_size(120, 420);
            self.cover_frame.add_css_class("hesper-cover-paused");
            self.obj().wire_signals();
        }
    }

    impl WidgetImpl for HesperLyricsPage {
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if !self.narrow.get() && width >= 760 && height >= 480 {
                let by_h = ((height as f64) * 0.48).round() as i32;
                let by_w = ((width as f64) * 0.35).round() as i32;
                let target_side = by_h.min(by_w).clamp(300, 460);
                if (target_side - self.last_cover_side.get()).abs() >= 12
                    && !self.pending_cover_resize.replace(true)
                {
                    let page_weak = self.obj().downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(page) = page_weak.upgrade() {
                            let imp = page.imp();
                            imp.pending_cover_resize.set(false);
                            if !imp.narrow.get() {
                                imp.last_cover_side.set(target_side);
                                imp.left_clamp.set_maximum_size(target_side);
                                imp.cover_frame.set_responsive_size(120, target_side);
                                imp.left_inner_box.set_size_request(target_side, -1);
                            }
                        }
                    });
                }
            }
        }
    }
    impl BoxImpl for HesperLyricsPage {}
}

glib::wrapper! {
    /// SPlayer-Next 风格全屏沉浸歌词页组件（含 `< 760sp` 窄屏单栏自适应、全页流体背景与轻量设置浮层）。
    pub struct HesperLyricsPage(ObjectSubclass<imp::HesperLyricsPage>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl Default for HesperLyricsPage {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl HesperLyricsPage {
    pub fn new() -> Self {
        Self::default()
    }

    /// 展开歌词页前同步预热 64×64 流体背景纹理与左栏封面尺寸，避免切页动画第 2 帧二次重排跳变。
    pub fn prepare_for_window_size(&self, width: i32, height: i32) {
        let imp = self.imp();
        if let Some(bg) = imp.fluid_bg.get() {
            let _ = bg.ensure_texture_clone();
        }
        if !imp.narrow.get() && width >= 760 && height >= 480 {
            let by_h = ((height as f64) * 0.48).round() as i32;
            let by_w = ((width as f64) * 0.35).round() as i32;
            let target_side = by_h.min(by_w).clamp(300, 460);
            if imp.last_cover_side.get() != target_side {
                imp.pending_cover_resize.set(false);
                imp.last_cover_side.set(target_side);
                imp.left_clamp.set_maximum_size(target_side);
                imp.cover_frame.set_responsive_size(120, target_side);
                imp.left_inner_box.set_size_request(target_side, -1);
            }
        }
    }

    /// 将冻结契约下的 [`LyricsView`] 挂载进右栏槽位，并绑定外层共享 `FluidBackgroundView` 以启用 `Screen` 融合。
    pub fn mount_lyrics_view(&self, lv: &LyricsView) {
        if let Some(bg) = self.imp().fluid_bg.get() {
            lv.bind_shared_background(bg);
        } else {
            lv.set_render_background(false);
        }
        lv.set_immersive_style(true);
        self.imp().lyrics_slot.append(lv);
    }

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

        let page_weak = self.downgrade();
        imp.collapse_button.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::SetLyricsOpen(false));
            }
        });

        let page_weak = self.downgrade();
        imp.drawer_toggle_button.connect_toggled(move |btn| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::ToggleQueueDrawer(btn.is_active()));
            }
        });

        let page_weak = self.downgrade();
        imp.blend_mode_switch.connect_active_notify(move |sw| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetLyricsBlendPlusLighter(sw.is_active()));
            }
        });

        let page_weak = self.downgrade();
        imp.translations_switch.connect_active_notify(move |sw| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetLyricsShowTranslations(sw.is_active()));
            }
        });

        let page_weak = self.downgrade();
        imp.play_pause_button.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::PlayPause);
            }
        });

        let page_weak = self.downgrade();
        imp.prev_button.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::Previous);
            }
        });

        let page_weak = self.downgrade();
        imp.next_button.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::Next);
            }
        });

        let page_weak = self.downgrade();
        imp.shuffle_button.connect_toggled(move |btn| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetShuffle(btn.is_active()));
            }
        });

        let page_weak = self.downgrade();
        imp.repeat_button.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::CycleRepeatMode);
            }
        });

        let page_weak = self.downgrade();
        imp.seek_scale
            .connect_change_value(move |_, _scroll, value| {
                if let Some(page) = page_weak.upgrade()
                    && !page.imp().suppress_signals.get()
                {
                    let duration = page.imp().duration_ms.get();
                    let clamped = value.clamp(0.0, duration.max(1) as f64) as u64;
                    page.imp()
                        .position_label
                        .set_label(&format_duration_ms(clamped));
                    page.emit_action(UiAction::SeekMs(clamped));
                }
                glib::Propagation::Proceed
            });

        let page_weak = self.downgrade();
        imp.volume_scale.connect_value_changed(move |scale| {
            if let Some(page) = page_weak.upgrade() {
                let vol = (scale.value() as f32).clamp(0.0, 1.0);
                if vol > 0.01 {
                    page.imp().last_nonzero_volume.set(vol);
                }
                page.update_volume_visuals(vol, !scale.is_sensitive());
                if !page.imp().suppress_signals.get() {
                    page.emit_action(UiAction::SetVolume(vol));
                }
            }
        });

        let page_weak = self.downgrade();
        imp.mute_button.connect_clicked(move |_| {
            let Some(page) = page_weak.upgrade() else {
                return;
            };
            if !page.imp().volume_scale.is_sensitive() {
                return;
            }
            let current = page.imp().volume_adjustment.value() as f32;
            let next = if current > 0.01 {
                page.imp().last_nonzero_volume.set(current);
                0.0
            } else {
                page.imp().last_nonzero_volume.get().clamp(0.1, 1.0)
            };
            page.imp().volume_adjustment.set_value(f64::from(next));
        });
    }

    fn update_volume_visuals(&self, volume: f32, locked: bool) {
        let imp = self.imp();
        if locked {
            imp.mute_button.set_icon_name("audio-volume-high-symbolic");
            imp.mute_button
                .set_tooltip_text(Some("Volume locked at 100% (Strict Bit-Perfect)"));
        } else {
            imp.mute_button.set_icon_name(volume_icon_name(volume));
            let pct = (volume.clamp(0.0, 1.0) * 100.0).round() as u32;
            imp.mute_button
                .set_tooltip_text(Some(&format!("Volume {pct}% (click to mute)")));
        }
    }

    /// 窄屏（`< 760sp`）自动回退为干净的单栏竖排布局，防止左右平铺裁切。
    pub fn set_narrow(&self, narrow: bool) {
        let imp = self.imp();
        imp.narrow.set(narrow);
        if narrow {
            imp.last_cover_side.set(0);
            imp.left_inner_box.set_size_request(-1, -1);
            imp.foreground_box.set_margin_start(14);
            imp.foreground_box.set_margin_end(14);
            imp.foreground_box.set_margin_top(10);
            imp.foreground_box.set_margin_bottom(12);
            imp.body_box.set_orientation(gtk::Orientation::Vertical);
            imp.body_box.set_spacing(12);
            imp.left_column.set_halign(gtk::Align::Fill);
            imp.left_column.set_valign(gtk::Align::Start);
            imp.left_clamp.set_maximum_size(760);
            imp.left_clamp.set_halign(gtk::Align::Fill);
            imp.meta_header_box
                .set_orientation(gtk::Orientation::Horizontal);
            imp.meta_header_box.set_halign(gtk::Align::Fill);
            imp.meta_header_box.set_spacing(12);
            imp.cover_frame.set_fixed_size(84);
            imp.cover_frame
                .remove_css_class("hesper-lyrics-artwork-frame");
            imp.cover_frame
                .add_css_class("hesper-lyrics-artwork-compact");
            imp.volume_row.set_visible(false);
        } else {
            imp.foreground_box.set_margin_start(32);
            imp.foreground_box.set_margin_end(28);
            imp.foreground_box.set_margin_top(16);
            imp.foreground_box.set_margin_bottom(22);
            imp.body_box.set_orientation(gtk::Orientation::Horizontal);
            imp.body_box.set_spacing(44);
            imp.left_column.set_halign(gtk::Align::Center);
            imp.left_column.set_valign(gtk::Align::Center);
            let raw_side = imp.last_cover_side.get();
            let side = if raw_side == 0 {
                420
            } else {
                raw_side.clamp(300, 460)
            };
            imp.left_clamp.set_maximum_size(side);
            imp.left_clamp.set_halign(gtk::Align::Center);
            imp.meta_header_box
                .set_orientation(gtk::Orientation::Vertical);
            imp.meta_header_box.set_halign(gtk::Align::Fill);
            imp.meta_header_box.set_spacing(24);
            imp.cover_frame.set_responsive_size(120, side);
            imp.cover_frame
                .remove_css_class("hesper-lyrics-artwork-compact");
            imp.cover_frame.add_css_class("hesper-lyrics-artwork-frame");
            imp.volume_row.set_visible(true);
        }
    }

    pub fn is_narrow(&self) -> bool {
        self.imp().narrow.get()
    }

    pub fn bind_snapshot(&self, snap: &PlaybackSnapshot) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);

        if let Some(track) = &snap.current_track {
            imp.title_label.set_label(&track.title);
            let sub = if track.album.is_empty() {
                track.artist.clone()
            } else {
                format!("{} — {}", track.artist, track.album)
            };
            imp.subtitle_label.set_label(&sub);
            imp.duration_ms.set(track.duration_ms);
            imp.seek_adjustment
                .set_upper(track.duration_ms.max(1) as f64);
            imp.duration_label
                .set_label(&format_duration_ms(track.duration_ms));
        } else {
            imp.title_label.set_label("Not Playing");
            imp.subtitle_label.set_label("Select a track to play");
            imp.duration_ms.set(0);
            imp.seek_adjustment.set_upper(100.0);
            imp.seek_adjustment.set_value(0.0);
            imp.position_label.set_label("0:00");
            imp.duration_label.set_label("0:00");
        }

        let is_playing = matches!(snap.state, PlaybackState::Playing);
        if let Some(bg) = imp.fluid_bg.get() {
            bg.set_playing(is_playing);
        }
        if is_playing {
            imp.play_pause_button
                .set_icon_name("media-playback-pause-symbolic");
            imp.play_pause_button.remove_css_class("hesper-play-paused");
            imp.cover_frame.remove_css_class("hesper-cover-paused");
        } else {
            imp.play_pause_button
                .set_icon_name("media-playback-start-symbolic");
            imp.play_pause_button.add_css_class("hesper-play-paused");
            imp.cover_frame.add_css_class("hesper-cover-paused");
        }

        imp.volume_scale.set_sensitive(!snap.strict_bit_perfect);
        imp.mute_button.set_sensitive(!snap.strict_bit_perfect);
        if snap.strict_bit_perfect {
            imp.volume_adjustment.set_value(1.0);
            self.update_volume_visuals(1.0, true);
        } else {
            let clamped = snap.volume.clamp(0.0, 1.0);
            if clamped > 0.01 {
                imp.last_nonzero_volume.set(clamped);
            }
            imp.volume_adjustment.set_value(f64::from(clamped));
            self.update_volume_visuals(clamped, false);
        }

        let details = if let PlaybackState::Error(err) = &snap.state {
            describe_playback_error(err)
        } else {
            describe_badge(&snap.badge)
        };
        for tone in [
            BadgeTone::Green,
            BadgeTone::Yellow,
            BadgeTone::Error,
            BadgeTone::Neutral,
        ] {
            imp.quality_dot.remove_css_class(dot_css_class(tone));
            imp.quality_badge_button
                .remove_css_class(quality_btn_css_class(tone));
        }
        imp.quality_dot.add_css_class(dot_css_class(details.tone));
        imp.quality_badge_button
            .add_css_class(quality_btn_css_class(details.tone));
        imp.quality_label.set_label(&details.pill_text);
        imp.quality_badge_button
            .set_tooltip_text(Some(&details.headline));

        imp.suppress_signals.set(prev);
    }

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

    pub fn set_artwork_texture(&self, texture: Option<&gdk::Texture>) {
        self.imp().cover_frame.set_texture(texture);
    }

    pub fn set_palette(&self, palette: &DynamicPalette) {
        if let Some(bg) = self.imp().fluid_bg.get() {
            bg.set_palette(palette);
        }
    }

    pub fn set_playback_controls(&self, controls: PlaybackControlState) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);

        imp.shuffle_button.set_active(controls.shuffle);
        imp.shuffle_button
            .set_tooltip_text(Some(if controls.shuffle {
                "Shuffle: On"
            } else {
                "Shuffle: Off"
            }));
        if controls.shuffle {
            imp.shuffle_button.add_css_class("hesper-mode-active");
        } else {
            imp.shuffle_button.remove_css_class("hesper-mode-active");
        }

        imp.repeat_button
            .set_icon_name(repeat_mode_icon_name(controls.repeat));
        imp.repeat_button
            .set_tooltip_text(Some(repeat_mode_tooltip(controls.repeat)));
        if controls.repeat == RepeatMode::Off {
            imp.repeat_button.remove_css_class("hesper-mode-active");
        } else {
            imp.repeat_button.add_css_class("hesper-mode-active");
        }

        imp.suppress_signals.set(prev);
    }

    pub fn set_offset_ms(&self, offset_ms: i32) {
        self.imp()
            .offset_value_label
            .set_label(&format!("{offset_ms:+} ms"));
    }

    pub fn set_blend_plus_lighter(&self, enabled: bool) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.blend_mode_switch.set_active(enabled);
        imp.suppress_signals.set(prev);
    }

    pub fn set_show_translations(&self, show: bool) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.translations_switch.set_active(show);
        imp.suppress_signals.set(prev);
    }

    pub fn set_queue_drawer_open(&self, open: bool) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.drawer_toggle_button.set_active(open);
        imp.suppress_signals.set(prev);
    }

    pub fn cover_frame(&self) -> &HesperArtworkFrame {
        &self.imp().cover_frame
    }

    pub fn quality_badge_button(&self) -> &gtk::Button {
        &self.imp().quality_badge_button
    }

    pub fn lyrics_settings_button(&self) -> &gtk::MenuButton {
        &self.imp().lyrics_settings_button
    }

    pub fn blend_mode_switch(&self) -> &gtk::Switch {
        &self.imp().blend_mode_switch
    }

    pub fn translations_switch(&self) -> &gtk::Switch {
        &self.imp().translations_switch
    }

    pub fn offset_minus_btn(&self) -> &gtk::Button {
        &self.imp().offset_minus_btn
    }

    pub fn offset_reset_btn(&self) -> &gtk::Button {
        &self.imp().offset_reset_btn
    }

    pub fn offset_plus_btn(&self) -> &gtk::Button {
        &self.imp().offset_plus_btn
    }
}
