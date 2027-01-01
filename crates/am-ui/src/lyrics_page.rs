//! SPlayer-Next 风格全屏沉浸歌词页 (`resources/ui/lyrics_page.blp`)。

mod marquee;
mod offset_label;

use marquee::HesperTitleMarquee;
use std::cell::{Cell, OnceCell, RefCell};
use std::sync::Arc;
use std::time::{Duration, Instant};

use am_core::{
    AudioClockReader, AudioQualityPriority, BitPerfectBadge, DynamicPalette, NonBitPerfectReason,
    PlaybackControlState, PlaybackError, PlaybackSnapshot, PlaybackState, RepeatMode,
};
use am_lyrics::layout_engine::FULLSCREEN_SPLIT_WIDTH as NARROW_LYRICS_WIDTH;
use am_lyrics::view::LyricsRenderLayer;
use am_lyrics::{FluidBackgroundView, LyricsView, NARROW_FULLSCREEN_LYRICS_INSET_PX};
use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{CompositeTemplate, gdk, glib, graphene, gsk, prelude::*};
use libadwaita as adw;
use libadwaita::prelude::AnimationExt;

use crate::artwork::HesperArtworkFrame;
use crate::badges::{BadgeDetails, describe_badge, describe_playback_error};
use crate::player_bar::{
    SourceQuality, TrackQualityState, apply_quality_badge, repeat_mode_icon_name,
    repeat_mode_tooltip, shuffle_tooltip, volume_icon_name,
};
use crate::seek::{SeekScaleController, SmoothClockSampler};
use crate::window::UiAction;

/// 全屏页无交互时的控件隐藏延迟（毫秒）。
pub const CONTROLS_IDLE_HIDE_DELAY_MS: u64 = 2_500;

const COMPACT_COVER_SIDE: i32 = 92;
// FullPlayer Classic: the side-by-side content sits between the two bars.
// Keep the body itself full-height so poster transitions share one coordinate space.
const WIDE_TOP: i32 = 56;
const WIDE_BOTTOM: i32 = 80;
const WIDE_LYRICS_END: i32 = 80;
const COVER_COLUMN_RATIO: f64 = 0.45;
const COVER_COLUMN_PADDING: i32 = 48;
const COVER_INFO_GAP: i32 = 24;
// At 12px: title 30, quality 24 + 8, artist and album 22 each, three 6px gaps.
const SHORT_WINDOW_RESERVE: i32 = COVER_INFO_GAP + 124 + WIDE_BOTTOM;
// Reserve room for fullscreen and the optional track menu.
const RIGHT_TOOLS_EXTENT: i32 = 24 + 2 * 36 + 8;
const OFFSET_QUICK_STEP_MS: i32 = 500;
const OFFSET_FINE_STEP_MS: i32 = 100;
const TRANSPORT_BUTTONS_WIDTH: i32 = 32 + 36 + 44 + 36 + 32;

// GTK blur radius (about twice the CSS sigma).
const MAX_LYRICS_DEFOCUS_RADIUS: f64 = 12.0;

/// 未喜爱空心圆角五角星内置符号图标名称（registered via `/io/github/scsfu/Hesper/icons`）。
pub const STAR_OUTLINE_ICON: &str = "hesper-star-outline-symbolic";
/// 已喜爱实心圆底镂空五角星内置符号图标名称。
pub const STAR_FILLED_BADGE_ICON: &str = "hesper-star-filled-badge-symbolic";

/// 全屏歌词页第 5 行 `⋮` 更多菜单支持的曲目操作项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackMenuAction {
    AddToLibrary,
    AddToPlaylist,
    CopyLink,
    TrackInfo,
    CreateStation,
    SleepTimer,
    Favorite,
    SuggestLess,
}

impl TrackMenuAction {
    pub const ALL: [Self; 8] = [
        Self::AddToLibrary,
        Self::AddToPlaylist,
        Self::CopyLink,
        Self::TrackInfo,
        Self::CreateStation,
        Self::SleepTimer,
        Self::Favorite,
        Self::SuggestLess,
    ];
}

/// 显式声明宿主已接通的曲目菜单能力集合。
///
/// 未开启的动作会自动隐藏，绝不展示点击无反应的空壳菜单项；
/// 若所有项均未接通，则整颗 `⋮` 按钮也会自动隐藏。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrackMenuCapabilities {
    pub add_to_library: bool,
    pub add_to_playlist: bool,
    pub copy_link: bool,
    pub track_info: bool,
    pub create_station: bool,
    pub sleep_timer: bool,
    pub favorite: bool,
    pub suggest_less: bool,
}

impl TrackMenuCapabilities {
    pub const fn none() -> Self {
        Self {
            add_to_library: false,
            add_to_playlist: false,
            copy_link: false,
            track_info: false,
            create_station: false,
            sleep_timer: false,
            favorite: false,
            suggest_less: false,
        }
    }

    pub const fn all() -> Self {
        Self {
            add_to_library: true,
            add_to_playlist: true,
            copy_link: true,
            track_info: true,
            create_station: true,
            sleep_timer: true,
            favorite: true,
            suggest_less: true,
        }
    }

    pub const fn is_enabled(self, action: TrackMenuAction) -> bool {
        match action {
            TrackMenuAction::AddToLibrary => self.add_to_library,
            TrackMenuAction::AddToPlaylist => self.add_to_playlist,
            TrackMenuAction::CopyLink => self.copy_link,
            TrackMenuAction::TrackInfo => self.track_info,
            TrackMenuAction::CreateStation => self.create_station,
            TrackMenuAction::SleepTimer => self.sleep_timer,
            TrackMenuAction::Favorite => self.favorite,
            TrackMenuAction::SuggestLess => self.suggest_less,
        }
    }

    pub fn set_enabled(&mut self, action: TrackMenuAction, enabled: bool) {
        match action {
            TrackMenuAction::AddToLibrary => self.add_to_library = enabled,
            TrackMenuAction::AddToPlaylist => self.add_to_playlist = enabled,
            TrackMenuAction::CopyLink => self.copy_link = enabled,
            TrackMenuAction::TrackInfo => self.track_info = enabled,
            TrackMenuAction::CreateStation => self.create_station = enabled,
            TrackMenuAction::SleepTimer => self.sleep_timer = enabled,
            TrackMenuAction::Favorite => self.favorite = enabled,
            TrackMenuAction::SuggestLess => self.suggest_less = enabled,
        }
    }

    pub const fn any_enabled(self) -> bool {
        self.add_to_library
            || self.add_to_playlist
            || self.copy_link
            || self.track_info
            || self.create_station
            || self.sleep_timer
            || self.favorite
            || self.suggest_less
    }

    pub fn enabled_actions(self) -> Vec<TrackMenuAction> {
        TrackMenuAction::ALL
            .into_iter()
            .filter(|&a| self.is_enabled(a))
            .collect()
    }

    pub const fn has_library_group(self) -> bool {
        self.add_to_library || self.add_to_playlist
    }

    pub const fn has_utility_group(self) -> bool {
        self.copy_link || self.track_info || self.create_station || self.sleep_timer
    }

    pub const fn has_taste_group(self) -> bool {
        self.favorite || self.suggest_less
    }

    /// 资料库分组与后续分组之间是否需要分隔线（避免空分组产生孤立/双分隔线）。
    pub const fn show_sep_after_library(self) -> bool {
        self.has_library_group() && (self.has_utility_group() || self.has_taste_group())
    }

    /// 口味分组之前是否需要分隔线。
    pub const fn show_sep_before_taste(self) -> bool {
        self.has_taste_group() && self.has_utility_group()
    }
}

/// 宽屏歌词页的封面和下方曲目信息共用此宽度。
pub fn compute_lyrics_cover_side(width: i32, height: i32) -> i32 {
    let inset_width = f64::from(width) * COVER_COLUMN_RATIO - f64::from(2 * COVER_COLUMN_PADDING);
    let side = (inset_width * 0.85).min(f64::from(height) * 0.5).max(200.0);
    // At very short heights leave enough room for four metadata rows and controls.
    (side.round() as i32).min((height - SHORT_WINDOW_RESERVE).max(120))
}

/// 计算单栏居中海报模式封面边长（关闭歌词或无歌词时按可用空间优雅放大）。
pub fn compute_poster_cover_side(width: i32, height: i32) -> i32 {
    let w = f64::from(width.max(320));
    let h = f64::from(height.max(320));
    if width < NARROW_LYRICS_WIDTH {
        (w * 0.56).min(h * 0.44).clamp(180.0, 340.0).round() as i32
    } else {
        ((w * 0.56).min(h * 0.48).clamp(260.0, 480.0).round() as i32)
            .max(compute_lyrics_cover_side(width, height))
    }
}

/// 全屏双栏尺寸与居中进度条宽度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FullscreenLayoutMetrics {
    pub left_column_width: i32,
    pub cover_side: i32,
    pub column_gap: i32,
    pub seek_bar_width: i32,
}

/// 按可用宽度划分左右栏，并限制底部进度条宽度。
pub fn compute_fullscreen_layout_metrics(width: i32, height: i32) -> FullscreenLayoutMetrics {
    let w = f64::from(width.max(760));
    let cover_side = compute_lyrics_cover_side(width, height);
    let left_column_width = (w * COVER_COLUMN_RATIO).round() as i32;
    // GTK allocates both the center column and its children on integral pixels.
    // An even width keeps the play button centered when the scale sets the column width.
    let seek_bar_width = ((w * 0.17).round() as i32 * 2).clamp(260, 400);
    FullscreenLayoutMetrics {
        left_column_width,
        cover_side,
        column_gap: 0,
        seek_bar_width,
    }
}

/// 控制区自动显隐状态机对空闲隐藏定时器的动作指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevealTimerAction {
    Keep,
    Arm(u64),
    Cancel,
}

/// 全屏页顶栏与底栏共享的交互显隐状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlsRevealState {
    is_playing: bool,
    pointer_in_controls: bool,
    dragging_seek: bool,
    dragging_volume: bool,
    popover_open: bool,
    drawer_open: bool,
    revealed: bool,
}

impl Default for ControlsRevealState {
    fn default() -> Self {
        Self {
            is_playing: false,
            pointer_in_controls: false,
            dragging_seek: false,
            dragging_volume: false,
            popover_open: false,
            drawer_open: false,
            revealed: true,
        }
    }
}

impl ControlsRevealState {
    pub fn is_revealed(&self) -> bool {
        self.revealed
    }

    pub fn should_stay_visible(&self) -> bool {
        self.pointer_in_controls
            || self.dragging_seek
            || self.dragging_volume
            || self.popover_open
            || self.drawer_open
    }

    fn refresh_for_activity(&mut self) -> RevealTimerAction {
        self.revealed = true;
        if self.should_stay_visible() {
            RevealTimerAction::Cancel
        } else {
            RevealTimerAction::Arm(CONTROLS_IDLE_HIDE_DELAY_MS)
        }
    }

    pub fn on_page_mapped(&mut self) -> RevealTimerAction {
        self.refresh_for_activity()
    }

    pub fn on_pointer_motion(&mut self, in_controls: bool) -> RevealTimerAction {
        self.pointer_in_controls = in_controls;
        self.refresh_for_activity()
    }

    pub fn on_pointer_leave(&mut self) -> RevealTimerAction {
        self.pointer_in_controls = false;
        if self.revealed {
            self.refresh_for_activity()
        } else {
            RevealTimerAction::Keep
        }
    }

    pub fn on_playing_changed(&mut self, playing: bool) -> RevealTimerAction {
        if self.is_playing == playing {
            return RevealTimerAction::Keep;
        }
        self.is_playing = playing;
        self.refresh_for_activity()
    }

    pub fn set_dragging_seek(&mut self, dragging: bool) -> RevealTimerAction {
        if self.dragging_seek == dragging {
            return RevealTimerAction::Keep;
        }
        self.dragging_seek = dragging;
        self.refresh_for_activity()
    }

    pub fn set_dragging_volume(&mut self, dragging: bool) -> RevealTimerAction {
        if self.dragging_volume == dragging {
            return RevealTimerAction::Keep;
        }
        self.dragging_volume = dragging;
        self.refresh_for_activity()
    }

    pub fn set_popover_open(&mut self, open: bool) -> RevealTimerAction {
        if self.popover_open == open {
            return RevealTimerAction::Keep;
        }
        self.popover_open = open;
        self.refresh_for_activity()
    }

    fn set_drawer_open(&mut self, open: bool) -> RevealTimerAction {
        self.drawer_open = open;
        self.refresh_for_activity()
    }

    pub fn on_idle_timeout(&mut self) -> bool {
        if self.should_stay_visible() {
            self.revealed = true;
            false
        } else {
            self.revealed = false;
            true
        }
    }
}

/// 为歌词页第 1 行右侧不收缩音质徽章生成紧凑、高信息密度的短文本。
pub fn format_lyrics_badge_label(
    badge: &BitPerfectBadge,
    playback_error: Option<&PlaybackError>,
) -> String {
    if let Some(err) = playback_error {
        return match err {
            PlaybackError::ClockMismatch { .. } => "Mismatch".to_string(),
            PlaybackError::AuthExpired(_) => "Auth Expired".to_string(),
            PlaybackError::UnsupportedLiveDrm => am_core::tr("Radio Unavailable").to_owned(),
            PlaybackError::DrmFailure(_) => "DRM Error".to_string(),
            PlaybackError::AudioFailure(_) => "Audio Error".to_string(),
        };
    }
    match badge {
        BitPerfectBadge::BitPerfect { rate_hz, bit_depth } => {
            format!("Bit-Perfect · {bit_depth}/{}", format_khz_short(*rate_hz))
        }
        BitPerfectBadge::NonBitPerfect {
            reason: NonBitPerfectReason::SoftwareVolumeActive,
            track_hz,
            ..
        } => format!("Vol · {} kHz", format_khz_short(*track_hz)),
        BitPerfectBadge::NonBitPerfect {
            track_hz,
            output_hz,
            ..
        } => format!(
            "{}→{} kHz",
            format_khz_short(*track_hz),
            format_khz_short(*output_hz)
        ),
        BitPerfectBadge::PassthroughIec61937 { carrier_hz } => {
            format!("IEC · {} kHz", format_khz_short(*carrier_hz))
        }
        BitPerfectBadge::AtmosRendered { .. } => "Atmos".to_string(),
        BitPerfectBadge::Inactive => "Audio".to_string(),
    }
}

fn format_khz_short(hz: u32) -> String {
    if hz.is_multiple_of(1000) {
        format!("{}", hz / 1000)
    } else {
        format!("{:.1}", hz as f64 / 1000.0)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct CoverPlacement {
    center: graphene::Point,
    side: f32,
}

impl CoverPlacement {
    fn interpolate(self, target: Self, progress: f32) -> Self {
        Self {
            center: self.center.interpolate(&target.center, f64::from(progress)),
            side: self.side + (target.side - self.side) * progress,
        }
    }

    fn transform(self, snapshot: &gtk::Snapshot, target: Self) {
        let scale = target.side / self.side;
        snapshot.translate(&target.center);
        snapshot.scale(scale, scale);
        snapshot.translate(&graphene::Point::new(-self.center.x(), -self.center.y()));
    }
}

#[derive(Clone)]
struct MetadataLayer {
    node: gsk::RenderNode,
    icon: Option<gsk::RenderNode>,
}

impl MetadataLayer {
    fn anchor(&self) -> graphene::Point {
        self.node.bounds().center()
    }

    fn snapshot_at(
        &self,
        snapshot: &gtk::Snapshot,
        anchor: graphene::Point,
        node: &gsk::RenderNode,
    ) {
        let origin = self.anchor();
        snapshot.save();
        snapshot.translate(&graphene::Point::new(
            anchor.x() - origin.x(),
            anchor.y() - origin.y(),
        ));
        snapshot.append_node(node);
        snapshot.restore();
    }
}

const METADATA_PARTS: usize = 4;
const ALBUM_METADATA_INDEX: usize = 3;

#[derive(Clone)]
struct MetadataPart {
    poster: Option<MetadataLayer>,
    lyrics: Option<MetadataLayer>,
    anchor: graphene::Point,
}

impl MetadataPart {
    // Keep the text as the motion anchor. A disappearing icon must neither
    // shift that anchor nor vanish when GTK hides it for the poster layout.
    fn snapshot_icon(&self, snapshot: &gtk::Snapshot, lyrics_opacity: f64) {
        if let Some(layer) = &self.lyrics
            && let Some(icon) = &layer.icon
        {
            let t = lyrics_opacity;
            snapshot.push_opacity(t * t * (3.0 - 2.0 * t));
            layer.snapshot_at(snapshot, self.anchor, icon);
            snapshot.pop();
        }
    }
}

#[derive(Clone)]
struct LyricsLayer {
    node: gsk::RenderNode,
    foreground: Option<(LyricsRenderLayer, graphene::Point)>,
}

fn finite_render_point(point: graphene::Point) -> bool {
    point.x().is_finite() && point.y().is_finite()
}

fn positive_render_bounds(bounds: graphene::Rect) -> bool {
    bounds.x().is_finite()
        && bounds.y().is_finite()
        && bounds.width().is_finite()
        && bounds.height().is_finite()
        && bounds.width() > 0.0
        && bounds.height() > 0.0
}

#[derive(Clone, Copy)]
enum LyricsFade {
    Defocus,
    Foreground,
}

impl LyricsLayer {
    fn snapshot(&self, snapshot: &gtk::Snapshot, opacity: f64, fade: LyricsFade) {
        if !opacity.is_finite() || opacity <= 0.0 {
            return;
        }

        if opacity < 1.0
            && let Some((layer, origin)) = &self.foreground
        {
            snapshot.save();
            snapshot.translate(origin);
            match fade {
                LyricsFade::Defocus => {
                    let radius = MAX_LYRICS_DEFOCUS_RADIUS * (1.0 - opacity);
                    layer.snapshot(snapshot, opacity, radius);
                }
                LyricsFade::Foreground => {
                    // A slight scale softens the fade without another filter pass.
                    let scale = 1.0 + 0.01 * (1.0 - opacity) as f32;
                    snapshot.scale(scale, scale);
                    layer.snapshot_foreground_fade(snapshot, opacity);
                }
            }
            snapshot.restore();
        } else {
            snapshot.push_opacity(opacity);
            snapshot.append_node(&self.node);
            snapshot.pop();
        }
    }
}

#[derive(Clone)]
struct LyricsBodyFrame {
    metadata: [Option<MetadataPart>; METADATA_PARTS],
    placement: CoverPlacement,
    lyrics: Option<LyricsLayer>,
    lyrics_opacity: f64,
    metadata_mix: f64,
}

mod body_imp {
    use super::*;

    #[derive(Default)]
    pub struct HesperLyricsBody {
        pub(super) cover: glib::WeakRef<HesperArtworkFrame>,
        pub(super) metadata: glib::WeakRef<gtk::Box>,
        pub(super) metadata_children: [glib::WeakRef<gtk::Widget>; METADATA_PARTS],
        pub(super) last_frame: RefCell<Option<LyricsBodyFrame>>,
        pub(super) from_frame: RefCell<Option<LyricsBodyFrame>>,
        pub(super) pending_animation: RefCell<Option<adw::SpringAnimation>>,
        pub(super) vulkan_fade: Cell<bool>,
        pub(super) suppress_lyrics_draw: Cell<bool>,
        pub(super) progress: Cell<f64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperLyricsBody {
        const NAME: &'static str = "HesperLyricsBody";
        type Type = super::HesperLyricsBody;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for HesperLyricsBody {}
    impl BoxImpl for HesperLyricsBody {}

    impl HesperLyricsBody {
        // A visibility toggle can reuse the outgoing text. A track change
        // must keep only the cover and metadata layout for the transition.
        pub(super) fn clear_lyrics_layers(&self) {
            for cached in [&self.last_frame, &self.from_frame] {
                if let Some(frame) = cached.borrow_mut().as_mut() {
                    frame.lyrics = None;
                    frame.lyrics_opacity = 0.0;
                }
            }
            self.obj().queue_draw();
        }

        // GTK caches each child node. Capture it through its immediate parent and
        // place it in body coordinates without including its siblings.
        fn capture(&self, child: &impl IsA<gtk::Widget>) -> Option<gsk::RenderNode> {
            if child.width() <= 0 || child.height() <= 0 {
                return None;
            }
            let body = self.obj();
            let parent = child.parent()?;
            let snapshot = gtk::Snapshot::new();
            parent.snapshot_child(child, &snapshot);
            let node = snapshot
                .to_node()
                .filter(|node| positive_render_bounds(node.bounds()))?;
            if parent == *body.upcast_ref::<gtk::Widget>() {
                return Some(node);
            }
            let offset = parent
                .compute_point(&*body, &graphene::Point::zero())
                .filter(|offset| finite_render_point(*offset))?;
            let transform = gsk::Transform::new().translate(&offset);
            Some(gsk::TransformNode::new(node, Some(&transform)).upcast())
        }

        fn capture_lyrics(&self, slot: &gtk::Widget) -> Option<LyricsLayer> {
            let node = self.capture(slot)?;
            let foreground = slot
                .first_child()
                .and_downcast::<LyricsView>()
                .and_then(|lyrics| {
                    Some((
                        lyrics.render_layer()?,
                        lyrics
                            .compute_point(&*self.obj(), &graphene::Point::zero())
                            .filter(|offset| finite_render_point(*offset))?,
                    ))
                });
            Some(LyricsLayer { node, foreground })
        }
    }

    impl WidgetImpl for HesperLyricsBody {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let body = self.obj();
            if body.width() <= 0 || body.height() <= 0 {
                return;
            }
            let (Some(cover), Some(metadata), Some(left_column), Some(lyrics_slot)) = (
                self.cover.upgrade(),
                self.metadata.upgrade(),
                body.first_child(),
                body.last_child(),
            ) else {
                self.parent_snapshot(snapshot);
                return;
            };
            let Some(cover_bounds) = cover.compute_bounds(&*body) else {
                self.parent_snapshot(snapshot);
                return;
            };
            if !positive_render_bounds(cover_bounds) {
                self.parent_snapshot(snapshot);
                return;
            }
            // Snapshot the regular hierarchy to keep GTK's ancestor caches
            // current, including when a label or the artwork changes on its own.
            let left = self.capture(&left_column);
            let placement = CoverPlacement {
                center: cover_bounds.center(),
                side: cover_bounds.width(),
            };
            let lyrics_visible = lyrics_slot.is_visible();
            let mut frame = LyricsBodyFrame {
                metadata: self.metadata_children.each_ref().map(|weak| {
                    let child = weak.upgrade()?;
                    if !child.is_mapped() {
                        return None;
                    }
                    let layer = MetadataLayer {
                        node: self.capture(&child)?,
                        icon: child
                            .prev_sibling()
                            .and_downcast::<gtk::Image>()
                            .filter(WidgetExt::is_mapped)
                            .and_then(|icon| self.capture(&icon)),
                    };
                    let anchor = layer.anchor();
                    let (poster, lyrics) = if lyrics_visible {
                        (None, Some(layer))
                    } else {
                        (Some(layer), None)
                    };
                    Some(MetadataPart {
                        poster,
                        lyrics,
                        anchor,
                    })
                }),
                placement,
                lyrics: lyrics_visible
                    .then(|| self.capture_lyrics(&lyrics_slot))
                    .flatten(),
                lyrics_opacity: f64::from(lyrics_visible),
                metadata_mix: f64::from(lyrics_visible),
            };
            let from_frame = self.from_frame.borrow();
            if let Some(from) = from_frame.as_ref() {
                let progress = self.progress.get().clamp(0.0, 1.0);
                frame.placement = from.placement.interpolate(placement, progress as f32);
                let cover_dx = placement.center.x() - from.placement.center.x();
                let cover_dy = placement.center.y() - from.placement.center.y();
                for (index, (part, old)) in
                    frame.metadata.iter_mut().zip(&from.metadata).enumerate()
                {
                    // The narrow header has no album row. Fade it at its poster
                    // position instead of taking it along with the artwork.
                    let pin_album = index == ALBUM_METADATA_INDEX
                        && body.orientation() == gtk::Orientation::Vertical;
                    match (part.as_mut(), old) {
                        (Some(target), Some(old)) => {
                            target.anchor = old.anchor.interpolate(&target.anchor, progress);
                            if lyrics_visible {
                                target.poster.clone_from(&old.poster);
                            } else {
                                target.lyrics.clone_from(&old.lyrics);
                            }
                        }
                        (Some(target), None) if !pin_album => {
                            target.anchor = graphene::Point::new(
                                target.anchor.x() - cover_dx * (1.0 - progress as f32),
                                target.anchor.y() - cover_dy * (1.0 - progress as f32),
                            );
                        }
                        (None, Some(old)) => {
                            let mut departing = old.clone();
                            if !pin_album {
                                departing.anchor = graphene::Point::new(
                                    old.anchor.x() + cover_dx * progress as f32,
                                    old.anchor.y() + cover_dy * progress as f32,
                                );
                            }
                            *part = Some(departing);
                        }
                        (Some(_), None) | (None, None) => {}
                    }
                }
                if !lyrics_visible {
                    frame.lyrics.clone_from(&from.lyrics);
                }
                frame.lyrics_opacity =
                    from.lyrics_opacity + (frame.lyrics_opacity - from.lyrics_opacity) * progress;
                // Text from the old track was discarded, but the cover and
                // metadata must still interpolate from their actual position.
                frame.metadata_mix =
                    from.metadata_mix + (frame.metadata_mix - from.metadata_mix) * progress;
            }
            if !self.suppress_lyrics_draw.get()
                && let Some(lyrics) = &frame.lyrics
            {
                let fade = if self.vulkan_fade.get() {
                    LyricsFade::Foreground
                } else {
                    LyricsFade::Defocus
                };
                lyrics.snapshot(snapshot, frame.lyrics_opacity, fade);
            }
            if from_frame.is_some() {
                if let Some(artwork) = self.capture(&cover) {
                    snapshot.save();
                    placement.transform(snapshot, frame.placement);
                    snapshot.append_node(&artwork);
                    snapshot.restore();
                }
                snapshot.push_opacity(metadata.opacity());
                snapshot.push_cross_fade(frame.metadata_mix);
                for part in frame.metadata.iter().flatten() {
                    if let Some(layer) = &part.poster {
                        layer.snapshot_at(snapshot, part.anchor, &layer.node);
                    }
                }
                snapshot.pop();
                for part in frame.metadata.iter().flatten() {
                    if let Some(layer) = &part.lyrics {
                        layer.snapshot_at(snapshot, part.anchor, &layer.node);
                    }
                }
                snapshot.pop();
                for part in frame.metadata.iter().flatten() {
                    part.snapshot_icon(snapshot, frame.metadata_mix);
                }
                snapshot.pop();
            } else if let Some(left) = left {
                snapshot.append_node(left);
            }
            drop(from_frame);
            self.last_frame.replace(Some(frame));

            // Start the clock after GTK has allocated and drawn the target layout.
            // Release the borrow before play(), which can finish synchronously.
            let pending = self.pending_animation.borrow_mut().take();
            if let Some(animation) = pending {
                let body = body.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(body) = body.upgrade()
                        && body.is_mapped()
                        && animation.state() == adw::AnimationState::Idle
                    {
                        animation.play();
                    }
                });
            }
        }
    }
}

glib::wrapper! {
    pub struct HesperLyricsBody(ObjectSubclass<body_imp::HesperLyricsBody>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

// GTK picks children before testing the container itself. Keep the buttons
// targetable, but let gaps between them fall through to the lyrics beneath.
mod controls_box_imp {
    use super::*;

    #[derive(Default)]
    pub struct HesperControlsBox;

    #[glib::object_subclass]
    impl ObjectSubclass for HesperControlsBox {
        const NAME: &'static str = "HesperControlsBox";
        type Type = super::HesperControlsBox;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for HesperControlsBox {}
    impl BoxImpl for HesperControlsBox {}
    impl WidgetImpl for HesperControlsBox {
        fn contains(&self, _x: f64, _y: f64) -> bool {
            false
        }
    }
}

mod meta_row_layout_imp {
    use super::*;

    const META_ROW_SPACING: i32 = 6;

    /// Align the icon and the cap line on the same row center. A flat
    /// capital avoids moving the baseline for ascenders and descenders.
    #[derive(Default)]
    pub struct MetaRowLayout;

    fn centered_cap_baseline(label: &gtk::Label, row_center: f32) -> i32 {
        let layout = label.layout();
        let cap = layout.copy();
        cap.set_width(-1);
        cap.set_text("H");
        let (ink, _) = cap.extents();
        let center =
            (layout.baseline() - cap.baseline() + ink.y()) as f32 + ink.height() as f32 * 0.5;
        // GtkLabel positions its Pango layout at an integer offset from
        // the allocated baseline. Round the offset only after centering.
        layout.baseline() / gtk::pango::SCALE
            + (row_center - center / gtk::pango::SCALE as f32).round() as i32
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MetaRowLayout {
        const NAME: &'static str = "HesperMetaRowLayout";
        type Type = super::MetaRowLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for MetaRowLayout {}

    impl LayoutManagerImpl for MetaRowLayout {
        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let mut min_sum = 0;
            let mut nat_sum = 0;
            let mut count = 0;
            let mut child = widget.first_child();
            while let Some(c) = child {
                if c.should_layout() {
                    let (mn, nt, _, _) = c.measure(orientation, for_size);
                    if orientation == gtk::Orientation::Horizontal {
                        if count > 0 {
                            min_sum += META_ROW_SPACING;
                            nat_sum += META_ROW_SPACING;
                        }
                        min_sum += mn;
                        nat_sum += nt;
                    } else {
                        min_sum = min_sum.max(mn);
                        nat_sum = nat_sum.max(nt);
                    }
                    count += 1;
                }
                child = c.next_sibling();
            }
            (min_sum, nat_sum, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            let Some(first) = widget.first_child() else {
                return;
            };
            let icon = first
                .downcast_ref::<gtk::Image>()
                .filter(|img| img.should_layout());
            let label_widget = if first.is::<gtk::Image>() {
                first.next_sibling()
            } else {
                Some(first.clone())
            };
            let Some(label_widget) = label_widget.filter(WidgetExt::should_layout) else {
                if let Some(icon) = icon {
                    let (_, iw, _, _) = icon.measure(gtk::Orientation::Horizontal, height);
                    let (_, ih, _, _) = icon.measure(gtk::Orientation::Vertical, iw);
                    let y = (height - ih) as f32 * 0.5;
                    let tr = gsk::Transform::new().translate(&graphene::Point::new(0.0, y));
                    icon.allocate(iw, ih, -1, Some(tr));
                }
                return;
            };

            let (icon_w, icon_h) = if let Some(icon) = icon {
                let (_, iw, _, _) = icon.measure(gtk::Orientation::Horizontal, height);
                let (_, ih, _, _) = icon.measure(gtk::Orientation::Vertical, iw);
                (iw.max(0), ih.max(0))
            } else {
                (0, 0)
            };
            let label_x = if icon.is_some() {
                icon_w + META_ROW_SPACING
            } else {
                0
            };
            let label_w = (width - label_x).max(0);
            let mut icon_cy = height as f32 * 0.5;
            let label = label_widget.downcast_ref::<gtk::Label>();
            let baseline = label
                .filter(|label| {
                    icon.is_some() && label.text().chars().any(|c| c.is_ascii_alphabetic())
                })
                .map_or(-1, |label| centered_cap_baseline(label, icon_cy));
            let origin = graphene::Point::new(label_x as f32, 0.0);
            label_widget.allocate(
                label_w,
                height,
                baseline,
                Some(gsk::Transform::new().translate(&origin)),
            );
            if let Some(icon) = icon {
                // Preserve the actual ink center for CJK and symbol-only rows.
                if baseline < 0
                    && let Some(label) = label
                {
                    let (ink, _) = label.layout().extents();
                    if ink.height() > 0 {
                        icon_cy = label.layout_offsets().1 as f32
                            + (ink.y() as f32 + ink.height() as f32 * 0.5)
                                / gtk::pango::SCALE as f32;
                    }
                }
                let y = icon_cy - icon_h as f32 * 0.5;
                let tr = gsk::Transform::new().translate(&graphene::Point::new(0.0, y));
                icon.allocate(icon_w, icon_h, -1, Some(tr));
            }
        }
    }
}

glib::wrapper! {
    pub struct MetaRowLayout(ObjectSubclass<meta_row_layout_imp::MetaRowLayout>)
        @extends gtk::LayoutManager;
}

glib::wrapper! {
    pub struct HesperControlsBox(ObjectSubclass<controls_box_imp::HesperControlsBox>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

// The blend belongs to the immediate parent of the two layers. Bypassing
// GtkOverlay's own snapshot leaves it dirty, so GTK stops propagating later
// queue_draw() calls from either layer before they reach the window.
mod scene_imp {
    use super::*;

    #[derive(Default)]
    pub struct HesperLyricsScene {
        pub(super) page: glib::WeakRef<super::HesperLyricsPage>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperLyricsScene {
        const NAME: &'static str = "HesperLyricsScene";
        type Type = super::HesperLyricsScene;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for HesperLyricsScene {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for HesperLyricsScene {
        // Like the original overlay, the foreground must not impose its
        // natural size on the window before the narrow layout takes over.
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let mut next = self.obj().first_child();
            while let Some(child) = next {
                next = child.next_sibling();
                if child.should_layout() {
                    child.allocate(width, height, baseline, None);
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let scene = self.obj();
            let Some(page) = self.page.upgrade() else {
                return;
            };
            let imp = page.imp();
            let page_w = scene.width() as f32;
            let page_h = scene.height() as f32;
            if page_w <= 0.0 || page_h <= 0.0 {
                return;
            }
            let Some(bg) = imp.fluid_bg.get() else {
                self.parent_snapshot(snapshot);
                return;
            };
            if !imp.body_box.imp().suppress_lyrics_draw.get() {
                self.parent_snapshot(snapshot);
                return;
            }

            // Capture FluidBackgroundView once through its direct parent so GtkGLArea emits
            // a GPU GdkGLTexture node with zero CPU readback.
            let bg_snap = gtk::Snapshot::new();
            scene.snapshot_child(bg, &bg_snap);
            let bg_node = bg_snap.to_node();

            // Capture foreground_box first so HesperLyricsBody refreshes last_frame when
            // invalidated, while returning GTK's cached node on background-only ticks.
            let fg_node = if imp.foreground_box.is_visible() {
                let fg_snap = gtk::Snapshot::new();
                scene.snapshot_child(&*imp.foreground_box, &fg_snap);
                fg_snap.to_node()
            } else {
                None
            };

            let page_bounds = graphene::Rect::new(0.0, 0.0, page_w, page_h);
            let body_offset = imp
                .body_box
                .compute_point(&*scene, &graphene::Point::zero())
                .filter(|pt| finite_render_point(*pt))
                .unwrap_or_else(graphene::Point::zero);
            let lyrics_draw = imp
                .body_box
                .imp()
                .last_frame
                .borrow()
                .as_ref()
                .and_then(|frame| {
                    let layer = frame.lyrics.clone()?;
                    let opacity = frame.lyrics_opacity;
                    if !opacity.is_finite() || opacity <= 0.0 {
                        return None;
                    }
                    let slot_bounds = imp
                        .lyrics_slot
                        .is_visible()
                        .then(|| imp.lyrics_slot.compute_bounds(&*scene))
                        .flatten();
                    let bounds = slot_bounds
                        .unwrap_or(page_bounds)
                        .intersection(&page_bounds)
                        .unwrap_or(page_bounds);
                    Some((layer, opacity, bounds))
                });

            let use_plus_lighter = imp
                .lyrics_slot
                .first_child()
                .and_downcast::<LyricsView>()
                .is_some_and(|lv| lv.external_blend_mode() && lv.blend_plus_lighter());

            if let Some((layer, opacity, bounds)) = lyrics_draw {
                let fade = if imp.body_box.imp().vulkan_fade.get() {
                    LyricsFade::Foreground
                } else {
                    LyricsFade::Defocus
                };
                am_lyrics::composite_lyrics_node(
                    snapshot,
                    &bounds,
                    bg_node.as_ref(),
                    use_plus_lighter,
                    |s| {
                        s.save();
                        s.translate(&body_offset);
                        layer.snapshot(s, opacity, fade);
                        s.restore();
                    },
                );
            } else if let Some(node) = bg_node.as_ref() {
                snapshot.append_node(node);
            }

            if let Some(node) = fg_node {
                snapshot.append_node(node);
            }
        }
    }
}

glib::wrapper! {
    pub struct HesperLyricsScene(ObjectSubclass<scene_imp::HesperLyricsScene>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod imp {
    use super::*;

    #[derive(CompositeTemplate)]
    #[template(resource = "/io/github/scsfu/Hesper/ui/lyrics_page.ui")]
    pub struct HesperLyricsPage {
        #[template_child]
        pub root_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub scene: TemplateChild<HesperLyricsScene>,
        #[template_child]
        pub foreground_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub top_bar: TemplateChild<gtk::CenterBox>,
        #[template_child]
        pub collapse_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub fullscreen_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub offset_rail: TemplateChild<gtk::Box>,
        #[template_child]
        pub offset_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub offset_popover: TemplateChild<gtk::Popover>,
        #[template_child]
        pub offset_value_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub offset_unit_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub offset_minus_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub offset_reset_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub offset_plus_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub offset_entry: TemplateChild<gtk::Entry>,
        #[template_child]
        pub offset_advance_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub offset_delay_btn: TemplateChild<gtk::Button>,
        pub temporary_offset_ms: Cell<i32>,
        pub device_offset_ms: Cell<i32>,
        #[template_child]
        pub translations_toggle: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub lyrics_visibility_toggle: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub drawer_toggle_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub body_box: TemplateChild<HesperLyricsBody>,
        #[template_child]
        pub left_column: TemplateChild<gtk::Box>,
        #[template_child]
        pub left_width_guide: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub left_clamp: TemplateChild<adw::Clamp>,
        #[template_child]
        pub left_inner_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub meta_header_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub bottom_tools: TemplateChild<gtk::Box>,
        #[template_child]
        pub center_controls: TemplateChild<gtk::Box>,
        #[template_child]
        pub live_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub seek_section_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub playback_icons: TemplateChild<gtk::Stack>,
        #[template_child]
        pub transport_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub controls_reveal_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub cover_frame: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub meta_text_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub title_badge_row: TemplateChild<HesperTitleMarquee>,
        #[template_child]
        pub title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub secondary_meta_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub badge_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub quality_badge_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub quality_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub quality_label_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub quality_label_a: TemplateChild<gtk::Label>,
        #[template_child]
        pub quality_label_b: TemplateChild<gtk::Label>,
        #[template_child]
        pub artist_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub album_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub album_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub album_label: TemplateChild<gtk::Label>,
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
        pub favorite_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub favorite_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub volume_menu_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub volume_popover: TemplateChild<gtk::Popover>,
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
        pub track_more_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub track_more_popover: TemplateChild<gtk::Popover>,
        #[template_child]
        pub menu_add_to_library_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_add_to_library_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub menu_add_to_library_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub menu_add_to_playlist_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_sep_library: TemplateChild<gtk::Separator>,
        #[template_child]
        pub menu_copy_link_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_track_info_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_create_station_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_sleep_timer_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_sep_taste: TemplateChild<gtk::Separator>,
        #[template_child]
        pub menu_favorite_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_favorite_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub menu_favorite_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub menu_suggest_less_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_suggest_less_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub lyrics_slot: TemplateChild<gtk::Box>,

        pub fluid_bg: OnceCell<FluidBackgroundView>,
        pub action_tx: RefCell<Option<async_channel::Sender<UiAction>>>,
        pub suppress_signals: Cell<bool>,
        pub(crate) seek_controller: SeekScaleController,
        pub current_track_id: RefCell<Option<String>>,
        pub controls: Cell<PlaybackControlState>,
        pub track_favorite: Cell<bool>,
        pub track_disliked: Cell<bool>,
        pub track_library_id: RefCell<Option<String>>,
        pub menu_capabilities: Cell<TrackMenuCapabilities>,
        pub quality_label_slot_a: Cell<bool>,
        pub last_quality_text: RefCell<String>,
        pub track_quality_state: RefCell<Option<TrackQualityState>>,
        pub(super) decoded_source: RefCell<Option<SourceQuality>>,
        pub resolved_tier: Cell<Option<AudioQualityPriority>>,
        pub last_badge_details: RefCell<Option<BadgeDetails>>,
        pub last_nonzero_volume: Cell<f32>,
        pub narrow: Cell<bool>,
        pub user_wants_lyrics: Cell<bool>,
        pub lyrics_track_id: RefCell<Option<String>>,
        pub track_inactive: Cell<bool>,
        pub hidden_cursor: OnceCell<Option<gdk::Cursor>>,
        pub cursor_hidden: Cell<bool>,
        pub poster_anim: RefCell<Option<adw::SpringAnimation>>,
        pub track_fade_anim: RefCell<Option<adw::TimedAnimation>>,
        pub last_cover_side: Cell<i32>,
        pub last_left_col_w: Cell<i32>,
        pub last_wide_height: Cell<i32>,
        pub last_seek_bar_w: Cell<i32>,
        pub last_alloc_size: Cell<(i32, i32)>,
        pub known_size: Cell<(i32, i32)>,
        pub pending_layout_sync: Cell<bool>,
        pub reveal_state: RefCell<ControlsRevealState>,
        pub idle_hide_source: RefCell<Option<glib::SourceId>>,
        pub idle_deadline: Cell<Instant>,
        pub last_pointer_xy: Cell<Option<(f64, f64)>>,
        pub clock_reader: RefCell<Option<Arc<dyn AudioClockReader>>>,
        pub clock_sampler: RefCell<SmoothClockSampler>,
        pub is_playing: Cell<bool>,
        pub duration_ms: Cell<u64>,
        pub has_valid_clock_sample: Cell<bool>,
        pub seek_tick_id: RefCell<Option<gtk::TickCallbackId>>,
    }

    impl Default for HesperLyricsPage {
        fn default() -> Self {
            Self {
                root_overlay: Default::default(),
                scene: Default::default(),
                foreground_box: Default::default(),
                top_bar: Default::default(),
                collapse_button: Default::default(),
                fullscreen_button: Default::default(),
                offset_rail: Default::default(),
                offset_button: Default::default(),
                offset_popover: Default::default(),
                offset_value_label: Default::default(),
                offset_unit_label: Default::default(),
                offset_minus_btn: Default::default(),
                offset_reset_btn: Default::default(),
                offset_plus_btn: Default::default(),
                offset_entry: Default::default(),
                offset_advance_btn: Default::default(),
                offset_delay_btn: Default::default(),
                temporary_offset_ms: Cell::default(),
                device_offset_ms: Cell::default(),
                translations_toggle: Default::default(),
                lyrics_visibility_toggle: Default::default(),
                drawer_toggle_button: Default::default(),
                body_box: Default::default(),
                left_column: Default::default(),
                left_width_guide: Default::default(),
                left_clamp: Default::default(),
                left_inner_box: Default::default(),
                meta_header_box: Default::default(),
                bottom_tools: Default::default(),
                center_controls: Default::default(),
                live_label: Default::default(),
                seek_section_box: Default::default(),
                playback_icons: Default::default(),
                transport_row: Default::default(),
                controls_reveal_box: Default::default(),
                cover_frame: Default::default(),
                meta_text_box: Default::default(),
                title_badge_row: Default::default(),
                title_label: Default::default(),
                secondary_meta_box: Default::default(),
                badge_row: Default::default(),
                quality_badge_button: Default::default(),
                quality_icon: Default::default(),
                quality_label_stack: Default::default(),
                quality_label_a: Default::default(),
                quality_label_b: Default::default(),
                artist_row: Default::default(),
                artist_icon: Default::default(),
                subtitle_label: Default::default(),
                album_row: Default::default(),
                album_icon: Default::default(),
                album_label: Default::default(),
                seek_scale: Default::default(),
                seek_adjustment: Default::default(),
                position_label: Default::default(),
                duration_label: Default::default(),
                shuffle_button: Default::default(),
                prev_button: Default::default(),
                play_pause_button: Default::default(),
                next_button: Default::default(),
                repeat_button: Default::default(),
                favorite_button: Default::default(),
                favorite_icon: Default::default(),
                volume_menu_button: Default::default(),
                volume_popover: Default::default(),
                volume_box: Default::default(),
                mute_button: Default::default(),
                volume_scale: Default::default(),
                volume_adjustment: Default::default(),
                volume_percent_label: Default::default(),
                track_more_button: Default::default(),
                track_more_popover: Default::default(),
                menu_add_to_library_btn: Default::default(),
                menu_add_to_library_icon: Default::default(),
                menu_add_to_library_label: Default::default(),
                menu_add_to_playlist_btn: Default::default(),
                menu_sep_library: Default::default(),
                menu_copy_link_btn: Default::default(),
                menu_track_info_btn: Default::default(),
                menu_create_station_btn: Default::default(),
                menu_sleep_timer_btn: Default::default(),
                menu_sep_taste: Default::default(),
                menu_favorite_btn: Default::default(),
                menu_favorite_icon: Default::default(),
                menu_favorite_label: Default::default(),
                menu_suggest_less_btn: Default::default(),
                menu_suggest_less_label: Default::default(),
                lyrics_slot: Default::default(),
                fluid_bg: OnceCell::new(),
                action_tx: RefCell::new(None),
                suppress_signals: Cell::new(false),
                seek_controller: SeekScaleController::new(),
                current_track_id: RefCell::new(None),
                controls: Cell::new(PlaybackControlState::default()),
                track_favorite: Cell::new(false),
                track_disliked: Cell::new(false),
                track_library_id: RefCell::new(None),
                menu_capabilities: Cell::new(TrackMenuCapabilities::none()),
                quality_label_slot_a: Cell::new(true),
                last_quality_text: RefCell::new("Audio".to_string()),
                track_quality_state: RefCell::new(None),
                decoded_source: RefCell::new(None),
                resolved_tier: Cell::new(None),
                last_badge_details: RefCell::new(None),
                last_nonzero_volume: Cell::new(1.0),
                narrow: Cell::new(false),
                user_wants_lyrics: Cell::new(true),
                lyrics_track_id: RefCell::default(),
                track_inactive: Cell::new(true),
                hidden_cursor: OnceCell::new(),
                cursor_hidden: Cell::new(false),
                poster_anim: RefCell::new(None),
                track_fade_anim: RefCell::new(None),
                last_cover_side: Cell::new(0),
                last_left_col_w: Cell::new(0),
                last_wide_height: Cell::new(0),
                last_seek_bar_w: Cell::new(0),
                last_alloc_size: Cell::new((0, 0)),
                known_size: Cell::new((0, 0)),
                pending_layout_sync: Cell::new(false),
                reveal_state: RefCell::new(ControlsRevealState::default()),
                idle_hide_source: RefCell::new(None),
                idle_deadline: Cell::new(Instant::now()),
                last_pointer_xy: Cell::new(None),
                clock_reader: RefCell::new(None),
                clock_sampler: RefCell::new(SmoothClockSampler::new()),
                is_playing: Cell::new(false),
                duration_ms: Cell::new(0),
                has_valid_clock_sample: Cell::new(false),
                seek_tick_id: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperLyricsPage {
        const NAME: &'static str = "HesperLyricsPage";
        type Type = super::HesperLyricsPage;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            HesperArtworkFrame::ensure_type();
            crate::quality_badge_layout::HesperBadgeLabelSlot::ensure_type();
            HesperTitleMarquee::ensure_type();
            HesperLyricsBody::ensure_type();
            HesperLyricsScene::ensure_type();
            HesperControlsBox::ensure_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for HesperLyricsPage {
        fn constructed(&self) {
            self.parent_constructed();
            crate::quality_badge_layout::install(&self.quality_badge_button);
            for row in [&*self.artist_row, &*self.album_row] {
                row.set_layout_manager(Some(glib::Object::new::<MetaRowLayout>()));
            }
            let body = self.body_box.imp();
            body.cover.set(Some(&*self.cover_frame));
            body.metadata.set(Some(&*self.meta_text_box));
            for (slot, widget) in body.metadata_children.iter().zip([
                self.title_badge_row.upcast_ref::<gtk::Widget>(),
                self.badge_row.upcast_ref(),
                self.subtitle_label.upcast_ref(),
                self.album_label.upcast_ref(),
            ]) {
                slot.set(Some(widget));
            }
            let fluid_bg = FluidBackgroundView::new();
            self.scene.imp().page.set(Some(&*self.obj()));
            fluid_bg.insert_before(&*self.scene, Some(&*self.foreground_box));
            let _ = self.fluid_bg.set(fluid_bg);

            self.cover_frame.set_responsive_size(120, 400);
            self.cover_frame.add_css_class("is-paused");
            self.obj().apply_menu_capabilities();
            self.obj().sync_track_rating_visuals();
            self.obj().apply_lyrics_layout_mode();
            self.obj().wire_signals();
        }

        fn dispose(&self) {
            self.obj().cancel_poster_animation();
            self.obj().cancel_track_fade_animation();
            self.cursor_hidden.set(false);
            self.obj().set_cursor(None::<&gdk::Cursor>);
            if let Some(id) = self.seek_tick_id.borrow_mut().take() {
                id.remove();
            }
            if let Some(src) = self.idle_hide_source.borrow_mut().take() {
                src.remove();
            }
            self.seek_controller.cancel_pending_timer();
            self.dispose_template();
        }
    }

    impl WidgetImpl for HesperLyricsPage {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            self.root_overlay.request_mode()
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            self.root_overlay.measure(orientation, for_size)
        }

        fn map(&self) {
            self.parent_map();
            self.clock_sampler.borrow_mut().reset();
            self.has_valid_clock_sample.set(false);
            let page = self.obj();
            let action = self.reveal_state.borrow_mut().on_page_mapped();
            page.apply_reveal_timer_action(action);
            page.sync_seek_tick_state();
        }

        fn unmap(&self) {
            if let Some(id) = self.seek_tick_id.borrow_mut().take() {
                id.remove();
            }
            if let Some(src) = self.idle_hide_source.borrow_mut().take() {
                src.remove();
            }
            let page = self.obj();
            page.apply_lyrics_layout_mode();
            self.body_box.imp().last_frame.take();
            page.cancel_track_fade_animation();
            self.cursor_hidden.set(false);
            page.set_cursor(None::<&gdk::Cursor>);
            self.clock_sampler.borrow_mut().reset();
            self.has_valid_clock_sample.set(false);
            self.parent_unmap();
            self.last_pointer_xy.set(None);
            page.sync_offset_rail();
            let mut state = self.reveal_state.borrow_mut();
            state.pointer_in_controls = false;
            state.dragging_seek = false;
            state.dragging_volume = false;
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            let lyrics = self.lyrics_slot.first_child().and_downcast::<LyricsView>();
            if let Some(lyrics) = &lyrics {
                let lyric_column_width = if self.narrow.get() {
                    width
                } else {
                    width - compute_fullscreen_layout_metrics(width, height).left_column_width
                };
                lyrics.set_fullscreen_size(lyric_column_width.max(1), height);
            }
            self.root_overlay.allocate(width, height, baseline, None);
            // Keep the reading inset inside the scroll range. Measure after allocation
            // so the cover size, metadata height and paused scale are all accounted for.
            if self.lyrics_slot.is_visible()
                && let Some(lyrics) = lyrics
            {
                let top = if self.narrow.get() {
                    0.0
                } else {
                    self.cover_frame
                        .compute_bounds(&lyrics)
                        .map_or(0.0, |rect| f64::from(rect.y().max(0.0)))
                };
                lyrics.set_unsynced_top_padding(top);
            }
            if self.last_alloc_size.get() != (width, height)
                || self.known_size.get() != (width, height)
            {
                self.last_alloc_size.set((width, height));
                self.known_size.set((width, height));
                if !self.pending_layout_sync.replace(true) {
                    let page_weak = self.obj().downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(page) = page_weak.upgrade() {
                            let imp = page.imp();
                            imp.pending_layout_sync.set(false);
                            let (w, h) = imp.last_alloc_size.get();
                            page.sync_layout_for_size(w, h);
                        }
                    });
                }
            }
        }
    }
}

glib::wrapper! {
    /// 全屏沉浸歌词页（宽度 `< 880px` 时将紧凑曲目头放在歌词上方）。
    pub struct HesperLyricsPage(ObjectSubclass<imp::HesperLyricsPage>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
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

    /// 展开歌词页前同步预热左栏封面尺寸，避免切页动画第 2 帧二次重排跳变。
    pub fn prepare_for_window_size(&self, width: i32, height: i32) {
        if width > 0 && height > 0 {
            self.sync_layout_for_size(width, height);
        }
    }

    fn effective_viewport_size(&self) -> (i32, i32) {
        let (kw, kh) = self.imp().known_size.get();
        if kw > 0 && kh > 0 {
            return (kw, kh);
        }
        (1280, 800)
    }

    /// 实时响应窗口尺寸变化（Hyprland 宽屏 ↔ 半屏切换）并刷新双栏/单栏及居中海报布局。
    pub fn sync_layout_for_size(&self, width: i32, height: i32) {
        if width <= 0 || height <= 0 {
            return;
        }
        let imp = self.imp();
        imp.known_size.set((width, height));
        let should_narrow = width < NARROW_LYRICS_WIDTH;
        if imp.narrow.get() != should_narrow {
            imp.narrow.set(should_narrow);
            self.apply_lyrics_layout_mode();
        } else if !should_narrow {
            let metrics = compute_fullscreen_layout_metrics(width, height);
            let cover_side = if self.is_poster_mode() {
                compute_poster_cover_side(width, height)
            } else {
                metrics.cover_side
            };
            if imp.last_cover_side.get() != cover_side
                || imp.last_left_col_w.get() != metrics.left_column_width
                || imp.last_wide_height.get() != height
                || imp.last_seek_bar_w.get() != metrics.seek_bar_width
            {
                self.apply_lyrics_layout_mode();
            }
        } else {
            self.apply_narrow_controls_layout(width);
            if self.is_poster_mode()
                && compute_poster_cover_side(width, height) != imp.last_cover_side.get()
            {
                self.apply_lyrics_layout_mode();
            }
        }
    }

    fn set_tool_side(&self, side: i32) {
        let imp = self.imp();
        for button in [
            imp.translations_toggle.upcast_ref::<gtk::Widget>(),
            imp.lyrics_visibility_toggle.upcast_ref(),
            imp.volume_menu_button.upcast_ref(),
        ] {
            button.set_size_request(side, side);
        }
    }

    fn apply_narrow_controls_layout(&self, viewport_width: i32) {
        let imp = self.imp();
        // Keep the outside button and the centered transport fixed. The other
        // three targets compact before they could collide in a 500px tile.
        let side = if viewport_width < 580 { 30 } else { 36 };
        self.set_tool_side(side);
        let gap = ((viewport_width - 500) / 10).clamp(0, 8);
        imp.bottom_tools.set_spacing(gap);
        let tools = 24 + 36 + 3 * (side + gap);
        let available = viewport_width - 2 * tools - TRANSPORT_BUTTONS_WIDTH;
        imp.transport_row
            .set_spacing(((available - 8) / 4).clamp(2, 14));
        let width = (viewport_width / 4 * 2 - 80).clamp(170, 360);
        imp.last_seek_bar_w.set(width);
        imp.seek_scale.set_width_request(width);
        // If the time labels reach under the tools, drop the seek row 2px
        // to keep its hit area clear of the 36px buttons.
        let (_, seek_width, _, _) = imp
            .seek_section_box
            .measure(gtk::Orientation::Horizontal, -1);
        let under_tools = seek_width > viewport_width - 2 * tools;
        imp.center_controls
            .set_spacing(if under_tools { 8 } else { 4 });
    }

    fn apply_wide_metrics_with_cover(&self, metrics: FullscreenLayoutMetrics, cover_side: i32) {
        let imp = self.imp();
        let poster_mode = self.is_poster_mode();
        imp.last_cover_side.set(cover_side);
        imp.last_left_col_w.set(metrics.left_column_width);
        imp.last_seek_bar_w.set(metrics.seek_bar_width);
        if poster_mode {
            imp.body_box.set_spacing(0);
            imp.left_width_guide.set_content_width(0);
        } else {
            imp.body_box.set_spacing(metrics.column_gap);
            imp.left_width_guide
                .set_content_width(metrics.left_column_width);
        }
        imp.left_clamp.set_maximum_size(cover_side);
        imp.cover_frame.set_responsive_size(120, cover_side);
        imp.left_inner_box.set_size_request(cover_side, -1);
        self.set_tool_side(36);
        imp.bottom_tools.set_spacing(8);
        imp.center_controls.set_spacing(4);
        imp.transport_row.set_spacing(14);
        imp.seek_scale.set_width_request(metrics.seek_bar_width);
    }

    /// 注入无锁 PipeWire 音频时钟接口，驱动全屏进度条按 VSync 帧级平滑推进。
    pub fn set_clock_reader(&self, reader: Arc<dyn AudioClockReader>) {
        *self.imp().clock_reader.borrow_mut() = Some(reader);
        self.imp().clock_sampler.borrow_mut().reset();
        self.imp().has_valid_clock_sample.set(false);
        self.sync_seek_tick_state();
    }

    /// 将 [`LyricsView`] 挂载进歌词区，并绑定外层共享 `FluidBackgroundView` 以启用 `plus-lighter` 融合。
    pub fn mount_lyrics_view(&self, lv: &LyricsView) {
        if let Some(bg) = self.imp().fluid_bg.get() {
            lv.bind_shared_background(bg);
            lv.set_external_blend_mode(true);
            self.imp().body_box.imp().suppress_lyrics_draw.set(true);
        } else {
            lv.set_render_background(false);
        }
        lv.set_immersive_style(true);
        lv.set_narrow_fullscreen_layout(self.is_narrow());
        self.imp().lyrics_slot.append(lv);
        self.apply_offset();
    }

    pub(crate) fn set_long_title_scroll(&self, enabled: bool) {
        self.imp().title_badge_row.set_scroll_enabled(enabled);
    }

    #[cfg(test)]
    pub(crate) fn long_title_scroll(&self) -> bool {
        self.imp().title_badge_row.is_scroll_enabled()
    }

    pub fn set_action_sender(&self, tx: async_channel::Sender<UiAction>) {
        *self.imp().action_tx.borrow_mut() = Some(tx);
    }

    fn emit_action(&self, action: UiAction) {
        if let Some(tx) = self.imp().action_tx.borrow().as_ref() {
            let _ = tx.try_send(action);
        }
    }

    pub(crate) fn current_track_id(&self) -> Option<String> {
        self.imp().current_track_id.borrow().clone()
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
        imp.lyrics_visibility_toggle.connect_toggled(move |btn| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                if btn.is_sensitive() {
                    page.set_user_lyrics_visible(btn.is_active());
                } else {
                    page.sync_lyrics_visibility_toggle();
                }
            }
        });

        let page_weak = self.downgrade();
        imp.drawer_toggle_button.connect_toggled(move |btn| {
            if let Some(page) = page_weak.upgrade() {
                let action = page
                    .imp()
                    .reveal_state
                    .borrow_mut()
                    .set_drawer_open(btn.is_active());
                page.apply_reveal_timer_action(action);
                if !page.imp().suppress_signals.get() {
                    page.emit_action(UiAction::ToggleQueueDrawer(btn.is_active()));
                }
            }
        });

        self.wire_offset_controls();
        let page_weak = self.downgrade();
        imp.translations_toggle.connect_toggled(move |button| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetLyricsShowTranslations(button.is_active()));
            }
        });

        // 底部居中 5 键官方对称播控：🔀 — ⏮ — ⏸ — ⏭ — 🔁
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

        // 第 4 行右端：⭐ 喜爱/取消喜爱按钮
        let page_weak = self.downgrade();
        imp.favorite_button.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.toggle_favorite_action();
            }
        });

        // 第 3 行：进度条防抖控制器（拖动期间仅预览，松手或键盘防抖收敛后发一次 SeekMs）
        let page_weak_sup = self.downgrade();
        let page_weak_commit = self.downgrade();
        imp.seek_controller.attach(
            &imp.seek_scale,
            &imp.position_label,
            move || {
                page_weak_sup
                    .upgrade()
                    .is_some_and(|page| page.imp().suppress_signals.get())
            },
            move |target_ms| {
                if let Some(page) = page_weak_commit.upgrade() {
                    page.emit_action(UiAction::SeekMs(target_ms));
                }
            },
        );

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

        let wire_volume_scroll = |widget: &gtk::Widget| {
            let scroll_ctrl =
                gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
            let page_weak = self.downgrade();
            scroll_ctrl.connect_scroll(move |_, _dx, dy| {
                let Some(page) = page_weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if !page.imp().volume_scale.is_sensitive() {
                    return glib::Propagation::Stop;
                }
                let current = page.imp().volume_adjustment.value();
                let next = (current - dy * 0.05).clamp(0.0, 1.0);
                page.imp().volume_adjustment.set_value(next);
                glib::Propagation::Stop
            });
            widget.add_controller(scroll_ctrl);
        };
        wire_volume_scroll(imp.volume_box.upcast_ref());
        wire_volume_scroll(imp.volume_menu_button.upcast_ref());

        // 第 5 行右端 `⋮` 更多菜单项事件绑定
        let wire_track_menu_btn = |btn: &gtk::Button, build_action: fn(String) -> UiAction| {
            let page_weak = self.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(page) = page_weak.upgrade() {
                    page.imp().track_more_popover.popdown();
                    if let Some(track_id) = page.current_track_id() {
                        page.emit_action(build_action(track_id));
                    }
                }
            });
        };

        let page_weak = self.downgrade();
        imp.menu_add_to_library_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.imp().track_more_popover.popdown();
                if let Some(track_id) = page.current_track_id() {
                    let action = match page.imp().track_library_id.borrow().clone() {
                        Some(library_id) => UiAction::RemoveTrackFromLibrary {
                            track_id,
                            library_id,
                        },
                        None => UiAction::AddTrackToLibrary { track_id },
                    };
                    page.emit_action(action);
                }
            }
        });
        wire_track_menu_btn(&imp.menu_add_to_playlist_btn, |track_id| {
            UiAction::AddTrackToPlaylist { track_id }
        });
        wire_track_menu_btn(&imp.menu_copy_link_btn, |track_id| {
            UiAction::CopyTrackLink { track_id }
        });
        wire_track_menu_btn(&imp.menu_track_info_btn, |track_id| {
            UiAction::OpenTrackInfo { track_id }
        });
        wire_track_menu_btn(&imp.menu_create_station_btn, |track_id| {
            UiAction::CreateTrackStation { track_id }
        });

        let page_weak = self.downgrade();
        imp.menu_sleep_timer_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.imp().track_more_popover.popdown();
                page.emit_action(UiAction::OpenSleepTimer);
            }
        });

        let page_weak = self.downgrade();
        imp.menu_favorite_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.imp().track_more_popover.popdown();
                page.toggle_favorite_action();
            }
        });

        let page_weak = self.downgrade();
        imp.menu_suggest_less_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.imp().track_more_popover.popdown();
                page.toggle_disliked_action();
            }
        });

        // 鼠标移动/悬停显隐与拖动/弹出菜单保持控制区可见（200ms 仅透明度过渡）
        let page_weak_drag = self.downgrade();
        imp.seek_controller
            .set_drag_state_callback(move |dragging| {
                if let Some(page) = page_weak_drag.upgrade() {
                    let action = page
                        .imp()
                        .reveal_state
                        .borrow_mut()
                        .set_dragging_seek(dragging);
                    page.apply_reveal_timer_action(action);
                }
            });

        let vol_legacy = gtk::EventControllerLegacy::new();
        vol_legacy.set_propagation_phase(gtk::PropagationPhase::Capture);
        let page_weak_vol = self.downgrade();
        vol_legacy.connect_event(move |_, ev| {
            if let Some(page) = page_weak_vol.upgrade() {
                match ev.event_type() {
                    gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                        let action = page
                            .imp()
                            .reveal_state
                            .borrow_mut()
                            .set_dragging_volume(true);
                        page.apply_reveal_timer_action(action);
                    }
                    gdk::EventType::ButtonRelease
                    | gdk::EventType::TouchEnd
                    | gdk::EventType::TouchCancel
                    | gdk::EventType::GrabBroken => {
                        let action = page
                            .imp()
                            .reveal_state
                            .borrow_mut()
                            .set_dragging_volume(false);
                        page.apply_reveal_timer_action(action);
                    }
                    _ => {}
                }
            }
            glib::Propagation::Proceed
        });
        imp.volume_scale.add_controller(vol_legacy);

        for popover in [
            &*imp.track_more_popover,
            &*imp.offset_popover,
            &*imp.volume_popover,
        ] {
            let weak = self.downgrade();
            popover.connect_visible_notify(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.sync_any_popover_open();
                }
            });
        }
        // The quality popover moves between the player bar and this page.
        let page_weak_quality = self.downgrade();
        imp.quality_badge_button.connect_active_notify(move |_| {
            if let Some(page) = page_weak_quality.upgrade() {
                page.sync_any_popover_open();
            }
        });

        let motion_ctrl = gtk::EventControllerMotion::new();
        motion_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        let page_weak = self.downgrade();
        let on_motion = move |_: &gtk::EventControllerMotion, x, y| {
            let Some(page) = page_weak.upgrade() else {
                return;
            };
            let imp = page.imp();
            // GTK can re-pick the same point when a widget changes under the pointer.
            if imp.last_pointer_xy.replace(Some((x, y))) == Some((x, y)) {
                return;
            }
            page.sync_offset_rail();
            let in_controls = page.point_in_controls_box(x, y);
            if in_controls
                && let Some(lv) = imp.lyrics_slot.first_child().and_downcast::<LyricsView>()
            {
                lv.clear_pointer_hover();
            }
            let action = imp.reveal_state.borrow_mut().on_pointer_motion(in_controls);
            page.apply_reveal_timer_action(action);
        };
        motion_ctrl.connect_enter(on_motion.clone());
        motion_ctrl.connect_motion(on_motion);
        let page_weak_leave = self.downgrade();
        motion_ctrl.connect_leave(move |_| {
            if let Some(page) = page_weak_leave.upgrade() {
                page.imp().last_pointer_xy.set(None);
                page.sync_offset_rail();
                if let Some(lv) = page
                    .imp()
                    .lyrics_slot
                    .first_child()
                    .and_downcast::<LyricsView>()
                {
                    lv.clear_pointer_hover();
                }
                let action = page.imp().reveal_state.borrow_mut().on_pointer_leave();
                page.apply_reveal_timer_action(action);
            }
        });
        imp.root_overlay.add_controller(motion_ctrl);
    }

    // Capture motion on the overlay so a hidden, non-targetable rail can wake up
    // without intercepting lyric clicks. The popover owns the pointer when open.
    fn sync_offset_rail(&self) {
        let imp = self.imp();
        let show = imp.offset_popover.is_visible()
            || imp.last_pointer_xy.get().is_some_and(|(x, y)| {
                imp.offset_rail.is_visible()
                    && self.widget_contains_overlay_point(&*imp.offset_rail, x, y)
            });
        if imp.offset_rail.can_target() == show {
            return;
        }
        imp.offset_rail.set_can_target(show);
        imp.offset_rail.set_sensitive(show);
        if show {
            imp.offset_rail.remove_css_class("is-immersive-hidden");
        } else {
            imp.offset_rail.add_css_class("is-immersive-hidden");
        }
    }

    fn sync_any_popover_open(&self) {
        let imp = self.imp();
        let open = imp.track_more_popover.is_visible()
            || imp.offset_popover.is_visible()
            || imp.volume_popover.is_visible()
            || imp.quality_badge_button.is_active();
        // A popdown can cancel a drag before the scale receives its release.
        if !imp.volume_popover.is_visible() {
            imp.reveal_state.borrow_mut().dragging_volume = false;
        }
        let action = imp.reveal_state.borrow_mut().set_popover_open(open);
        self.apply_reveal_timer_action(action);
    }

    fn widget_contains_overlay_point(
        &self,
        target: &impl IsA<gtk::Widget>,
        overlay_x: f64,
        overlay_y: f64,
    ) -> bool {
        let Some(pt) = self.imp().root_overlay.compute_point(
            target,
            &graphene::Point::new(overlay_x as f32, overlay_y as f32),
        ) else {
            return false;
        };
        // Include hidden controls for wake-up motion, but leave transparent
        // gaps to the lyric hover handler just as GTK does for clicks.
        target
            .pick(
                f64::from(pt.x()),
                f64::from(pt.y()),
                gtk::PickFlags::NON_TARGETABLE | gtk::PickFlags::INSENSITIVE,
            )
            .is_some()
    }

    fn point_in_controls_box(&self, overlay_x: f64, overlay_y: f64) -> bool {
        let imp = self.imp();
        self.widget_contains_overlay_point(&*imp.controls_reveal_box, overlay_x, overlay_y)
            || self.widget_contains_overlay_point(&*imp.offset_rail, overlay_x, overlay_y)
            || self.widget_contains_overlay_point(&*imp.top_bar, overlay_x, overlay_y)
            || self.widget_contains_overlay_point(&*imp.quality_badge_button, overlay_x, overlay_y)
    }

    pub(crate) fn apply_controls_reveal_visuals(&self) {
        let imp = self.imp();
        let revealed = imp.reveal_state.borrow().is_revealed();
        for target in [
            imp.controls_reveal_box.upcast_ref::<gtk::Widget>(),
            imp.top_bar.upcast_ref::<gtk::Widget>(),
        ] {
            if revealed {
                target.remove_css_class("is-immersive-hidden");
                target.set_can_target(true);
            } else {
                target.add_css_class("is-immersive-hidden");
                target.set_can_target(false);
            }
        }
        if revealed {
            if imp.cursor_hidden.get() {
                imp.cursor_hidden.set(false);
                self.set_cursor(None::<&gdk::Cursor>);
            }
        } else if !imp.cursor_hidden.get() {
            imp.cursor_hidden.set(true);
            let cursor = imp
                .hidden_cursor
                .get_or_init(|| gdk::Cursor::from_name("none", None));
            self.set_cursor(cursor.as_ref());
        }
    }

    fn apply_reveal_timer_action(&self, action: RevealTimerAction) {
        if action == RevealTimerAction::Keep {
            return;
        }
        let imp = self.imp();
        if !imp.top_bar.can_target() {
            self.apply_controls_reveal_visuals();
        }
        if let RevealTimerAction::Arm(delay_ms) = action
            && self.is_mapped()
        {
            // Rapid motion only extends the deadline. Keep a single wake-up source.
            let delay = Duration::from_millis(delay_ms);
            imp.idle_deadline.set(Instant::now() + delay);
            if imp.idle_hide_source.borrow().is_none() {
                self.schedule_idle_check(delay);
            }
        } else if let Some(src) = imp.idle_hide_source.borrow_mut().take() {
            src.remove();
        }
    }

    fn schedule_idle_check(&self, delay: Duration) {
        let page_weak = self.downgrade();
        let source = glib::timeout_add_local_once(delay, move || {
            let Some(page) = page_weak.upgrade() else {
                return;
            };
            let imp = page.imp();
            imp.idle_hide_source.borrow_mut().take();
            if let Some(remaining) = imp
                .idle_deadline
                .get()
                .checked_duration_since(Instant::now())
            {
                // GLib timeouts have millisecond resolution.
                page.schedule_idle_check(remaining.max(Duration::from_millis(1)));
            } else if imp.reveal_state.borrow_mut().on_idle_timeout() {
                page.apply_controls_reveal_visuals();
            }
        });
        *self.imp().idle_hide_source.borrow_mut() = Some(source);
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

    fn toggle_favorite_action(&self) {
        let Some(track_id) = self.current_track_id() else {
            return;
        };
        let next = !self.is_track_favorite();
        self.set_track_favorite(next);
        self.emit_action(UiAction::SetTrackFavorite {
            track_id,
            favorite: next,
        });
    }

    fn toggle_disliked_action(&self) {
        let Some(track_id) = self.current_track_id() else {
            return;
        };
        let next = !self.is_track_disliked();
        self.set_track_disliked(next);
        self.emit_action(UiAction::SetTrackDisliked {
            track_id,
            disliked: next,
        });
    }

    fn update_volume_visuals(&self, volume: f32, locked: bool) {
        let imp = self.imp();
        let pct = (volume.clamp(0.0, 1.0) * 100.0).round() as u32;
        imp.volume_percent_label.set_label(&format!("{pct}%"));
        if locked {
            imp.mute_button.set_icon_name("audio-volume-high-symbolic");
            imp.volume_menu_button
                .set_icon_name("audio-volume-high-symbolic");
            imp.mute_button
                .set_tooltip_text(Some("Volume locked at 100% (Strict Bit-Perfect)"));
            imp.volume_menu_button
                .set_tooltip_text(Some("Volume locked at 100% (Strict Bit-Perfect)"));
        } else {
            let icon = volume_icon_name(volume);
            imp.mute_button.set_icon_name(icon);
            imp.volume_menu_button.set_icon_name(icon);
            imp.mute_button
                .set_tooltip_text(Some(&format!("Volume {pct}% (click to mute)")));
            imp.volume_menu_button.set_tooltip_text(Some(&format!(
                "Volume {pct}% (click for slider, scroll to adjust)"
            )));
        }
    }

    fn sync_track_rating_visuals(&self) {
        let imp = self.imp();
        let has_track = imp
            .current_track_id
            .borrow()
            .as_deref()
            .is_some_and(|id| !am_core::is_live_track_id(id));
        let fav = imp.track_favorite.get();
        let disliked = imp.track_disliked.get();
        let in_library = imp.track_library_id.borrow().is_some();

        imp.menu_add_to_library_icon
            .set_icon_name(Some(if in_library {
                "user-trash-symbolic"
            } else {
                "list-add-symbolic"
            }));
        imp.menu_add_to_library_label.set_label(if in_library {
            am_core::tr("Remove from Library")
        } else {
            am_core::tr("Add to Library")
        });

        imp.favorite_button.set_sensitive(has_track);
        imp.favorite_icon.set_icon_name(Some(if fav {
            STAR_FILLED_BADGE_ICON
        } else {
            STAR_OUTLINE_ICON
        }));
        imp.favorite_button.set_tooltip_text(Some(if fav {
            "Remove from Favorites"
        } else {
            "Favorite Track"
        }));
        if fav {
            imp.favorite_button.add_css_class("is-favorited");
        } else {
            imp.favorite_button.remove_css_class("is-favorited");
        }

        imp.menu_favorite_icon.set_icon_name(Some(if fav {
            STAR_FILLED_BADGE_ICON
        } else {
            STAR_OUTLINE_ICON
        }));
        imp.menu_favorite_label.set_label(if fav {
            am_core::tr("Undo Favorite")
        } else {
            am_core::tr("Favorite")
        });
        if fav {
            imp.menu_favorite_btn
                .add_css_class("hesper-menu-item-active");
        } else {
            imp.menu_favorite_btn
                .remove_css_class("hesper-menu-item-active");
        }

        imp.menu_suggest_less_label.set_label(if disliked {
            am_core::tr("Undo Suggest Less")
        } else {
            am_core::tr("Suggest Less")
        });
        if disliked {
            imp.menu_suggest_less_btn
                .add_css_class("hesper-menu-item-active");
        } else {
            imp.menu_suggest_less_btn
                .remove_css_class("hesper-menu-item-active");
        }

        for btn in [
            &*imp.menu_add_to_library_btn,
            &*imp.menu_add_to_playlist_btn,
            &*imp.menu_copy_link_btn,
            &*imp.menu_track_info_btn,
            &*imp.menu_create_station_btn,
            &*imp.menu_favorite_btn,
            &*imp.menu_suggest_less_btn,
        ] {
            btn.set_sensitive(has_track);
        }
        self.apply_menu_capabilities();
    }

    fn apply_menu_capabilities(&self) {
        let imp = self.imp();
        let mut caps = imp.menu_capabilities.get();
        let track_id = imp.current_track_id.borrow();
        if track_id.as_deref().is_some_and(am_core::is_live_track_id) {
            caps = TrackMenuCapabilities {
                sleep_timer: caps.sleep_timer,
                ..TrackMenuCapabilities::none()
            };
        }
        let is_nonpublic_library_track = track_id.as_deref().is_some_and(|id| id.starts_with("i."));

        let show_library_group = caps.add_to_library || caps.add_to_playlist;
        let show_copy_link = caps.copy_link && !is_nonpublic_library_track;
        let show_create_station = caps.create_station && !is_nonpublic_library_track;
        let show_middle_group =
            show_copy_link || caps.track_info || show_create_station || caps.sleep_timer;
        let show_taste_group = caps.favorite || caps.suggest_less;

        imp.menu_add_to_library_btn.set_visible(caps.add_to_library);
        imp.menu_add_to_playlist_btn
            .set_visible(caps.add_to_playlist);
        imp.menu_sep_library.set_visible(false);
        imp.menu_copy_link_btn.set_visible(show_copy_link);
        imp.menu_track_info_btn.set_visible(caps.track_info);
        imp.menu_create_station_btn.set_visible(show_create_station);
        imp.menu_sleep_timer_btn.set_visible(caps.sleep_timer);
        imp.menu_sep_taste.set_visible(false);
        imp.menu_favorite_btn.set_visible(caps.favorite);
        imp.menu_suggest_less_btn.set_visible(caps.suggest_less);

        let any_enabled = show_library_group || show_middle_group || show_taste_group;
        imp.track_more_button.set_visible(any_enabled);
        if !any_enabled {
            imp.track_more_popover.popdown();
        }
    }

    fn update_quality_badge_text_smooth(&self, next_text: &str) {
        let imp = self.imp();
        let mut last = imp.last_quality_text.borrow_mut();
        if last.as_str() == next_text {
            return;
        }
        *last = next_text.to_string();
        drop(last);

        let showing_a = imp.quality_label_slot_a.get();
        if showing_a {
            imp.quality_label_b.set_label(next_text);
            imp.quality_label_stack.set_visible_child_name("b");
            imp.quality_label_slot_a.set(false);
        } else {
            imp.quality_label_a.set_label(next_text);
            imp.quality_label_stack.set_visible_child_name("a");
            imp.quality_label_slot_a.set(true);
        }
        imp.quality_label_stack.queue_allocate();
    }

    /// 更新全屏歌词页当前曲目临时音质档位状态，与 `HesperPlayerBar::set_track_quality_state` 保持一致。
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
        self.refresh_quality_badge();
    }

    fn refresh_quality_badge(&self) {
        let imp = self.imp();
        let details = imp
            .last_badge_details
            .borrow()
            .clone()
            .unwrap_or_else(|| describe_badge(&BitPerfectBadge::Inactive));
        let resolved = imp
            .track_quality_state
            .borrow()
            .as_ref()
            .filter(|s| imp.current_track_id.borrow().as_ref() == Some(&s.track_id))
            .and(imp.resolved_tier.get())
            .map(SourceQuality::Tier);
        let decoded = imp.decoded_source.borrow();
        let source = decoded.as_ref().or(resolved.as_ref());
        let label = apply_quality_badge(
            &imp.quality_badge_button,
            &imp.quality_icon,
            source,
            &details,
        );
        self.update_quality_badge_text_smooth(label);
    }

    /// 配置 `⋮` 更多菜单已接通的能力集合（未接通项自动隐藏，绝不展示空壳按钮）。
    pub fn set_track_menu_capabilities(&self, capabilities: TrackMenuCapabilities) {
        self.imp().menu_capabilities.set(capabilities);
        self.apply_menu_capabilities();
    }

    pub fn track_menu_capabilities(&self) -> TrackMenuCapabilities {
        self.imp().menu_capabilities.get()
    }

    /// 重置曲目专属状态，保留用户选择的歌词显示偏好。
    fn reset_for_track(&self, track_id: Option<String>) -> bool {
        let imp = self.imp();
        if *imp.current_track_id.borrow() == track_id {
            return false;
        }
        imp.body_box.imp().clear_lyrics_layers();
        imp.decoded_source.take();
        imp.title_badge_row.restart();
        // Never commit a pending edit on behalf of the next track.
        self.set_temporary_offset_ms(0);
        if imp.offset_popover.is_visible() {
            imp.offset_button.popdown();
        }
        let was_visible = self.effective_lyrics_visible();
        let fallback_library_id = track_id
            .as_deref()
            .filter(|id| id.starts_with("i."))
            .map(str::to_owned);
        *imp.current_track_id.borrow_mut() = track_id;
        *imp.track_library_id.borrow_mut() = fallback_library_id;
        imp.seek_controller.reset();
        imp.clock_sampler.borrow_mut().reset();
        imp.has_valid_clock_sample.set(false);
        imp.track_favorite.set(false);
        imp.track_disliked.set(false);
        self.sync_track_rating_visuals();
        self.sync_lyrics_visibility(was_visible);
        true
    }

    /// 切歌时预设曲目 ID，避免后续快照重置已到达的歌词或评分。
    pub fn set_active_track_id(&self, track_id: Option<&str>) {
        self.reset_for_track(track_id.map(str::to_owned));
    }

    /// 同步当前播放曲目的在库 ID（决定 `⋮` 菜单展示「添加到资料库」或「从资料库中删除」）。
    pub fn set_track_library_id(&self, library_id: Option<&str>) {
        *self.imp().track_library_id.borrow_mut() = library_id.map(str::to_owned);
        self.sync_track_rating_visuals();
    }

    pub fn track_library_id(&self) -> Option<String> {
        self.imp().track_library_id.borrow().clone()
    }

    /// 语言切换后刷新全屏歌词页 `⋮` 菜单的动态标签（收藏/减少推荐/资料库状态）。
    pub fn refresh_dynamic_translations(&self) {
        self.sync_track_rating_visuals();
    }

    /// 同步当前曲目的喜爱态（与第 4 行 ⭐ 按钮及 `⋮` 菜单项双向联动）。
    pub fn set_track_favorite(&self, favorite: bool) {
        let imp = self.imp();
        imp.track_favorite.set(favorite);
        if favorite {
            imp.track_disliked.set(false);
        }
        self.sync_track_rating_visuals();
    }

    pub fn is_track_favorite(&self) -> bool {
        self.imp().track_favorite.get()
    }

    /// 同步当前曲目的「减少推荐」状态（与喜爱态互斥）。
    pub fn set_track_disliked(&self, disliked: bool) {
        let imp = self.imp();
        imp.track_disliked.set(disliked);
        if disliked {
            imp.track_favorite.set(false);
        }
        self.sync_track_rating_visuals();
    }

    pub fn is_track_disliked(&self) -> bool {
        self.imp().track_disliked.get()
    }

    fn cancel_poster_animation(&self) {
        let imp = self.imp();
        // `skip()` emits `done` synchronously.
        imp.body_box.imp().pending_animation.take();
        let anim = imp.poster_anim.borrow_mut().take();
        if let Some(anim) = anim {
            anim.skip();
        }
        imp.body_box.imp().from_frame.take();
        self.set_lyrics_visibility_transition(false);
        imp.body_box.queue_draw();
    }

    fn set_lyrics_visibility_transition(&self, active: bool) {
        if let Some(lyrics) = self
            .imp()
            .lyrics_slot
            .first_child()
            .and_downcast::<LyricsView>()
        {
            lyrics.set_visibility_transition(active);
        }
    }

    fn cancel_track_fade_animation(&self) {
        let imp = self.imp();
        // `skip()` emits `done` synchronously.
        let anim = imp.track_fade_anim.borrow_mut().take();
        if let Some(anim) = anim {
            anim.skip();
        }
        imp.meta_text_box.set_opacity(1.0);
    }

    fn trigger_track_fade_animation(&self) {
        self.cancel_track_fade_animation();
        if !self.is_mapped() {
            return;
        }
        let imp = self.imp();
        imp.meta_text_box.set_opacity(0.55);
        let page_weak = self.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |val| {
            if let Some(page) = page_weak.upgrade() {
                page.imp().meta_text_box.set_opacity(val.clamp(0.0, 1.0));
            }
        });
        let anim = adw::TimedAnimation::new(&*imp.meta_text_box, 0.55, 1.0, 260, target);
        anim.set_easing(adw::Easing::EaseOutCubic);
        let page_done = self.downgrade();
        anim.connect_done(move |anim| {
            let Some(page) = page_done.upgrade() else {
                return;
            };
            let imp = page.imp();
            {
                let mut current = imp.track_fade_anim.borrow_mut();
                if !current.as_ref().is_some_and(|active| active == anim) {
                    return;
                }
                current.take();
            }
            imp.meta_text_box.set_opacity(1.0);
        });
        *imp.track_fade_anim.borrow_mut() = Some(anim.clone());
        anim.play();
    }

    pub fn effective_lyrics_visible(&self) -> bool {
        self.imp().user_wants_lyrics.get() && self.lyrics_available()
    }

    fn lyrics_available(&self) -> bool {
        let imp = self.imp();
        !imp.track_inactive.get()
            && imp
                .lyrics_track_id
                .borrow()
                .as_ref()
                .is_some_and(|id| imp.current_track_id.borrow().as_ref() == Some(id))
    }

    pub fn is_poster_mode(&self) -> bool {
        !self.effective_lyrics_visible()
    }

    pub fn set_user_lyrics_visible(&self, visible: bool) {
        let imp = self.imp();
        let prev_effective = self.effective_lyrics_visible();
        imp.user_wants_lyrics.set(visible);
        self.sync_lyrics_visibility(prev_effective);
    }

    fn sync_translation_availability(&self) {
        let imp = self.imp();
        let enabled = self.effective_lyrics_visible()
            && imp
                .lyrics_slot
                .first_child()
                .and_downcast::<LyricsView>()
                .is_some_and(|view| view.has_translations());
        imp.translations_toggle.set_sensitive(enabled);
    }

    fn sync_lyrics_visibility_toggle(&self) {
        let imp = self.imp();
        let available = self.lyrics_available();
        let visible = self.effective_lyrics_visible();
        self.sync_translation_availability();
        imp.lyrics_visibility_toggle.set_sensitive(available);
        if imp.lyrics_visibility_toggle.is_active() != visible {
            let prev = imp.suppress_signals.replace(true);
            imp.lyrics_visibility_toggle.set_active(visible);
            imp.suppress_signals.set(prev);
        }
        imp.lyrics_visibility_toggle
            .set_tooltip_text(Some(if available {
                "Show / Hide Lyrics"
            } else {
                "No lyrics available for this track"
            }));
    }

    fn sync_lyrics_visibility(&self, was_visible: bool) {
        self.sync_lyrics_visibility_toggle();
        if self.effective_lyrics_visible() != was_visible {
            self.transition_lyrics_visibility();
        }
    }

    pub fn set_has_lyrics(&self, has_lyrics: bool) {
        let track_id = self.current_track_id();
        self.set_lyrics_track_id(if has_lyrics { track_id } else { None });
    }

    /// Cache hits may arrive before the audio worker publishes its first snapshot.
    /// An older snapshot can hide these lyrics, but must not invalidate them.
    pub fn set_lyrics_track_id(&self, track_id: Option<String>) {
        let imp = self.imp();
        if *imp.lyrics_track_id.borrow() == track_id {
            // A localized document can replace the original for the same track.
            self.sync_translation_availability();
            return;
        }
        let was_visible = self.effective_lyrics_visible();
        if imp.lyrics_track_id.borrow().is_some() {
            imp.body_box.imp().clear_lyrics_layers();
        }
        imp.lyrics_track_id.replace(track_id);
        self.sync_lyrics_visibility(was_visible);
    }

    fn transition_lyrics_visibility(&self) {
        let imp = self.imp();
        let body = imp.body_box.imp();
        let from = if self.is_mapped() && self.settings().is_gtk_enable_animations() {
            body.last_frame.borrow().clone()
        } else {
            None
        };
        self.apply_lyrics_layout_mode();
        let Some(from) = from else {
            return;
        };
        self.set_lyrics_visibility_transition(true);
        // Wide Vulkan transitions miss vblank when the animated line blur feeds
        // the additive pass. Keep the normal depth and fade directly
        // over the shared backdrop until the transition has settled.
        body.vulkan_fade.set(
            !self.is_narrow()
                && self
                    .native()
                    .and_then(|native| native.renderer())
                    .is_some_and(|renderer| renderer.type_().name() == "GskVulkanRenderer"),
        );
        body.from_frame.replace(Some(from));
        body.progress.set(0.0);
        imp.body_box.queue_draw();

        let page_weak = self.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(page) = page_weak.upgrade() {
                let body = &page.imp().body_box;
                body.imp().progress.set(value);
                body.queue_draw();
            }
        });
        let anim = adw::SpringAnimation::new(
            self,
            0.0,
            1.0,
            adw::SpringParams::new(0.92, 1.0, 240.0),
            target,
        );
        anim.set_clamp(true);
        let page_weak = self.downgrade();
        anim.connect_done(move |anim| {
            let Some(page) = page_weak.upgrade() else {
                return;
            };
            let imp = page.imp();
            {
                let mut current = imp.poster_anim.borrow_mut();
                if !current.as_ref().is_some_and(|active| active == anim) {
                    return;
                }
                current.take();
            }
            imp.body_box.imp().pending_animation.take();
            imp.body_box.imp().from_frame.take();
            page.set_lyrics_visibility_transition(false);
            imp.body_box.queue_draw();
        });
        *imp.poster_anim.borrow_mut() = Some(anim.clone());
        body.pending_animation.replace(Some(anim));
    }

    fn apply_meta_text_alignment(&self, centered: bool) {
        let imp = self.imp();
        if centered {
            imp.title_label.set_xalign(0.5);
            imp.badge_row.set_halign(gtk::Align::Center);
            imp.artist_row.set_hexpand(false);
            imp.artist_row.set_halign(gtk::Align::Center);
            imp.subtitle_label.set_hexpand(false);
            imp.subtitle_label.set_xalign(0.5);
            imp.album_row.set_hexpand(false);
            imp.album_row.set_halign(gtk::Align::Center);
            imp.album_label.set_hexpand(false);
            imp.album_label.set_xalign(0.5);
        } else {
            imp.title_label.set_xalign(0.0);
            imp.badge_row.set_halign(gtk::Align::Start);
            imp.artist_row.set_hexpand(true);
            imp.artist_row.set_halign(gtk::Align::Fill);
            imp.subtitle_label.set_hexpand(true);
            imp.subtitle_label.set_xalign(0.0);
            imp.album_row.set_hexpand(true);
            imp.album_row.set_halign(gtk::Align::Fill);
            imp.album_label.set_hexpand(true);
            imp.album_label.set_xalign(0.0);
        }
    }

    fn position_wide_content(&self, height: i32, cover: Option<i32>) {
        let imp = self.imp();
        let wide = cover.is_some();
        imp.lyrics_slot
            .set_margin_top(if wide { WIDE_TOP } else { 0 });
        imp.lyrics_slot
            .set_margin_bottom(if wide { WIDE_BOTTOM } else { 0 });
        imp.lyrics_slot
            .set_margin_end(if wide { WIDE_LYRICS_END } else { 0 });
        // PlayerData: gap-[0.5em], my-1 on both sides of the badge row.
        let em = (f64::from(height) * 14.0 / 1080.0).clamp(12.0, 16.0);
        let gap = if wide { (em * 0.5).round() as i32 } else { 6 };
        // PlayerData sizes Lucide icons at 1em of the subtitle font.
        // Both glyphs occupy 22 of the 24 viewBox units vertically.
        let icon_size = (1.2 * em).round() as i32;
        for icon in [&*imp.artist_icon, &*imp.album_icon] {
            icon.set_visible(wide);
            icon.set_pixel_size(icon_size);
        }
        imp.meta_text_box.set_spacing(gap);
        imp.secondary_meta_box.set_spacing(gap);
        imp.badge_row.set_margin_top(if wide { 4 } else { 0 });
        imp.badge_row.set_margin_bottom(if wide { 4 } else { 0 });
        // PlayerData uses a 1em line, 4.8px vertical padding and a 1px
        // border. Reserve the total height so the icon fits inside the padding.
        imp.quality_badge_button.set_height_request(if wide {
            (em + 2.0 * (4.8 + 1.0)).round() as i32
        } else {
            -1
        });
        for (label, factor, leading) in [
            (&*imp.live_label, 1.0, 1.0),
            (&*imp.quality_label_a, 1.0, 1.0),
            (&*imp.quality_label_b, 1.0, 1.0),
            (&*imp.title_label, 2.0, 1.25),
            (&*imp.subtitle_label, 1.2, 1.5),
            (&*imp.album_label, 1.2, 1.5),
        ] {
            if wide {
                let attrs = gtk::pango::AttrList::new();
                let px = em * factor;
                attrs.insert(gtk::pango::AttrSize::new_size_absolute(
                    (px * f64::from(gtk::pango::SCALE)).round() as i32,
                ));
                label.set_attributes(Some(&attrs));
                label.set_height_request((px * leading).round() as i32);
            } else {
                label.set_attributes(None);
                label.set_height_request(-1);
            }
        }

        let top = cover.map_or(0, |side| {
            // Position the square alone. Text, translations and album availability
            // must never move the artwork or the focus of the opposite column.
            // Classic centers in the inset viewport, then lifts by 11vh of the whole window.
            let body_height = f64::from(height - WIDE_TOP - WIDE_BOTTOM);
            let y = f64::from(WIDE_TOP) + body_height * 0.5
                - f64::from(height) * 0.11
                - f64::from(side) * 0.5;
            // Some fonts exceed the nominal line height. Reserve the measured
            // text and controls when a short window cannot fit the 11vh lift.
            let (_, info, _, _) = imp.meta_text_box.measure(gtk::Orientation::Vertical, side);
            let reserve = SHORT_WINDOW_RESERVE.max(COVER_INFO_GAP + info + WIDE_BOTTOM);
            (y.round() as i32).clamp(0, (height - side - reserve).max(0))
        });
        imp.left_column.set_margin_top(top);
    }

    fn apply_lyrics_layout_mode(&self) {
        let imp = self.imp();
        self.cancel_poster_animation();

        let narrow = imp.narrow.get();
        let poster_mode = self.is_poster_mode();
        let compact_header = narrow && !poster_mode;
        let (vw, vh) = self.effective_viewport_size();
        if let Some(lyrics) = imp.lyrics_slot.first_child().and_downcast::<LyricsView>() {
            lyrics.set_narrow_fullscreen_layout(narrow);
        }
        if poster_mode && imp.offset_popover.is_visible() {
            imp.offset_button.popdown();
        }
        let pointer_was_on_rail = imp.offset_rail.can_target();
        imp.offset_rail.set_visible(!poster_mode);
        self.sync_offset_rail();
        // A track change may remove the controls under a stationary pointer.
        if poster_mode && pointer_was_on_rail {
            let action = imp.reveal_state.borrow_mut().on_pointer_leave();
            self.apply_reveal_timer_action(action);
        }
        imp.lyrics_slot.set_visible(!poster_mode);
        imp.lyrics_slot.set_can_target(!poster_mode);
        if poster_mode {
            imp.body_box.add_css_class("is-poster-mode");
            imp.left_column.add_css_class("is-poster-mode");
        } else {
            imp.body_box.remove_css_class("is-poster-mode");
            imp.left_column.remove_css_class("is-poster-mode");
        }
        self.apply_meta_text_alignment(poster_mode);
        imp.album_row
            .set_visible(!compact_header && !imp.album_label.label().is_empty());
        imp.secondary_meta_box
            .reorder_child_after(&*imp.badge_row, compact_header.then_some(&*imp.artist_row));
        imp.cover_frame.set_valign(if compact_header {
            gtk::Align::Start
        } else {
            gtk::Align::Center
        });
        if compact_header {
            self.add_css_class("has-compact-header");
            imp.meta_header_box
                .set_margin_start(NARROW_FULLSCREEN_LYRICS_INSET_PX);
            // Keep a 12px gap before the two top-right controls, even while
            // the track menu is loading or the toolbar is fading.
            imp.meta_header_box.set_margin_end(RIGHT_TOOLS_EXTENT + 12);
            imp.left_clamp.set_tightening_threshold(NARROW_LYRICS_WIDTH);
            imp.meta_header_box
                .add_css_class("hesper-lyrics-compact-header");
        } else {
            self.remove_css_class("has-compact-header");
            imp.meta_header_box.set_margin_start(0);
            imp.meta_header_box.set_margin_end(0);
            imp.left_clamp.set_tightening_threshold(280);
            imp.meta_header_box
                .remove_css_class("hesper-lyrics-compact-header");
        }

        if !narrow {
            let metrics = compute_fullscreen_layout_metrics(vw, vh);
            let target_cover_side = if poster_mode {
                compute_poster_cover_side(vw, vh)
            } else {
                metrics.cover_side
            };
            imp.foreground_box.set_margin_top(0);
            imp.foreground_box.set_margin_bottom(0);
            imp.foreground_box.set_spacing(0);
            imp.body_box.set_orientation(gtk::Orientation::Horizontal);
            imp.last_wide_height.set(vh);
            self.position_wide_content(vh, (!poster_mode).then_some(target_cover_side));
            imp.left_column.set_vexpand(false);
            imp.left_column.set_valign(if poster_mode {
                gtk::Align::Center
            } else {
                gtk::Align::Start
            });
            if poster_mode {
                imp.body_box.set_spacing(0);
                imp.left_width_guide.set_content_width(0);
                imp.left_column.set_hexpand(true);
                imp.left_column.set_halign(gtk::Align::Center);
            } else {
                imp.left_column.set_hexpand(false);
                imp.left_column.set_halign(gtk::Align::Fill);
            }
            imp.left_clamp.set_halign(gtk::Align::Center);
            self.apply_wide_metrics_with_cover(metrics, target_cover_side);
            imp.meta_header_box
                .set_orientation(gtk::Orientation::Vertical);
            imp.meta_header_box.set_halign(gtk::Align::Fill);
            imp.meta_header_box
                .set_spacing(if poster_mode { 20 } else { COVER_INFO_GAP });
            imp.cover_frame
                .remove_css_class("hesper-lyrics-artwork-compact");
            imp.cover_frame.add_css_class("hesper-lyrics-artwork-frame");
        } else {
            self.position_wide_content(vh, None);
            imp.last_left_col_w.set(0);
            imp.last_wide_height.set(0);
            imp.left_width_guide.set_content_width(0);
            imp.left_inner_box.set_size_request(-1, -1);
            self.apply_narrow_controls_layout(vw);
            imp.foreground_box.set_margin_top(if compact_header {
                NARROW_FULLSCREEN_LYRICS_INSET_PX
            } else {
                0
            });
            imp.foreground_box
                .set_margin_bottom(if compact_header { 12 } else { 0 });
            imp.foreground_box.set_spacing(0);
            imp.body_box.set_orientation(gtk::Orientation::Vertical);
            if poster_mode {
                let target_cover_side = compute_poster_cover_side(vw, vh);
                imp.last_cover_side.set(target_cover_side);
                imp.body_box.set_spacing(0);
                imp.left_column.set_hexpand(true);
                imp.left_column.set_vexpand(true);
                imp.left_column.set_halign(gtk::Align::Center);
                imp.left_column.set_valign(gtk::Align::Center);
                imp.left_clamp.set_maximum_size(target_cover_side.max(220));
                imp.left_clamp.set_halign(gtk::Align::Center);
                imp.meta_header_box
                    .set_orientation(gtk::Orientation::Vertical);
                imp.meta_header_box.set_halign(gtk::Align::Fill);
                imp.meta_header_box.set_spacing(16);
                imp.cover_frame.set_responsive_size(120, target_cover_side);
                imp.cover_frame
                    .remove_css_class("hesper-lyrics-artwork-compact");
                imp.cover_frame.add_css_class("hesper-lyrics-artwork-frame");
            } else {
                imp.last_cover_side.set(COMPACT_COVER_SIDE);
                imp.body_box.set_spacing(16);
                imp.left_column.set_hexpand(false);
                imp.left_column.set_vexpand(false);
                imp.left_column.set_halign(gtk::Align::Fill);
                imp.left_column.set_valign(gtk::Align::Start);
                imp.left_clamp.set_maximum_size(NARROW_LYRICS_WIDTH);
                imp.left_clamp.set_halign(gtk::Align::Fill);
                imp.meta_header_box
                    .set_orientation(gtk::Orientation::Horizontal);
                imp.meta_header_box.set_halign(gtk::Align::Fill);
                imp.meta_header_box.set_spacing(16);
                imp.cover_frame.set_fixed_size(COMPACT_COVER_SIDE);
                imp.cover_frame
                    .remove_css_class("hesper-lyrics-artwork-frame");
                imp.cover_frame
                    .add_css_class("hesper-lyrics-artwork-compact");
            }
        }
    }

    /// 将歌词页切换为窄屏或宽屏布局。
    pub fn set_narrow(&self, narrow: bool) {
        self.imp().narrow.set(narrow);
        self.apply_lyrics_layout_mode();
    }

    pub fn is_narrow(&self) -> bool {
        self.imp().narrow.get()
    }

    pub fn bind_snapshot(&self, snap: &PlaybackSnapshot) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);

        if self.reset_for_track(snap.current_track.as_ref().map(|t| t.track_id.clone())) {
            self.trigger_track_fade_animation();
        }
        let live = snap
            .current_track
            .as_ref()
            .is_some_and(am_core::TrackMetadata::is_live);
        imp.live_label.set_visible(live);
        imp.seek_section_box.set_visible(!live);
        SourceQuality::update(&imp.decoded_source, snap);
        let prev_lyrics_visible = self.effective_lyrics_visible();
        let track_inactive =
            snap.current_track.is_none() || matches!(snap.state, PlaybackState::Idle);
        if imp.track_inactive.replace(track_inactive) != track_inactive {
            self.sync_lyrics_visibility(prev_lyrics_visible);
        }

        if let Some(track) = &snap.current_track {
            if imp.title_label.label() != track.title {
                imp.title_label.set_label(&track.title);
                imp.title_badge_row.restart();
            }
            imp.subtitle_label.set_label(&track.artist);
            imp.album_label.set_label(&track.album);
            imp.album_row.set_visible(
                !track.album.is_empty() && (!imp.narrow.get() || self.is_poster_mode()),
            );
        } else {
            imp.title_label.set_label("Not Playing");
            imp.subtitle_label.set_label("Select a track to play");
            imp.album_label.set_label("");
            imp.album_row.set_visible(false);
            imp.has_valid_clock_sample.set(false);
        }
        imp.duration_ms.set(imp.seek_controller.bind_track(
            snap.current_track.as_ref(),
            &imp.seek_scale,
            &imp.position_label,
            &imp.duration_label,
        ));

        let is_playing = matches!(snap.state, PlaybackState::Playing);
        if imp.is_playing.replace(is_playing) != is_playing {
            if let Some(bg) = imp.fluid_bg.get() {
                bg.set_playing(is_playing);
            }
            if is_playing {
                imp.playback_icons.set_visible_child_name("pause");
                imp.cover_frame.remove_css_class("is-paused");
            } else {
                imp.playback_icons.set_visible_child_name("play");
                imp.cover_frame.add_css_class("is-paused");
            }
        }
        let reveal_action = imp.reveal_state.borrow_mut().on_playing_changed(is_playing);
        self.apply_reveal_timer_action(reveal_action);
        self.sync_seek_tick_state();

        imp.volume_scale.set_sensitive(!snap.strict_bit_perfect);
        imp.mute_button.set_sensitive(!snap.strict_bit_perfect);
        if snap.strict_bit_perfect {
            imp.quality_badge_button
                .add_css_class("hesper-strict-active");
            imp.volume_adjustment.set_value(1.0);
            self.update_volume_visuals(1.0, true);
        } else {
            imp.quality_badge_button
                .remove_css_class("hesper-strict-active");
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
        imp.last_badge_details.replace(Some(details));
        self.refresh_quality_badge();

        imp.suppress_signals.set(prev);
    }

    /// 刷新当前播放进度条与时间标签（拖拽及松手收敛窗口内不覆盖本地预览；播放且已挂载帧时钟时仅补齐时长，不抢写滑块）。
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

    pub fn set_artwork_texture(&self, texture: Option<&gdk::Texture>) {
        self.imp().cover_frame.set_texture(texture);
    }

    pub(crate) fn set_fluid_settings(&self, settings: am_core::FluidSettings) {
        if let Some(bg) = self.imp().fluid_bg.get() {
            bg.set_settings(settings);
        }
    }

    pub fn set_cover_mesh(&self, mesh: Option<am_lyrics::CoverMesh>) {
        if let Some(bg) = self.imp().fluid_bg.get() {
            bg.set_mesh(mesh);
        }
    }

    pub fn set_palette(&self, palette: &DynamicPalette) {
        if let Some(bg) = self.imp().fluid_bg.get() {
            bg.set_palette(palette);
        }
    }

    /// 同步独立随机与循环状态到全屏歌词页居中 5 键（与底栏、抽屉及 MPRIS2 双向同步）。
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

    fn wire_offset_controls(&self) {
        let imp = self.imp();
        imp.offset_button
            .child()
            .unwrap()
            .set_layout_manager(Some(glib::Object::new::<offset_label::OffsetLabelLayout>()));
        let reset = imp.offset_reset_btn.downgrade();
        imp.offset_entry.connect_changed(move |entry| {
            if let Some(reset) = reset.upgrade() {
                reset.set_sensitive(entry.text().trim().parse::<i32>() != Ok(0));
            }
        });
        for (button, delta) in [
            (&*imp.offset_advance_btn, OFFSET_QUICK_STEP_MS),
            (&*imp.offset_delay_btn, -OFFSET_QUICK_STEP_MS),
            (&*imp.offset_plus_btn, OFFSET_FINE_STEP_MS),
            (&*imp.offset_minus_btn, -OFFSET_FINE_STEP_MS),
        ] {
            let weak = self.downgrade();
            button.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.commit_offset(delta);
                }
            });
        }
        let weak = self.downgrade();
        imp.offset_reset_btn.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.set_temporary_offset_ms(0);
            }
        });
        let weak = self.downgrade();
        imp.offset_entry.connect_activate(move |entry| {
            if let Some(page) = weak.upgrade() {
                page.commit_offset(0);
                entry.select_region(0, -1);
            }
        });
        let weak = self.downgrade();
        imp.offset_popover.connect_visible_notify(move |popover| {
            if let Some(page) = weak.upgrade() {
                if !popover.is_visible() {
                    page.commit_offset(0);
                }
                page.sync_offset_rail();
            }
        });
    }

    fn commit_offset(&self, delta_ms: i32) {
        let imp = self.imp();
        let value = imp
            .offset_entry
            .text()
            .trim()
            .parse::<i32>()
            .unwrap_or_else(|_| imp.temporary_offset_ms.get());
        self.set_temporary_offset_ms(value.saturating_add(delta_ms));
    }

    fn set_temporary_offset_ms(&self, ms: i32) {
        let imp = self.imp();
        let ms = crate::clamp_offset_ms(ms);
        imp.temporary_offset_ms.set(ms);
        let display = if ms == 0 {
            String::from("0")
        } else {
            format!("{:+}", f64::from(ms) / 1000.0)
        };
        imp.offset_value_label.set_label(&display);
        imp.offset_entry.set_text(&ms.to_string());
        self.apply_offset();
    }

    pub(crate) fn set_device_offset_ms(&self, ms: i32) {
        self.imp().device_offset_ms.set(ms);
        self.apply_offset();
    }

    fn apply_offset(&self) {
        let imp = self.imp();
        if let Some(view) = imp.lyrics_slot.first_child().and_downcast::<LyricsView>() {
            view.set_offset_ms(imp.device_offset_ms.get() + imp.temporary_offset_ms.get());
        }
    }

    pub fn set_show_translations(&self, show: bool) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.translations_toggle.set_active(show);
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

    pub fn title_label(&self) -> &gtk::Label {
        &self.imp().title_label
    }

    pub fn subtitle_label(&self) -> &gtk::Label {
        &self.imp().subtitle_label
    }

    pub fn album_label(&self) -> &gtk::Label {
        &self.imp().album_label
    }

    pub fn top_bar(&self) -> &gtk::CenterBox {
        &self.imp().top_bar
    }

    pub(crate) fn fullscreen_button(&self) -> &gtk::Button {
        &self.imp().fullscreen_button
    }

    pub(crate) fn sync_fullscreen_button(&self, fullscreen: bool) {
        let (icon, tooltip) = if fullscreen {
            ("view-restore-symbolic", "Exit Fullscreen (Esc)")
        } else {
            ("view-fullscreen-symbolic", "Enter Fullscreen")
        };
        let button = self.fullscreen_button();
        if fullscreen {
            button.add_css_class("is-restore");
        } else {
            button.remove_css_class("is-restore");
        }
        button.set_icon_name(icon);
        button.set_tooltip_text(Some(am_core::tr(tooltip)));
    }

    pub fn lyrics_visibility_toggle(&self) -> &gtk::ToggleButton {
        &self.imp().lyrics_visibility_toggle
    }

    pub fn lyrics_slot(&self) -> &gtk::Box {
        &self.imp().lyrics_slot
    }

    pub fn volume_menu_button(&self) -> &gtk::MenuButton {
        &self.imp().volume_menu_button
    }

    pub fn volume_popover(&self) -> &gtk::Popover {
        &self.imp().volume_popover
    }

    pub fn artist_row(&self) -> &gtk::Box {
        &self.imp().artist_row
    }

    pub fn album_row(&self) -> &gtk::Box {
        &self.imp().album_row
    }

    pub fn is_cursor_hidden(&self) -> bool {
        self.imp().cursor_hidden.get()
    }

    pub fn quality_badge_button(&self) -> &gtk::MenuButton {
        &self.imp().quality_badge_button
    }

    pub fn quality_badge_text(&self) -> String {
        self.imp().last_quality_text.borrow().clone()
    }

    pub fn seek_scale(&self) -> &gtk::Scale {
        &self.imp().seek_scale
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

    pub fn prev_button(&self) -> &gtk::Button {
        &self.imp().prev_button
    }

    pub fn play_pause_button(&self) -> &gtk::Button {
        &self.imp().play_pause_button
    }

    pub fn next_button(&self) -> &gtk::Button {
        &self.imp().next_button
    }

    pub fn favorite_button(&self) -> &gtk::Button {
        &self.imp().favorite_button
    }

    pub fn favorite_icon(&self) -> &gtk::Image {
        &self.imp().favorite_icon
    }

    pub fn track_more_button(&self) -> &gtk::MenuButton {
        &self.imp().track_more_button
    }

    pub fn track_menu_item_button(&self, action: TrackMenuAction) -> &gtk::Button {
        let imp = self.imp();
        match action {
            TrackMenuAction::AddToLibrary => &imp.menu_add_to_library_btn,
            TrackMenuAction::AddToPlaylist => &imp.menu_add_to_playlist_btn,
            TrackMenuAction::CopyLink => &imp.menu_copy_link_btn,
            TrackMenuAction::TrackInfo => &imp.menu_track_info_btn,
            TrackMenuAction::CreateStation => &imp.menu_create_station_btn,
            TrackMenuAction::SleepTimer => &imp.menu_sleep_timer_btn,
            TrackMenuAction::Favorite => &imp.menu_favorite_btn,
            TrackMenuAction::SuggestLess => &imp.menu_suggest_less_btn,
        }
    }

    pub fn is_track_menu_action_visible(&self, action: TrackMenuAction) -> bool {
        self.track_menu_item_button(action)
            .property::<bool>("visible")
    }

    pub fn controls_reveal_box(&self) -> &gtk::Box {
        &self.imp().controls_reveal_box
    }

    pub fn is_controls_revealed(&self) -> bool {
        self.imp().reveal_state.borrow().is_revealed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_line_blurs(node: gsk::RenderNode, depth: usize) -> usize {
        if let Some(blur) = node.downcast_ref::<gsk::BlurNode>() {
            assert_eq!(depth, 0, "nested line blur");
            assert!(blur.bounds().height() < 160.0, "blur spans several lines");
            assert_line_blurs(blur.child(), depth + 1);
            return 1;
        }
        if let Some(container) = node.downcast_ref::<gsk::ContainerNode>() {
            return (0..container.n_children())
                .map(|index| assert_line_blurs(container.child(index), depth))
                .sum();
        }
        if let Some(matrix) = node.downcast_ref::<gsk::ColorMatrixNode>() {
            return assert_line_blurs(matrix.child(), depth);
        }
        if let Some(fade) = node.downcast_ref::<gsk::CrossFadeNode>() {
            assert_eq!(assert_line_blurs(fade.start_child(), depth), 0);
            return assert_line_blurs(fade.end_child(), depth);
        }
        if let Some(mask) = node.downcast_ref::<gsk::MaskNode>() {
            return assert_line_blurs(mask.source(), depth);
        }
        if let Some(opacity) = node.downcast_ref::<gsk::OpacityNode>() {
            return assert_line_blurs(opacity.child(), depth);
        }
        if let Some(transform) = node.downcast_ref::<gsk::TransformNode>() {
            return assert_line_blurs(transform.child(), depth);
        }
        if let Some(clip) = node.downcast_ref::<gsk::ClipNode>() {
            return assert_line_blurs(clip.child(), depth);
        }
        0
    }

    fn playing_snapshot(track_id: &str) -> PlaybackSnapshot {
        PlaybackSnapshot {
            state: PlaybackState::Playing,
            current_track: Some(am_core::TrackMetadata {
                track_id: track_id.into(),
                title: "Track".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                codec: "ALAC".into(),
                sample_rate_hz: 44_100,
                bit_depth: 16,
                channels: 2,
                duration_ms: 180_000,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn player_text_crossfades_on_tracks_stations_and_live_metadata_only_when_changed() {
        crate::run_gtk_test(|| {
            let bar = crate::player_bar::HesperPlayerBar::new();
            let imp = bar.imp();
            let settings = bar.settings();
            let animations = settings.is_gtk_enable_animations();
            settings.set_gtk_enable_animations(true);
            let window = gtk::Window::builder()
                .child(&bar)
                .default_width(1200)
                .build();
            bar.bind_snapshot(&playing_snapshot("song-a"));
            window.present();
            bar.allocate(1200, 86, -1, None);

            let cover = imp
                .artwork_frame
                .picture()
                .unwrap()
                .parent()
                .and_downcast::<gtk::Stack>()
                .unwrap();
            assert_eq!(cover.transition_duration(), 200);
            for stack in [&*imp.title_stack, &*imp.subtitle_stack] {
                assert_eq!(stack.transition_type(), gtk::StackTransitionType::Crossfade);
                assert_eq!(stack.transition_duration(), cover.transition_duration());
            }
            let reveal = &imp.subtitle_revealer;
            let fade = reveal.child().and_downcast::<gtk::Revealer>().unwrap();
            assert_eq!(reveal.transition_duration(), cover.transition_duration());
            assert_eq!(fade.transition_duration(), cover.transition_duration());

            let mut next = playing_snapshot("song-b");
            for (id, title, artist) in [
                ("song-b", "Another song", "Singer"),
                ("live:ra.1", "Station A", "Host A"),
                ("live:ra.2", "Station B", "Host B"),
                ("live:ra.2", "Now playing", "New singer"),
            ] {
                let old_title = bar.track_title_label().clone();
                let old_subtitle = bar.track_subtitle_label().clone();
                let track = next.current_track.as_mut().unwrap();
                track.track_id = id.into();
                track.title = title.into();
                track.artist = artist.into();
                track.album.clear();
                bar.bind_snapshot(&next);
                assert!(imp.title_stack.is_transition_running());
                assert!(imp.subtitle_stack.is_transition_running());
                assert_ne!(bar.track_title_label(), &old_title);
                assert_ne!(bar.track_subtitle_label(), &old_subtitle);
                let current_title = bar.track_title_label().clone();
                let current_subtitle = bar.track_subtitle_label().clone();
                bar.bind_snapshot(&next);
                assert_eq!(bar.track_title_label(), &current_title);
                assert_eq!(bar.track_subtitle_label(), &current_subtitle);
                assert_eq!(current_title.label(), title);
                assert_eq!(current_subtitle.label(), artist);
            }
            next.current_track.as_mut().unwrap().artist.clear();
            bar.bind_snapshot(&next);
            assert!(!reveal.reveals_child() && !fade.reveals_child());
            assert_eq!(bar.track_subtitle_label().label(), "New singer");
            next.current_track.as_mut().unwrap().artist = "Back on air".into();
            bar.bind_snapshot(&next);
            assert!(reveal.reveals_child() && fade.reveals_child());
            assert_eq!(bar.track_subtitle_label().label(), "Back on air");
            window.close();
            settings.set_gtk_enable_animations(animations);
        });
    }

    #[test]
    fn live_radio_replaces_seek_controls_updates_metadata_and_restores_on_demand() {
        crate::run_gtk_test(|| {
            let page = HesperLyricsPage::new();
            let bar = crate::player_bar::HesperPlayerBar::new();
            let song = playing_snapshot("song");
            let bind = |snapshot: &PlaybackSnapshot| {
                bar.bind_snapshot(snapshot);
                page.bind_snapshot(snapshot);
            };
            bind(&song);
            bar.set_position_ms(72_000, 180_000);
            page.set_position_ms(72_000, 180_000);
            page.imp()
                .seek_controller
                .state_rc()
                .borrow_mut()
                .on_pointer_press();

            let mut live = playing_snapshot(&am_core::live_track_id("ra.test"));
            let track = live.current_track.as_mut().unwrap();
            track.duration_ms = 0;
            track.album.clear();
            track.title = "Advertisement".into();
            track.artist.clear();
            bind(&live);
            assert!(!bar.imp().subtitle_revealer.reveals_child());
            assert!(!page.imp().seek_controller.state_rc().borrow().is_dragging());
            assert!(!bar.imp().time_display_box.get_visible());
            assert!(!page.imp().seek_section_box.get_visible());
            assert!(!page.imp().favorite_button.get_sensitive());
            bar.set_compact(true);
            assert!(!bar.imp().badge_group.get_visible());
            for label in [&*bar.imp().live_label, &*page.imp().live_label] {
                assert!(label.get_visible());
                assert_eq!(label.label(), "LIVE");
            }
            for scale in [bar.seek_scale(), page.seek_scale()] {
                assert!(!scale.get_sensitive());
                assert!(
                    scale
                        .emit_by_name::<bool>("change-value", &[&gtk::ScrollType::Jump, &42.0_f64])
                );
            }
            // A metadata update keeps the station identity and can arrive while paused.
            live.state = PlaybackState::Paused;
            let track = live.current_track.as_mut().unwrap();
            track.title = "New Title".into();
            track.artist = "New Artist".into();
            bind(&live);
            bar.set_position_ms(77_000, 180_000);
            page.set_position_ms(77_000, 180_000);
            assert_eq!(bar.track_title_label().label(), "New Title");
            assert_eq!(page.imp().title_label.label(), "New Title");
            assert!(bar.imp().subtitle_revealer.reveals_child());
            assert_eq!(bar.track_subtitle_label().label(), "New Artist");
            assert_eq!(page.imp().subtitle_label.label(), "New Artist");
            assert_eq!(bar.imp().duration_ms.get(), 0);
            assert_eq!(page.imp().duration_ms.get(), 0);

            bind(&song);
            assert!(!bar.imp().live_label.get_visible());
            assert!(!page.imp().live_label.get_visible());
            assert!(bar.seek_scale().get_sensitive() && page.seek_scale().get_sensitive());
            assert!(page.imp().favorite_button.get_sensitive());
            assert!(!bar.imp().time_display_box.get_visible());
            bar.set_compact(false);
            assert!(bar.imp().time_display_box.get_visible());
            assert!(page.imp().seek_section_box.get_visible());
            assert_eq!(bar.imp().duration_label.label(), "3:00");
            assert_eq!(page.imp().duration_label.label(), "3:00");
            assert_eq!(bar.position_label().label(), "0:00");
            assert_eq!(page.position_label().label(), "0:00");
        });
    }

    #[test]
    fn live_badges_share_quality_height_and_keep_passive_outlines() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let bar = crate::player_bar::HesperPlayerBar::new();
            let mut live = playing_snapshot(&am_core::live_track_id("ra.test"));
            let track = live.current_track.as_mut().unwrap();
            track.artist.clear();
            track.album.clear();
            bar.bind_snapshot(&live);
            page.bind_snapshot(&live);
            let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
            root.append(&page);
            root.append(&bar);
            let host = gtk::Window::builder().child(&root).build();
            host.add_css_class("hesper-window");
            host.present();
            page.prepare_for_window_size(1280, 800);
            page.allocate(1280, 800, -1, None);
            bar.allocate(1280, 86, -1, None);
            let title = bar.track_title_label().compute_bounds(&bar).unwrap();
            let cover = bar.imp().artwork_frame.compute_bounds(&bar).unwrap();
            assert!((title.center().y() - cover.center().y()).abs() <= 0.5);
            for (label, quality, gap, alpha) in [
                (&*bar.imp().live_label, bar.quality_menu_button(), 8.0, 1.0),
                (
                    &*page.imp().live_label,
                    page.quality_badge_button(),
                    6.0,
                    0.6,
                ),
            ] {
                let badge = label.parent().unwrap();
                let row = quality.parent().unwrap();
                assert!(badge.is_visible() && !badge.can_target() && !label.can_target());
                assert_eq!(badge.next_sibling().as_ref(), Some(quality.upcast_ref()));
                let bounds = badge.compute_bounds(&row).unwrap();
                let other = quality.compute_bounds(&row).unwrap();
                assert_eq!(other.x() - bounds.bottom_right().x(), gap);
                assert_eq!(bounds.height(), other.height());
                assert_eq!(
                    bounds.height(),
                    if quality == bar.quality_menu_button() {
                        22.0
                    } else {
                        24.0
                    }
                );
                let actual = label.color().alpha();
                assert!(
                    (actual - alpha).abs() < 0.005,
                    "expected {alpha}, got {actual}"
                );
                for hover in [false, true] {
                    if hover {
                        badge.set_state_flags(gtk::StateFlags::PRELIGHT, false);
                    }
                    let snapshot = gtk::Snapshot::new();
                    row.snapshot_child(&badge, &snapshot);
                    let mut pixels =
                        gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, 1, 2).unwrap();
                    {
                        let cr = gtk::cairo::Context::new(&pixels).unwrap();
                        cr.translate(-f64::from(bounds.center().x()), -f64::from(bounds.y()));
                        snapshot.to_node().unwrap().draw(&cr);
                    }
                    let stride = pixels.stride() as usize;
                    let ink = pixels.data().unwrap();
                    assert!(ink[0].abs_diff(77) <= 1);
                    assert_eq!(ink[stride], 0);
                }
            }
            bar.bind_snapshot(&PlaybackSnapshot::default());
            assert!(bar.imp().subtitle_revealer.reveals_child());
            host.close();
        });
    }

    #[test]
    fn late_previous_snapshot_cannot_erase_preloaded_library_lyrics() {
        crate::run_gtk_test(|| {
            let page = HesperLyricsPage::new();
            let previous = playing_snapshot("previous");
            page.bind_snapshot(&previous);
            page.set_active_track_id(Some("i.next"));
            page.set_has_lyrics(true);
            page.bind_snapshot(&previous);
            assert!(!page.effective_lyrics_visible());
            page.bind_snapshot(&playing_snapshot("i.next"));
            assert!(page.effective_lyrics_visible());
        });
    }

    #[test]
    fn lyrics_loaded_during_previous_snapshot_wait_for_their_track() {
        crate::run_gtk_test(|| {
            let page = HesperLyricsPage::new();
            page.bind_snapshot(&playing_snapshot("previous"));
            page.set_lyrics_track_id(Some("i.next".into()));
            assert!(!page.effective_lyrics_visible());
            page.bind_snapshot(&playing_snapshot("i.next"));
            assert!(page.effective_lyrics_visible());
        });
    }

    #[test]
    fn fullscreen_hit_test_reaches_controls_and_lyrics_through_empty_space() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let imp = page.imp();
            let lyrics = LyricsView::new(Arc::new(am_core::AtomicClockStore::new()));
            lyrics.set_lyrics(Some(Arc::new(
                am_lyrics::parse_ttml(
                    r#"<tt><body><p>Text<span role="x-translation">译文</span></p></body></tt>"#,
                )
                .unwrap(),
            )));
            page.mount_lyrics_view(&lyrics);
            page.bind_snapshot(&playing_snapshot("hit"));
            page.set_has_lyrics(true);
            let host = gtk::Window::builder().child(&page).build();
            host.present();
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
            for width in [1280, 880, 879, 580, 579, 500] {
                page.prepare_for_window_size(width, 800);
                page.allocate(width, 800, -1, None);
                page.allocate(width, 800, -1, None);
                let pick = |x: f32, y: f32| {
                    page.pick(x as f64, y as f64, gtk::PickFlags::DEFAULT)
                        .unwrap()
                };
                for btn in [
                    imp.fullscreen_button.upcast_ref::<gtk::Widget>(),
                    imp.quality_badge_button.upcast_ref(),
                    imp.collapse_button.upcast_ref(),
                    imp.shuffle_button.upcast_ref(),
                    imp.prev_button.upcast_ref(),
                    imp.play_pause_button.upcast_ref(),
                    imp.next_button.upcast_ref(),
                    imp.repeat_button.upcast_ref(),
                    imp.translations_toggle.upcast_ref(),
                    imp.lyrics_visibility_toggle.upcast_ref(),
                    imp.volume_menu_button.upcast_ref(),
                    imp.drawer_toggle_button.upcast_ref(),
                    imp.seek_scale.upcast_ref(),
                ] {
                    let rect = btn.compute_bounds(&page).unwrap();
                    for t in [0.2, 0.5, 0.8] {
                        let p = pick(rect.x() + rect.width() * t, rect.center().y());
                        assert!(
                            &p == btn || p.is_ancestor(btn),
                            "{width}px {:?} {rect:?} at {t} hit {:?} {:?}",
                            btn.buildable_id(),
                            p.buildable_id(),
                            p.type_().name()
                        );
                    }
                }
                let bottom = imp.controls_reveal_box.compute_bounds(&page).unwrap();
                let x = width as f32 * 0.75;
                let y = bottom.y() + 4.0;
                let hit = pick(x, y);
                assert!(!page.point_in_controls_box(f64::from(x), f64::from(y)));
                if page.is_narrow() {
                    assert_eq!(hit, *lyrics.upcast_ref::<gtk::Widget>());
                }
                // During the fade the controls must already ignore clicks. A
                // subsequent pointer motion over a button must still wake them.
                assert!(imp.reveal_state.borrow_mut().on_idle_timeout());
                page.apply_controls_reveal_visuals();
                for btn in [&*imp.play_pause_button, &*imp.fullscreen_button] {
                    let center = btn.compute_bounds(&page).unwrap().center();
                    let p = pick(center.x(), center.y());
                    assert!(p != *btn && !p.is_ancestor(btn));
                    assert!(
                        page.point_in_controls_box(f64::from(center.x()), f64::from(center.y()))
                    );
                }
                imp.reveal_state.borrow_mut().on_pointer_motion(false);
                page.apply_controls_reveal_visuals();
            }
            host.close();
        });
    }

    #[test]
    fn fullscreen_idle_timer_ignores_refreshes_and_holds_for_controls_and_drawer() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let imp = page.imp();
            let snap = playing_snapshot("idle");
            page.set_track_menu_capabilities(TrackMenuCapabilities::all());
            page.bind_snapshot(&snap);
            let host = gtk::Window::builder().child(&page).build();
            host.present();
            page.prepare_for_window_size(1280, 800);
            page.allocate(1280, 800, -1, None);
            let motion = imp
                .root_overlay
                .observe_controllers()
                .iter::<glib::Object>()
                .filter_map(|ctrl| ctrl.unwrap().downcast::<gtk::EventControllerMotion>().ok())
                .find(|ctrl| ctrl.propagation_phase() == gtk::PropagationPhase::Capture)
                .unwrap();
            let move_to = |x: f64, y: f64| motion.emit_by_name::<()>("motion", &[&x, &y]);
            let timer = || {
                imp.idle_hide_source
                    .borrow()
                    .as_ref()
                    .map(glib::SourceId::as_raw)
            };
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
            move_to(640., 400.);
            let idle = timer().expect("motion over the content must arm idle hiding");
            let deadline = imp.idle_deadline.get();
            page.bind_snapshot(&snap);
            motion.emit_by_name::<()>("enter", &[&640., &400.]);
            move_to(640., 400.);
            assert_eq!(imp.idle_deadline.get(), deadline);
            move_to(641., 400.);
            assert_eq!(timer(), Some(idle));

            // Drive the actual GLib timeout without waiting for the full idle delay.
            page.apply_reveal_timer_action(RevealTimerAction::Cancel);
            page.apply_reveal_timer_action(RevealTimerAction::Arm(0));
            for _ in 0..8 {
                ctx.iteration(false);
                if timer().is_none() {
                    break;
                }
            }
            assert!(!page.is_controls_revealed());
            assert!(!imp.top_bar.can_target() && !imp.controls_reveal_box.can_target());
            move_to(620., 400.);
            assert!(page.is_controls_revealed());
            assert!(imp.top_bar.can_target() && imp.controls_reveal_box.can_target());

            imp.quality_badge_button
                .set_popover(Some(&gtk::Popover::new()));
            for button in [
                &*imp.volume_menu_button,
                &*imp.track_more_button,
                &*imp.quality_badge_button,
            ] {
                button.popup();
                assert!(timer().is_none(), "menu must hold controls visible");
                page.set_queue_drawer_open(true);
                if button == &*imp.volume_menu_button {
                    imp.reveal_state.borrow_mut().set_dragging_volume(true);
                }
                button.popdown();
                assert!(timer().is_none(), "drawer must still hold controls visible");
                page.set_queue_drawer_open(false);
                assert!(timer().is_some());
            }
            for button in [
                imp.play_pause_button.upcast_ref::<gtk::Widget>(),
                imp.fullscreen_button.upcast_ref(),
                imp.quality_badge_button.upcast_ref(),
            ] {
                let center = button.compute_bounds(&page).unwrap().center();
                move_to(center.x().into(), center.y().into());
                assert!(timer().is_none(), "button hover must hold controls visible");
                move_to(640., 400.);
                assert!(timer().is_some());
            }
            host.close();
            assert!(timer().is_none());
        });
    }

    #[test]
    fn offset_rail_reveals_at_the_edge_and_discards_edits_on_track_change() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let imp = page.imp();
            let lyrics = LyricsView::new(Arc::new(am_core::AtomicClockStore::new()));
            page.mount_lyrics_view(&lyrics);
            page.bind_snapshot(&playing_snapshot("first"));
            page.set_has_lyrics(true);
            let host = gtk::Window::builder().child(&page).build();
            host.set_default_size(500, 800);
            host.present();
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
            let motion = imp
                .root_overlay
                .observe_controllers()
                .iter::<glib::Object>()
                .filter_map(|ctrl| ctrl.unwrap().downcast::<gtk::EventControllerMotion>().ok())
                .find(|ctrl| ctrl.propagation_phase() == gtk::PropagationPhase::Capture)
                .unwrap();
            let move_to = |x: f64| motion.emit_by_name::<()>("motion", &[&x, &400.0_f64]);
            for width in [1280, 500] {
                page.prepare_for_window_size(width, 800);
                page.allocate(width, 800, -1, None);
                move_to(200.);
                assert!(!imp.offset_rail.can_target());
                move_to(f64::from(width - 1));
                assert!(imp.offset_rail.can_target());
                assert!(!imp.offset_rail.has_css_class("is-immersive-hidden"));
                assert!(imp.idle_hide_source.borrow().is_none());
                assert!(page.measure(gtk::Orientation::Horizontal, -1).0 <= 500);
                let button = &*imp.offset_button;
                let center = button.compute_bounds(button).unwrap().center();
                let ink = |label: &gtk::Label| {
                    let bounds = label.compute_bounds(button).unwrap();
                    let (x, y) = label.layout_offsets();
                    let (rect, _) = label.layout().extents();
                    let unit = gtk::pango::SCALE as f32;
                    graphene::Rect::new(
                        bounds.x() + x as f32 + rect.x() as f32 / unit,
                        bounds.y() + y as f32 + rect.y() as f32 / unit,
                        rect.width() as f32 / unit,
                        rect.height() as f32 / unit,
                    )
                };
                let number = ink(&imp.offset_value_label);
                let unit = ink(&imp.offset_unit_label);
                for control in [&*imp.offset_advance_btn, &*imp.offset_delay_btn] {
                    assert_eq!((control.width(), control.height()), (30, 30));
                }
                assert_eq!(
                    (imp.offset_button.width(), imp.offset_button.height(),),
                    (40, 24)
                );
                let baseline = |label: &gtk::Label| {
                    let bounds = label.compute_bounds(button).unwrap();
                    let (_, y) = label.layout_offsets();
                    bounds.y()
                        + y as f32
                        + label.layout().baseline() as f32 / gtk::pango::SCALE as f32
                };
                assert!(
                    (baseline(&imp.offset_value_label) - baseline(&imp.offset_unit_label)).abs()
                        <= 0.5
                );
                assert!((number.union(&unit).center().y() - center.y()).abs() <= 0.5);
                assert!((number.union(&unit).center().x() - center.x()).abs() <= 0.5);
                assert!(!imp.offset_reset_btn.is_sensitive());
            }

            page.set_temporary_offset_ms(125);
            assert_eq!(imp.offset_value_label.label(), "+0.125");
            assert!(imp.offset_reset_btn.is_sensitive());
            assert_eq!(lyrics.offset_ms(), 125);
            imp.offset_advance_btn.emit_clicked();
            assert_eq!(lyrics.offset_ms(), 625);
            imp.offset_delay_btn.emit_clicked();
            assert_eq!(lyrics.offset_ms(), 125);
            imp.offset_button.popup();
            let start = Instant::now();
            while imp.offset_entry.width() == 0 {
                assert!(start.elapsed() < Duration::from_secs(3));
                ctx.iteration(false);
            }
            let stepper = imp.offset_entry.parent().unwrap();
            let minus = imp.offset_minus_btn.compute_bounds(&stepper).unwrap();
            let plus = imp.offset_plus_btn.compute_bounds(&stepper).unwrap();
            let entry = imp.offset_entry.compute_bounds(&stepper).unwrap();
            assert!(entry.width() > 0.0);
            assert_eq!(
                entry.center().x(),
                (minus.center().x() + plus.center().x()) * 0.5
            );
            assert_eq!(
                gtk::prelude::EditableExt::alignment(&*imp.offset_entry),
                0.5
            );
            move_to(200.);
            assert!(imp.offset_rail.can_target());
            assert!(imp.idle_hide_source.borrow().is_none());
            imp.offset_entry.set_text("-350");
            page.set_device_offset_ms(0);
            assert_eq!(imp.offset_entry.text(), "-350");
            imp.offset_entry.emit_activate();
            assert_eq!(lyrics.offset_ms(), -350);
            imp.offset_plus_btn.emit_clicked();
            assert_eq!(lyrics.offset_ms(), -250);
            imp.offset_minus_btn.emit_clicked();
            assert_eq!(lyrics.offset_ms(), -350);
            imp.offset_entry.set_text("invalid");
            imp.offset_entry.emit_activate();
            assert_eq!(imp.offset_entry.text(), "-350");
            assert_eq!(lyrics.offset_ms(), -350);
            imp.offset_entry.set_text("9999");
            imp.offset_entry.emit_activate();
            assert_eq!(lyrics.offset_ms(), crate::OFFSET_MAX_MS);
            imp.offset_reset_btn.emit_clicked();
            assert_eq!(lyrics.offset_ms(), 0);
            assert_eq!(imp.offset_value_label.label(), "0");
            imp.offset_entry.set_text("400");
            imp.offset_reset_btn.emit_clicked();
            assert_eq!(imp.offset_entry.text(), "0");
            imp.offset_plus_btn.emit_clicked();
            assert_eq!(lyrics.offset_ms(), 100);
            imp.offset_entry.set_text("700");
            page.bind_snapshot(&playing_snapshot("next"));
            assert!(!imp.offset_popover.is_visible());
            assert!(!imp.offset_rail.can_target());
            assert!(imp.idle_hide_source.borrow().is_some());
            assert_eq!(lyrics.offset_ms(), 0);
            host.close();
        });
    }

    #[test]
    fn translation_shortcut_tracks_available_lines_without_resetting_the_preference() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let lyrics = LyricsView::new(Arc::new(am_core::AtomicClockStore::new()));
            page.mount_lyrics_view(&lyrics);
            let (tx, rx) = async_channel::unbounded();
            page.set_action_sender(tx);
            let toggle = &page.imp().translations_toggle;
            let load = |id: &str, extra: &str| {
                let xml = format!("<tt><body><div><p>Song{extra}</p></div></body></tt>");
                lyrics.set_lyrics(Some(Arc::new(am_lyrics::parse_ttml(&xml).unwrap())));
                page.set_lyrics_track_id(Some(id.to_owned()));
            };
            page.set_show_translations(false);
            page.bind_snapshot(&playing_snapshot("first"));
            load("first", "");
            assert!(!toggle.is_sensitive() && !toggle.is_active());
            load("first", r#"<span role="x-translation">译文</span>"#);
            assert!(toggle.is_sensitive());
            toggle.emit_clicked();
            assert!(toggle.is_active());
            assert!(matches!(
                rx.try_recv(),
                Ok(UiAction::SetLyricsShowTranslations(true))
            ));
            page.set_user_lyrics_visible(false);
            assert!(!toggle.is_sensitive() && toggle.is_active());
            page.set_user_lyrics_visible(true);
            load("next", r#"<span role="x-roman">romanization</span>"#);
            assert!(!toggle.is_sensitive());
            page.bind_snapshot(&playing_snapshot("next"));
            assert!(toggle.is_sensitive() && toggle.is_active());
            toggle.emit_clicked();
            assert!(!toggle.is_active());
            assert!(matches!(
                rx.try_recv(),
                Ok(UiAction::SetLyricsShowTranslations(false))
            ));
            page.set_show_translations(true);
            page.set_has_lyrics(false);
            assert!(!toggle.is_sensitive() && toggle.is_active());
            assert!(rx.is_empty());
        });
    }

    #[test]
    fn missing_lyrics_force_poster_without_overwriting_the_user_preference() {
        crate::run_gtk_test(|| {
            let page = HesperLyricsPage::new();
            let toggle = page.lyrics_visibility_toggle();
            let assert_poster = |available| {
                assert!(page.is_poster_mode());
                assert!(!page.lyrics_slot().is_visible());
                assert!(!toggle.is_active());
                assert_eq!(toggle.is_sensitive(), available);
                assert_eq!(page.imp().left_column.halign(), gtk::Align::Center);
            };
            let assert_lyrics = || {
                assert!(page.effective_lyrics_visible());
                assert!(toggle.is_active());
                assert!(toggle.is_sensitive());
            };

            assert_poster(false);
            let mut first = playing_snapshot("first-with-lyrics");
            page.set_active_track_id(Some("first-with-lyrics"));
            page.set_has_lyrics(true);
            assert_poster(false);
            page.bind_snapshot(&first);
            assert_lyrics();
            first.state = PlaybackState::Paused;
            page.bind_snapshot(&first);
            assert_lyrics();
            first.state = PlaybackState::Idle;
            page.bind_snapshot(&first);
            assert_poster(false);

            for track_id in ["instrumental-1", "instrumental-2"] {
                page.set_active_track_id(Some(track_id));
                page.bind_snapshot(&playing_snapshot(track_id));
                page.set_has_lyrics(false);
                assert_poster(false);
            }

            page.bind_snapshot(&playing_snapshot("second-with-lyrics"));
            page.set_has_lyrics(true);
            assert_lyrics();
            toggle.set_active(false);
            assert_poster(true);
            page.bind_snapshot(&playing_snapshot("instrumental-3"));
            toggle.set_active(true);
            assert_poster(false);
            page.bind_snapshot(&playing_snapshot("third-with-lyrics"));
            page.set_has_lyrics(true);
            assert_poster(true);
            toggle.set_active(true);
            assert_lyrics();
            page.bind_snapshot(&PlaybackSnapshot::default());
            assert_poster(false);
        });
    }

    #[test]
    fn lyrics_collapse_ink_is_centered_and_compact_corners_align_with_artwork() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let settings = gtk::Settings::default().unwrap();
            let original_theme = settings.gtk_icon_theme_name();
            settings.set_gtk_icon_theme_name(Some("Adwaita"));
            for (fullscreen, menus) in [
                (false, TrackMenuCapabilities::none()),
                (true, TrackMenuCapabilities::all()),
            ] {
                let page = HesperLyricsPage::new();
                let imp = page.imp();
                page.bind_snapshot(&playing_snapshot("corners"));
                page.set_track_menu_capabilities(menus);
                page.set_has_lyrics(true);
                page.sync_fullscreen_button(fullscreen);
                page.prepare_for_window_size(500, 800);
                let host = gtk::Window::builder().child(&page).build();
                host.present();

                // Measure the glyph, excluding the button's circular hover surface.
                let ink = |button: &gtk::Widget| {
                    let mut image = button.clone();
                    while !image.is::<gtk::Image>() {
                        image = image.first_child().unwrap();
                    }
                    let parent = image.parent().unwrap();
                    let rect = button.compute_bounds(&page).unwrap();
                    assert_eq!((rect.width(), rect.height()), (36.0, 36.0));
                    for x in [rect.x() + 1.0, rect.x() + 35.0] {
                        let hit = page
                            .pick(x.into(), rect.center().y().into(), gtk::PickFlags::DEFAULT)
                            .unwrap();
                        assert!(hit == *button || hit.is_ancestor(button));
                    }
                    let snapshot = gtk::Snapshot::new();
                    parent.snapshot_child(&image, &snapshot);
                    let rect = parent.compute_bounds(&page).unwrap();
                    let mut surface =
                        gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 36, 36)
                            .unwrap();
                    let cr = gtk::cairo::Context::new(&surface).unwrap();
                    snapshot.to_node().unwrap().draw(&cr);
                    drop(cr);
                    let stride = surface.stride() as usize;
                    let pixels = surface.data().unwrap();
                    let mut edges = [f32::INFINITY; 4];
                    for (y, row) in pixels.chunks_exact(stride).enumerate() {
                        for (x, &rgba) in row.as_chunks::<4>().0.iter().enumerate() {
                            if u32::from_ne_bytes(rgba) >> 24 >= 128 {
                                let x = rect.x() + x as f32;
                                let y = rect.y() + y as f32;
                                edges[0] = edges[0].min(x);
                                edges[1] = edges[1].min(y);
                                edges[2] = edges[2].min(page.width() as f32 - x - 1.0);
                                edges[3] = edges[3].min(page.height() as f32 - y - 1.0);
                            }
                        }
                    }
                    edges
                };
                for (width, height) in [(500, 800), (700, 900), (879, 1080), (1280, 800)] {
                    page.prepare_for_window_size(width, height);
                    page.allocate(width, height, -1, None);
                    let [left, up, end, bottom] = ink(imp.collapse_button.upcast_ref());
                    let center = imp.collapse_button.compute_bounds(&page).unwrap().center();
                    assert_eq!((left + width as f32 - end) / 2.0, center.x());
                    assert_eq!((up + height as f32 - bottom) / 2.0, center.y());
                    if !page.is_narrow() {
                        continue;
                    }
                    let cover = page.cover_frame().compute_bounds(&page).unwrap();
                    assert_eq!(cover, graphene::Rect::new(34.0, 34.0, 92.0, 92.0));
                    let [_, _, right, lower] = ink(imp.drawer_toggle_button.upcast_ref());
                    let top = ink(imp.fullscreen_button.upcast_ref())[1];
                    let outer = if imp.track_more_button.is_visible() {
                        imp.track_more_button.upcast_ref()
                    } else {
                        imp.fullscreen_button.upcast_ref()
                    };
                    let [_, upper, end, _] = ink(outer);
                    assert_eq!(
                        [left, bottom, right, lower, top, upper, end],
                        [cover.x(); 7]
                    );
                }
                host.close();
            }
            settings.set_gtk_icon_theme_name(original_theme.as_deref());
        });
    }

    #[test]
    fn allocated_width_switches_between_stacked_lyrics_and_two_columns() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let imp = page.imp();
            let lyrics = LyricsView::new(Arc::new(am_core::AtomicClockStore::new()));
            page.mount_lyrics_view(&lyrics);
            page.bind_snapshot(&playing_snapshot("layout"));
            page.set_has_lyrics(true);
            let context = glib::MainContext::default();
            let allocate = |width| {
                page.allocate(width, 800, -1, None);
                while imp.pending_layout_sync.get() {
                    context.iteration(false);
                }
                page.allocate(width, 800, -1, None);
            };
            let assert_narrow_insets = |width| {
                assert_eq!(lyrics.width(), width);
                let origin = graphene::Point::zero();
                let cover_x = page
                    .cover_frame()
                    .compute_point(&lyrics, &origin)
                    .unwrap()
                    .x();
                assert_eq!(cover_x, NARROW_FULLSCREEN_LYRICS_INSET_PX as f32);
                let cover_page_x = page
                    .cover_frame()
                    .compute_point(&page, &origin)
                    .unwrap()
                    .x();
                assert_eq!(cover_page_x, cover_x);
                let cover = page.cover_frame().compute_bounds(&page).unwrap();
                let title = imp.title_label.compute_bounds(&page).unwrap();
                assert!(
                    title.x() + title.width() + 12.0
                        <= imp.fullscreen_button.compute_bounds(&page).unwrap().x()
                );
                let column = lyrics.compute_bounds(&page).unwrap();
                assert!((column.y() - cover.y() - cover.height() - 16.0).abs() <= 1.0);
                assert_eq!(column.y(), 142.0);
                assert_eq!(column.height(), 646.0);
            };

            allocate(500);
            let compact_seek_width = page.seek_scale().width();
            assert!(compact_seek_width >= 170);
            assert!(page.measure(gtk::Orientation::Horizontal, -1).0 <= 500);
            assert_narrow_insets(500);

            allocate(879);
            assert!(page.seek_scale().width() > compact_seek_width);
            assert!(page.is_narrow());
            assert!(page.lyrics_slot().is_visible());
            assert_eq!(imp.body_box.orientation(), gtk::Orientation::Vertical);
            assert_eq!(
                imp.meta_header_box.orientation(),
                gtk::Orientation::Horizontal
            );
            assert_eq!(
                imp.secondary_meta_box.orientation(),
                gtk::Orientation::Vertical
            );
            assert_eq!(
                imp.artist_row.last_child().as_ref(),
                Some(imp.subtitle_label.upcast_ref())
            );
            assert_eq!(
                imp.artist_row.next_sibling().as_ref(),
                Some(imp.badge_row.upcast_ref())
            );
            assert_eq!(
                (page.cover_frame().width(), page.cover_frame().height()),
                (COMPACT_COVER_SIDE, COMPACT_COVER_SIDE)
            );
            assert_narrow_insets(879);
            page.set_has_lyrics(false);
            allocate(879);
            assert!(page.is_poster_mode());
            assert!(!page.lyrics_slot().is_visible());
            assert_eq!(imp.left_column.halign(), gtk::Align::Center);
            assert!(page.cover_frame().width() > COMPACT_COVER_SIDE);
            page.set_has_lyrics(true);
            allocate(879);
            assert!(page.lyrics_slot().is_visible());
            assert_eq!(page.cover_frame().width(), COMPACT_COVER_SIDE);

            allocate(880);
            assert!(!page.is_narrow());
            assert_eq!(imp.body_box.orientation(), gtk::Orientation::Horizontal);
            assert_eq!(
                imp.secondary_meta_box.orientation(),
                gtk::Orientation::Vertical
            );
            assert_eq!(
                imp.badge_row.next_sibling().as_ref(),
                Some(imp.artist_row.upcast_ref())
            );
            assert_eq!(
                imp.album_row.last_child().as_ref(),
                Some(imp.album_label.upcast_ref())
            );
            assert_eq!(
                lyrics.width(),
                am_lyrics::layout_engine::FULLSCREEN_SPLIT_LYRICS_WIDTH
            );
            // Calibrated Classic geometry, including a height-only resize
            // at fixed width where the left column limits the cover.
            for (width, height, side, center_y) in [
                (880, 500, 250, 183.0_f32),
                (880, 800, 255, 300.0),
                (1120, 740, 347, 276.6),
                (1120, 900, 347, 339.0),
                (1280, 800, 400, 300.0),
                (1440, 900, 450, 339.0),
                (1600, 1000, 500, 378.0),
                (1920, 1080, 540, 409.2),
                (2560, 1440, 720, 549.6),
            ] {
                page.prepare_for_window_size(width, height);
                page.allocate(width, height, -1, None);
                let slot = lyrics.compute_bounds(&page).unwrap();
                let cover = imp.cover_frame.compute_bounds(&page).unwrap();
                let title = imp.title_label.compute_bounds(&page).unwrap();
                let artist = imp.artist_row.compute_bounds(&page).unwrap();
                let left = (width as f32 * 0.45).round();
                assert_eq!(
                    slot,
                    graphene::Rect::new(
                        left,
                        56.0,
                        width as f32 - left - 80.0,
                        height as f32 - 136.0
                    )
                );
                assert_eq!((cover.width(), cover.height()), (side as f32, side as f32));
                assert!((cover.center().x() - left * 0.5).abs() <= 0.5);
                let info = imp.meta_text_box.compute_bounds(&page).unwrap();
                let center_y =
                    center_y.min(height as f32 - 80.0 - info.height() - 24.0 - side as f32 * 0.5);
                assert!(
                    (cover.center().y() - center_y).abs() <= 0.5,
                    "{width}x{height} {cover:?}"
                );
                assert_eq!(title.y() - cover.y() - cover.height(), 24.0);
                assert_eq!(title.x(), cover.x());
                assert_eq!(info.x(), cover.x());
                assert_eq!(info.width(), cover.width());
                assert_eq!(artist.x(), title.x());
                assert!(imp.artist_icon.is_visible() && imp.album_icon.is_visible());
                let em = (height as f32 * 14.0 / 1080.0).clamp(12.0, 16.0);
                let badge = imp.quality_badge_button.compute_bounds(&page).unwrap();
                let album = imp.album_row.compute_bounds(&page).unwrap();
                assert_eq!(album.x(), title.x());
                assert_eq!(badge.height(), (em + 11.6).round());
                assert_eq!(album.y() - artist.y() - artist.height(), (em * 0.5).round());
                for (label, icon) in [
                    (&*imp.subtitle_label, &*imp.artist_icon),
                    (&*imp.album_label, &*imp.album_icon),
                ] {
                    let icon = icon.compute_bounds(&page).unwrap();
                    let size = (1.2 * em).round();
                    assert_eq!((icon.width(), icon.height()), (size, size));
                    assert_eq!(
                        label.compute_bounds(&page).unwrap().x() - icon.x() - icon.width(),
                        6.0
                    );
                }
                assert_eq!(
                    badge.y() - title.y() - title.height(),
                    (em * 0.5).round() + 4.0
                );
                assert_eq!(
                    artist.y() - badge.y() - badge.height(),
                    (em * 0.5).round() + 4.0
                );
                assert!(
                    imp.album_label
                        .compute_bounds(&page)
                        .unwrap()
                        .bottom_left()
                        .y()
                        <= height as f32 - 80.0
                );
            }
        });
    }

    #[test]
    fn wide_timed_lyric_top_aligns_in_the_classic_viewport() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let clock = Arc::new(am_core::AtomicClockStore::new());
            clock.publish(am_core::AudioClockSnapshot {
                generation: 1,
                logical_base_pts_ns: 2_000_000_000,
                pw_rate_num: 1,
                pw_rate_denom: 48_000,
                sample_rate_hz: 48_000,
                ..Default::default()
            });
            let lyrics = LyricsView::new(clock);
            page.mount_lyrics_view(&lyrics);
            lyrics.set_blend_plus_lighter(false);
            lyrics.set_lyrics(Some(Arc::new(
                am_lyrics::parse_ttml(
                    "<tt><body><div><p begin='0s' end='4s'>Playing</p></div></body></tt>",
                )
                .unwrap(),
            )));
            page.bind_snapshot(&playing_snapshot("focus"));
            page.set_has_lyrics(true);
            let window = gtk::Window::builder().child(&page).build();
            window.present();
            for (width, height) in [
                (880, 800),
                (1280, 800),
                (1600, 900),
                (1600, 1080),
                (1920, 1080),
                (2560, 1000),
            ] {
                page.prepare_for_window_size(width, height);
                page.allocate(width, height, -1, None);
                let snapshot = gtk::Snapshot::new();
                lyrics.parent().unwrap().snapshot_child(&lyrics, &snapshot);
                let ink = snapshot.to_node().unwrap().bounds();
                let offset = lyrics.compute_bounds(&page).unwrap().y();
                let expected_px = 48.0 * height as f32 / 1080.0;
                // The line center sits 0.4em padding + 0.6em leading below the group top.
                let expected = 56.0 + 0.35 * (height - 136) as f32 + expected_px;
                assert!((lyrics.main_font_px() - expected_px).abs() < 0.001);
                // Pango's glyph ink is not perfectly symmetric around the line box.
                assert!(
                    (offset + ink.center().y() - expected).abs() < lyrics.main_font_px() * 0.15,
                    "{width}x{height}: {ink:?} in viewport at {offset}, expected {expected}"
                );
            }
            window.close();
        });
    }

    #[test]
    fn long_title_scrolls_inside_the_metadata_column_only_while_overflowing() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let imp = page.imp();
            let mut track = playing_snapshot("marquee");
            track.current_track.as_mut().unwrap().title = "Symphony No. 9 — 交响曲 ".repeat(10);
            page.bind_snapshot(&track);
            page.set_has_lyrics(true);
            let host = gtk::Window::builder().child(&page).build();
            host.present();
            for width in [500, 1600] {
                page.prepare_for_window_size(width, 1000);
                page.allocate(width, 1000, -1, None);
                let row = &*imp.title_badge_row;
                assert!(imp.title_label.width() > row.width());
                assert_eq!(row.width(), imp.meta_text_box.width());
                assert_eq!(
                    row.is_scrolling(),
                    row.settings().is_gtk_enable_animations()
                );
                let snapshot = gtk::Snapshot::new();
                row.parent().unwrap().snapshot_child(row, &snapshot);
                let bounds = snapshot.to_node().unwrap().bounds();
                assert!(bounds.width() <= row.width() as f32);
            }
            page.bind_snapshot(&playing_snapshot("short"));
            page.allocate(1600, 1000, -1, None);
            assert_eq!(imp.title_label.width(), imp.title_badge_row.width());
            assert!(!imp.title_badge_row.is_scrolling());
            host.close();
        });
    }

    #[test]
    fn playback_changes_transition_the_cover_and_swap_icons_without_reflow() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let imp = page.imp();
            let mut snap = playing_snapshot("cover-scale");
            page.bind_snapshot(&snap);
            page.set_has_lyrics(true);
            page.prepare_for_window_size(1280, 800);
            // No frame clock while unmapped. Resolve the CSS transform at its endpoint.
            let settle = || {
                imp.cover_frame.queue_allocate();
                page.allocate(1280, 800, -1, None);
            };
            settle();
            let playing = imp.cover_frame.compute_bounds(&page).unwrap();
            let meta = imp.meta_text_box.compute_bounds(&page).unwrap();
            assert_eq!(
                imp.playback_icons.transition_type(),
                gtk::StackTransitionType::Crossfade
            );
            assert_eq!(
                imp.playback_icons.visible_child_name().as_deref(),
                Some("pause")
            );
            snap.state = PlaybackState::Paused;
            page.bind_snapshot(&snap);
            settle();
            assert_eq!(
                imp.playback_icons.visible_child_name().as_deref(),
                Some("play")
            );
            let paused = imp.cover_frame.compute_bounds(&page).unwrap();
            assert_eq!(playing.center(), paused.center());
            assert!((paused.width() - playing.width() * 0.90).abs() < 0.5);
            assert_eq!(imp.meta_text_box.compute_bounds(&page).unwrap(), meta);
            snap.state = PlaybackState::Playing;
            page.bind_snapshot(&snap);
            settle();
            assert_eq!(imp.cover_frame.compute_bounds(&page).unwrap(), playing);
            assert_eq!(
                imp.playback_icons.visible_child_name().as_deref(),
                Some("pause")
            );
        });
    }

    #[test]
    fn mapped_playback_animates_artwork_between_stable_layouts() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let settings = page.settings();
            let animations = settings.is_gtk_enable_animations();
            settings.set_gtk_enable_animations(true);
            let mut snap = playing_snapshot("animated-cover");
            page.bind_snapshot(&snap);
            page.set_has_lyrics(true);
            page.prepare_for_window_size(1120, 740);
            // A tiled host can otherwise force the compact 92px header.
            let host = gtk::Window::builder()
                .resizable(false)
                .default_width(1120)
                .default_height(740)
                .child(&page)
                .build();
            host.present();
            let imp = page.imp();
            let ctx = glib::MainContext::default();
            let wait_for = |ready: &dyn Fn() -> bool| {
                let start = std::time::Instant::now();
                while !ready() {
                    assert!(
                        start.elapsed().as_secs() < 3,
                        "artwork transition did not settle"
                    );
                    ctx.iteration(false);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            };
            let scale = || {
                let side = imp.cover_frame.width().max(1) as f32;
                imp.cover_frame.compute_bounds(&page).unwrap().width() / side
            };
            wait_for(&|| {
                imp.cover_frame.is_mapped()
                    && imp.body_box.imp().last_frame.borrow().is_some()
                    && (scale() - 1.0).abs() < 0.001
            });
            let meta = imp.meta_text_box.compute_bounds(&page).unwrap();
            for (state, end) in [(PlaybackState::Paused, 0.90), (PlaybackState::Playing, 1.0)] {
                snap.state = state;
                page.bind_snapshot(&snap);
                let intermediate = Cell::new(false);
                wait_for(&|| {
                    let s = scale();
                    if (0.901..0.999).contains(&s) {
                        intermediate.set(true);
                    }
                    (s - end).abs() < 0.0001
                });
                assert!(intermediate.get(), "cover jumped to {end}");
                assert_eq!(imp.meta_text_box.compute_bounds(&page).unwrap(), meta);
            }
            host.close();
            settings.set_gtk_enable_animations(animations);
        });
    }

    #[test]
    fn fullscreen_controls_keep_centered_transport_clear_of_corner_tools() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let imp = page.imp();
            let volume = imp.volume_menu_button.first_child().unwrap();
            assert!(
                imp.top_bar.center_widget().is_none(),
                "fullscreen top bar must not render a center horizontal collapse pill"
            );
            page.set_position_ms(3_723_000, 7_200_000);
            let height = 800;
            for width in [
                500, 530, 579, 580, 620, 700, 800, 879, 880, 1280, 1600, 1920, 500,
            ] {
                page.prepare_for_window_size(width, height);
                page.allocate(width, height, -1, None);
                let wide = width >= NARROW_LYRICS_WIDTH;
                let top_x = width as f32 - 36.0 - 24.0;
                let top_y = 24.0;
                let outer = 24.0;
                let right_x = width as f32 - outer - 36.0;
                let bottom_y = height as f32 - 60.0;
                let side = if width < 580 { 30.0 } else { 36.0 };
                let step = side + imp.bottom_tools.spacing() as f32;
                let check = |button: &gtk::Widget, x, y, size| {
                    let bounds = button.compute_bounds(&page).unwrap();
                    assert_eq!(
                        bounds,
                        graphene::Rect::new(x, y, size, size),
                        "{:?} at {width}px",
                        button.buildable_id()
                    );
                };
                check(imp.fullscreen_button.upcast_ref(), top_x, top_y, 36.0);
                check(imp.collapse_button.upcast_ref(), outer, bottom_y, 36.0);
                check(
                    imp.drawer_toggle_button.upcast_ref(),
                    right_x,
                    bottom_y,
                    36.0,
                );
                let tool_y = bottom_y + (36.0 - side) / 2.0;
                check(
                    imp.translations_toggle.upcast_ref(),
                    right_x - 3.0 * step,
                    tool_y,
                    side,
                );
                check(
                    imp.lyrics_visibility_toggle.upcast_ref(),
                    right_x - 2.0 * step,
                    tool_y,
                    side,
                );
                check(&volume, right_x - step, tool_y, side);

                let transport = imp.transport_row.compute_bounds(&page).unwrap();
                let tools = imp.bottom_tools.compute_bounds(&page).unwrap();
                assert!(
                    transport.x() + transport.width() <= tools.x(),
                    "{width}: {transport:?} overlaps {tools:?}"
                );
                let center_controls = imp.center_controls.compute_bounds(&page).unwrap();
                let bottom_center_y = bottom_y + 18.0;
                assert!(
                    (center_controls.center().y() - bottom_center_y).abs() <= 0.5,
                    "bottom center_controls y ({}) must align with corner buttons ({bottom_center_y}) at {width}px",
                    center_controls.center().y(),
                );

                let play = imp.play_pause_button.compute_bounds(&page).unwrap();
                assert!(
                    (play.center().x() - width as f32 / 2.0).abs() <= 0.5,
                    "play center at {width}px: {play:?}"
                );
                let seek = page.seek_scale().compute_bounds(&page).unwrap();
                assert!(
                    (seek.center().x() - width as f32 / 2.0).abs() <= 0.5,
                    "seek center at {width}px: {seek:?}"
                );
                assert!(seek.width() >= 170.0);
                if wide {
                    assert_eq!(
                        imp.seek_scale.width(),
                        compute_fullscreen_layout_metrics(width, height).seek_bar_width
                    );
                    let left_col = imp.left_column.compute_bounds(&page).unwrap();
                    let expected_cy = height as f32 * 0.5;
                    assert!(
                        (left_col.center().y() - expected_cy).abs() <= 1.0,
                        "wide left_column center_y ({}) must be vertically centered at {expected_cy} (width={width}, height={height})",
                        left_col.center().y()
                    );
                }
                let position = imp.position_label.compute_bounds(&page).unwrap();
                let duration = imp.duration_label.compute_bounds(&page).unwrap();
                assert!(
                    position.x() + position.width() <= seek.x()
                        && seek.x() + seek.width() <= duration.x()
                );
                assert!((position.center().y() - seek.center().y()).abs() <= 0.5);
                assert!((duration.center().y() - seek.center().y()).abs() <= 0.5);
                let seek_track = page.seek_scale().range_rect();
                let seek_track_center_y =
                    seek.y() + seek_track.y() as f32 + seek_track.height() as f32 / 2.0;
                assert_eq!(seek.height(), 16.0);
                assert_eq!(seek_track_center_y, seek.center().y(), "seek at {width}px");
                let seek_row = imp.seek_section_box.compute_bounds(&page).unwrap();
                let bar = imp.controls_reveal_box.compute_bounds(&page).unwrap();
                assert_eq!(bar.center().y(), bottom_center_y);
                let above = transport.y() - bar.y();
                if !wide {
                    // The lyric viewport ends 12px above the edge with 64px clear inside.
                    assert!(
                        transport.y() >= height as f32 - 76.0,
                        "{width}: {transport:?}"
                    );
                }
                let below = bar.y() + bar.height() - seek_row.y() - seek_row.height();
                assert_eq!(above, below, "controls must be centered at {width}px");
                let under_tools = seek_row.x() + seek_row.width() > tools.x();
                let row_gap = seek_row.y() - play.y() - play.height();
                assert_eq!(row_gap, if under_tools { 8.0 } else { 4.0 }, "{width}px");
                assert!(!under_tools || seek_row.y() >= tools.y() + tools.height());
                assert!(page.measure(gtk::Orientation::Horizontal, -1).0 <= 500);
            }
        });
    }

    #[test]
    fn unsynced_lyrics_ink_aligns_with_the_artwork_across_breakpoints() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let lyrics = LyricsView::new(Arc::new(am_core::AtomicClockStore::new()));
            lyrics.set_blend_plus_lighter(false);
            lyrics.set_lyrics(Some(Arc::new(
                am_lyrics::parse_ttml(
                    r#"<tt xmlns="http://www.w3.org/ns/ttml"><body><div><p>I found the narrow edge</p></div></body></tt>"#,
                )
                .unwrap(),
            )));
            page.mount_lyrics_view(&lyrics);
            page.bind_snapshot(&playing_snapshot("narrow-artwork"));
            page.set_has_lyrics(true);
            let artwork = gdk::MemoryTexture::new(
                2,
                2,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned([0, 255, 0, 255].repeat(4)),
                8,
            );
            page.set_artwork_texture(Some(artwork.upcast_ref()));
            let window = gtk::Window::builder().child(&page).build();
            window.present();

            for width in [500, 800, 879, 880, 1280, 500] {
                page.prepare_for_window_size(width, 800);
                page.allocate(width, 800, -1, None);
                let expected_px = if width < NARROW_LYRICS_WIDTH {
                    34.0
                } else {
                    48.0 * 800.0 / 1080.0
                };
                assert!((lyrics.main_font_px() - 0.75 * expected_px).abs() < 0.001);
                let picture = page.cover_frame().picture().unwrap();
                assert!(picture.is_mapped());
                let picture_origin = picture
                    .compute_point(&lyrics, &graphene::Point::zero())
                    .unwrap();

                let snapshot = gtk::Snapshot::new();
                lyrics.parent().unwrap().snapshot_child(&lyrics, &snapshot);
                let mut surface = gtk::cairo::ImageSurface::create(
                    gtk::cairo::Format::ARgb32,
                    lyrics.width(),
                    lyrics.height(),
                )
                .unwrap();
                let cr = gtk::cairo::Context::new(&surface).unwrap();
                snapshot.to_node().unwrap().draw(&cr);
                drop(cr);
                let stride = surface.stride() as usize;
                let pixels = surface.data().unwrap();
                let text_x = pixels
                    .chunks_exact(stride)
                    .filter_map(|row| {
                        row.as_chunks::<4>()
                            .0
                            .iter()
                            .position(|pixel| u32::from_ne_bytes(*pixel) >> 24 > 32)
                    })
                    .min()
                    .unwrap();
                let text_y = pixels
                    .chunks_exact(stride)
                    .position(|row| {
                        row.as_chunks::<4>()
                            .0
                            .iter()
                            .any(|pixel| u32::from_ne_bytes(*pixel) >> 24 > 32)
                    })
                    .unwrap() as f32;
                if width < NARROW_LYRICS_WIDTH {
                    assert_eq!(picture_origin.x(), NARROW_FULLSCREEN_LYRICS_INSET_PX as f32);
                    assert_eq!(text_x as f32, picture_origin.x(), "{width}px window");
                    assert!(text_y <= 1.0, "narrow text_y={text_y}");
                } else {
                    assert!(
                        (text_y - picture_origin.y()).abs() <= 1.0,
                        "{width}px window: text_y={text_y} image_y={}",
                        picture_origin.y()
                    );
                }
            }
            window.close();
        });
    }

    #[test]
    fn rapid_track_changes_and_lyrics_toggles_interrupt_animations() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let imp = page.imp();
            let body = imp.body_box.imp();
            let lyrics = LyricsView::new(Arc::new(am_core::AtomicClockStore::new()));
            lyrics.set_lyrics(Some(Arc::new(
                am_lyrics::parse_ttml(
                    r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" itunes:timing="Line"><body><div>
                        <p begin="00:00.000" end="00:03.000">The first line</p>
                        <p begin="00:03.200" end="00:06.000">The second line<span ttm:role="x-bg">(echo)</span></p>
                        <p begin="00:06.100" end="00:08.200">The third line<span ttm:role="x-bg">(echo)</span></p>
                    </div></body></tt>"#,
                )
                .unwrap(),
            )));
            page.mount_lyrics_view(&lyrics);
            let mut snapshot = playing_snapshot("track-initial");
            page.bind_snapshot(&snapshot);
            page.set_has_lyrics(true);
            let artwork = gdk::MemoryTexture::new(
                2,
                2,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned([0, 255, 0, 255].repeat(4)),
                8,
            );
            imp.cover_frame
                .picture()
                .unwrap()
                .parent()
                .and_downcast::<gtk::Stack>()
                .unwrap()
                .set_transition_duration(0);
            page.set_artwork_texture(Some(artwork.upcast_ref()));
            let window = gtk::Window::builder()
                .child(&page)
                .default_width(800)
                .default_height(800)
                .build();
            let settings = window.settings();
            let animations_were_enabled = settings.is_gtk_enable_animations();
            settings.set_gtk_enable_animations(true);
            window.present();
            page.prepare_for_window_size(800, 800);
            assert!(page.is_mapped());
            let draw = |width| {
                page.allocate(width, 800, -1, None);
                let snapshot = gtk::Snapshot::new();
                imp.body_box
                    .parent()
                    .unwrap()
                    .snapshot_child(&*imp.body_box, &snapshot);
                assert!(snapshot.to_node().is_some());
                body.last_frame.borrow().clone().unwrap()
            };
            let assert_rendered_cover = |width, placement: CoverPlacement| {
                // Inspect the composed body, including any accidentally retained cover.
                let snapshot = gtk::Snapshot::new();
                body.snapshot(&snapshot);
                let mut surface =
                    gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, width, 800)
                        .unwrap();
                let cr = gtk::cairo::Context::new(&surface).unwrap();
                snapshot.to_node().unwrap().draw(&cr);
                drop(cr);
                let stride = surface.stride() as usize;
                let pixels = surface.data().unwrap();
                let (mut x0, mut y0, mut x1, mut y1) = (width, 800, 0, 0);
                for (y, row) in pixels.chunks_exact(stride).enumerate() {
                    for (x, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
                        if u32::from_ne_bytes(*pixel) == 0xff00ff00 {
                            x0 = x0.min(x as i32);
                            y0 = y0.min(y as i32);
                            x1 = x1.max(x as i32 + 1);
                            y1 = y1.max(y as i32 + 1);
                        }
                    }
                }
                assert!((x1 - x0) as f32 >= placement.side - 3.0);
                assert!((x1 - x0) as f32 <= placement.side + 1.0);
                assert!((y1 - y0) as f32 >= placement.side - 3.0);
                assert!((y1 - y0) as f32 <= placement.side + 1.0);
                assert!(((x1 + x0) as f32 / 2.0 - placement.center.x()).abs() < 1.0);
                assert!(((y1 + y0) as f32 / 2.0 - placement.center.y()).abs() < 1.0);
            };
            let initial = draw(800);
            assert_eq!(initial.placement.side, COMPACT_COVER_SIDE as f32);
            assert_rendered_cover(800, initial.placement);

            snapshot.current_track.as_mut().unwrap().track_id = "track-0".into();
            page.bind_snapshot(&snapshot);
            assert!(body.from_frame.borrow().as_ref().unwrap().lyrics.is_none());
            assert!(body.last_frame.borrow().as_ref().unwrap().lyrics.is_none());
            let first_fade = page.imp().track_fade_anim.borrow().clone().unwrap();
            snapshot.current_track.as_mut().unwrap().track_id = "track-1".into();
            page.bind_snapshot(&snapshot);
            page.set_has_lyrics(true);
            let current_fade = page.imp().track_fade_anim.borrow().clone().unwrap();
            first_fade.emit_by_name::<()>("done", &[]);
            assert_eq!(
                page.imp().track_fade_anim.borrow().as_ref(),
                Some(&current_fade)
            );
            current_fade.skip();
            let restored_lyrics = imp.poster_anim.borrow().clone().unwrap();
            restored_lyrics.skip();
            draw(800);

            let toggle = page.lyrics_visibility_toggle();
            toggle.set_active(false);
            let interrupted = imp.poster_anim.borrow().clone().unwrap();
            let start = draw(800);
            let size_request = imp.cover_frame.width_request();
            let column_request = imp.left_inner_box.width_request();
            let column_margin = imp.left_column.margin_start();
            assert!(!page.lyrics_slot().is_visible());
            assert!(!page.lyrics_slot().can_target());
            assert_eq!(initial.placement.center, start.placement.center);
            assert_eq!(initial.placement.side, start.placement.side);
            assert_rendered_cover(800, start.placement);

            body.progress.set(0.4);
            imp.body_box.queue_draw();
            let mid = draw(800);
            assert!(mid.placement.side > start.placement.side);
            assert!(mid.placement.center.y() > start.placement.center.y());
            assert!((mid.lyrics_opacity - 0.6).abs() < f64::EPSILON);
            assert_rendered_cover(800, mid.placement);
            let assert_rendered_defocus = |frame: &LyricsBodyFrame, expect_blur| {
                let layer = frame.lyrics.as_ref().unwrap();
                let snapshot = gtk::Snapshot::new();
                layer.snapshot(&snapshot, frame.lyrics_opacity, LyricsFade::Defocus);
                let node = snapshot.to_node().unwrap();
                let count = assert_line_blurs(node, 0);
                let normal_count = assert_line_blurs(layer.node.clone(), 0);
                if expect_blur {
                    assert!(count > normal_count, "focused lines are also defocused");
                    assert!(count > 1, "defocus applies to each visible line");
                } else {
                    assert_eq!(count, normal_count);
                }
            };
            assert_rendered_defocus(&mid, true);
            assert_eq!(
                mid.lyrics.as_ref().unwrap().node.bounds(),
                start.lyrics.as_ref().unwrap().node.bounds()
            );
            assert_eq!(imp.cover_frame.width_request(), size_request);
            assert_eq!(imp.left_inner_box.width_request(), column_request);
            assert_eq!(imp.left_column.margin_start(), column_margin);

            toggle.set_active(true);
            let reversed = draw(800);
            assert_eq!(reversed.placement.center, mid.placement.center);
            assert_eq!(reversed.placement.side, mid.placement.side);
            assert!((reversed.lyrics_opacity - mid.lyrics_opacity).abs() < f64::EPSILON);
            assert_rendered_defocus(&reversed, true);
            assert_rendered_cover(800, reversed.placement);
            toggle.set_active(false);
            let current = imp.poster_anim.borrow().clone().unwrap();
            assert_ne!(interrupted, current);
            interrupted.emit_by_name::<()>("done", &[]);
            assert_eq!(imp.poster_anim.borrow().as_ref(), Some(&current));

            // TrackSelected can clear the document in the middle of a
            // user-triggered fade, before the next snapshot arrives.
            assert!(body.from_frame.borrow().as_ref().unwrap().lyrics.is_some());
            page.set_has_lyrics(false);
            assert!(body.from_frame.borrow().as_ref().unwrap().lyrics.is_none());
            assert!(draw(800).lyrics.is_none());

            for track in 2..14 {
                snapshot.current_track.as_mut().unwrap().track_id = format!("track-{track}");
                page.bind_snapshot(&snapshot);
                page.set_has_lyrics(true);
                toggle.set_active(true);
                assert!(page.lyrics_slot().is_visible());
                toggle.set_active(false);
                assert!(page.is_poster_mode());
            }
            let fade_out = imp.poster_anim.borrow().clone().unwrap();
            fade_out.skip();
            assert!(!page.lyrics_slot().is_visible());
            assert!(imp.poster_anim.borrow().is_none());
            let poster = draw(800);
            assert!(poster.lyrics.is_none());
            let album_anchor = |frame: &LyricsBodyFrame| {
                let part = frame.metadata[ALBUM_METADATA_INDEX].as_ref().unwrap();
                assert!(part.poster.is_some());
                assert!(part.lyrics.is_none());
                part.anchor
            };
            let poster_album_anchor = album_anchor(&poster);
            assert_eq!(page.title_label().xalign(), 0.5);

            toggle.set_active(true);
            assert!(page.effective_lyrics_visible());
            assert!(page.lyrics_slot().is_visible());
            assert!(page.lyrics_slot().can_target());
            assert!(draw(800).lyrics_opacity.abs() < f64::EPSILON);
            body.progress.set(0.4);
            imp.body_box.queue_draw();
            let album_leaving = draw(800);
            assert_eq!(album_anchor(&album_leaving), poster_album_anchor);
            assert!((album_leaving.lyrics_opacity - 0.4).abs() < f64::EPSILON);

            toggle.set_active(false);
            let album_reversing = draw(800);
            assert_eq!(album_anchor(&album_reversing), poster_album_anchor);
            assert_eq!(album_reversing.lyrics_opacity, album_leaving.lyrics_opacity);
            body.progress.set(0.5);
            imp.body_box.queue_draw();
            let album_returning = draw(800);
            assert_eq!(album_anchor(&album_returning), poster_album_anchor);
            assert!((album_returning.lyrics_opacity - 0.2).abs() < f64::EPSILON);

            toggle.set_active(true);
            let fade_in = imp.poster_anim.borrow().clone().unwrap();
            fade_in.skip();
            assert!(imp.poster_anim.borrow().is_none());
            let shown = draw(800);
            assert!((shown.lyrics_opacity - 1.0).abs() < f64::EPSILON);
            assert_rendered_defocus(&shown, false);
            assert!(shown.metadata[ALBUM_METADATA_INDEX].is_none());

            toggle.set_active(false);
            assert_eq!(album_anchor(&draw(800)), poster_album_anchor);
            body.progress.set(0.4);
            imp.body_box.queue_draw();
            let album_entering = draw(800);
            assert_eq!(album_anchor(&album_entering), poster_album_anchor);
            assert!((album_entering.lyrics_opacity - 0.6).abs() < f64::EPSILON);
            toggle.set_active(true);
            let fade_in = imp.poster_anim.borrow().clone().unwrap();
            fade_in.skip();
            draw(800);

            let assert_depth_blur = |frame: &LyricsBodyFrame, width| {
                let node = &frame.lyrics.as_ref().unwrap().node;
                let serialized = node.serialize();
                let tree = String::from_utf8_lossy(serialized.as_ref());
                assert!(
                    tree.contains("blur {") || tree.contains("texture {"),
                    "depth blur (live or cached texture) missing at {width}px"
                );
                assert!(!lyrics.frame_latency_stats().blur_downgraded);
            };
            lyrics.notify_transition_started(380);
            assert_depth_blur(&draw(800), 800);
            page.prepare_for_window_size(1280, 800);
            let wide_start = draw(1280);
            assert_depth_blur(&wide_start, 1280);
            let anchors = |frame: &LyricsBodyFrame| {
                frame
                    .metadata
                    .each_ref()
                    .map(|part| part.as_ref().unwrap().anchor)
            };
            let lyrics_anchors = anchors(&wide_start);
            let icon_opacities = |frame: &LyricsBodyFrame| {
                [2, ALBUM_METADATA_INDEX].map(|index| {
                    let part = frame.metadata[index].as_ref().unwrap();
                    let snapshot = gtk::Snapshot::new();
                    part.snapshot_icon(&snapshot, frame.metadata_mix);
                    let node = snapshot.to_node().unwrap();
                    node.downcast_ref::<gsk::OpacityNode>().unwrap().opacity()
                })
            };
            toggle.set_active(false);
            let wide_leaving = draw(1280);
            assert_eq!(wide_leaving.placement.center, wide_start.placement.center);
            assert_eq!(anchors(&wide_leaving), lyrics_anchors);
            body.progress.set(0.4);
            imp.body_box.queue_draw();
            let wide_mid = draw(1280);
            for opacity in icon_opacities(&wide_mid) {
                assert!((opacity - 0.648).abs() < 1e-4);
            }
            assert!(wide_mid.placement.center.x() > wide_start.placement.center.x());
            assert!(
                (wide_mid.placement.center.x() - wide_mid.placement.center.x().round()).abs()
                    > 0.01
            );
            assert_rendered_cover(1280, wide_mid.placement);
            let layer = wide_mid.lyrics.as_ref().unwrap();
            let snapshot = gtk::Snapshot::new();
            layer.snapshot(&snapshot, wide_mid.lyrics_opacity, LyricsFade::Foreground);
            let fade_node = snapshot.to_node().unwrap();
            let normal_blurs = assert_line_blurs(layer.node.clone(), 0);
            let layer_tree = String::from_utf8_lossy(layer.node.serialize().as_ref()).into_owned();
            assert!(
                normal_blurs > 0 || layer_tree.contains("texture {"),
                "expected live or pre-baked depth blur during wide foreground fade"
            );
            assert_eq!(assert_line_blurs(fade_node.clone(), 0), normal_blurs);
            let serialized = fade_node.serialize();
            assert!(!String::from_utf8_lossy(serialized.as_ref()).contains("blend {"));
            let wide_exit = imp.poster_anim.borrow().clone().unwrap();
            wide_exit.skip();
            let poster_anchors = anchors(&draw(1280));
            let assert_metadata_path = |frame: &LyricsBodyFrame, from, to| {
                for ((actual, from), to) in anchors(frame).into_iter().zip(from).zip(to) {
                    let from: graphene::Point = from;
                    let expected = from.interpolate(&to, 0.4);
                    assert!(actual.distance(&expected).0 < 0.01);
                }
            };
            for (from, to) in lyrics_anchors.into_iter().zip(poster_anchors) {
                assert!(to.x() > from.x());
            }
            assert_metadata_path(&wide_mid, lyrics_anchors, poster_anchors);
            toggle.set_active(true);
            assert_eq!(anchors(&draw(1280)), poster_anchors);
            body.progress.set(0.4);
            imp.body_box.queue_draw();
            let wide_return = draw(1280);
            for opacity in icon_opacities(&wide_return) {
                assert!((opacity - 0.352).abs() < 1e-4);
            }
            assert_metadata_path(&wide_return, poster_anchors, lyrics_anchors);
            toggle.set_active(false);
            let reversed = draw(1280);
            assert_eq!(anchors(&reversed), anchors(&wide_return));
            assert_eq!(icon_opacities(&reversed), icon_opacities(&wide_return));
            window.close();
            settings.set_gtk_enable_animations(animations_were_enabled);
        });
    }

    #[test]
    fn track_menu_capabilities_default_hides_all_unwired_shells() {
        let caps = TrackMenuCapabilities::default();
        assert!(!caps.any_enabled());
        assert!(caps.enabled_actions().is_empty());
        assert!(!caps.show_sep_after_library());
        assert!(!caps.show_sep_before_taste());
        for action in TrackMenuAction::ALL {
            assert!(!caps.is_enabled(action));
        }
    }

    #[test]
    fn track_menu_capabilities_filters_items_and_separators_cleanly() {
        let mut caps = TrackMenuCapabilities::none();
        caps.set_enabled(TrackMenuAction::AddToLibrary, true);
        assert!(caps.any_enabled());
        assert!(!caps.show_sep_after_library());
        assert!(!caps.show_sep_before_taste());

        // 仅资料库 + 口味分组时，只显示一个分隔线，不产生双分隔线
        caps.set_enabled(TrackMenuAction::Favorite, true);
        assert!(caps.show_sep_after_library());
        assert!(!caps.show_sep_before_taste());

        // 三组都非空时，两个分隔线都显示
        caps.set_enabled(TrackMenuAction::CreateStation, true);
        assert!(caps.show_sep_after_library());
        assert!(caps.show_sep_before_taste());

        assert_eq!(
            caps.enabled_actions(),
            vec![
                TrackMenuAction::AddToLibrary,
                TrackMenuAction::CreateStation,
                TrackMenuAction::Favorite,
            ]
        );
    }

    #[test]
    fn formats_compact_lyrics_badge_labels_and_cover_side() {
        assert_eq!(
            format_lyrics_badge_label(
                &BitPerfectBadge::BitPerfect {
                    rate_hz: 96_000,
                    bit_depth: 24,
                },
                None
            ),
            "Bit-Perfect · 24/96"
        );
        assert_eq!(
            format_lyrics_badge_label(
                &BitPerfectBadge::NonBitPerfect {
                    track_hz: 44_100,
                    output_hz: 48_000,
                    reason: NonBitPerfectReason::AllowedRatesNotConfigured,
                },
                None
            ),
            "44.1→48 kHz"
        );
        assert_eq!(
            format_lyrics_badge_label(
                &BitPerfectBadge::Inactive,
                Some(&PlaybackError::ClockMismatch {
                    requested_hz: 96_000,
                    actual_hz: 48_000,
                    reason: NonBitPerfectReason::AllowedRatesNotConfigured,
                })
            ),
            "Mismatch"
        );
        assert_eq!(
            format_lyrics_badge_label(&BitPerfectBadge::Inactive, None),
            "Audio"
        );

        assert!((280..=480).contains(&compute_lyrics_cover_side(1280, 800)));
        assert_eq!(compute_lyrics_cover_side(880, 500), 250);
        assert_eq!(compute_lyrics_cover_side(2560, 1440), 720);

        assert!(compute_poster_cover_side(960, 1040) > compute_lyrics_cover_side(960, 1040));
        assert!(compute_poster_cover_side(1280, 800) >= 400);
        assert_eq!(compute_poster_cover_side(2560, 1440), 720);
        assert!((180..=340).contains(&compute_poster_cover_side(640, 900)));

        let m = compute_fullscreen_layout_metrics(1280, 800);
        assert_eq!(m.left_column_width, 576);
        assert_eq!(m.column_gap, 0);
        assert_eq!(m.cover_side, 400);
        assert_eq!(m.seek_bar_width, 400);
        assert_eq!(
            compute_fullscreen_layout_metrics(800, 600).seek_bar_width,
            272
        );
    }

    #[test]
    fn controls_reveal_state_hides_after_idle_while_playing_and_reveals_on_interaction() {
        let mut st = ControlsRevealState::default();
        assert!(st.is_revealed());

        // 暂停时静止也可进入沉浸模式。
        assert_eq!(
            st.on_pointer_leave(),
            RevealTimerAction::Arm(CONTROLS_IDLE_HIDE_DELAY_MS)
        );
        assert!(st.on_idle_timeout());
        assert!(!st.is_revealed());

        // 开始播放且鼠标不在控制区 -> 预约 2.5s 自动隐藏
        assert_eq!(
            st.on_playing_changed(true),
            RevealTimerAction::Arm(CONTROLS_IDLE_HIDE_DELAY_MS)
        );
        assert!(st.is_revealed());
        assert!(st.on_idle_timeout());
        assert!(!st.is_revealed());

        // 鼠标移动回全屏页但未进入控制区 -> 立即淡入 200ms 并重新计 2.5s
        assert_eq!(
            st.on_pointer_motion(false),
            RevealTimerAction::Arm(CONTROLS_IDLE_HIDE_DELAY_MS)
        );
        assert!(st.is_revealed());

        // 鼠标进入控制区 / 拖动进度条 / 拖动音量 / 打开菜单 -> 取消隐藏并常亮
        assert_eq!(st.on_pointer_motion(true), RevealTimerAction::Cancel);
        assert!(!st.on_idle_timeout());
        assert!(st.is_revealed());

        assert_eq!(st.set_dragging_seek(true), RevealTimerAction::Cancel);
        assert_eq!(st.on_pointer_leave(), RevealTimerAction::Cancel);
        assert!(st.is_revealed());
        assert_eq!(
            st.set_dragging_seek(false),
            RevealTimerAction::Arm(CONTROLS_IDLE_HIDE_DELAY_MS)
        );
        assert!(st.on_idle_timeout());
        assert!(!st.is_revealed());

        // 暂停恢复显示
        assert_eq!(
            st.on_playing_changed(false),
            RevealTimerAction::Arm(CONTROLS_IDLE_HIDE_DELAY_MS)
        );
        assert!(st.is_revealed());
    }

    #[test]
    fn meta_icons_optically_center_with_label_ink_and_title_scroll_toggles() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let page = HesperLyricsPage::new();
            let imp = page.imp();
            assert!(page.long_title_scroll());

            let mut snap = playing_snapshot("optical-meta");
            snap.current_track.as_mut().unwrap().title =
                "Very Long Symphony Title For Scroll Toggle ".repeat(6);
            page.bind_snapshot(&snap);
            page.set_has_lyrics(true);
            page.prepare_for_window_size(1280, 800);
            let host = gtk::Window::builder().child(&page).build();
            host.present();

            for (height, artist, album) in [
                (800, "Charlie Puth", "Nine Track Mind"),
                (1000, "Charlie Puth", "Nine Track Mind"),
                (1080, "Charlie Puth", "Nine Track Mind"),
                (1440, "Charlie Puth", "Nine Track Mind"),
                (1080, "gyjpq Melody", "Symphony gjpqy"),
                (1440, "周杰伦", "十一月的萧邦"),
            ] {
                snap.current_track.as_mut().unwrap().artist = artist.to_string();
                snap.current_track.as_mut().unwrap().album = album.to_string();
                page.bind_snapshot(&snap);
                page.prepare_for_window_size(1280, height);
                page.allocate(1280, height, -1, None);

                for (row, icon, label) in [
                    (&*imp.artist_row, &*imp.artist_icon, &*imp.subtitle_label),
                    (&*imp.album_row, &*imp.album_icon, &*imp.album_label),
                ] {
                    let icon_b = icon.compute_bounds(row).unwrap();
                    let label_b = label.compute_bounds(row).unwrap();
                    let layout = label.layout();
                    let probe = layout.copy();
                    if label.text().is_ascii() {
                        // Use a different flat capital for an independent check.
                        probe.set_text("E");
                        assert_eq!(icon_b.center().y(), row.height() as f32 * 0.5);
                    }
                    let (ink, _) = probe.extents();
                    let (_, off_y) = label.layout_offsets();
                    let ink_mid = label_b.y()
                        + off_y as f32
                        + ((layout.baseline() - probe.baseline() + ink.y()) as f32
                            + ink.height() as f32 * 0.5)
                            / gtk::pango::SCALE as f32;
                    assert!(
                        (icon_b.center().y() - ink_mid).abs() <= 0.5,
                        "artist={artist} album={album}: icon_cy={} ink_mid={ink_mid}",
                        icon_b.center().y()
                    );
                    assert_eq!(label_b.x() - icon_b.x() - icon_b.width(), 6.0);
                    assert!((label.color().alpha() - 0.60).abs() <= 0.005);

                    // Measure the rendered ink, not just the GtkImage allocation.
                    let snapshot = gtk::Snapshot::new();
                    row.snapshot_child(icon, &snapshot);
                    let mut mask = gtk::cairo::ImageSurface::create(
                        gtk::cairo::Format::A8,
                        icon.width(),
                        row.height(),
                    )
                    .unwrap();
                    let cr = gtk::cairo::Context::new(&mask).unwrap();
                    snapshot.to_node().unwrap().draw(&cr);
                    drop(cr);
                    let stride = mask.stride() as usize;
                    let data = mask.data().unwrap();
                    let threshold = (icon.color().alpha() * 127.5).round() as u8;
                    let has_ink = |line: &[u8]| line.iter().any(|&a| a >= threshold);
                    let top = data.chunks_exact(stride).position(has_ink).unwrap() as f32;
                    let end = data.chunks_exact(stride).rposition(has_ink).unwrap() as f32 + 1.0;
                    assert!(((end + top) * 0.5 - ink_mid).abs() <= 1.0);
                    assert!((end - top - icon_b.height() * 22.0 / 24.0).abs() <= 1.1);
                    // Outlined mic and disc cover about 22% and 30% of the square.
                    let area = data.iter().map(|&a| f32::from(a)).sum::<f32>()
                        / (255.0 * icon.color().alpha() * icon_b.width() * icon_b.height());
                    assert!(
                        (0.18..0.34).contains(&area),
                        "unexpected icon weight: {area}"
                    );
                }
            }

            page.set_long_title_scroll(false);
            assert!(!page.long_title_scroll());
            assert!(!imp.title_badge_row.is_scrolling());
            assert_eq!(imp.title_badge_row.distance(), 0.0);

            page.set_long_title_scroll(true);
            assert!(page.long_title_scroll());
            host.close();
        });
    }

    // Sample the content independently of the outline. Subpixel positions are
    // significant here: an odd-height glyph on an even-height row may cover
    // half a device pixel on each side. Measure at 1/8 px, with 50% coverage.
    fn check_badge_ink(button: &gtk::MenuButton, icon: &gtk::Image, label: &gtk::Label) {
        const SCALE: i32 = 8;
        let row = button.child().unwrap();
        let parent = row.parent().unwrap();
        // SPlayer-Next 4f6dab8e uses px-2 in QualityControl and px-1.5 in
        // PlayerData. Measure the layout padding separately from ink bearings.
        let fullscreen = button.has_css_class("hesper-lyrics-quality-badge");
        let padding = if fullscreen { 6.0 } else { 8.0 };
        let content = row.compute_bounds(button).unwrap();
        assert_eq!(content.x() - 1.0, padding);
        assert_eq!(
            button.width() as f32 - content.bottom_right().x() - 1.0,
            padding
        );
        let origin = parent.compute_bounds(button).unwrap();
        let snapshot = gtk::Snapshot::new();
        parent.snapshot_child(&row, &snapshot);
        let (w, h) = (button.width() * SCALE, button.height() * SCALE);
        let mut mask = gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, w, h).unwrap();
        {
            let cr = gtk::cairo::Context::new(&mask).unwrap();
            cr.scale(f64::from(SCALE), f64::from(SCALE));
            cr.translate(f64::from(origin.x()), f64::from(origin.y()));
            snapshot.to_node().unwrap().draw(&cr);
        }
        let stride = mask.stride() as usize;
        let pixels = mask.data().unwrap();
        let split = if icon.get_visible() {
            (icon.compute_bounds(button).unwrap().bottom_right().x() + 2.0) * SCALE as f32
        } else {
            0.0
        };
        // Icon and label share the same color. The midpoint of their
        // 4px gap partitions the mask without cutting any glyphs.
        let mut rects = [[w, h, 0, 0]; 2];
        let threshold = label.color().alpha() * 127.5;
        for (y, line) in pixels.chunks_exact(stride).enumerate() {
            for (x, &alpha) in line[..w as usize].iter().enumerate() {
                if f32::from(alpha) < threshold {
                    continue;
                }
                let (x, y) = (x as i32, y as i32);
                let r = &mut rects[usize::from(x as f32 >= split)];
                r[0] = r[0].min(x);
                r[1] = r[1].min(y);
                r[2] = r[2].max(x + 1);
                r[3] = r[3].max(y + 1);
            }
        }
        let first = usize::from(!icon.get_visible());
        let pads =
            rects.map(|[l, t, r, b]| [l, t, w - r, h - b].map(|v| v as f32 / SCALE as f32 - 1.0));
        let case = format!(
            "{} {}×{} insets {:?}",
            label.text(),
            button.width(),
            button.height(),
            &pads[first..]
        );
        for [_, top, _, bottom] in &pads[first..] {
            assert!(*top + *bottom < (button.height() - 2) as f32, "{case}");
            assert!((top - bottom).abs() <= 0.125, "{case}");
        }
        assert!((pads[first][0] - pads[1][2]).abs() <= 0.125, "{case}");
        if icon.get_visible() {
            let painted = (rects[0][3] - rects[0][1]) as f32 / SCALE as f32;
            // Scale the full 12px SVG height by the native viewBox width.
            let (size, width) = match icon.icon_name().as_deref() {
                Some("hesper-dolby-atmos-symbolic") => (13, 17.0),
                Some("hesper-lossless-symbolic") => (16, 19.0),
                other => panic!("unexpected quality icon {other:?}"),
            };
            assert_eq!(icon.pixel_size(), size);
            let expected = size as f32 * 12.0 / width;
            assert!((painted - expected).abs() <= 0.5, "{case} height={painted}");
        }
    }

    #[test]
    fn quality_badge_painted_insets() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let bar = crate::HesperPlayerBar::new();
            let page = HesperLyricsPage::new();
            let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
            root.add_css_class("hesper-window");
            root.add_css_class("hesper-dark");
            root.append(&bar);
            root.append(&page);
            let css = gtk::CssProvider::new();
            let palette =
                crate::palette_pair_from_seed(material_colors::color::Rgb::new(118, 108, 42), &[])
                    .dark;
            css.load_from_string(&crate::generate_palette_css(&palette));
            gtk::style_context_add_provider_for_display(
                &root.display(),
                &css,
                gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
            );
            let host = gtk::Window::builder().child(&root).build();
            let imp = page.imp();
            imp.quality_label_stack.set_transition_duration(0);
            host.present();
            let mut snap = playing_snapshot("badge-insets");
            for (codec, hz) in [
                ("EAC3", 48_000),
                ("FLAC", 96_000),
                ("ALAC", 48_000),
                ("AAC", 44_100),
            ] {
                let track = snap.current_track.as_mut().unwrap();
                track.codec = codec.into();
                track.sample_rate_hz = hz;
                page.bind_snapshot(&snap);
                page.set_has_lyrics(true);
                bar.bind_snapshot(&snap);
                bar.allocate(1200, 86, -1, None);
                check_badge_ink(
                    bar.quality_menu_button(),
                    &bar.imp().quality_icon,
                    &bar.imp().badge_label,
                );
                let label = if imp.quality_label_slot_a.get() {
                    &*imp.quality_label_a
                } else {
                    &*imp.quality_label_b
                };
                assert_eq!(label.text(), bar.compact_badge_text());
                assert_eq!(imp.quality_icon.get_visible(), codec != "AAC");
                for h in [800, 1000, 1080, 1200, 1440] {
                    page.prepare_for_window_size(1920, h);
                    page.allocate(1920, h, -1, None);
                    check_badge_ink(page.quality_badge_button(), &imp.quality_icon, label);
                }
                let ink = palette.lyric_active;
                for (widget, alpha) in [
                    (imp.title_label.upcast_ref::<gtk::Widget>(), 1.0),
                    (imp.subtitle_label.upcast_ref(), 0.6),
                    (imp.album_label.upcast_ref(), 0.6),
                    (imp.artist_icon.upcast_ref(), 0.4),
                    (imp.album_icon.upcast_ref(), 0.4),
                    (label.upcast_ref(), 0.6),
                    (imp.quality_icon.upcast_ref(), 0.6),
                ] {
                    let color = widget.color();
                    assert_eq!(color, gdk::RGBA::new(ink.r, ink.g, ink.b, alpha));
                }
            }
            gtk::style_context_remove_provider_for_display(&root.display(), &css);
            host.close();
        });
    }

    #[test]
    fn quality_badge_falls_back_to_resolved_atmos_tier_in_lockstep_with_player_bar() {
        use crate::player_bar::{HesperPlayerBar, TrackQualityOption};

        crate::run_gtk_test(|| {
            let page = HesperLyricsPage::new();
            let bar = HesperPlayerBar::new();

            // Incomplete snapshot (no decoded channels, neutral badge) for an Atmos track.
            let mut snap = PlaybackSnapshot {
                state: PlaybackState::Playing,
                current_track: Some(am_core::TrackMetadata {
                    track_id: "atmos-track".into(),
                    title: "Spatial Song".into(),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    codec: "UNKNOWN".into(),
                    sample_rate_hz: 0,
                    bit_depth: 0,
                    channels: 0,
                    duration_ms: 200_000,
                }),
                badge: BitPerfectBadge::Inactive,
                ..Default::default()
            };
            let mut state = TrackQualityState {
                track_id: "other-track".into(),
                options: vec![TrackQualityOption {
                    tier: AudioQualityPriority::DolbyAtmos,
                    available: true,
                    active: true,
                    detail: Some("Dolby Atmos".into()),
                }],
                ..Default::default()
            };

            // Track ID mismatch: neither bar nor lyrics page may borrow another track's tier.
            page.bind_snapshot(&snap);
            bar.bind_snapshot(&snap);
            page.set_track_quality_state(Some(&state));
            bar.set_track_quality_state(Some(&state));
            assert_eq!(page.quality_badge_text(), am_core::tr("Audio"));
            assert_eq!(page.quality_badge_text(), bar.compact_badge_text());

            // Matching TrackQualityState resolves Atmos immediately without decoded details.
            state.track_id = "atmos-track".into();
            page.set_track_quality_state(Some(&state));
            bar.set_track_quality_state(Some(&state));
            assert_eq!(page.quality_badge_text(), "Atmos");
            assert_eq!(page.quality_badge_text(), bar.compact_badge_text());
            assert!(page.imp().quality_icon.is_visible());
            assert_eq!(
                page.imp().quality_icon.icon_name().as_deref(),
                Some("hesper-dolby-atmos-symbolic")
            );
            assert_eq!(page.imp().quality_icon.pixel_size(), 13);

            // While switching, the requested option must not overwrite the resolved Atmos tier.
            state.switching = true;
            state.options[0].tier = AudioQualityPriority::Lossless48k;
            page.set_track_quality_state(Some(&state));
            bar.set_track_quality_state(Some(&state));
            assert_eq!(page.quality_badge_text(), "Atmos");
            assert_eq!(page.quality_badge_text(), bar.compact_badge_text());

            // Repeated incomplete snapshot without decoded metadata keeps Atmos (never regresses to Audio).
            page.bind_snapshot(&snap);
            bar.bind_snapshot(&snap);
            assert_eq!(page.quality_badge_text(), "Atmos");
            assert_eq!(page.quality_badge_text(), bar.compact_badge_text());

            // Decoded stream metadata takes precedence over resolved_tier.
            let track = snap.current_track.as_mut().unwrap();
            track.codec = "ALAC".into();
            track.sample_rate_hz = 96_000;
            track.channels = 2;
            page.bind_snapshot(&snap);
            bar.bind_snapshot(&snap);
            assert_eq!(page.quality_badge_text(), "Hi-Res");
            assert_eq!(page.quality_badge_text(), bar.compact_badge_text());

            // Track switch clears decoded_source and ignores the previous track's resolved tier.
            let next_snap = PlaybackSnapshot {
                state: PlaybackState::Playing,
                current_track: Some(am_core::TrackMetadata {
                    track_id: "next-track".into(),
                    title: "Next".into(),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    codec: "UNKNOWN".into(),
                    sample_rate_hz: 0,
                    bit_depth: 0,
                    channels: 0,
                    duration_ms: 180_000,
                }),
                badge: BitPerfectBadge::Inactive,
                ..Default::default()
            };
            page.bind_snapshot(&next_snap);
            bar.bind_snapshot(&next_snap);
            assert_eq!(page.quality_badge_text(), am_core::tr("Audio"));
            assert_eq!(page.quality_badge_text(), bar.compact_badge_text());

            // Atmos fallback works even if set_track_quality_state arrived before bind_snapshot.
            let next_state = TrackQualityState {
                track_id: "next-track".into(),
                options: vec![TrackQualityOption {
                    tier: AudioQualityPriority::DolbyAtmos,
                    available: true,
                    active: true,
                    detail: None,
                }],
                ..Default::default()
            };
            page.set_active_track_id(Some("next-track"));
            page.set_track_quality_state(Some(&next_state));
            bar.set_track_quality_state(Some(&next_state));
            page.bind_snapshot(&next_snap);
            bar.bind_snapshot(&next_snap);
            assert_eq!(page.quality_badge_text(), "Atmos");
            assert_eq!(page.quality_badge_text(), bar.compact_badge_text());
        });
    }

    #[test]
    fn common_parent_additive_blend_wires_external_mode_without_blending_chrome() {
        crate::run_gtk_test(|| {
            let page = HesperLyricsPage::new();
            let lyrics = LyricsView::new(Arc::new(am_core::AtomicClockStore::new()));
            page.mount_lyrics_view(&lyrics);
            assert!(lyrics.external_blend_mode());
            assert!(page.imp().body_box.imp().suppress_lyrics_draw.get());

            let parsed = am_lyrics::parse_ttml(
                r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata">
                <body><div>
                    <p begin="00:00.000" end="00:05.000">additive blend test line</p>
                </div></body>
                </tt>"#,
            )
            .unwrap();
            lyrics.set_lyrics(Some(Arc::new(parsed)));
            lyrics.set_blend_plus_lighter(true);
            page.set_palette(&DynamicPalette::default_dark());
            page.set_has_lyrics(true);
            let mut cover = [0u8; 32 * 32 * 4];
            for (i, px) in cover.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *px = [(i * 7) as u8, 90, 220u8.wrapping_sub(i as u8), 255];
            }
            page.set_cover_mesh(Some(am_lyrics::CoverMesh::from_cover(&cover, 0)));
            page.set_fluid_settings(am_core::FluidSettings {
                engine: am_core::FluidEngine::Mesh,
                frame_rate: am_core::FluidFrameRate::Fps60,
                render_scale: am_core::FluidRenderScale::Full,
                freeze_on_pause: true,
            });

            let win = gtk::Window::builder()
                .default_width(1280)
                .default_height(800)
                .child(&page)
                .build();
            win.present();
            let ctx = glib::MainContext::default();
            for _ in 0..8 {
                ctx.iteration(false);
            }
            page.bind_snapshot(&playing_snapshot("additive-blend"));
            page.set_has_lyrics(true);
            page.prepare_for_window_size(1280, 800);
            for _ in 0..4 {
                ctx.iteration(false);
            }
            page.allocate(1280, 800, -1, None);
            // skip() synchronously emits done, which borrows poster_anim mutably.
            let poster_anim = page.imp().poster_anim.borrow().clone();
            if let Some(anim) = poster_anim {
                anim.skip();
            }
            page.allocate(1280, 800, -1, None);

            let snap = gtk::Snapshot::new();
            win.snapshot_child(&page, &snap);
            let node = snap
                .to_node()
                .expect("lyrics page should produce a render node");
            let serialized = String::from_utf8_lossy(node.serialize().as_ref()).into_owned();
            assert!(
                serialized.contains("cross-fade {") && serialized.contains("color-matrix {"),
                "expected common-parent additive blend node in HesperLyricsPage snapshot (lyrics_slot_vis={}, last_frame_lyrics={}, gl_mesh={}, gl_avail={})",
                page.lyrics_slot().is_visible(),
                page.imp()
                    .body_box
                    .imp()
                    .last_frame
                    .borrow()
                    .as_ref()
                    .is_some_and(|f| f.lyrics.is_some()),
                page.imp()
                    .fluid_bg
                    .get()
                    .is_some_and(|b| b.is_using_gl_mesh()),
                page.imp()
                    .fluid_bg
                    .get()
                    .is_some_and(|b| b.is_gl_available()),
            );
            assert!(
                page.imp()
                    .body_box
                    .imp()
                    .last_frame
                    .borrow()
                    .as_ref()
                    .and_then(|f| f.lyrics.as_ref())
                    .is_some_and(|l| !String::from_utf8_lossy(l.node.serialize().as_ref())
                        .contains("cross-fade {")),
                "retained LyricsLayer inside HesperLyricsBody must stay pure foreground"
            );

            // A descendant must invalidate the page on its own. No allocation, event
            // loop iteration or unrelated label change may rescue a stale ancestor.
            let bg = page.imp().fluid_bg.get().unwrap();
            bg.queue_draw();
            let refreshed = gtk::Snapshot::new();
            win.snapshot_child(&page, &refreshed);
            assert_ne!(
                node.as_ptr(),
                refreshed.to_node().unwrap().as_ptr(),
                "background redraw did not reach the page"
            );
            // Turning off blend_plus_lighter removes the additive blend node cleanly.
            assert_eq!(serialized.matches("cross-fade {").count(), 1);

            lyrics.set_blend_plus_lighter(false);
            assert!(!lyrics.blend_plus_lighter());
            let snap_off = gtk::Snapshot::new();
            win.snapshot_child(&page, &snap_off);
            let node_off = snap_off
                .to_node()
                .expect("lyrics page without additive blend should still render");
            assert!(
                !String::from_utf8_lossy(node_off.serialize().as_ref()).contains("cross-fade {")
            );

            win.close();
            for _ in 0..4 {
                ctx.iteration(false);
            }
        });
    }
}
