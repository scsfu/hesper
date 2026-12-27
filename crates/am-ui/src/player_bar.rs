//! 模块化底部 M3 Tonal 播放控制栏 (`resources/ui/player_bar.blp`)。

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use am_core::{
    AudioClockReader, AudioQualityPriority, BitPerfectBadge, PlaybackControlState, PlaybackError,
    PlaybackSnapshot, PlaybackState, RepeatMode,
};
use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{CompositeTemplate, gdk, glib, prelude::*};

use crate::artwork::{ARTWORK_CROSSFADE_MS, HesperArtworkFrame};
use crate::badges::{BadgeDetails, BadgeTone, describe_badge, describe_playback_error};
use crate::seek::{SeekScaleController, SmoothClockSampler};
use crate::window::UiAction;

/// 底部音质弹窗中当前播放曲目的单个音质档位选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackQualityOption {
    pub tier: AudioQualityPriority,
    pub available: bool,
    pub active: bool,
    pub detail: Option<String>,
}

/// 底部音质弹窗中当前播放曲目的临时音质切换状态（绝不修改全局设置）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackQualityState {
    pub track_id: String,
    /// 当前已解析的流，切换时仍与实际播放档位一致。
    pub stream_description: String,
    pub switching: bool,
    pub options: Vec<TrackQualityOption>,
}

fn quality_tier_label(tier: AudioQualityPriority) -> &'static str {
    match tier {
        AudioQualityPriority::DolbyAtmos => am_core::tr("Dolby Atmos"),
        AudioQualityPriority::HiResLossless => am_core::tr("Hi-Res Lossless"),
        AudioQualityPriority::Lossless48k => am_core::tr("Lossless"),
        AudioQualityPriority::HighQualityAac => "AAC",
    }
}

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
        RepeatMode::Off => am_core::tr("Repeat: Off (click for Repeat All)"),
        RepeatMode::All => am_core::tr("Repeat: All (click for Repeat One)"),
        RepeatMode::One => am_core::tr("Repeat: One (click to turn Off)"),
    }
}

pub fn shuffle_tooltip(enabled: bool) -> &'static str {
    shuffle_tooltip_for(enabled, am_core::active_language())
}

fn shuffle_tooltip_for(enabled: bool, lang: am_core::ResolvedLanguage) -> &'static str {
    if enabled {
        am_core::tr_for(lang, "Shuffle: On")
    } else {
        am_core::tr_for(lang, "Shuffle: Off")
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

/// A restored queue entry (zero channels) contains only catalogue estimates.
/// Keep the last verified source across incomplete updates of the same track.
pub(crate) enum SourceQuality {
    Tier(AudioQualityPriority),
    Codec(String),
}

impl SourceQuality {
    pub(crate) fn update(source: &RefCell<Option<Self>>, snap: &PlaybackSnapshot) {
        if let Some(next) = Self::decoded(snap) {
            source.replace(Some(next));
        }
    }

    fn decoded(snap: &PlaybackSnapshot) -> Option<Self> {
        use AudioQualityPriority::*;
        if matches!(
            snap.badge,
            BitPerfectBadge::AtmosRendered { .. } | BitPerfectBadge::PassthroughIec61937 { .. }
        ) {
            return Some(Self::Tier(DolbyAtmos));
        }
        let track = snap.current_track.as_ref().filter(|t| t.channels > 0)?;
        let codec = track.codec.trim().to_ascii_uppercase();
        let tier = match codec.as_str() {
            "" | "UNKNOWN" => return None,
            "EAC3" | "EC-3" | "E-AC-3" => DolbyAtmos,
            "AAC" | "AAC_LATM" | "AAC_FIXED" => HighQualityAac,
            name if matches!(name, "ALAC" | "FLAC" | "PCM") || name.starts_with("PCM_") => {
                match track.sample_rate_hz {
                    0 => return None,
                    1..=48_000 => Lossless48k,
                    _ => HiResLossless,
                }
            }
            "MP3FLOAT" => return Some(Self::Codec("MP3".into())),
            _ => return Some(Self::Codec(codec)),
        };
        Some(Self::Tier(tier))
    }
}

pub(crate) fn apply_quality_badge<'a>(
    button: &gtk::MenuButton,
    icon: &gtk::Image,
    source: Option<&'a SourceQuality>,
    details: &BadgeDetails,
) -> &'a str {
    use AudioQualityPriority::*;
    use SourceQuality::*;
    let (label, symbol) = match source {
        Some(Tier(DolbyAtmos)) => ("Atmos", Some("hesper-dolby-atmos-symbolic")),
        Some(Tier(HiResLossless)) => ("Hi-Res", Some("hesper-lossless-symbolic")),
        Some(Tier(Lossless48k)) => ("Lossless", Some("hesper-lossless-symbolic")),
        Some(Tier(HighQualityAac)) => ("AAC", None),
        Some(Codec(codec)) => (codec.as_str(), None),
        None if details.tone == BadgeTone::Error => (am_core::tr("Error"), None),
        None => (am_core::tr("Audio"), None),
    };
    icon.set_icon_name(symbol);
    // The solid Double D mark fills 10.8/17 of its viewport, versus 10/19
    // for the waveform. Match the cap height of the adjacent tier label.
    icon.set_pixel_size(if matches!(source, Some(Tier(DolbyAtmos))) {
        14
    } else {
        18
    });
    icon.set_visible(symbol.is_some());
    for tone in [
        BadgeTone::Green,
        BadgeTone::Yellow,
        BadgeTone::Error,
        BadgeTone::Neutral,
    ] {
        if tone == details.tone {
            button.add_css_class(quality_btn_css_class(tone));
        } else {
            button.remove_css_class(quality_btn_css_class(tone));
        }
    }
    button.set_tooltip_text(Some(&details.headline));
    button.update_property(&[gtk::accessible::Property::Description(&details.headline)]);
    label
}

fn quality_btn_css_class(tone: BadgeTone) -> &'static str {
    match tone {
        BadgeTone::Green => "hesper-quality-ok",
        BadgeTone::Yellow => "hesper-quality-warning",
        BadgeTone::Error => "hesper-quality-error",
        BadgeTone::Neutral => "hesper-quality-neutral",
    }
}

mod track_trigger_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct TrackTriggerLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for TrackTriggerLayout {
        const NAME: &'static str = "HesperTrackTriggerLayout";
        type Type = super::TrackTriggerLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for TrackTriggerLayout {}

    impl LayoutManagerImpl for TrackTriggerLayout {
        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else {
                return (0, 0, -1, -1);
            };
            let (minimum, natural, _, _) = child.measure(orientation, for_size);
            // Keep the start slot's natural width at the ellipsized minimum
            // so long track names cannot displace the center. The slot expands
            // up to the transport controls while the cover stays fixed at 56px.
            let natural = if orientation == gtk::Orientation::Horizontal {
                minimum
            } else {
                natural
            };
            (minimum, natural, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            if width > 0
                && height > 0
                && let Some(child) = widget.first_child().filter(WidgetExt::should_layout)
            {
                let (_, child_nat_h, _, _) = child.measure(gtk::Orientation::Vertical, width);
                let child_h = child_nat_h.clamp(1, height);
                let y_offset = ((height - child_h) as f32 * 0.5).round();
                let transform = (y_offset.abs() > 0.0).then(|| {
                    gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(0.0, y_offset))
                });
                child.allocate(width, child_h, -1, transform);
            }
        }
    }
}

glib::wrapper! {
    pub struct TrackTriggerLayout(ObjectSubclass<track_trigger_layout_imp::TrackTriggerLayout>)
        @extends gtk::LayoutManager;
}

fn compute_pango_optical_dy(label: &gtk::Label) -> f32 {
    let (ink, logical) = label.layout().extents();
    if ink.height() <= 0 || logical.height() <= 0 {
        return 0.0;
    }
    let logical_mid = logical.y() as f32 + logical.height() as f32 * 0.5;
    let ink_mid = ink.y() as f32 + ink.height() as f32 * 0.5;
    ((logical_mid - ink_mid) / gtk::pango::SCALE as f32).clamp(-6.0, 6.0)
}

#[derive(Clone, Copy, Default)]
enum InkAlignment {
    #[default]
    Natural,
    RightEdge,
    LastPixelCenter,
}

mod optical_center_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct OpticalCenterLayout {
        pub last_dy: Cell<f32>,
        pub(super) alignment: Cell<InkAlignment>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for OpticalCenterLayout {
        const NAME: &'static str = "HesperOpticalCenterLayout";
        type Type = super::OpticalCenterLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for OpticalCenterLayout {}

    impl LayoutManagerImpl for OpticalCenterLayout {
        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else {
                return (0, 0, -1, -1);
            };
            let (minimum, natural, _, _) = child.measure(orientation, for_size);
            (minimum, natural, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            if width > 0
                && height > 0
                && let Some(child) = widget.first_child().filter(WidgetExt::should_layout)
            {
                let (_, child_nat_h, _, _) = child.measure(gtk::Orientation::Vertical, width);
                let child_h = child_nat_h.max(1);
                let (dy, x_offset, y_offset) =
                    if let Some(label) = child.downcast_ref::<gtk::Label>() {
                        let dy = compute_pango_optical_dy(label);
                        let (_, logical) = label.layout().extents();
                        let scale = gtk::pango::SCALE as f32;
                        let logical_mid_local =
                            (logical.y() as f32 + logical.height() as f32 * 0.5) / scale;
                        let y_offset = (height as f32 * 0.5) - logical_mid_local + dy;
                        let x_offset = match self.alignment.get() {
                            InkAlignment::Natural => 0.0,
                            InkAlignment::RightEdge => {
                                let (ink, logical) = label.layout().pixel_extents();
                                (logical.width() - ink.x() - ink.width()) as f32
                            }
                            InkAlignment::LastPixelCenter => {
                                // A rounded digit can barely touch the last pixel
                                // of its enclosing rectangle. Keep its edge halfway
                                // into that pixel so the painted gap stays constant.
                                let (ink, _) = label.layout().extents();
                                width as f32 - 0.5 - (ink.x() + ink.width()) as f32 / scale
                            }
                        };
                        (dy, x_offset, y_offset)
                    } else {
                        (0.0, 0.0, (height - child_h) as f32 * 0.5)
                    };
                self.last_dy.set(dy);
                if x_offset != 0.0 || y_offset.abs() > 1e-3 {
                    let transform = gtk::gsk::Transform::new()
                        .translate(&gtk::graphene::Point::new(x_offset, y_offset));
                    child.allocate(width, child_h, -1, Some(transform));
                } else {
                    child.allocate(width, child_h, -1, None);
                }
            }
        }
    }
}

glib::wrapper! {
    /// Centers a single label's visible Pango `ink_rect` vertically within its allocated logical box
    /// without altering widget margins or capsule height.
    pub struct OpticalCenterLayout(ObjectSubclass<optical_center_layout_imp::OpticalCenterLayout>)
        @extends gtk::LayoutManager;
}

impl OpticalCenterLayout {
    pub fn last_dy(&self) -> f32 {
        self.imp().last_dy.get()
    }
}

// Keep the outgoing label intact for GtkStack's native crossfade. Only
// switch pages when the displayed string changes, never on clock updates.
struct TrackText<'a> {
    stack: &'a gtk::Stack,
    current: &'a gtk::Label,
    next: &'a gtk::Label,
}

impl<'a> TrackText<'a> {
    fn new(stack: &'a gtk::Stack, a: &'a gtk::Label, b: &'a gtk::Label) -> Self {
        let (current, next) = if stack.visible_child().as_ref() == Some(b.upcast_ref()) {
            (b, a)
        } else {
            (a, b)
        };
        Self {
            stack,
            current,
            next,
        }
    }

    fn update(self, text: &str) {
        if self.current.label() == text {
            return;
        }
        if self.stack.is_mapped() {
            self.next.set_label(text);
            self.stack.set_visible_child(self.next);
        } else {
            self.current.set_label(text);
        }
    }
}

mod imp {
    use super::*;

    #[derive(CompositeTemplate)]
    #[template(resource = "/io/github/scsfu/Hesper/ui/player_bar.ui")]
    pub struct HesperPlayerBar {
        #[template_child]
        pub main_row_box: TemplateChild<gtk::CenterBox>,
        #[template_child]
        pub controls_right_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub track_trigger_slot: TemplateChild<gtk::Box>,
        #[template_child]
        pub open_lyrics_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub track_info_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub artwork_frame: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub track_meta_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub title_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub track_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub track_title_alt: TemplateChild<gtk::Label>,
        #[template_child]
        pub subtitle_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub subtitle_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub track_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub track_subtitle_alt: TemplateChild<gtk::Label>,
        #[template_child]
        pub transport_buttons_box: TemplateChild<gtk::Box>,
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
        pub badge_group: TemplateChild<gtk::Box>,
        #[template_child]
        pub live_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub time_display_box: TemplateChild<gtk::Box>,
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
        pub quality_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub badge_label_slot: TemplateChild<gtk::Box>,
        #[template_child]
        pub badge_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub quality_headline_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub quality_explanation_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub quality_switcher_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub quality_switcher_heading: TemplateChild<gtk::Label>,
        #[template_child]
        pub quality_options_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub strict_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub volume_menu_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub volume_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub mute_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub volume_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        pub volume_adjustment: TemplateChild<gtk::Adjustment>,
        #[template_child]
        pub volume_percent_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub queue_drawer_button: TemplateChild<gtk::ToggleButton>,

        pub action_tx: RefCell<Option<async_channel::Sender<UiAction>>>,
        pub suppress_signals: Cell<bool>,
        pub(crate) seek_controller: SeekScaleController,
        pub current_track_id: RefCell<Option<String>>,
        pub last_nonzero_volume: Cell<f32>,
        pub controls: Cell<PlaybackControlState>,
        pub clock_reader: RefCell<Option<Arc<dyn AudioClockReader>>>,
        pub clock_sampler: RefCell<SmoothClockSampler>,
        pub show_time: Cell<bool>,
        pub is_playing: Cell<bool>,
        pub duration_ms: Cell<u64>,
        pub has_valid_clock_sample: Cell<bool>,
        pub seek_tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub last_badge: RefCell<BitPerfectBadge>,
        pub last_error: RefCell<Option<PlaybackError>>,
        pub track_quality_state: RefCell<Option<TrackQualityState>>,
        pub(super) decoded_source: RefCell<Option<SourceQuality>>,
        pub resolved_tier: Cell<Option<AudioQualityPriority>>,
        pub decoded_stream: RefCell<Option<String>>,
    }

    impl Default for HesperPlayerBar {
        fn default() -> Self {
            Self {
                main_row_box: Default::default(),
                controls_right_box: Default::default(),
                track_trigger_slot: Default::default(),
                open_lyrics_button: Default::default(),
                track_info_box: Default::default(),
                artwork_frame: Default::default(),
                track_meta_box: Default::default(),
                title_stack: Default::default(),
                track_title_label: Default::default(),
                track_title_alt: Default::default(),
                subtitle_revealer: Default::default(),
                subtitle_stack: Default::default(),
                track_subtitle_label: Default::default(),
                track_subtitle_alt: Default::default(),
                transport_buttons_box: Default::default(),
                shuffle_button: Default::default(),
                prev_button: Default::default(),
                play_pause_button: Default::default(),
                next_button: Default::default(),
                repeat_button: Default::default(),
                badge_group: Default::default(),
                live_label: Default::default(),
                time_display_box: Default::default(),
                position_label: Default::default(),
                seek_scale: Default::default(),
                seek_adjustment: Default::default(),
                duration_label: Default::default(),
                quality_menu_button: Default::default(),
                quality_popover: Default::default(),
                quality_icon: Default::default(),
                badge_label_slot: Default::default(),
                badge_label: Default::default(),
                quality_headline_label: Default::default(),
                quality_explanation_label: Default::default(),
                quality_switcher_section: Default::default(),
                quality_switcher_heading: Default::default(),
                quality_options_box: Default::default(),
                strict_switch: Default::default(),
                volume_menu_button: Default::default(),
                volume_box: Default::default(),
                mute_button: Default::default(),
                volume_scale: Default::default(),
                volume_adjustment: Default::default(),
                volume_percent_label: Default::default(),
                queue_drawer_button: Default::default(),
                action_tx: RefCell::new(None),
                suppress_signals: Cell::new(false),
                seek_controller: SeekScaleController::new(),
                current_track_id: RefCell::new(None),
                last_nonzero_volume: Cell::new(1.0),
                controls: Cell::new(PlaybackControlState::default()),
                clock_reader: RefCell::new(None),
                clock_sampler: RefCell::new(SmoothClockSampler::new()),
                show_time: Cell::new(true),
                is_playing: Cell::new(false),
                duration_ms: Cell::new(0),
                has_valid_clock_sample: Cell::new(false),
                seek_tick_id: RefCell::new(None),
                last_badge: RefCell::new(BitPerfectBadge::Inactive),
                last_error: RefCell::new(None),
                track_quality_state: RefCell::new(None),
                decoded_source: RefCell::new(None),
                resolved_tier: Cell::new(None),
                decoded_stream: RefCell::default(),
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
            crate::quality_badge_layout::HesperBadgeLabelSlot::ensure_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for HesperPlayerBar {
        fn constructed(&self) {
            self.parent_constructed();
            self.artwork_frame.set_fixed_size(56);
            self.artwork_frame.enable_picture_crossfade();
            self.title_stack
                .set_transition_duration(ARTWORK_CROSSFADE_MS);
            self.track_trigger_slot
                .set_layout_manager(Some(glib::Object::new::<TrackTriggerLayout>()));
            crate::quality_badge_layout::install(&self.quality_menu_button);
            // Center the digits and slash on the same axis as the badge.
            let mut child = self.time_display_box.first_child();
            while let Some(slot) = child {
                child = slot.next_sibling();
                let layout = glib::Object::new::<OpticalCenterLayout>();
                if slot.first_child().as_ref() == Some(self.duration_label.upcast_ref()) {
                    layout.imp().alignment.set(InkAlignment::LastPixelCenter);
                }
                slot.set_layout_manager(Some(layout));
            }
            self.obj().wire_signals();
        }

        fn dispose(&self) {
            if let Some(id) = self.seek_tick_id.borrow_mut().take() {
                id.remove();
            }
            self.seek_controller.cancel_pending_timer();
            self.dispose_template();
        }
    }

    impl WidgetImpl for HesperPlayerBar {
        fn map(&self) {
            self.parent_map();
            self.clock_sampler.borrow_mut().reset();
            self.has_valid_clock_sample.set(false);
            self.obj().sync_seek_tick_state();
        }

        fn unmap(&self) {
            if let Some(id) = self.seek_tick_id.borrow_mut().take() {
                id.remove();
            }
            self.clock_sampler.borrow_mut().reset();
            self.has_valid_clock_sample.set(false);
            self.parent_unmap();
        }
    }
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

    /// 注入无锁 PipeWire 音频时钟接口，驱动底栏进度条按 VSync 帧级平滑推进。
    pub fn set_clock_reader(&self, reader: Arc<dyn AudioClockReader>) {
        *self.imp().clock_reader.borrow_mut() = Some(reader);
        self.imp().clock_sampler.borrow_mut().reset();
        self.imp().has_valid_clock_sample.set(false);
        self.sync_seek_tick_state();
    }

    fn sync_seek_tick_state(&self) {
        let imp = self.imp();
        let need_tick = self.is_mapped()
            && imp.is_playing.get()
            && imp.duration_ms.get() > 0
            && imp.clock_reader.borrow().is_some();

        if need_tick && imp.seek_tick_id.borrow().is_none() {
            let tick_id = self
                .add_tick_callback(|widget, frame_clock| widget.on_seek_frame_tick(frame_clock));
            *imp.seek_tick_id.borrow_mut() = Some(tick_id);
        } else if !need_tick && let Some(id) = imp.seek_tick_id.borrow_mut().take() {
            id.remove();
            imp.has_valid_clock_sample.set(false);
        }
    }

    fn on_seek_frame_tick(&self, frame_clock: &gdk::FrameClock) -> glib::ControlFlow {
        let imp = self.imp();
        if !self.is_mapped() || !imp.is_playing.get() || imp.duration_ms.get() == 0 {
            *imp.seek_tick_id.borrow_mut() = None;
            imp.has_valid_clock_sample.set(false);
            return glib::ControlFlow::Break;
        }

        let frame_time_ns = (frame_clock.frame_time().max(0) as u64).saturating_mul(1_000);
        let dur_ms = imp.duration_ms.get();
        let sampled = imp
            .clock_reader
            .borrow()
            .as_deref()
            .and_then(|r| imp.clock_sampler.borrow_mut().sample(r, frame_time_ns));

        if let Some((pos_f64, _pos_u64, _clock_playing)) = sampled {
            imp.has_valid_clock_sample.set(true);
            if let Some(accepted_f64) = imp
                .seek_controller
                .accept_clock_position_f64(pos_f64, dur_ms)
            {
                let prev = imp.suppress_signals.replace(true);
                if (imp.seek_adjustment.value() - accepted_f64).abs() > 0.05 {
                    imp.seek_adjustment.set_value(accepted_f64);
                }
                imp.seek_controller.sync_position_label_if_changed(
                    &imp.position_label,
                    accepted_f64.round() as u64,
                );
                imp.suppress_signals.set(prev);
            }
        }
        glib::ControlFlow::Continue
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
        imp.shuffle_button.connect_toggled(move |btn| {
            if let Some(bar) = bar_weak.upgrade()
                && !bar.imp().suppress_signals.get()
            {
                bar.emit_action(UiAction::SetShuffle(btn.is_active()));
            }
        });

        let bar_weak = self.downgrade();
        imp.repeat_button.connect_clicked(move |_| {
            if let Some(bar) = bar_weak.upgrade() {
                bar.emit_action(UiAction::CycleRepeatMode);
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

        let wire_volume_scroll = |widget: &gtk::Widget| {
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
            widget.add_controller(scroll_ctrl);
        };
        wire_volume_scroll(imp.volume_box.upcast_ref());
        wire_volume_scroll(imp.volume_menu_button.upcast_ref());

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
        imp.volume_percent_label.set_label(&format!("{pct}%"));
        if locked {
            imp.mute_button.set_icon_name("audio-volume-high-symbolic");
            imp.volume_menu_button
                .set_icon_name("audio-volume-high-symbolic");
            imp.mute_button.set_tooltip_text(Some(am_core::tr(
                "Volume locked at 100% (Strict Bit-Perfect)",
            )));
            imp.volume_menu_button.set_tooltip_text(Some(am_core::tr(
                "Volume locked at 100% (Strict Bit-Perfect)",
            )));
        } else {
            let icon = volume_icon_name(volume);
            imp.mute_button.set_icon_name(icon);
            imp.volume_menu_button.set_icon_name(icon);
            let zh = am_core::active_language() == am_core::ResolvedLanguage::ZhCn;
            let mute_tip = if zh {
                format!("音量 {pct}%（点击静音）")
            } else {
                format!("Volume {pct}% (click to mute)")
            };
            let menu_tip = if zh {
                format!("音量 {pct}%（点击展开滑块，滚轮调节）")
            } else {
                format!("Volume {pct}% (click for slider, scroll to adjust)")
            };
            imp.mute_button.set_tooltip_text(Some(&mute_tip));
            imp.volume_menu_button.set_tooltip_text(Some(&menu_tip));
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
        *self.imp().last_badge.borrow_mut() = badge.clone();
        *self.imp().last_error.borrow_mut() = None;
        self.refresh_badge();
    }

    /// 在 `PlaybackState::Error` 时展示红色错误徽章（包括 `ClockMismatch`）。
    pub fn set_playback_error_badge(&self, err: &PlaybackError) {
        *self.imp().last_error.borrow_mut() = Some(err.clone());
        self.refresh_badge();
    }

    pub(crate) fn output_status(&self) -> BadgeDetails {
        let imp = self.imp();
        if let Some(err) = imp.last_error.borrow().as_ref() {
            describe_playback_error(err)
        } else {
            describe_badge(&imp.last_badge.borrow())
        }
    }

    fn refresh_badge(&self) {
        self.apply_badge_details(&self.output_status());
    }

    /// 语言切换后刷新底栏动态音频状态、未播占位与悬浮提示。
    pub fn refresh_dynamic_translations(&self) {
        let imp = self.imp();
        self.refresh_badge();
        if imp.current_track_id.borrow().is_none() {
            self.track_title_label()
                .set_label(am_core::tr("Not Playing"));
            self.track_subtitle_label()
                .set_label(am_core::tr("Select a track or import cookies"));
        }
        let controls = imp.controls.get();
        imp.shuffle_button
            .set_tooltip_text(Some(shuffle_tooltip(controls.shuffle)));
        imp.repeat_button
            .set_tooltip_text(Some(repeat_mode_tooltip(controls.repeat)));
        let vol = imp.volume_adjustment.value() as f32;
        self.update_volume_visuals(vol, self.is_volume_locked());
        self.render_track_quality_switcher();
    }

    /// 更新底部音质弹窗中的「当前曲目临时音质切换」列表（传 `None` 时隐藏切换区块）。
    pub fn set_track_quality_state(&self, state: Option<&TrackQualityState>) {
        let imp = self.imp();
        let previous = imp.track_quality_state.replace(state.cloned());
        // While switching, the active option describes the request, not the stream.
        imp.resolved_tier.set(state.and_then(|next| {
            if next.switching {
                previous
                    .filter(|old| old.track_id == next.track_id)
                    .and(imp.resolved_tier.get())
            } else {
                next.options
                    .iter()
                    .find(|option| option.active)
                    .map(|option| option.tier)
            }
        }));
        self.refresh_badge();
        self.render_track_quality_switcher();
    }

    /// Show the resolved online stream for this track, falling back to verified decoder data.
    pub(crate) fn current_stream_description(&self) -> String {
        let imp = self.imp();
        let state = imp.track_quality_state.borrow();
        let decoded = imp.decoded_stream.borrow();
        state
            .as_ref()
            .filter(|s| imp.current_track_id.borrow().as_ref() == Some(&s.track_id))
            .map(|s| s.stream_description.as_str())
            .filter(|stream| !stream.is_empty())
            .or(decoded.as_deref())
            .unwrap_or("—")
            .to_owned()
    }

    fn render_track_quality_switcher(&self) {
        let imp = self.imp();
        while let Some(child) = imp.quality_options_box.first_child() {
            imp.quality_options_box.remove(&child);
        }
        let state = imp.track_quality_state.borrow().clone();
        let Some(state) = state.filter(|s| !s.options.is_empty()) else {
            imp.quality_switcher_section.set_visible(false);
            return;
        };

        imp.quality_switcher_heading
            .set_label(am_core::tr("Current Track Quality"));
        imp.quality_switcher_section.set_visible(true);

        for opt in &state.options {
            let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row_box.set_valign(gtk::Align::Center);
            row_box.set_hexpand(true);

            let title_lbl = gtk::Label::builder()
                .label(quality_tier_label(opt.tier))
                .xalign(0.0)
                .hexpand(true)
                .single_line_mode(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            title_lbl.add_css_class("hesper-quality-option-title");
            row_box.append(&title_lbl);

            let detail = if !opt.available {
                Some(am_core::tr("Unavailable"))
            } else if state.switching && opt.active {
                Some(am_core::tr("Switching…"))
            } else {
                opt.detail.as_deref()
            };
            if let Some(detail) = detail {
                let detail_lbl = gtk::Label::builder()
                    .label(detail)
                    .xalign(1.0)
                    .single_line_mode(true)
                    .build();
                detail_lbl.add_css_class("caption");
                detail_lbl.add_css_class("hesper-quality-option-detail");
                let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                let layout = glib::Object::new::<OpticalCenterLayout>();
                layout.imp().alignment.set(InkAlignment::RightEdge);
                slot.set_layout_manager(Some(layout));
                slot.append(&detail_lbl);
                row_box.append(&slot);
            }

            let btn = gtk::Button::builder()
                .child(&row_box)
                .focus_on_click(false)
                .sensitive(opt.available && !state.switching)
                .build();
            btn.add_css_class("flat");
            btn.add_css_class("hesper-quality-option-btn");
            if opt.active {
                btn.add_css_class("is-active");
            }
            if !opt.available {
                btn.add_css_class("is-unavailable");
            }

            if opt.available && !opt.active {
                let tier = opt.tier;
                let bar_weak = self.downgrade();
                let pop_weak = imp.quality_popover.downgrade();
                btn.connect_clicked(move |_| {
                    if let Some(pop) = pop_weak.upgrade() {
                        pop.popdown();
                    }
                    if let Some(bar) = bar_weak.upgrade() {
                        bar.emit_action(UiAction::SwitchCurrentTrackQuality(tier));
                    }
                });
            }
            imp.quality_options_box.append(&btn);
        }
    }

    fn apply_badge_details(&self, details: &BadgeDetails) {
        let imp = self.imp();
        let resolved = imp
            .track_quality_state
            .borrow()
            .as_ref()
            .filter(|s| imp.current_track_id.borrow().as_ref() == Some(&s.track_id))
            .and(imp.resolved_tier.get())
            .map(SourceQuality::Tier);
        let decoded = imp.decoded_source.borrow();
        let source = decoded.as_ref().or(resolved.as_ref());
        let label =
            apply_quality_badge(&imp.quality_menu_button, &imp.quality_icon, source, details);
        imp.badge_label.set_label(label);
        imp.badge_label_slot.queue_allocate();
        let headline = match imp.last_error.borrow().as_ref() {
            Some(PlaybackError::ClockMismatch { .. }) => am_core::tr("Strict Bit-Perfect Halted"),
            Some(_) => &details.pill_text,
            None => match &*imp.last_badge.borrow() {
                BitPerfectBadge::BitPerfect { .. } => am_core::tr("Bit-Perfect Direct Output"),
                BitPerfectBadge::NonBitPerfect { .. } => am_core::tr("Non-Bit-Perfect Output"),
                BitPerfectBadge::PassthroughIec61937 { .. } => {
                    am_core::tr("HDMI IEC 61937 Passthrough")
                }
                BitPerfectBadge::AtmosRendered { .. } => am_core::tr("Dolby Atmos"),
                BitPerfectBadge::Inactive => &details.headline,
            },
        };
        imp.quality_headline_label.set_label(headline);
        let diagnostic = matches!(details.tone, BadgeTone::Yellow | BadgeTone::Error);
        imp.quality_explanation_label.set_visible(diagnostic);
        imp.quality_explanation_label
            .set_label(if diagnostic { &details.explanation } else { "" });
    }

    pub(crate) fn begin_live_tuning(&self) {
        let imp = self.imp();
        imp.decoded_source.take();
        imp.decoded_stream.take();
        self.set_track_quality_state(None);
        self.set_badge(&BitPerfectBadge::Inactive);
        self.set_live_controls(true);
    }

    fn set_live_controls(&self, live: bool) {
        let imp = self.imp();
        imp.live_label.set_visible(live);
        imp.time_display_box
            .set_visible(!live && imp.show_time.get());
        imp.seek_scale.set_visible(!live);
    }

    /// 将 `PlaybackSnapshot` 绑定到播放栏控件（Strict 模式自动锁音量至 100%）。
    pub fn bind_snapshot(&self, snap: &PlaybackSnapshot) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);

        let incoming_track_id = snap.current_track.as_ref().map(|t| t.track_id.clone());
        let track_changed = *imp.current_track_id.borrow() != incoming_track_id;
        if track_changed {
            *imp.current_track_id.borrow_mut() = incoming_track_id;
            imp.decoded_source.take();
            imp.seek_controller.reset();
            imp.clock_sampler.borrow_mut().reset();
            imp.has_valid_clock_sample.set(false);
        }

        let live = snap
            .current_track
            .as_ref()
            .is_some_and(am_core::TrackMetadata::is_live);
        self.set_live_controls(live);

        // Restored sessions have estimated metadata until the decoder reports real channels.
        let decoded_stream = snap
            .current_track
            .as_ref()
            .filter(|t| t.channels > 0)
            .map(|t| {
                let codec = t.codec.to_ascii_uppercase();
                let rate = crate::badges::format_khz(t.sample_rate_hz);
                if t.bit_depth > 0 {
                    format!("{codec} {}-bit / {rate} kHz", t.bit_depth)
                } else {
                    format!("{codec} / {rate} kHz")
                }
            });
        SourceQuality::update(&imp.decoded_source, snap);
        if track_changed || decoded_stream.is_some() {
            imp.decoded_stream.replace(decoded_stream);
        }

        if let Some(track) = &snap.current_track {
            self.title_text().update(&track.title);
            let subtitle = match (track.artist.trim(), track.album.trim()) {
                (artist, "") => artist.to_owned(),
                ("", album) => album.to_owned(),
                (artist, album) => format!("{artist} · {album}"),
            };
            // Keep the outgoing text until it has faded away. A new artist
            // can reverse a running transition without collapsing the row.
            if !subtitle.is_empty() {
                self.subtitle_text().update(&subtitle);
            }
            imp.subtitle_revealer.set_reveal_child(!subtitle.is_empty());
        } else {
            self.title_text().update(am_core::tr("Not Playing"));
            self.subtitle_text()
                .update(am_core::tr("Select a track or import cookies"));
            imp.subtitle_revealer.set_reveal_child(true);
            imp.has_valid_clock_sample.set(false);
        }
        imp.duration_ms.set(imp.seek_controller.bind_track(
            snap.current_track.as_ref(),
            &imp.seek_scale,
            &imp.position_label,
            &imp.duration_label,
        ));

        let is_playing = matches!(snap.state, PlaybackState::Playing);
        imp.is_playing.set(is_playing);
        if is_playing {
            imp.play_pause_button
                .set_icon_name("media-playback-pause-symbolic");
            imp.play_pause_button.remove_css_class("hesper-play-paused");
        } else {
            imp.play_pause_button
                .set_icon_name("media-playback-start-symbolic");
            imp.play_pause_button.add_css_class("hesper-play-paused");
        }
        self.sync_seek_tick_state();

        self.set_volume_config(snap.strict_bit_perfect, snap.volume);

        if let PlaybackState::Error(err) = &snap.state {
            self.set_playback_error_badge(err);
        } else {
            self.set_badge(&snap.badge);
        }

        imp.suppress_signals.set(prev);
    }

    /// Settings refreshes must not clear the current track, clock or stream badge.
    pub fn set_volume_config(&self, strict: bool, volume: f32) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.strict_switch.set_active(strict);
        if !strict {
            let clamped = volume.clamp(0.0, 1.0);
            if clamped > 0.01 {
                imp.last_nonzero_volume.set(clamped);
            }
            imp.volume_adjustment.set_value(f64::from(clamped));
        }
        self.update_strict_visual(strict);
        imp.suppress_signals.set(prev);
    }

    /// 同步独立随机与循环状态到底栏中区 5 键（与全屏歌词页、抽屉、MPRIS2 双向同步）。
    pub fn set_playback_controls(&self, controls: PlaybackControlState) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.controls.set(controls);

        imp.shuffle_button.set_active(controls.shuffle);
        imp.shuffle_button
            .set_tooltip_text(Some(shuffle_tooltip(controls.shuffle)));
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

    /// 刷新当前播放进度条与时间标签（拖拽及松手收敛窗口内不覆盖本地预览；播放且帧时钟有效时不抢写滑块）。
    pub fn set_position_ms(&self, position_ms: u64, duration_ms: u64) {
        let imp = self.imp();
        if imp.live_label.get_visible() {
            return;
        }
        let prev = imp.suppress_signals.replace(true);
        imp.duration_ms.set(duration_ms);
        let upper = duration_ms.max(1);
        imp.seek_adjustment.set_upper(upper as f64);
        imp.seek_controller
            .sync_duration_label_if_changed(&imp.duration_label, duration_ms);

        let frame_clock_active =
            imp.seek_tick_id.borrow().is_some() && imp.has_valid_clock_sample.get();
        if !frame_clock_active
            && let Some(accepted_ms) = imp
                .seek_controller
                .accept_clock_position(position_ms, duration_ms)
        {
            imp.seek_adjustment.set_value(accepted_ms as f64);
            imp.seek_controller
                .sync_position_label_if_changed(&imp.position_label, accepted_ms);
        }
        imp.suppress_signals.set(prev);
    }

    /// 更新锁死 56×56 封面缩略图预览。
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

    /// 窄屏（半屏平铺）紧凑模式切换：收起次级右栏控件与外侧模式键，保持封面+歌名宽裕且居中播放键不偏心。
    pub fn set_compact(&self, compact: bool) {
        self.set_layout(compact, !compact, !compact);
    }

    pub(crate) fn set_layout(&self, compact: bool, show_quality: bool, show_time: bool) {
        let imp = self.imp();
        // 依次收起时长、音质、随机与循环，保留主控和两侧工具的点击尺寸。
        imp.volume_scale.set_visible(true);
        imp.volume_menu_button.set_visible(true);
        imp.show_time.set(show_time);
        imp.time_display_box
            .set_visible(show_time && !imp.live_label.get_visible());
        imp.quality_menu_button.set_visible(show_quality);
        imp.shuffle_button.set_visible(!compact);
        imp.repeat_button.set_visible(!compact);

        if compact {
            self.add_css_class("is-compact");
        } else {
            self.remove_css_class("is-compact");
        }
        imp.track_info_box.set_spacing(if compact { 8 } else { 12 });
        for label in [&*imp.track_subtitle_label, &*imp.track_subtitle_alt] {
            label.set_margin_top(if compact { 2 } else { 4 });
        }
    }

    pub fn quality_options_box(&self) -> &gtk::Box {
        &self.imp().quality_options_box
    }

    pub fn quality_switcher_section(&self) -> &gtk::Box {
        &self.imp().quality_switcher_section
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

    fn title_text(&self) -> TrackText<'_> {
        let imp = self.imp();
        TrackText::new(
            &imp.title_stack,
            &imp.track_title_label,
            &imp.track_title_alt,
        )
    }

    fn subtitle_text(&self) -> TrackText<'_> {
        let imp = self.imp();
        TrackText::new(
            &imp.subtitle_stack,
            &imp.track_subtitle_label,
            &imp.track_subtitle_alt,
        )
    }

    pub fn track_title_label(&self) -> &gtk::Label {
        self.title_text().current
    }

    pub fn track_subtitle_label(&self) -> &gtk::Label {
        self.subtitle_text().current
    }

    pub fn position_label(&self) -> &gtk::Label {
        &self.imp().position_label
    }

    pub fn shuffle_button(&self) -> &gtk::ToggleButton {
        &self.imp().shuffle_button
    }

    pub fn repeat_button(&self) -> &gtk::Button {
        &self.imp().repeat_button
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
    fn maps_shuffle_and_repeat_independently() {
        assert_eq!(
            shuffle_tooltip_for(true, am_core::ResolvedLanguage::En),
            "Shuffle: On"
        );
        assert_eq!(
            shuffle_tooltip_for(false, am_core::ResolvedLanguage::En),
            "Shuffle: Off"
        );
        assert_eq!(
            shuffle_tooltip_for(true, am_core::ResolvedLanguage::ZhCn),
            "随机播放：开"
        );
        assert_eq!(
            shuffle_tooltip_for(false, am_core::ResolvedLanguage::ZhCn),
            "随机播放：关"
        );
        for repeat in [RepeatMode::Off, RepeatMode::All, RepeatMode::One] {
            assert!(!repeat_mode_icon_name(repeat).is_empty());
            assert!(!repeat_mode_tooltip(repeat).is_empty());
        }
        let both = PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::One,
            autoplay: true,
        };
        assert!(both.shuffle);
        assert_eq!(both.repeat, RepeatMode::One);
        assert!(both.autoplay);
    }

    #[test]
    fn maps_volume_levels_to_expected_icons() {
        assert_eq!(volume_icon_name(0.0), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon_name(0.2), "audio-volume-low-symbolic");
        assert_eq!(volume_icon_name(0.5), "audio-volume-medium-symbolic");
        assert_eq!(volume_icon_name(0.9), "audio-volume-high-symbolic");
    }

    #[test]
    fn player_cover_crossfades_between_two_pictures_without_a_placeholder_flash() {
        crate::run_gtk_test(|| {
            let bar = HesperPlayerBar::new();
            let settings = bar.settings();
            let animations = settings.is_gtk_enable_animations();
            settings.set_gtk_enable_animations(true);
            let texture = |red| {
                gdk::MemoryTexture::new(
                    1,
                    1,
                    gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from_owned([red, 0, 0, 255]),
                    4,
                )
                .upcast::<gdk::Texture>()
            };
            let [song, station_a, station_b] = [20, 100, 240].map(texture);
            bar.set_artwork_texture(Some(&song));
            let frame = bar.artwork_frame();
            let first = frame.picture().unwrap();
            let stack = first.parent().and_downcast::<gtk::Stack>().unwrap();
            let window = gtk::Window::builder()
                .child(&bar)
                .default_width(1200)
                .build();
            window.present();
            bar.allocate(1200, 86, -1, None);
            assert_eq!(stack.transition_type(), gtk::StackTransitionType::Crossfade);
            assert_eq!(stack.transition_duration(), 200);
            assert_eq!(
                stack.transition_duration(),
                bar.imp().title_stack.transition_duration()
            );

            bar.begin_live_tuning();
            assert_eq!(first.paintable().as_ref(), Some(song.upcast_ref()));
            bar.set_artwork_texture(Some(&station_a));
            let second = frame.picture().unwrap();
            assert_ne!(first, second);
            assert!(stack.is_transition_running());
            assert_eq!(stack.visible_child().as_ref(), Some(second.upcast_ref()));
            assert_eq!(first.paintable().as_ref(), Some(song.upcast_ref()));
            assert_eq!(second.paintable().as_ref(), Some(station_a.upcast_ref()));
            bar.set_artwork_texture(Some(&station_a));
            assert_eq!(frame.picture(), Some(second));

            // A rapid second tune reuses the first slot, preserving the outgoing station.
            bar.begin_live_tuning();
            bar.set_artwork_texture(Some(&station_b));
            assert!(stack.is_transition_running());
            assert_eq!(frame.picture(), Some(first));
            assert_eq!(first.paintable().as_ref(), Some(station_b.upcast_ref()));
            assert_eq!(second.paintable().as_ref(), Some(station_a.upcast_ref()));
            bar.set_artwork_texture(None);
            assert_eq!(stack.visible_child_name().as_deref(), Some("fallback"));
            assert!(frame.picture().unwrap().paintable().is_none());
            assert_eq!(first.paintable().as_ref(), Some(station_b.upcast_ref()));
            bar.set_artwork_texture(Some(&song));
            assert_eq!(frame.picture(), Some(second));
            assert_eq!(second.paintable().as_ref(), Some(song.upcast_ref()));
            settings.set_gtk_enable_animations(false);
            bar.set_artwork_texture(None);
            assert_eq!(stack.visible_child_name().as_deref(), Some("fallback"));
            assert!(first.paintable().is_none() && second.paintable().is_none());
            window.close();
            settings.set_gtk_enable_animations(animations);
        });
    }

    #[test]
    fn quality_badge_keeps_the_playing_tier_during_settings_and_stream_updates() {
        crate::run_gtk_test(|| {
            let bar = HesperPlayerBar::new();
            let mut snapshot = PlaybackSnapshot {
                current_track: Some(am_core::TrackMetadata {
                    track_id: "current".into(),
                    title: "Title".into(),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    codec: "alac".into(),
                    sample_rate_hz: 96_000,
                    bit_depth: 24,
                    channels: 0, // Restored catalogue hints are not decoded metadata.
                    duration_ms: 180_000,
                }),
                ..Default::default()
            };
            let mut state = TrackQualityState {
                track_id: "other".into(),
                options: vec![TrackQualityOption {
                    tier: AudioQualityPriority::HighQualityAac,
                    available: true,
                    active: true,
                    detail: None,
                }],
                ..Default::default()
            };
            bar.bind_snapshot(&snapshot);
            bar.set_track_quality_state(Some(&state));
            assert_eq!(bar.compact_badge_text(), am_core::tr("Audio"));
            state.track_id = "current".into();
            bar.set_track_quality_state(Some(&state));
            assert_eq!(bar.compact_badge_text(), "AAC");
            state.switching = true;
            state.options[0].tier = AudioQualityPriority::Lossless48k;
            bar.set_track_quality_state(Some(&state));
            assert_eq!(bar.compact_badge_text(), "AAC");
            snapshot.current_track.as_mut().unwrap().channels = 2;
            bar.bind_snapshot(&snapshot);
            assert_eq!(bar.compact_badge_text(), "Hi-Res");
            snapshot.current_track.as_mut().unwrap().channels = 0;
            bar.bind_snapshot(&snapshot);
            bar.set_volume_config(true, 0.2);
            bar.refresh_dynamic_translations();
            assert_eq!(bar.compact_badge_text(), "Hi-Res");
            assert!(bar.is_volume_locked());
            assert_eq!(bar.imp().track_title_label.label(), "Title");
            snapshot.current_track.as_mut().unwrap().track_id = "next".into();
            bar.bind_snapshot(&snapshot);
            assert_eq!(bar.compact_badge_text(), am_core::tr("Audio"));
        });
    }

    #[test]
    fn quality_popover_shows_diagnostics_only_for_warnings_and_errors() {
        crate::run_gtk_test(|| {
            let bar = HesperPlayerBar::new();
            let imp = bar.imp();
            for (badge, title) in [
                (BitPerfectBadge::Inactive, "Audio Output Idle"),
                (
                    BitPerfectBadge::BitPerfect {
                        rate_hz: 96_000,
                        bit_depth: 24,
                    },
                    "Bit-Perfect Direct Output",
                ),
                (
                    BitPerfectBadge::PassthroughIec61937 {
                        carrier_hz: 192_000,
                    },
                    "HDMI IEC 61937 Passthrough",
                ),
                (
                    BitPerfectBadge::AtmosRendered {
                        renderer: "orender".into(),
                    },
                    "Dolby Atmos",
                ),
            ] {
                bar.set_badge(&badge);
                assert_eq!(imp.quality_headline_label.label(), am_core::tr(title));
                assert!(imp.quality_headline_label.is_single_line_mode());
                assert!(!imp.quality_explanation_label.get_visible());
            }
            let warning = BitPerfectBadge::NonBitPerfect {
                track_hz: 96_000,
                output_hz: 48_000,
                reason: am_core::NonBitPerfectReason::AllowedRatesNotConfigured,
            };
            bar.set_badge(&warning);
            assert!(imp.quality_explanation_label.get_visible());
            assert_eq!(
                imp.quality_explanation_label.label(),
                describe_badge(&warning).explanation
            );
            let error = PlaybackError::ClockMismatch {
                requested_hz: 96_000,
                actual_hz: 48_000,
                reason: am_core::NonBitPerfectReason::ClockLockedByOtherStream,
            };
            bar.set_playback_error_badge(&error);
            assert_eq!(
                imp.quality_headline_label.label(),
                am_core::tr("Strict Bit-Perfect Halted")
            );
            assert!(imp.quality_explanation_label.get_visible());
            assert_eq!(
                imp.quality_explanation_label.label(),
                describe_playback_error(&error).explanation
            );
            bar.set_badge(&BitPerfectBadge::Inactive);
            assert!(!imp.quality_explanation_label.get_visible());
        });
    }

    #[test]
    fn quality_specs_share_the_strict_switch_right_edge() {
        use AudioQualityPriority::*;
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let bar = HesperPlayerBar::new();
            let imp = bar.imp();
            let content = imp.quality_popover.child().unwrap();
            let specs = [
                (DolbyAtmos, Some("E-AC-3 JOC")),
                (HiResLossless, None),
                (Lossless48k, Some("24-bit / 44.1 kHz")),
                (HighQualityAac, Some("256 kbps")),
            ];
            let previous = am_core::active_language();
            am_core::set_active_language(am_core::AppLanguage::ZhCn);
            bar.set_track_quality_state(Some(&TrackQualityState {
                options: specs
                    .map(|(tier, detail)| TrackQualityOption {
                        tier,
                        available: detail.is_some(),
                        active: tier == DolbyAtmos,
                        detail: detail.map(str::to_owned),
                    })
                    .into(),
                ..Default::default()
            }));
            am_core::set_active_language(match previous {
                am_core::ResolvedLanguage::ZhCn => am_core::AppLanguage::ZhCn,
                am_core::ResolvedLanguage::En => am_core::AppLanguage::En,
            });
            let height = content.measure(gtk::Orientation::Vertical, 300).1;
            content.allocate(300, height, -1, None);
            let right = imp
                .strict_switch
                .compute_bounds(&content)
                .unwrap()
                .bottom_right()
                .x();
            let mut child = imp.quality_options_box.first_child();
            for (tier, spec) in specs {
                let button = child.unwrap().downcast::<gtk::Button>().unwrap();
                child = button.next_sibling();
                assert_eq!(button.has_css_class("is-active"), tier == DolbyAtmos);
                let title = button.child().unwrap().first_child().unwrap();
                let slot = title.next_sibling().unwrap();
                let detail = slot.first_child().and_downcast::<gtk::Label>().unwrap();
                assert_eq!(detail.label(), spec.unwrap_or("不可用"));
                assert_eq!(detail.xalign(), 1.0);
                let bounds = detail.compute_bounds(&content).unwrap();
                let (ink, _) = detail.layout().pixel_extents();
                let painted_right =
                    bounds.x() + (detail.layout_offsets().0 + ink.x() + ink.width()) as f32;
                assert_eq!(painted_right, right, "{tier:?}");
                assert!(slot.next_sibling().is_none());
                assert_eq!(
                    slot.compute_bounds(&content).unwrap().bottom_right().x(),
                    right
                );
            }
            assert!(child.is_none());
        });
    }

    #[test]
    fn quality_popover_keeps_long_status_and_single_line_options_compact() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let bar = HesperPlayerBar::new();
            bar.set_track_quality_state(Some(&TrackQualityState {
                options: vec![TrackQualityOption {
                    tier: AudioQualityPriority::HiResLossless,
                    available: true,
                    active: true,
                    detail: Some("24-bit / 192 kHz".into()),
                }],
                ..Default::default()
            }));
            let imp = bar.imp();
            bar.set_playback_error_badge(&PlaybackError::AudioFailure("x".repeat(210)));
            let surface = imp.quality_popover.first_child().unwrap();
            let (_, width, _, _) = surface.measure(gtk::Orientation::Horizontal, -1);
            assert!((300..=320).contains(&width), "popover width is {width}px");

            let row = imp
                .quality_options_box
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap()
                .child()
                .and_downcast::<gtk::Box>()
                .unwrap();
            let title = row.first_child().and_downcast::<gtk::Label>().unwrap();
            let slot = title.next_sibling().unwrap();
            let detail = slot.first_child().and_downcast::<gtk::Label>().unwrap();
            assert!(title.is_single_line_mode());
            assert!(detail.is_single_line_mode());
            assert_eq!(title.xalign(), 0.0);
            assert_eq!(detail.label(), "24-bit / 192 kHz");

            for class in ["caption", "dim-label"] {
                assert!(imp.quality_explanation_label.has_css_class(class));
            }
            let content = imp.quality_popover.child().unwrap();
            let summary = imp.quality_headline_label.parent().unwrap();
            let strict = imp.strict_switch.parent().unwrap();
            let strict_hint = strict
                .first_child()
                .unwrap()
                .last_child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            assert!(strict_hint.is_single_line_mode());
            let assert_spacing = |with_options: bool| {
                let height = content.measure(gtk::Orientation::Vertical, 300).1;
                content.allocate(300, height, -1, None);
                let summary = summary.compute_bounds(&content).unwrap();
                let strict = strict.compute_bounds(&content).unwrap();
                assert_eq!(summary.x(), strict.x());
                assert_eq!(imp.quality_switcher_section.get_visible(), with_options);
                let last = if with_options {
                    let quality = imp
                        .quality_switcher_section
                        .compute_bounds(&content)
                        .unwrap();
                    assert_eq!(quality.y() - summary.y() - summary.height(), 10.0);
                    quality
                } else {
                    summary
                };
                assert_eq!(strict.y() - last.y() - last.height(), 10.0);
            };
            assert_spacing(true);
            bar.set_badge(&BitPerfectBadge::Inactive);
            assert_spacing(true);
            bar.set_track_quality_state(None);
            assert_spacing(false);
        });
    }

    #[test]
    fn quality_badge_tracks_stream_tier_and_centers_ink_and_symbol() {
        use am_core::NonBitPerfectReason;

        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let win = gtk::Window::new();
            let bar = HesperPlayerBar::new();
            win.set_child(Some(&bar));
            win.set_default_size(960, 120);
            win.present();
            let ctx = glib::MainContext::default();
            let drain = || {
                while ctx.pending() {
                    ctx.iteration(false);
                }
            };
            drain();

            let prev_lang = am_core::active_language();
            let btn = bar.quality_menu_button();
            assert_eq!(bar.track_meta_box().margin_top(), 0);
            assert_eq!(bar.track_subtitle_label().margin_top(), 4);
            let icon = &*bar.imp().quality_icon;
            let label = &*bar.imp().badge_label;
            let slot = &*bar.imp().badge_label_slot;

            let layout_bar = || {
                drain();
                let _ = bar.measure(gtk::Orientation::Horizontal, -1);
                let _ = bar.measure(gtk::Orientation::Vertical, 960);
                bar.allocate(960, 86, -1, None);
            };

            let assert_centered = |case: &str| {
                layout_bar();
                assert!(!label.has_css_class("hesper-quality-label-latin"));
                assert!(!label.has_css_class("hesper-quality-label-cjk"));
                assert_eq!(label.margin_top(), 0);
                assert_eq!(label.margin_bottom(), 0);

                let btn_b = btn.compute_bounds(&bar).unwrap();
                assert!(
                    (btn_b.height() - 22.0).abs() <= 0.5,
                    "{case}: expected 22px badge height, got {}px",
                    btn_b.height()
                );

                let lbl_b = label.compute_bounds(btn).unwrap();
                let (ink, logical) = label.layout().extents();
                let scale = gtk::pango::SCALE as f32;
                let expected_dy = ((logical.y() as f32 + logical.height() as f32 * 0.5)
                    - (ink.y() as f32 + ink.height() as f32 * 0.5))
                    / scale;
                let lm = slot
                    .layout_manager()
                    .and_downcast::<OpticalCenterLayout>()
                    .expect("OpticalCenterLayout on badge_label_slot");
                assert!(
                    (lm.last_dy() - expected_dy).abs() <= 0.05,
                    "{case}: expected optical dy={expected_dy}, got {}",
                    lm.last_dy()
                );

                let (_, layout_off_y) = label.layout_offsets();
                let ink_center_in_btn = lbl_b.y()
                    + layout_off_y as f32
                    + (ink.y() as f32 + ink.height() as f32 * 0.5) / scale;
                let capsule_center = btn_b.height() * 0.5;
                if icon.get_visible() {
                    let icon_center = icon.compute_bounds(btn).unwrap().center().y();
                    assert!((ink_center_in_btn - icon_center).abs() <= 0.5, "{case}");
                }
                assert!(
                    (ink_center_in_btn - capsule_center).abs() <= 0.5,
                    "{case}: ink center ({ink_center_in_btn}) must match 22px badge center ({capsule_center})"
                );
            };

            am_core::set_active_language(am_core::AppLanguage::ZhCn);
            bar.set_badge(&BitPerfectBadge::Inactive);
            assert_eq!(bar.compact_badge_text(), "音频");
            assert_centered("音频");

            am_core::set_active_language(am_core::AppLanguage::En);
            bar.set_badge(&BitPerfectBadge::Inactive);
            assert_eq!(bar.compact_badge_text(), "Audio");
            assert_centered("Audio");

            for (codec, hz, tier, symbol) in [
                ("ALAC", 48_000, "Lossless", Some("hesper-lossless-symbolic")),
                ("flac", 96_000, "Hi-Res", Some("hesper-lossless-symbolic")),
                ("eac3", 48_000, "Atmos", Some("hesper-dolby-atmos-symbolic")),
                ("aac", 44_100, "AAC", None),
                ("mp3", 44_100, "MP3", None),
                ("opus", 48_000, "OPUS", None),
            ] {
                // Never derive the source format from a resampled driver rate.
                bar.bind_snapshot(&PlaybackSnapshot {
                    current_track: Some(am_core::TrackMetadata {
                        track_id: "playing".into(),
                        title: "Track".into(),
                        artist: String::new(),
                        album: String::new(),
                        codec: codec.into(),
                        sample_rate_hz: hz,
                        bit_depth: 24,
                        channels: 2,
                        duration_ms: 180_000,
                    }),
                    badge: BitPerfectBadge::NonBitPerfect {
                        track_hz: hz,
                        output_hz: 192_000,
                        reason: NonBitPerfectReason::AllowedRatesNotConfigured,
                    },
                    ..Default::default()
                });
                if tier == "Lossless" {
                    crate::apply_widget_tree_translations(label, am_core::ResolvedLanguage::ZhCn);
                }
                assert_eq!(bar.compact_badge_text(), tier);
                assert_eq!(icon.get_visible(), symbol.is_some());
                assert_eq!(icon.icon_name().as_deref(), symbol);
                assert_eq!(icon.pixel_size(), if tier == "Atmos" { 14 } else { 18 });
                assert!(btn.has_css_class("hesper-quality-warning"));
                assert!(btn.tooltip_text().unwrap().contains("192"));
                assert_centered(tier);
            }

            am_core::set_active_language(match prev_lang {
                am_core::ResolvedLanguage::ZhCn => am_core::AppLanguage::ZhCn,
                am_core::ResolvedLanguage::En => am_core::AppLanguage::En,
            });
            win.close();
        });
    }

    #[test]
    fn quality_badges_use_playback_tones_on_both_surfaces() {
        use material_colors::color::Rgb;

        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
            root.add_css_class("hesper-window");
            root.add_css_class("hesper-dark");
            let bar = HesperPlayerBar::new();
            let page = crate::HesperLyricsPage::new();
            root.append(&bar);
            root.append(&page);
            let display = gdk::Display::default().unwrap();
            let provider = gtk::CssProvider::new();
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
            );
            let seed = Rgb::new(118, 108, 42);
            let palettes = crate::palette_pair_from_seed(seed, &[]);
            let schemes = material_colors::theme::ThemeBuilder::with_source(seed)
                .variant(material_colors::dynamic_color::Variant::TonalSpot)
                .build()
                .schemes;
            let colors = |snapshot: PlaybackSnapshot| {
                bar.bind_snapshot(&snapshot);
                page.bind_snapshot(&snapshot);
                [bar.quality_menu_button(), page.quality_badge_button()].map(|button| {
                    let color = button.first_child().unwrap().color();
                    assert_eq!(color.alpha(), 1.0);
                    let mut foreground = color;
                    if button == page.quality_badge_button() {
                        foreground.set_alpha(0.60);
                        assert_eq!(page.imp().quality_label_a.color(), foreground);
                        assert_eq!(page.imp().quality_label_b.color(), foreground);
                        assert_eq!(page.imp().quality_icon.color(), foreground);
                    } else {
                        assert_eq!(bar.imp().badge_label.color(), foreground);
                        assert_eq!(bar.imp().quality_icon.color(), foreground);
                    }
                    let [r, g, b] = [color.red(), color.green(), color.blue()]
                        .map(|c| (c * 255.0).round() as u8);
                    Rgb::new(r, g, b)
                })
            };
            for (palette, dock) in [
                (&palettes.dark, schemes.dark),
                (&palettes.light, schemes.light),
            ] {
                crate::palette::sync_window_theme_class(&root, palette.is_dark);
                provider.load_from_string(&crate::generate_palette_css(palette));
                let ink = palette.lyric_active;
                let cover = Rgb::new(
                    (ink.r * 255.0).round() as u8,
                    (ink.g * 255.0).round() as u8,
                    (ink.b * 255.0).round() as u8,
                );
                for badge in [
                    BitPerfectBadge::Inactive,
                    BitPerfectBadge::BitPerfect {
                        rate_hz: 96_000,
                        bit_depth: 24,
                    },
                    BitPerfectBadge::AtmosRendered {
                        renderer: "orender".into(),
                    },
                ] {
                    assert_eq!(
                        colors(PlaybackSnapshot {
                            badge,
                            ..Default::default()
                        }),
                        [dock.on_surface_variant, cover]
                    );
                }
                let warning = colors(PlaybackSnapshot {
                    badge: BitPerfectBadge::NonBitPerfect {
                        track_hz: 96_000,
                        output_hz: 48_000,
                        reason: am_core::NonBitPerfectReason::AllowedRatesNotConfigured,
                    },
                    ..Default::default()
                });
                let amber = Rgb::new(255, 221, 140);
                let dock_amber = if palette.is_dark {
                    amber
                } else {
                    Rgb::new(113, 71, 0)
                };
                assert_eq!(warning, [dock_amber, amber]);
                let error = colors(PlaybackSnapshot {
                    state: PlaybackState::Error(PlaybackError::AudioFailure("error".into())),
                    ..Default::default()
                });
                let red = Rgb::new(255, 193, 188);
                let dock_red = if palette.is_dark {
                    red
                } else {
                    Rgb::new(153, 30, 37)
                };
                assert_eq!(error, [dock_red, red]);
            }
            gtk::style_context_remove_provider_for_display(&display, &provider);
        });
    }

    #[test]
    fn icon_controls_keep_square_targets_while_pressed() {
        use gtk::cairo;

        fn check(button: &gtk::Widget, side: i32) {
            let parent = button.parent().unwrap();
            let bounds = button.compute_bounds(&parent).unwrap();
            assert_eq!(
                (bounds.width(), bounds.height()),
                (side as f32, side as f32),
                "{button:?}"
            );
            let flags = gtk::StateFlags::PRELIGHT | gtk::StateFlags::ACTIVE;
            button.set_state_flags(flags, false);
            // Snapshot the first pressed frame, before a transition could run.
            button.queue_draw();
            let snap = gtk::Snapshot::new();
            parent.snapshot_child(button, &snap);
            let mut mask = cairo::ImageSurface::create(cairo::Format::A8, side, side).unwrap();
            {
                let cr = cairo::Context::new(&mask).unwrap();
                cr.translate(-f64::from(bounds.x()), -f64::from(bounds.y()));
                snap.to_node().unwrap().draw(&cr);
            }
            let stride = mask.stride() as usize;
            let pixels = mask.data().unwrap();
            let center = side as usize / 2;
            assert_eq!(pixels[stride + 1], 0, "square hover for {button:?}");
            assert!(pixels[stride + center] > 4, "missing hover on {button:?}");
            assert!(
                (125..=180).contains(pixels.iter().max().unwrap()),
                "icon must dim immediately on {button:?}"
            );
            assert_eq!(button.compute_bounds(&parent).unwrap(), bounds);
            button.unset_state_flags(flags);
        }

        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let win = gtk::Window::new();
            win.add_css_class("hesper-window");
            win.add_css_class("hesper-dark");
            let bar = HesperPlayerBar::new();
            win.set_child(Some(&bar));
            win.set_default_size(1200, 86);
            win.present();
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
            let imp = bar.imp();
            assert_eq!(
                imp.queue_drawer_button.icon_name().as_deref(),
                Some("view-list-symbolic")
            );
            let volume = imp.volume_menu_button.first_child().unwrap();
            for (width, compact) in [(1200, false), (500, true)] {
                bar.set_compact(compact);
                let _ = bar.measure(gtk::Orientation::Horizontal, -1);
                let _ = bar.measure(gtk::Orientation::Vertical, width);
                bar.allocate(width, 86, -1, None);
                let icon_size = |button: &gtk::Widget| {
                    let mut image = button.first_child().unwrap();
                    while !image.is::<gtk::Image>() {
                        image = image.first_child().unwrap();
                    }
                    // Vertical measurement excludes the paused triangle's optical left margin.
                    image.measure(gtk::Orientation::Vertical, -1).0
                };
                assert_eq!(icon_size(imp.play_pause_button.upcast_ref()), 18);
                assert_eq!(icon_size(imp.queue_drawer_button.upcast_ref()), 16);
                assert_eq!(icon_size(&volume), 16);
                let buttons: [&gtk::Widget; 4] = [
                    imp.prev_button.upcast_ref(),
                    imp.next_button.upcast_ref(),
                    imp.shuffle_button.upcast_ref(),
                    imp.repeat_button.upcast_ref(),
                ];
                for button in buttons.into_iter().filter(|b| b.get_visible()) {
                    assert_eq!(icon_size(button), 16);
                    check(button, 38);
                }
                check(imp.queue_drawer_button.upcast_ref(), 36);
                check(&volume, 36);
            }

            let page = crate::HesperLyricsPage::new();
            win.set_child(Some(&page));
            let volume = page.volume_menu_button().first_child().unwrap();
            for (width, side) in [(1200, 36), (500, 30)] {
                page.prepare_for_window_size(width, 800);
                page.allocate(width, 800, -1, None);
                check(&volume, side);
                check(page.fullscreen_button().upcast_ref(), 36);
            }
            win.close();
        });
    }

    #[test]
    fn docked_bar_opaque_body_starts_at_the_seek_divider() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let settings = gtk::Settings::default().unwrap();
            let original_theme = settings.gtk_icon_theme_name();
            settings.set_gtk_icon_theme_name(Some("Adwaita"));
            let parent = gtk::Box::new(gtk::Orientation::Vertical, 0);
            parent.add_css_class("hesper-window");
            parent.add_css_class("hesper-dark");
            let bar = HesperPlayerBar::new();
            parent.append(&bar);
            let win = gtk::Window::new();
            win.set_child(Some(&parent));
            win.present();
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
            let width = 1200;
            let height = bar.measure(gtk::Orientation::Vertical, width).1;
            parent.allocate(width, height, -1, None);

            // Sample the unplayed end of the track so the progress colour
            // cannot mask where the opaque background actually starts.
            let snapshot = gtk::Snapshot::new();
            parent.snapshot_child(&bar, &snapshot);
            let mut mask =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, width, height).unwrap();
            snapshot
                .to_node()
                .unwrap()
                .draw(&gtk::cairo::Context::new(&mask).unwrap());
            let stride = mask.stride() as usize;
            let pixels = mask.data().unwrap();
            let top = pixels
                .chunks(stride)
                .position(|row| row[width as usize - 8] == 255)
                .unwrap() as i32;
            let imp = bar.imp();
            let art = imp.artwork_frame.compute_bounds(&bar).unwrap();
            let overlay = imp
                .artwork_frame
                .next_sibling()
                .and_downcast::<gtk::Image>()
                .unwrap();
            assert_eq!(overlay.compute_bounds(&bar).unwrap(), art);
            assert!(!overlay.can_target());
            assert_eq!(overlay.pixel_size(), 24);
            assert_eq!(
                overlay.icon_name().as_deref(),
                Some("hesper-chevron-up-symbolic")
            );
            let button: &gtk::Widget = imp.open_lyrics_button.upcast_ref();
            let hits_cover = |x: f32, y: f32| {
                let hit = bar
                    .pick(x.into(), y.into(), gtk::PickFlags::DEFAULT)
                    .unwrap();
                hit == *button || hit.is_ancestor(button)
            };
            assert!(hits_cover(art.center().x(), art.center().y()));
            assert!(!hits_cover(art.bottom_right().x() + 1.0, art.center().y()));
            for label in [&*imp.track_title_label, &*imp.track_subtitle_label] {
                let pt = label.compute_bounds(&bar).unwrap().center();
                assert!(!hits_cover(pt.x(), pt.y()));
            }
            // The solid play disc must keep high contrast against a dark bar.
            let disc = gtk::Snapshot::new();
            imp.transport_buttons_box
                .snapshot_child(&*imp.play_pause_button, &disc);
            let node = disc.to_node().unwrap();
            let center = node.bounds().center();
            let mut sample =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 1, 1).unwrap();
            {
                let cr = gtk::cairo::Context::new(&sample).unwrap();
                cr.translate(-f64::from(center.x()), -f64::from(center.y()) + 14.0);
                node.draw(&cr);
            }
            assert!(sample.data().unwrap()[..4].iter().all(|&c| c > 210));
            assert!(imp.play_pause_button.color().red() < 0.3);
            let queue = gtk::Snapshot::new();
            imp.controls_right_box
                .snapshot_child(&*imp.queue_drawer_button, &queue);
            let paint = queue.to_node().unwrap().bounds();
            let tools = imp.controls_right_box.compute_bounds(&bar).unwrap();
            let right = width as f32 - tools.x() - paint.bottom_right().x();
            settings.set_gtk_icon_theme_name(original_theme.as_deref());
            win.close();
            assert_eq!(height - top, 80);
            assert_eq!(art.y() - top as f32, 12.0);
            assert_eq!(height as f32 - art.bottom_right().y(), 12.0);
            assert_eq!(art.x(), 12.0);
            // Adwaita paints 14px inside the native 16px view-list icon.
            assert!((paint.width() - 14.0).abs() < 0.01);
            assert!((right - 23.0).abs() < 0.01, "queue inset={right}");
        });
    }

    // Sample each child independently. The time has font side bearings and
    // both symbolic icons occupy less space than their pointer targets.
    fn tool_paint_span(tools: &gtk::Box, child: &gtk::Widget) -> (i32, i32) {
        let snapshot = gtk::Snapshot::new();
        tools.snapshot_child(child, &snapshot);
        let mut mask =
            gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, tools.width(), tools.height())
                .unwrap();
        snapshot
            .to_node()
            .unwrap()
            .draw(&gtk::cairo::Context::new(&mask).unwrap());
        let stride = mask.stride() as usize;
        let pixels = mask.data().unwrap();
        let mut visible = (0..tools.width())
            .filter(|&x| pixels.chunks_exact(stride).any(|row| row[x as usize] > 4));
        (visible.next().unwrap(), visible.next_back().unwrap() + 1)
    }

    #[test]
    fn player_bar_three_zones_share_vertical_center_without_seek_displacement() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let win = gtk::Window::new();
            win.add_css_class("hesper-window");
            win.add_css_class("hesper-dark");
            let bar = HesperPlayerBar::new();
            let settings = gtk::Settings::default().unwrap();
            let original_theme = settings.gtk_icon_theme_name();
            settings.set_gtk_icon_theme_name(Some("Adwaita"));
            bar.set_can_target(false);
            bar.bind_snapshot(&PlaybackSnapshot {
                badge: BitPerfectBadge::AtmosRendered {
                    renderer: "orender".into(),
                },
                ..Default::default()
            });
            assert_eq!(bar.compact_badge_text(), "Atmos");
            bar.update_volume_visuals(1.0, false);
            bar.track_title_label().set_label("夜曲 Nocturne");
            bar.track_subtitle_label()
                .set_label("周杰伦 · 十一月的萧邦");
            bar.set_position_ms(39_000, 217_000);
            win.set_child(Some(&bar));
            win.set_default_size(1200, 86);
            win.present();

            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }

            let imp = bar.imp();
            for bar_height in [86, 96] {
                let _ = bar.measure(gtk::Orientation::Horizontal, -1);
                let _ = bar.measure(gtk::Orientation::Vertical, 1200);
                bar.allocate(1200, bar_height, -1, None);

                let row_b = imp.main_row_box.compute_bounds(&bar).unwrap();
                assert!(
                    (row_b.y() - 6.0).abs() <= 0.5,
                    "main_row_box must start at the divider, got y={}",
                    row_b.y()
                );

                let left_btn_b = imp.open_lyrics_button.compute_bounds(&bar).unwrap();
                let left_art_b = imp.artwork_frame.compute_bounds(&bar).unwrap();
                let left_meta_b = imp.track_meta_box.compute_bounds(&bar).unwrap();
                let center_box_b = imp.transport_buttons_box.compute_bounds(&bar).unwrap();
                let play_b = imp.play_pause_button.compute_bounds(&bar).unwrap();
                let right_box_b = imp.controls_right_box.compute_bounds(&bar).unwrap();
                let time_b = imp.time_display_box.compute_bounds(&bar).unwrap();
                let quality_b = imp.quality_menu_button.compute_bounds(&bar).unwrap();
                let vol_b = imp.volume_menu_button.compute_bounds(&bar).unwrap();
                let queue_b = imp.queue_drawer_button.compute_bounds(&bar).unwrap();

                assert_eq!((play_b.width(), play_b.height()), (44.0, 44.0));
                let prev_b = imp.prev_button.compute_bounds(&bar).unwrap();
                let next_b = imp.next_button.compute_bounds(&bar).unwrap();
                assert_eq!(play_b.x() - prev_b.bottom_right().x(), 14.0);
                assert_eq!(next_b.x() - play_b.bottom_right().x(), 14.0);
                assert_eq!(row_b.bottom_right().y(), bar_height as f32);
                let expected_cy = row_b.center().y();
                let tools = &*imp.controls_right_box;
                let spans = [
                    imp.time_display_box.upcast_ref(),
                    imp.badge_group.upcast_ref(),
                    imp.volume_menu_button.upcast_ref(),
                    imp.queue_drawer_button.upcast_ref(),
                ]
                .map(|child| tool_paint_span(tools, child));
                let gaps = [0, 1, 2].map(|i| spans[i + 1].0 - spans[i].1);
                assert_eq!(gaps, [14, 14, 25], "painted gaps: {gaps:?}");
                assert_eq!(quality_b.x() - time_b.bottom_right().x(), 14.0);
                assert_eq!(vol_b.x() - quality_b.bottom_right().x(), 4.0);
                for label in [
                    &*imp.position_label,
                    &*imp.duration_label,
                    &*imp.badge_label,
                ] {
                    let (ink, _) = label.layout().extents();
                    let bounds = label.compute_bounds(&bar).unwrap();
                    let ink_cy = bounds.y()
                        + label.layout_offsets().1 as f32
                        + (ink.y() as f32 + 0.5 * ink.height() as f32) / gtk::pango::SCALE as f32;
                    assert!(
                        (ink_cy - expected_cy).abs() <= 0.5,
                        "{} ink center {ink_cy} differs from {expected_cy}",
                        label.label()
                    );
                }
                let centers = [
                    ("left_btn", left_btn_b.center().y()),
                    ("left_art", left_art_b.center().y()),
                    ("left_meta", left_meta_b.center().y()),
                    ("center_box", center_box_b.center().y()),
                    (
                        "shuffle",
                        imp.shuffle_button
                            .compute_bounds(&bar)
                            .unwrap()
                            .center()
                            .y(),
                    ),
                    ("previous", prev_b.center().y()),
                    ("play_btn", play_b.center().y()),
                    ("next", next_b.center().y()),
                    (
                        "repeat",
                        imp.repeat_button.compute_bounds(&bar).unwrap().center().y(),
                    ),
                    ("right_box", right_box_b.center().y()),
                    ("time_box", time_b.center().y()),
                    ("quality_btn", quality_b.center().y()),
                    ("volume_btn", vol_b.center().y()),
                    ("queue_btn", queue_b.center().y()),
                ];
                assert_eq!((vol_b.width(), vol_b.height()), (36.0, 36.0));
                assert_eq!((queue_b.width(), queue_b.height()), (36.0, 36.0));
                assert_eq!(queue_b.x() - vol_b.bottom_right().x(), 4.0);
                assert_eq!(quality_b.height(), 22.0);
                for (name, cy) in centers {
                    assert!(
                        (cy - expected_cy).abs() <= 0.5,
                        "h={bar_height}: {name} center_y={cy} deviates from expected {expected_cy}"
                    );
                }
            }
            // Check every final digit, including the narrow 1 and rounded 9.
            let tools = &*imp.controls_right_box;
            for seconds in 210..220 {
                bar.set_position_ms(39_000, seconds * 1000);
                bar.allocate(1200, 86, -1, None);
                let time = tool_paint_span(tools, imp.time_display_box.upcast_ref());
                let quality = tool_paint_span(tools, imp.badge_group.upcast_ref());
                assert_eq!(
                    quality.0 - time.1,
                    14,
                    "duration {}",
                    imp.duration_label.label()
                );
            }
            bar.begin_live_tuning();
            bar.allocate(1280, 86, -1, None);
            let badges = tool_paint_span(tools, imp.badge_group.upcast_ref());
            let volume = tool_paint_span(tools, imp.volume_menu_button.upcast_ref());
            assert_eq!(volume.0 - badges.1, 14);
            settings.set_gtk_icon_theme_name(original_theme.as_deref());
            win.close();
        });
    }
}
