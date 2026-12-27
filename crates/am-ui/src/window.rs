//! Blueprint 复合模板 `HesperWindow`、导航视图模型、`UiAction` 通道与 `LyricsView` 挂载窗口。

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use adw::subclass::prelude::*;
use am_core::{
    AudioClockReader, BitPerfectBadge, DynamicPalette, NonBitPerfectReason, OutputRouteMode,
    PlaybackControlState, PlaybackError, PlaybackSnapshot, PlaybackState, RepeatMode,
};
use am_lyrics::LyricsView;
use gtk4 as gtk;
use gtk4::{CompositeTemplate, gdk, gio, glib};
use libadwaita as adw;
use tracing::warn;
use uuid::Uuid;

use crate::artwork::HesperArtworkFrame;
use crate::dialogs::{
    AuthStatus, HesperSettingsPage, OffsetState, WrapperHealth, present_clock_mismatch_dialog,
};
use crate::lyrics_page::{HesperLyricsPage, TrackMenuCapabilities};
use crate::palette::{
    ArtworkLuminance, DynamicCssManager, PalettePair, default_palette_for_scheme, luminance,
    page_surfaces, sync_window_language_class, sync_window_theme_class,
};
use crate::player_bar::{
    HesperPlayerBar, OpticalCenterLayout, format_duration_ms, repeat_mode_icon_name,
    repeat_mode_tooltip,
};

mod artist;
mod collection;
mod context_menu;
mod cover_grid;
mod credits;
pub use credits::{TrackCreditGroup, TrackCredits, TrackCreditsUpdate};
mod discovery;
mod drawer;
mod library;
mod library_artists;
mod library_pagination;
mod models;
pub use models::*;
mod motion;
pub use motion::{MotionRequest, MotionSource, MotionVideoFrame, motion_bucket};
mod nav_row;
mod queue_drag;
mod queue_row;
mod search;
use queue_drag::{
    QueueDragAutoScroller, QueueDragGroup, QueueDropRowKind, attach_queue_drag_source,
};
use queue_row::QueueRow;
pub use search::{SearchMedia, SearchPage, SearchRequest, SearchSection};
mod thumbnails;
pub use thumbnails::COLLECTION_ARTWORK_PX;
use thumbnails::{ThumbKey, Thumbnails, thumbnail_bucket_px};
mod track_table;
mod widgets;
#[cfg(test)]
use artist::{ARTIST_HERO_MAX_HEIGHT, ARTIST_TOP_SONGS_PREVIEW, artist_hero_target_height};
use collection::CollectionPendingRows;
#[cfg(test)]
use collection::{CollectionAudioBadgeKind, resolve_collection_audio_badges};
use context_menu::{EntityContextMenuState, EntityContextTarget};
use cover_grid::{CoverGrid, CoverRail};
use discovery::{CardGeometry, attach_horizontal_edge_pagers, build_horizontal_edge_pager_overlay};
#[cfg(test)]
use discovery::{hold_scroll_step, radial_pager_alpha, shelf_click_step_px};
use library::LibraryContainer;
pub(crate) use track_table::track_table_header_text;
use track_table::{
    TRACK_TABLE_CONTENT_MARGIN, TRACK_TABLE_DIVIDER_END_IN_ROW, TRACK_TABLE_DIVIDER_START_IN_ROW,
    TRACK_TABLE_LIST_MARGIN_END, TRACK_TABLE_LIST_MARGIN_START, TrackTableLayout,
    album_track_number,
};
use widgets::CollectionTextLayout;
pub use widgets::SymbolicAspectIcon;

pub const ARTIST_BLUR_THUMBNAIL_PX: u32 = 96;
pub const ARTIST_HERO_THUMBNAIL_PX: u32 = 1440;
/// 海报与动态视频没有各自的官方焦点时均居中裁剪。
const ARTIST_HERO_DEFAULT_FOCAL_Y: f32 = 0.5;
const ARTIST_LATEST_COVER_PX: i32 = 156;
const ARTIST_HERO_MIN_HEIGHT: i32 = 240;
/// Navigation (docked or overlaid) and the library artist list use the same logical width.
const SIDEBAR_WIDTH_PX: i32 = 256;
/// A 220px pitch gives six regular or five artist covers at 1600px.
const COVER_CARD_PX: i32 = 192;
// Apple Music web uses different crops of the same 4:1 subscriptionHero artwork.
const WIDE_ARTWORK_ASPECT: f64 = 68.0 / 39.0;
const WIDE_ARTWORK_HEIGHT: i32 = COVER_CARD_PX;
const WIDE_ARTWORK_WIDTH: i32 = (WIDE_ARTWORK_HEIGHT as f64 * WIDE_ARTWORK_ASPECT).round() as i32;
const COVER_MIN_SIDE: i32 = 100;
const COVER_CARD_SPACING: i32 = 16;
const COLLECTION_INITIAL_BATCH: usize = 36;
const COLLECTION_SCROLL_BATCH: usize = 36;
const TRACK_SCROLL_PREFETCH_PX: f64 = 640.0;

fn switch_stack_page(stack: &gtk::Stack, name: &str, crossfade_ms: u32) {
    if stack.visible_child_name().as_deref() == Some(name) {
        return;
    }
    let can_animate = crossfade_ms > 0
        && stack.is_mapped()
        && stack
            .visible_child()
            .is_some_and(|c| c.is_mapped() && c.width() > 0 && c.height() > 0)
        && stack.child_by_name(name).is_some();
    if can_animate {
        stack.set_transition_duration(crossfade_ms);
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    } else {
        stack.set_transition_type(gtk::StackTransitionType::None);
    }
    stack.set_visible_child_name(name);
}

mod imp {
    use super::*;

    #[derive(CompositeTemplate)]
    #[template(resource = "/io/github/scsfu/Hesper/ui/window.ui")]
    pub struct HesperWindow {
        #[template_child]
        pub narrow_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub track_columns_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub player_bar_bin: TemplateChild<adw::BreakpointBin>,
        #[template_child]
        pub hide_time_player_bar_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub narrow_player_bar_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub compact_player_bar_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub track_menu_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub queue_drawer_split: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub root_view_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub split_view: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub sidebar_header: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub sidebar_brand_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub sidebar_brand_logo: TemplateChild<gtk::Image>,
        #[template_child]
        pub sidebar_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub sidebar_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub nav_discovery_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_search_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_home_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_new_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_radio_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_library_recently_added_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_artists_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_albums_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_songs_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_library_made_for_you_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_playlists_static_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_playlists_all_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_playlists_favorites_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub nav_playlists_user_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_footer_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub nav_settings_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub content_nav_page: TemplateChild<adw::NavigationPage>,
        #[template_child]
        pub content_toolbar_view: TemplateChild<adw::ToolbarView>,
        #[template_child]
        pub content_header_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub content_header_backdrop: TemplateChild<gtk::Box>,
        #[template_child]
        pub content_header: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub header_title: TemplateChild<adw::WindowTitle>,
        #[template_child]
        pub content_menu_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub content_back_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub content_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub content_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub search_submit_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub search_results_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub search_landing_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub search_results_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub search_landing_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub search_categories_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub search_categories_heading: TemplateChild<gtk::Label>,
        #[template_child]
        pub search_categories_grid: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub search_library: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub search_section_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub search_section_title: TemplateChild<gtk::Label>,
        #[template_child]
        pub search_section_body: TemplateChild<gtk::Box>,
        #[template_child]
        pub search_more: TemplateChild<gtk::Button>,
        #[template_child]
        pub search_results_cards_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub home_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub home_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub home_sign_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub home_content_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub home_shelves_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub new_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub new_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub new_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub new_content_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub new_genres_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_genres_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub new_genres_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub new_genres_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_shelves_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_top_songs_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_top_songs_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub new_top_albums_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_top_albums_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub new_top_albums_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub new_top_albums_box: TemplateChild<CoverRail>,
        #[template_child]
        pub new_top_playlists_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub new_top_playlists_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub new_top_playlists_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub new_top_playlists_box: TemplateChild<CoverRail>,
        #[template_child]
        pub radio_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub radio_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub radio_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub radio_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub radio_content_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub radio_guest_banner: TemplateChild<gtk::Box>,
        #[template_child]
        pub radio_sign_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub radio_shelves_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub library_heading_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_summary_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_refresh_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_sign_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_tabs_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_recently_added_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_recently_added_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_recently_added_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub library_artists_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_artists_panes_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub library_artists_panes: TemplateChild<gtk::Box>,
        #[template_child]
        pub library_artists_master_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_artists_divider: TemplateChild<gtk::Separator>,
        #[template_child]
        pub library_artists_master_scrollbar: TemplateChild<gtk::Scrollbar>,
        #[template_child]
        pub library_artists_detail_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_artists_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub library_artist_open: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_name: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_artist_chevron: TemplateChild<gtk::Image>,
        #[template_child]
        pub library_artist_plain_name: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_artist_play: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_shuffle: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_favorite: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_favorite_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub library_artist_more: TemplateChild<gtk::Button>,
        #[template_child]
        pub library_artist_loading: TemplateChild<gtk::Spinner>,
        #[template_child]
        pub library_artist_status: TemplateChild<gtk::Label>,
        #[template_child]
        pub library_artist_albums: TemplateChild<CoverGrid>,
        pub library_artist_request: Cell<u64>,
        pub library_artist_selection: RefCell<Option<SearchResultItem>>,
        pub library_artist_catalog_id: RefCell<Option<String>>,
        pub library_artist_album_ids: RefCell<Vec<String>>,
        pub library_artist_is_favorite: Cell<Option<bool>>,
        #[template_child]
        pub library_albums_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_albums_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_albums_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub library_songs_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_songs_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_songs_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub library_made_for_you_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_made_for_you_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_made_for_you_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub library_playlists_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub library_playlists_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub library_playlists_grid: TemplateChild<CoverGrid>,
        pub(super) library_pagination: OnceCell<[library_pagination::LibraryPagination; 6]>,
        #[template_child]
        pub collection_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub collection_empty_status: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub collection_sign_in_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub collection_stage: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub collection_header_content: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_tint: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub collection_info_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub collection_artist_links: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub collection_library_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_complete_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_footer: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_footer_meta: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_artwork: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub collection_artwork_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_meta_column: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_title_slot: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_metadata_flow: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub collection_description_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_description_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_description_more_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub collection_actions_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub collection_play_all_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_shuffle_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_queue_all_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub collection_empty_playlist: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub collection_tracks_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub collection_loading_spinner: TemplateChild<adw::Spinner>,
        #[template_child]
        pub artist_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub artist_stage: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub artist_gradient: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub artist_hero: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub artist_scroll_shade: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_hero_controls: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_actions: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_shelves: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_bio_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_artwork: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub artist_blurred_artwork: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub artist_avatar: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub artist_logo: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub artist_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub artist_play_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_favorite_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_favorite_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub artist_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_highlights: TemplateChild<gtk::Grid>,
        #[template_child]
        pub artist_latest_release_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_latest_card_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_latest_artwork: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub artist_latest_album_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_latest_meta_row: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_latest_title: TemplateChild<gtk::Label>,
        #[template_child]
        pub artist_latest_explicit: TemplateChild<gtk::Image>,
        #[template_child]
        pub artist_latest_date: TemplateChild<gtk::Label>,
        #[template_child]
        pub artist_latest_track_count: TemplateChild<gtk::Label>,
        #[template_child]
        pub artist_latest_library_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_top_songs_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_top_songs_more_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_top_songs_list: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub artist_catalog_albums_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_catalog_albums_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub artist_singles_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_singles_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub artist_appears_on_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_appears_on_grid: TemplateChild<CoverGrid>,
        #[template_child]
        pub artist_loading_spinner: TemplateChild<adw::Spinner>,
        #[template_child]
        pub artist_empty_content_status: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub browse_drilldown_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub browse_drilldown_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub browse_drilldown_empty_status: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub browse_drilldown_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub browse_drilldown_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub browse_drilldown_shelves_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub browse_drilldown_songs_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub browse_drilldown_songs_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub settings_page: TemplateChild<HesperSettingsPage>,
        #[template_child]
        pub player_bar: TemplateChild<HesperPlayerBar>,
        #[template_child]
        pub lyrics_page: TemplateChild<HesperLyricsPage>,
        #[template_child]
        pub drawer_tab_up_next: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub drawer_tab_history: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub drawer_clear_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub drawer_close_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub drawer_shuffle_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub drawer_repeat_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub drawer_repeat_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub drawer_repeat_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_autoplay_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub drawer_meta_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub drawer_source_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub drawer_up_next_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub drawer_up_next_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub drawer_up_next_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub drawer_history_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub drawer_history_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub drawer_history_meta_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub drawer_history_subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub drawer_history_list: TemplateChild<gtk::ListBox>,

        pub(super) queue_drag_scroller: OnceCell<Rc<QueueDragAutoScroller>>,
        pub(super) active_queue_drag_group: RefCell<Option<Rc<QueueDragGroup>>>,

        pub lyrics_view: OnceCell<LyricsView>,
        pub lyrics_requested_fullscreen: Cell<bool>,
        pub css_manager: OnceCell<DynamicCssManager>,
        pub action_tx: async_channel::Sender<UiAction>,
        pub action_rx: async_channel::Receiver<UiAction>,
        pub auth_status: RefCell<AuthStatus>,
        pub wrapper_health: RefCell<WrapperHealth>,
        pub current_collection_id: RefCell<Option<String>>,
        pub current_collection_is_playlist: Cell<bool>,
        pub current_collection_in_library: Cell<bool>,
        pub current_collection_can_edit: Cell<Option<bool>>,
        pub current_collection_can_delete: Cell<Option<bool>>,
        pub current_collection_catalog_id: RefCell<Option<String>>,
        pub current_collection_description: RefCell<Option<String>>,
        pub collection_description_expandable: Cell<bool>,
        pub current_collection_is_favorite_songs: Cell<bool>,
        pub pinned_playlist_ids: RefCell<HashSet<String>>,
        pub current_artist_id: RefCell<Option<String>>,
        pub current_artist_catalog_id: RefCell<Option<String>>,
        pub loaded_artist_history_id: Cell<Option<u64>>,
        pub artist_top_songs_restore_request: Cell<Option<u64>>,
        pub current_artist_favorite: Cell<Option<bool>>,
        pub artist_favorite_states: RefCell<HashMap<String, bool>>,
        pub artist_catalog_mappings: RefCell<HashMap<String, String>>,
        pub artist_favorite_pending: RefCell<HashSet<String>>,
        pub current_artist_top_songs: RefCell<Vec<TrackListItem>>,
        pub artist_top_songs_page: RefCell<Option<gtk::Box>>,
        pub artist_top_songs_scroll: RefCell<Option<gtk::ScrolledWindow>>,
        pub artist_top_songs_table: RefCell<Option<gtk::ListBox>>,
        pub artist_load_more: OnceCell<gtk::Button>,
        pub artist_top_songs_artist_label: RefCell<Option<gtk::Label>>,
        pub artist_top_songs_actions: RefCell<Option<gtk::Box>>,
        pub artist_top_songs_status: RefCell<Option<gtk::Label>>,
        pub artist_top_songs_request: Cell<u64>,
        pub current_artist_bio: RefCell<Option<String>>,
        pub current_artist_latest_album: RefCell<Option<SearchResultItem>>,
        pub collection_complete_album: RefCell<Option<String>>,
        pub collection_artwork_color: Cell<Option<(f64, f64, f64)>>,
        pub current_collection_meta_items: RefCell<(Vec<String>, Vec<String>)>,
        pub(super) search: search::SearchState,
        pub active_library_tab: Cell<LibraryTab>,
        pub signed_in: Cell<bool>,
        pub home_loaded_once: Cell<bool>,
        pub selected_new_genre_id: RefCell<Option<String>>,
        pub user_has_navigated: Cell<bool>,
        pub library_tab_caches: RefCell<[LibraryTabCacheSlot; 6]>,
        pub sidebar_playlists: RefCell<Vec<SidebarPlaylistItem>>,
        pub favorite_playlist_id: RefCell<Option<String>>,
        pub current_page: RefCell<SidebarPage>,
        pub detail_request: Cell<u64>,
        pub detail_loading_pending: Cell<bool>,
        pub nav_history: RefCell<Vec<(SidebarPage, Option<u64>)>>,
        pub current_detail: Cell<Option<u64>>,
        pub last_browse_page: RefCell<SidebarPage>,
        pub playback_palette: RefCell<Option<PalettePair>>,
        pub playback_tint_active: Cell<bool>,
        pub artist_artwork_url: RefCell<Option<String>>,
        pub artist_logo_url: RefCell<Option<String>>,
        pub(super) artist_artwork_keys: RefCell<Option<(ThumbKey, ThumbKey)>>,
        pub page_luminance: Cell<f32>,
        pub collection_artwork_url: RefCell<Option<String>>,
        pub detail_artwork_palettes: RefCell<VecDeque<(String, PalettePair)>>,
        pub global_palette: RefCell<Option<DynamicPalette>>,
        pub lyrics_palette: RefCell<Option<DynamicPalette>>,
        pub suppress_drawer_sync: Cell<bool>,
        pub suppress_mode_sync: Cell<bool>,
        pub suppress_page_persist: Cell<bool>,
        pub applying_language: Cell<bool>,
        pub(super) motion: motion::MotionArtwork,
        pub long_title_scroll: Cell<bool>,
        pub playback_controls: Cell<PlaybackControlState>,
        pub queue_source_header: RefCell<Option<String>>,
        pub queue_has_manual: Cell<bool>,
        pub queue_has_autoplay: Cell<bool>,
        pub active_drawer_tab: Cell<DrawerTab>,
        pub queue_count: Cell<usize>,
        pub history_count: Cell<usize>,
        pub(super) thumbnails: Thumbnails,
        pub collection_thumb_slots:
            RefCell<HashMap<String, Vec<glib::WeakRef<HesperArtworkFrame>>>>,
        pub pinned_artist_ids: RefCell<HashSet<String>>,
        pub pinned_album_ids: RefCell<HashSet<String>>,
        pub pinned_song_ids: RefCell<HashSet<String>>,
        pub favorited_collection_ids: RefCell<HashSet<String>>,
        pub track_row_indicators:
            RefCell<HashMap<String, Vec<glib::WeakRef<crate::HesperEqIndicator>>>>,
        pub track_row_widgets: RefCell<HashMap<String, Vec<glib::WeakRef<gtk::Widget>>>>,
        pub active_track_row: RefCell<Option<(String, &'static str, bool)>>,
        pub loading_track_row: RefCell<Option<String>>,
        pub collection_render_gen: Cell<u64>,
        pub collection_append_queued: Cell<bool>,
        pub(super) collection_pending_rows: RefCell<Option<super::CollectionPendingRows>>,
        pub(super) library_songs_pending_rows: RefCell<VecDeque<SearchResultItem>>,
        pub(super) track_table_state: super::track_table::TrackTableState,
        pub(super) entity_context_menu: EntityContextMenuState,
    }

    impl Default for HesperWindow {
        fn default() -> Self {
            let (action_tx, action_rx) = async_channel::unbounded();
            Self {
                narrow_breakpoint: Default::default(),
                track_columns_breakpoint: Default::default(),
                player_bar_bin: Default::default(),
                hide_time_player_bar_breakpoint: Default::default(),
                narrow_player_bar_breakpoint: Default::default(),
                compact_player_bar_breakpoint: Default::default(),
                toast_overlay: Default::default(),
                track_menu_overlay: Default::default(),
                queue_drawer_split: Default::default(),
                root_view_stack: Default::default(),
                split_view: Default::default(),
                sidebar_header: Default::default(),
                sidebar_brand_box: Default::default(),
                sidebar_brand_logo: Default::default(),
                sidebar_title_label: Default::default(),
                sidebar_scroll: Default::default(),
                nav_discovery_list: Default::default(),
                nav_search_row: Default::default(),
                nav_home_row: Default::default(),
                nav_new_row: Default::default(),
                nav_radio_row: Default::default(),
                nav_library_list: Default::default(),
                nav_library_recently_added_row: Default::default(),
                nav_library_artists_row: Default::default(),
                nav_library_albums_row: Default::default(),
                nav_library_songs_row: Default::default(),
                nav_library_made_for_you_row: Default::default(),
                nav_playlists_static_list: Default::default(),
                nav_playlists_all_row: Default::default(),
                nav_playlists_favorites_row: Default::default(),
                nav_playlists_user_list: Default::default(),
                nav_footer_list: Default::default(),
                nav_settings_row: Default::default(),
                content_nav_page: Default::default(),
                content_toolbar_view: Default::default(),
                content_header_overlay: Default::default(),
                content_header_backdrop: Default::default(),
                content_header: Default::default(),
                header_title: Default::default(),
                content_menu_button: Default::default(),
                content_back_button: Default::default(),
                content_refresh_btn: Default::default(),
                content_stack: Default::default(),
                search_entry: Default::default(),
                search_submit_button: Default::default(),
                search_results_stack: Default::default(),
                search_landing_scroll: Default::default(),
                search_results_scroll: Default::default(),
                search_landing_status_label: Default::default(),
                search_categories_section: Default::default(),
                search_categories_heading: Default::default(),
                search_categories_grid: Default::default(),
                search_library: Default::default(),
                search_section_scroll: Default::default(),
                search_section_title: Default::default(),
                search_section_body: Default::default(),
                search_more: Default::default(),
                search_results_cards_box: Default::default(),
                home_stack: Default::default(),
                home_scroll: Default::default(),
                home_sign_in_btn: Default::default(),
                home_refresh_btn: Default::default(),
                home_status_label: Default::default(),
                home_content_refresh_btn: Default::default(),
                home_shelves_box: Default::default(),
                new_stack: Default::default(),
                new_scroll: Default::default(),
                new_refresh_btn: Default::default(),
                new_status_label: Default::default(),
                new_content_refresh_btn: Default::default(),
                new_genres_section: Default::default(),
                new_genres_overlay: Default::default(),
                new_genres_scroll: Default::default(),
                new_genres_box: Default::default(),
                new_shelves_box: Default::default(),
                new_top_songs_section: Default::default(),
                new_top_songs_list: Default::default(),
                new_top_albums_section: Default::default(),
                new_top_albums_overlay: Default::default(),
                new_top_albums_scroll: Default::default(),
                new_top_albums_box: Default::default(),
                new_top_playlists_section: Default::default(),
                new_top_playlists_overlay: Default::default(),
                new_top_playlists_scroll: Default::default(),
                new_top_playlists_box: Default::default(),
                radio_stack: Default::default(),
                radio_scroll: Default::default(),
                radio_refresh_btn: Default::default(),
                radio_status_label: Default::default(),
                radio_content_refresh_btn: Default::default(),
                radio_guest_banner: Default::default(),
                radio_sign_in_btn: Default::default(),
                radio_shelves_box: Default::default(),
                library_heading_label: Default::default(),
                library_summary_label: Default::default(),
                library_refresh_btn: Default::default(),
                library_stack: Default::default(),
                library_sign_in_btn: Default::default(),
                library_tabs_stack: Default::default(),
                library_recently_added_stack: Default::default(),
                library_recently_added_scroll: Default::default(),
                library_recently_added_grid: Default::default(),
                library_artists_stack: Default::default(),
                library_artists_panes_overlay: Default::default(),
                library_artists_panes: Default::default(),
                library_artists_master_scroll: Default::default(),
                library_artists_divider: Default::default(),
                library_artists_master_scrollbar: Default::default(),
                library_artists_detail_scroll: Default::default(),
                library_artists_list: Default::default(),
                library_artist_open: Default::default(),
                library_artist_name: Default::default(),
                library_artist_chevron: Default::default(),
                library_artist_plain_name: Default::default(),
                library_artist_play: Default::default(),
                library_artist_shuffle: Default::default(),
                library_artist_favorite: Default::default(),
                library_artist_favorite_icon: Default::default(),
                library_artist_more: Default::default(),
                library_artist_loading: Default::default(),
                library_artist_status: Default::default(),
                library_artist_albums: Default::default(),
                library_artist_request: Default::default(),
                library_artist_selection: Default::default(),
                library_artist_catalog_id: Default::default(),
                library_artist_album_ids: Default::default(),
                library_artist_is_favorite: Default::default(),
                library_albums_stack: Default::default(),
                library_albums_scroll: Default::default(),
                library_albums_grid: Default::default(),
                library_songs_stack: Default::default(),
                library_songs_scroll: Default::default(),
                library_songs_list: Default::default(),
                library_made_for_you_stack: Default::default(),
                library_made_for_you_scroll: Default::default(),
                library_made_for_you_grid: Default::default(),
                library_playlists_stack: Default::default(),
                library_playlists_scroll: Default::default(),
                library_playlists_grid: Default::default(),
                library_pagination: Default::default(),
                collection_stack: Default::default(),
                collection_empty_status: Default::default(),
                collection_sign_in_btn: Default::default(),
                collection_scroll: Default::default(),
                collection_stage: Default::default(),
                collection_header_content: Default::default(),
                collection_tint: Default::default(),
                collection_info_scroll: Default::default(),
                collection_artist_links: Default::default(),
                collection_library_btn: Default::default(),
                collection_complete_btn: Default::default(),
                collection_footer: Default::default(),
                collection_footer_meta: Default::default(),
                collection_artwork: Default::default(),
                collection_artwork_row: Default::default(),
                collection_meta_column: Default::default(),
                collection_title_slot: Default::default(),
                collection_title_label: Default::default(),
                collection_subtitle_label: Default::default(),
                collection_metadata_flow: Default::default(),
                collection_description_row: Default::default(),
                collection_description_label: Default::default(),
                collection_description_more_label: Default::default(),
                collection_actions_box: Default::default(),
                collection_play_all_btn: Default::default(),
                collection_shuffle_btn: Default::default(),
                collection_queue_all_btn: Default::default(),
                collection_more_btn: Default::default(),
                collection_empty_playlist: Default::default(),
                collection_tracks_list: Default::default(),
                collection_loading_spinner: Default::default(),
                artist_stack: Default::default(),
                artist_stage: Default::default(),
                artist_gradient: Default::default(),
                artist_scroll: Default::default(),
                artist_hero: Default::default(),
                artist_scroll_shade: Default::default(),
                artist_hero_controls: Default::default(),
                artist_actions: Default::default(),
                artist_shelves: Default::default(),
                artist_bio_btn: Default::default(),
                artist_artwork: Default::default(),
                artist_blurred_artwork: Default::default(),
                artist_avatar: Default::default(),
                artist_logo: Default::default(),
                artist_title_label: Default::default(),
                artist_play_btn: Default::default(),
                artist_favorite_btn: Default::default(),
                artist_favorite_icon: Default::default(),
                artist_more_btn: Default::default(),
                artist_highlights: Default::default(),
                artist_latest_release_section: Default::default(),
                artist_latest_card_box: Default::default(),
                artist_latest_artwork: Default::default(),
                artist_latest_album_btn: Default::default(),
                artist_latest_meta_row: Default::default(),
                artist_latest_title: Default::default(),
                artist_latest_explicit: Default::default(),
                artist_latest_date: Default::default(),
                artist_latest_track_count: Default::default(),
                artist_latest_library_btn: Default::default(),
                artist_top_songs_section: Default::default(),
                artist_top_songs_more_btn: Default::default(),
                artist_top_songs_list: Default::default(),
                artist_catalog_albums_section: Default::default(),
                artist_catalog_albums_grid: Default::default(),
                artist_singles_section: Default::default(),
                artist_singles_grid: Default::default(),
                artist_appears_on_section: Default::default(),
                artist_appears_on_grid: Default::default(),
                artist_loading_spinner: Default::default(),
                artist_empty_content_status: Default::default(),
                browse_drilldown_stack: Default::default(),
                browse_drilldown_scroll: Default::default(),
                browse_drilldown_empty_status: Default::default(),
                browse_drilldown_title_label: Default::default(),
                browse_drilldown_subtitle_label: Default::default(),
                browse_drilldown_shelves_box: Default::default(),
                browse_drilldown_songs_section: Default::default(),
                browse_drilldown_songs_list: Default::default(),
                settings_page: Default::default(),
                player_bar: Default::default(),
                lyrics_page: Default::default(),
                drawer_tab_up_next: Default::default(),
                drawer_tab_history: Default::default(),
                drawer_clear_btn: Default::default(),
                drawer_close_btn: Default::default(),
                drawer_shuffle_btn: Default::default(),
                drawer_repeat_btn: Default::default(),
                drawer_repeat_icon: Default::default(),
                drawer_repeat_label: Default::default(),
                drawer_autoplay_btn: Default::default(),
                drawer_meta_box: Default::default(),
                drawer_source_label: Default::default(),
                drawer_subtitle_label: Default::default(),
                drawer_stack: Default::default(),
                drawer_up_next_stack: Default::default(),
                drawer_up_next_scroll: Default::default(),
                drawer_up_next_list: Default::default(),
                drawer_history_stack: Default::default(),
                drawer_history_scroll: Default::default(),
                drawer_history_meta_box: Default::default(),
                drawer_history_subtitle_label: Default::default(),
                drawer_history_list: Default::default(),
                queue_drag_scroller: OnceCell::new(),
                active_queue_drag_group: RefCell::new(None),
                lyrics_view: OnceCell::new(),
                lyrics_requested_fullscreen: Cell::new(false),
                css_manager: OnceCell::new(),
                action_tx,
                action_rx,
                auth_status: RefCell::new(AuthStatus::default()),
                wrapper_health: RefCell::new(WrapperHealth::default()),
                current_collection_id: RefCell::new(None),
                current_collection_is_playlist: Cell::new(false),
                current_collection_in_library: Cell::new(false),
                current_collection_can_edit: Cell::new(None),
                current_collection_can_delete: Cell::new(None),
                current_collection_catalog_id: RefCell::new(None),
                current_collection_description: RefCell::new(None),
                collection_description_expandable: Cell::new(false),
                current_collection_is_favorite_songs: Cell::new(false),
                pinned_playlist_ids: RefCell::new(HashSet::new()),
                current_artist_id: RefCell::new(None),
                current_artist_catalog_id: RefCell::new(None),
                loaded_artist_history_id: Cell::new(None),
                artist_top_songs_restore_request: Cell::new(None),
                current_artist_favorite: Cell::new(None),
                artist_favorite_states: RefCell::default(),
                artist_catalog_mappings: RefCell::default(),
                artist_favorite_pending: RefCell::default(),
                current_artist_top_songs: RefCell::new(Vec::new()),
                artist_top_songs_page: RefCell::new(None),
                artist_top_songs_scroll: RefCell::new(None),
                artist_top_songs_table: RefCell::new(None),
                artist_load_more: OnceCell::new(),
                artist_top_songs_artist_label: RefCell::new(None),
                artist_top_songs_actions: RefCell::new(None),
                artist_top_songs_status: RefCell::new(None),
                artist_top_songs_request: Cell::new(0),
                current_artist_bio: RefCell::new(None),
                current_artist_latest_album: RefCell::new(None),
                collection_complete_album: RefCell::new(None),
                collection_artwork_color: Cell::new(None),
                current_collection_meta_items: RefCell::new((Vec::new(), Vec::new())),
                search: Default::default(),
                active_library_tab: Cell::new(LibraryTab::Songs),
                signed_in: Cell::new(false),
                home_loaded_once: Cell::new(false),
                selected_new_genre_id: RefCell::new(None),
                user_has_navigated: Cell::new(false),
                library_tab_caches: RefCell::new(Default::default()),
                sidebar_playlists: RefCell::new(Vec::new()),
                favorite_playlist_id: RefCell::new(None),
                current_page: RefCell::new(SidebarPage::New),
                detail_request: Cell::new(0),
                detail_loading_pending: Cell::new(false),
                nav_history: RefCell::new(Vec::new()),
                current_detail: Cell::new(None),
                last_browse_page: RefCell::new(SidebarPage::New),
                playback_palette: RefCell::default(),
                playback_tint_active: Cell::default(),
                artist_artwork_url: RefCell::default(),
                artist_logo_url: RefCell::default(),
                artist_artwork_keys: RefCell::default(),
                page_luminance: Cell::new(0.08),
                collection_artwork_url: RefCell::default(),
                detail_artwork_palettes: RefCell::default(),
                global_palette: RefCell::default(),
                lyrics_palette: RefCell::default(),
                suppress_drawer_sync: Cell::new(false),
                suppress_mode_sync: Cell::new(false),
                suppress_page_persist: Cell::new(false),
                applying_language: Cell::new(false),
                motion: Default::default(),
                long_title_scroll: Cell::new(true),
                playback_controls: Cell::new(PlaybackControlState::default()),
                queue_source_header: RefCell::new(None),
                queue_has_manual: Cell::new(false),
                queue_has_autoplay: Cell::new(false),
                active_drawer_tab: Cell::new(DrawerTab::UpNext),
                queue_count: Cell::new(0),
                history_count: Cell::new(0),
                thumbnails: Thumbnails::default(),
                collection_thumb_slots: RefCell::new(HashMap::new()),
                pinned_artist_ids: RefCell::new(HashSet::new()),
                pinned_album_ids: RefCell::new(HashSet::new()),
                pinned_song_ids: RefCell::new(HashSet::new()),
                favorited_collection_ids: RefCell::new(HashSet::new()),
                track_row_indicators: RefCell::new(HashMap::new()),
                track_row_widgets: RefCell::new(HashMap::new()),
                active_track_row: RefCell::new(None),
                loading_track_row: RefCell::new(None),
                collection_render_gen: Cell::new(0),
                collection_append_queued: Cell::new(false),
                collection_pending_rows: RefCell::new(None),
                library_songs_pending_rows: RefCell::new(VecDeque::new()),
                track_table_state: Default::default(),
                entity_context_menu: Default::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperWindow {
        const NAME: &'static str = "HesperWindow";
        type Type = super::HesperWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            HesperArtworkFrame::ensure_type();
            CoverGrid::ensure_type();
            CoverRail::ensure_type();
            nav_row::NavRowBox::ensure_type();
            widgets::WrappedRow::ensure_type();
            HesperPlayerBar::ensure_type();
            HesperLyricsPage::ensure_type();
            HesperSettingsPage::ensure_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for HesperWindow {}
    impl WidgetImpl for HesperWindow {}
    impl WindowImpl for HesperWindow {}
    impl ApplicationWindowImpl for HesperWindow {}
    impl AdwApplicationWindowImpl for HesperWindow {}
}

glib::wrapper! {
    /// Hesper 主窗口（加载 Blueprint `.ui` 并直接挂载自管滚动的 [`LyricsView`]）。
    pub struct HesperWindow(ObjectSubclass<imp::HesperWindow>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gtk::gio::ActionGroup, gtk::gio::ActionMap, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl HesperWindow {
    /// 构造主窗口，直接挂载 [`LyricsView`] 并绑定 `AdwStyleManager` 明暗主题与色板同步。
    pub fn new(app: &adw::Application, clock_reader: Arc<dyn AudioClockReader>) -> Self {
        let window: Self = glib::Object::builder().property("application", app).build();

        let _ = window.imp().css_manager.set(DynamicCssManager::new());

        let lyrics_view = LyricsView::new(Arc::clone(&clock_reader));
        // 冻结契约：直接加入普通 Box 槽位，严禁外套 GtkScrolledWindow，且保留 hexpand/vexpand/Overflow::Hidden。
        window.imp().lyrics_page.mount_lyrics_view(&lyrics_view);
        let _ = window.imp().lyrics_view.set(lyrics_view.clone());

        window
            .imp()
            .player_bar
            .set_clock_reader(Arc::clone(&clock_reader));
        window.imp().lyrics_page.set_clock_reader(clock_reader);
        window
            .imp()
            .player_bar
            .set_action_sender(window.imp().action_tx.clone());
        window
            .imp()
            .lyrics_page
            .set_action_sender(window.imp().action_tx.clone());
        window
            .imp()
            .settings_page
            .set_action_sender(window.imp().action_tx.clone());
        window
            .imp()
            .settings_page
            .set_cache_summary("0 B (0 files)", false);
        window.wire_signals(&lyrics_view);

        let open_settings_action = gio::SimpleAction::new("open-settings", None);
        let win_weak_act = window.downgrade();
        open_settings_action.connect_activate(move |_, _| {
            if let Some(win) = win_weak_act.upgrade() {
                win.set_lyrics_open(false);
                win.navigate_to(SidebarPage::Settings);
            }
        });
        window.add_action(&open_settings_action);
        app.set_accels_for_action("win.open-settings", &["<Primary>comma"]);

        let style_manager = adw::StyleManager::default();
        sync_window_language_class(&window, am_core::active_language());
        window.refresh_palettes();
        window.sync_drawer_subtitle();

        let win_weak = window.downgrade();
        style_manager.connect_dark_notify(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.refresh_palettes();
            }
        });

        let imp = window.imp();
        // AdwToolbarView wraps both bar slots in GtkWindowHandle. Disable only
        // the bottom wrapper's titlebar gestures, leaving the player's own
        // buttons, sliders and touch handling untouched.
        if let Some(handle) = imp
            .player_bar_bin
            .ancestor(gtk::WindowHandle::static_type())
        {
            for obj in handle.observe_controllers().snapshot() {
                if (obj.is::<gtk::GestureDrag>() || obj.is::<gtk::GestureClick>())
                    && let Some(gesture) = obj.downcast_ref::<gtk::Gesture>()
                {
                    gesture.set_propagation_phase(gtk::PropagationPhase::None);
                }
            }
        }
        imp.split_view
            .set_min_sidebar_width(f64::from(SIDEBAR_WIDTH_PX));
        imp.split_view
            .set_max_sidebar_width(f64::from(SIDEBAR_WIDTH_PX));
        imp.library_artists_master_scroll
            .set_width_request(SIDEBAR_WIDTH_PX);
        let header_height_group = gtk::SizeGroup::new(gtk::SizeGroupMode::Vertical);
        header_height_group.add_widget(&*imp.sidebar_header);
        header_height_group.add_widget(&*imp.content_header);
        imp.artist_stage
            .set_measure_overlay(&*imp.artist_scroll, true);
        for frame in [
            &*imp.collection_artwork,
            &*imp.artist_artwork,
            &*imp.artist_blurred_artwork,
            &*imp.artist_avatar,
            &*imp.artist_logo,
            &*imp.artist_latest_artwork,
            imp.lyrics_page.cover_frame(),
        ] {
            window.watch_thumbnail(frame);
        }
        imp.collection_artwork.set_fixed_size(224);
        // Scroll overflowing credits at their measured ink height. The minimum
        // of an ellipsized inline label may only be the dots.
        if let Some(viewport) = imp
            .collection_info_scroll
            .child()
            .and_downcast::<gtk::Viewport>()
        {
            viewport.set_vscroll_policy(gtk::ScrollablePolicy::Natural);
        }
        imp.collection_meta_column
            .set_spacing(widgets::COLLECTION_INK_GAP);
        imp.collection_title_slot
            .set_layout_manager(Some(CollectionTextLayout::new(0)));
        imp.collection_description_row
            .set_layout_manager(Some(CollectionTextLayout::new(
                imp.collection_description_row.spacing(),
            )));
        let desc_click = gtk::GestureClick::new();
        let win_weak = window.downgrade();
        desc_click.connect_released(move |_, _, _, _| {
            if let Some(win) = win_weak.upgrade()
                && win.imp().collection_description_expandable.get()
            {
                win.present_collection_description_dialog();
            }
        });
        imp.collection_description_row.add_controller(desc_click);
        let win_weak = window.downgrade();
        imp.collection_scroll
            .hadjustment()
            .connect_page_size_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_collection_description_truncation();
                }
            });
        imp.collection_header_content
            .set_margin_start(TRACK_TABLE_CONTENT_MARGIN);
        imp.collection_header_content
            .set_margin_end(TRACK_TABLE_CONTENT_MARGIN);
        if let Some(container) = imp
            .collection_tracks_list
            .parent()
            .and_downcast::<gtk::Box>()
        {
            container.set_margin_start(TRACK_TABLE_LIST_MARGIN_START);
            container.set_margin_end(TRACK_TABLE_LIST_MARGIN_END);
        }
        if let Some(container) = imp.library_songs_list.parent().and_downcast::<gtk::Box>() {
            container.set_margin_start(TRACK_TABLE_LIST_MARGIN_START);
            container.set_margin_end(TRACK_TABLE_LIST_MARGIN_END);
        }
        for widget in [
            imp.collection_footer.upcast_ref::<gtk::Widget>(),
            imp.collection_empty_playlist.upcast_ref(),
        ] {
            widget.set_margin_start(TRACK_TABLE_DIVIDER_START_IN_ROW);
            widget.set_margin_end(TRACK_TABLE_DIVIDER_END_IN_ROW);
        }
        imp.collection_stage
            .set_measure_overlay(&*imp.collection_scroll, true);
        for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
            // Scroll already blends the two layers. Never fade either through its placeholder.
            artwork.set_transition_enabled(false);
            artwork.set_responsive_dimensions(
                32,
                32,
                ARTIST_HERO_MIN_HEIGHT - 2,
                ARTIST_HERO_MIN_HEIGHT - 2,
                None,
            );
            artwork.set_vertical_focal_point(ARTIST_HERO_DEFAULT_FOCAL_Y);
        }
        imp.artist_blurred_artwork.hide_placeholder_icon();
        imp.artist_logo.hide_placeholder_icon();
        imp.artist_logo.set_transition_enabled(false);
        imp.artist_logo
            .set_responsive_dimensions(32, 32, 24, 24, None);
        imp.artist_logo.set_picture_fit(gtk::ContentFit::Contain);
        // The label remains the accessible title and the fallback until the
        // PNG has actually decoded, including when a request fails.
        let title = imp.artist_title_label.downgrade();
        imp.artist_logo
            .picture()
            .unwrap()
            .connect_paintable_notify(move |picture| {
                if let Some(title) = title.upgrade() {
                    title.set_opacity(if picture.paintable().is_some() {
                        0.0
                    } else {
                        1.0
                    });
                }
            });
        imp.artist_latest_artwork
            .set_fixed_size(ARTIST_LATEST_COVER_PX);
        window.set_signed_in(false);
        window.restore_startup_page(SidebarPage::New);

        window
    }

    fn emit_action(&self, action: UiAction) {
        let _ = self.imp().action_tx.try_send(action);
    }

    fn wire_detail_prefetch(
        &self,
        widget: &impl IsA<gtk::Widget>,
        action: impl Fn() -> Option<UiAction> + 'static,
    ) {
        let controller = gtk::EventControllerMotion::new();
        let pending = Rc::new(RefCell::new(None::<glib::SourceId>));
        let entering = Rc::clone(&pending);
        let widget_weak = widget.as_ref().downgrade();
        let sender = self.imp().action_tx.clone();
        controller.connect_enter(move |_, _, _| {
            let Some(action) = action() else {
                return;
            };
            let (queued, sender, action, widget) = (
                Rc::clone(&entering),
                sender.clone(),
                action,
                widget_weak.clone(),
            );
            let source = glib::timeout_add_local_once(Duration::from_millis(200), move || {
                queued.borrow_mut().take();
                if widget.upgrade().is_some_and(|widget| widget.is_mapped()) {
                    let _ = sender.try_send(action);
                }
            });
            if let Some(previous) = entering.borrow_mut().replace(source) {
                previous.remove();
            }
        });
        let leaving = Rc::clone(&pending);
        controller.connect_leave(move |_| {
            if let Some(source) = leaving.borrow_mut().take() {
                source.remove();
            }
        });
        widget.connect_unmap(move |_| {
            if let Some(source) = pending.borrow_mut().take() {
                source.remove();
            }
        });
        widget.add_controller(controller);
    }

    fn wire_signals(&self, lyrics_view: &LyricsView) {
        let imp = self.imp();

        let win_weak = self.downgrade();
        imp.track_columns_breakpoint.connect_apply(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.set_track_columns_compact(true);
            }
        });
        let win_weak = self.downgrade();
        imp.track_columns_breakpoint.connect_unapply(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.set_track_columns_compact(false);
            }
        });

        imp.content_header_overlay
            .set_measure_overlay(&*imp.content_header, true);
        clear_adw_header_box_spacing(imp.content_header.upcast_ref());
        let win_weak = self.downgrade();
        imp.settings_page.connect_subpage_changed(move || {
            if let Some(win) = win_weak.upgrade() {
                win.sync_content_header();
            }
        });
        let win_weak = self.downgrade();
        imp.settings_page.connect_scroll_changed(move || {
            if let Some(win) = win_weak.upgrade() {
                win.sync_content_header_foreground();
            }
        });
        let win_weak = self.downgrade();
        imp.content_stack
            .connect_visible_child_name_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_content_header();
                    win.refresh_palettes();
                }
            });
        for stack in [&imp.artist_stack, &imp.collection_stack] {
            let win_weak = self.downgrade();
            stack.connect_visible_child_name_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_content_header();
                    win.refresh_palettes();
                }
            });
        }
        for stack in [
            &imp.home_stack,
            &imp.new_stack,
            &imp.radio_stack,
            &imp.search_results_stack,
            &imp.library_stack,
            &imp.library_tabs_stack,
            &imp.library_recently_added_stack,
            &imp.library_artists_stack,
            &imp.library_albums_stack,
            &imp.library_songs_stack,
            &imp.library_made_for_you_stack,
            &imp.library_playlists_stack,
            &imp.browse_drilldown_stack,
        ] {
            let win_weak = self.downgrade();
            stack.connect_visible_child_name_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_content_header();
                }
            });
        }
        for scroller in [
            &imp.search_landing_scroll,
            &imp.search_results_scroll,
            &imp.search_section_scroll,
            &imp.home_scroll,
            &imp.new_scroll,
            &imp.radio_scroll,
            &imp.library_recently_added_scroll,
            &imp.library_artists_master_scroll,
            &imp.library_artists_detail_scroll,
            &imp.library_albums_scroll,
            &imp.library_songs_scroll,
            &imp.library_made_for_you_scroll,
            &imp.library_playlists_scroll,
            &imp.collection_scroll,
            &imp.browse_drilldown_scroll,
        ] {
            let win_weak = self.downgrade();
            scroller.vadjustment().connect_value_changed(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.sync_content_header_foreground();
                }
            });
        }
        let win_weak = self.downgrade();
        imp.content_nav_page.connect_title_notify(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.sync_content_header();
            }
        });
        if imp.split_view.is_collapsed() {
            imp.split_view.add_css_class("hesper-sidebar-collapsed");
        }
        let win_weak = self.downgrade();
        imp.split_view.connect_collapsed_notify(move |split| {
            if split.is_collapsed() {
                split.add_css_class("hesper-sidebar-collapsed");
            } else {
                split.remove_css_class("hesper-sidebar-collapsed");
            }
            if let Some(win) = win_weak.upgrade() {
                if split.is_collapsed() && win.is_queue_drawer_open() {
                    split.set_show_sidebar(false);
                }
                win.sync_content_header();
            }
        });
        let queue_split = imp.queue_drawer_split.downgrade();
        imp.split_view.connect_show_sidebar_notify(move |split| {
            if split.is_collapsed()
                && split.shows_sidebar()
                && let Some(queue_split) = queue_split.upgrade()
            {
                queue_split.set_show_sidebar(false);
            }
        });
        let split = imp.split_view.downgrade();
        imp.content_menu_button.connect_clicked(move |_| {
            if let Some(split) = split.upgrade() {
                split.set_show_sidebar(!split.shows_sidebar());
            }
        });
        let win_weak = self.downgrade();
        imp.content_back_button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                let imp = win.imp();
                if win.showing_account_subpage() {
                    imp.settings_page.pop_to_root();
                } else if win.can_navigate_back() {
                    imp.user_has_navigated.set(true);
                    win.navigate_back();
                }
            }
        });
        let win_weak = self.downgrade();
        imp.content_refresh_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.trigger_active_page_refresh();
            }
        });
        let win_weak = self.downgrade();
        imp.collection_scroll
            .vadjustment()
            .connect_value_changed(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.schedule_collection_rows_append();
                }
            });
        let win_weak = self.downgrade();
        imp.collection_scroll
            .vadjustment()
            .connect_page_size_notify(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.schedule_collection_rows_append();
                }
            });

        let win_weak = self.downgrade();
        imp.player_bar_bin
            .connect_current_breakpoint_notify(move |bin| {
                if let Some(win) = win_weak.upgrade() {
                    let imp = win.imp();
                    let breakpoint = bin.current_breakpoint();
                    let compact = breakpoint.as_ref() == Some(&*imp.compact_player_bar_breakpoint);
                    let narrow = breakpoint.as_ref() == Some(&*imp.narrow_player_bar_breakpoint);
                    let show_time = breakpoint.is_none();
                    let show_quality = !compact && !narrow;
                    imp.player_bar.set_layout(compact, show_quality, show_time);
                }
            });

        // Esc 逐层关闭播放队列、歌词窗口全屏和歌词页。
        let key_ctrl = gtk::EventControllerKey::new();
        let win_weak = self.downgrade();
        key_ctrl.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == gdk::Key::Escape
                && let Some(win) = win_weak.upgrade()
            {
                if win.is_queue_drawer_open() {
                    win.set_queue_drawer_open(false);
                    return glib::Propagation::Stop;
                }
                if win.is_lyrics_open() {
                    win.dismiss_lyrics_layer();
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        self.add_controller(key_ctrl);

        let win_weak = self.downgrade();
        lyrics_view.connect_seek_requested(move |ms| {
            if let Some(win) = win_weak.upgrade()
                && win.player_bar().seek_scale().get_sensitive()
            {
                win.emit_action(UiAction::SeekLyric(ms));
            }
        });

        // 侧边栏官方三大分组 + 底部设置行统一激活路由
        let wire_sidebar_list = |list: &gtk::ListBox| {
            // 抽屉展开时 GTK 会把焦点交给首行。只有当前页面可选中，其余行仍可激活。
            let mut index = 0;
            while let Some(row) = list.row_at_index(index) {
                row.set_selectable(false);
                index += 1;
            }
            let win_weak = self.downgrade();
            list.connect_row_activated(move |_, row| {
                let Some(win) = win_weak.upgrade() else {
                    return;
                };
                win.imp().user_has_navigated.set(true);
                match row.widget_name().as_str() {
                    "search" => win.navigate_to(SidebarPage::Search),
                    "home" => win.navigate_to(SidebarPage::Home),
                    "new" => win.navigate_to(SidebarPage::New),
                    "radio" => win.navigate_to(SidebarPage::Radio),
                    "library_recently_added" => win.navigate_to(SidebarPage::LibraryRecentlyAdded),
                    "library_artists" => win.navigate_to(SidebarPage::LibraryArtists),
                    "library_albums" => win.navigate_to(SidebarPage::LibraryAlbums),
                    "library_songs" => win.navigate_to(SidebarPage::LibrarySongs),
                    "library_made_for_you" => win.navigate_to(SidebarPage::LibraryMadeForYou),
                    "playlists_all" => win.navigate_to(SidebarPage::PlaylistsAll),
                    "playlists_favorites" => win.navigate_to(SidebarPage::PlaylistsFavorites),
                    "settings" => win.navigate_to(SidebarPage::Settings),
                    other if other.starts_with("user_playlist:") => {
                        let pid = other.trim_start_matches("user_playlist:").to_string();
                        let title = win
                            .imp()
                            .sidebar_playlists
                            .borrow()
                            .iter()
                            .find(|p| p.id == pid)
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| "Playlist".to_string());
                        win.open_sidebar_user_playlist(pid, title);
                    }
                    _ => {}
                }
            });
        };
        wire_sidebar_list(&imp.nav_discovery_list);
        wire_sidebar_list(&imp.nav_library_list);
        wire_sidebar_list(&imp.nav_playlists_static_list);
        wire_sidebar_list(&imp.nav_playlists_user_list);
        wire_sidebar_list(&imp.nav_footer_list);
        let win_weak = self.downgrade();
        self.wire_detail_prefetch(&*imp.nav_playlists_favorites_row, move || {
            let window = win_weak.upgrade()?;
            let id = window.imp().favorite_playlist_id.borrow().clone()?;
            Some(sidebar_playlist_prefetch(
                id,
                am_core::tr("Favorite Songs").to_owned(),
            ))
        });
        self.attach_right_click_menu(&*imp.nav_playlists_favorites_row, move |win, rect| {
            if let Some(id) = win.imp().favorite_playlist_id.borrow().clone() {
                win.open_entity_context_menu_at(
                    rect,
                    EntityContextTarget::Playlist {
                        id,
                        title: am_core::tr("Favorite Songs").to_owned(),
                        is_library_playlist: true,
                        is_favorite_songs: true,
                        show_open_playlist: true,
                    },
                );
            }
        });

        let win_weak = self.downgrade();
        imp.library_refresh_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                let tab = win.imp().active_library_tab.get();
                win.emit_action(UiAction::LoadLibrary { tab, reset: true });
            }
        });

        self.wire_library_pagination();
        self.wire_library_artists();

        let wire_sign_in = |btn: &gtk::Button| {
            let win_weak = self.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.imp().user_has_navigated.set(true);
                    win.navigate_to_account_settings();
                }
            });
        };
        wire_sign_in(&imp.home_sign_in_btn);
        wire_sign_in(&imp.radio_sign_in_btn);
        wire_sign_in(&imp.library_sign_in_btn);
        wire_sign_in(&imp.collection_sign_in_btn);

        let wire_refresh_btn = |btn: &gtk::Button, make_action: fn() -> UiAction| {
            let win_weak = self.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.emit_action(make_action());
                }
            });
        };
        wire_refresh_btn(&imp.home_refresh_btn, || UiAction::LoadHome { force: true });
        wire_refresh_btn(&imp.home_content_refresh_btn, || UiAction::LoadHome {
            force: true,
        });
        wire_refresh_btn(&imp.radio_refresh_btn, || UiAction::LoadRadio {
            force: true,
        });
        wire_refresh_btn(&imp.radio_content_refresh_btn, || UiAction::LoadRadio {
            force: true,
        });

        let wire_new_refresh = |btn: &gtk::Button| {
            let win_weak = self.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    let genre_id = win.imp().selected_new_genre_id.borrow().clone();
                    win.emit_action(UiAction::LoadNew {
                        force: true,
                        genre_id,
                    });
                }
            });
        };
        wire_new_refresh(&imp.new_refresh_btn);
        wire_new_refresh(&imp.new_content_refresh_btn);

        attach_horizontal_edge_pagers(&imp.new_genres_overlay, &imp.new_genres_scroll, true);
        attach_horizontal_edge_pagers(
            &imp.new_top_albums_overlay,
            &imp.new_top_albums_scroll,
            false,
        );
        imp.new_top_albums_box
            .bind_scrolled_window(&imp.new_top_albums_scroll);
        attach_horizontal_edge_pagers(
            &imp.new_top_playlists_overlay,
            &imp.new_top_playlists_scroll,
            false,
        );
        imp.new_top_playlists_box
            .bind_scrolled_window(&imp.new_top_playlists_scroll);

        self.wire_search();

        self.wire_detail_headers();

        // 专辑/歌单批量播放/随机/入队
        let win_weak = self.downgrade();
        imp.collection_play_all_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(id) = win.imp().current_collection_id.borrow().clone()
            {
                win.emit_action(UiAction::PlayCollection { collection_id: id });
            }
        });

        let win_weak = self.downgrade();
        imp.collection_shuffle_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(id) = win.imp().current_collection_id.borrow().clone()
            {
                win.emit_action(UiAction::ShuffleCollection { collection_id: id });
            }
        });

        let win_weak = self.downgrade();
        imp.collection_queue_all_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(id) = win.imp().current_collection_id.borrow().clone()
            {
                win.emit_action(UiAction::EnqueueCollection { collection_id: id });
            }
        });

        // Play the artist's top songs.
        let win_weak = self.downgrade();
        imp.artist_play_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(artist_id) = win.imp().current_artist_id.borrow().clone()
            {
                win.emit_action(UiAction::PlayArtistTopSongs {
                    artist_id,
                    shuffle: false,
                });
            }
        });

        // GTK 在合成器确认后才更新 fullscreened，也可能由窗口管理器直接切换。
        imp.lyrics_page.sync_fullscreen_button(self.is_fullscreen());
        self.connect_fullscreened_notify(|win| {
            let fullscreen = win.is_fullscreen();
            if !fullscreen {
                win.imp().lyrics_requested_fullscreen.set(false);
            }
            win.lyrics_page().sync_fullscreen_button(fullscreen);
        });
        let win_weak = self.downgrade();
        imp.lyrics_page
            .fullscreen_button()
            .connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade()
                    && !win.exit_lyrics_fullscreen()
                {
                    win.imp().lyrics_requested_fullscreen.set(true);
                    win.fullscreen();
                }
            });

        // 右侧轻量播放列表抽屉状态同步
        let win_weak = self.downgrade();
        imp.queue_drawer_split
            .connect_show_sidebar_notify(move |split| {
                if let Some(win) = win_weak.upgrade() {
                    let open = split.shows_sidebar();
                    if open
                        && win.imp().split_view.is_collapsed()
                        && win.imp().split_view.shows_sidebar()
                    {
                        win.imp().split_view.set_show_sidebar(false);
                    }
                    let prev = win.imp().suppress_drawer_sync.replace(true);
                    win.imp().player_bar.set_queue_drawer_open(open);
                    win.imp().lyrics_page.set_queue_drawer_open(open);
                    win.imp().suppress_drawer_sync.set(prev);
                }
            });

        let win_weak = self.downgrade();
        imp.drawer_close_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.set_queue_drawer_open(false);
            }
        });

        let scroller = QueueDragAutoScroller::attach(self);
        let _ = imp.queue_drag_scroller.set(scroller);
        self.setup_queue_list_drop_target();

        let win_weak = self.downgrade();
        imp.drawer_tab_up_next.connect_toggled(move |btn| {
            if let Some(win) = win_weak.upgrade()
                && btn.is_active()
            {
                win.imp().active_drawer_tab.set(DrawerTab::UpNext);
                win.imp().drawer_stack.set_visible_child_name("up_next");
                win.sync_drawer_subtitle();
            }
        });

        let win_weak = self.downgrade();
        imp.drawer_tab_history.connect_toggled(move |btn| {
            if let Some(win) = win_weak.upgrade()
                && btn.is_active()
            {
                win.imp().active_drawer_tab.set(DrawerTab::History);
                win.imp().drawer_stack.set_visible_child_name("history");
                win.sync_drawer_subtitle();
            }
        });

        let win_weak = self.downgrade();
        imp.drawer_clear_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                match win.imp().active_drawer_tab.get() {
                    DrawerTab::UpNext => win.emit_action(UiAction::ClearQueue),
                    DrawerTab::History => win.emit_action(UiAction::ClearHistory),
                }
            }
        });

        // 抽屉顶部三颗独立播控胶囊
        let win_weak = self.downgrade();
        imp.drawer_shuffle_btn.connect_toggled(move |btn| {
            if let Some(win) = win_weak.upgrade()
                && !win.imp().suppress_mode_sync.get()
            {
                win.emit_action(UiAction::SetShuffle(btn.is_active()));
            }
        });

        let win_weak = self.downgrade();
        imp.drawer_repeat_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.emit_action(UiAction::CycleRepeatMode);
            }
        });

        let win_weak = self.downgrade();
        imp.drawer_autoplay_btn.connect_toggled(move |btn| {
            if let Some(win) = win_weak.upgrade()
                && !win.imp().suppress_mode_sync.get()
            {
                win.emit_action(UiAction::SetAutoplay(btn.is_active()));
            }
        });
    }

    /// 获取已挂载的 [`LyricsView`] 引用。
    pub fn lyrics_view(&self) -> Option<LyricsView> {
        self.imp().lyrics_view.get().cloned()
    }

    /// 获取阶段二 `src/app.rs` 消费的 `UiAction` 接收端。
    pub fn action_receiver(&self) -> async_channel::Receiver<UiAction> {
        self.imp().action_rx.clone()
    }

    /// 获取 `UiAction` 发送端（供外部组件复用）。
    pub fn action_sender(&self) -> async_channel::Sender<UiAction> {
        self.imp().action_tx.clone()
    }

    /// 兼容应用层的状态文本更新。重要提示通过独立的 Toast 或对话框显示。
    pub fn set_status_text(&self, _text: &str) {}

    /// 更新底部音质/直通徽章展示。
    pub fn set_badge(&self, badge: &BitPerfectBadge) {
        let imp = self.imp();
        imp.player_bar.set_badge(badge);
        imp.settings_page
            .set_output_status(&imp.player_bar.output_status());
    }

    /// 将完整 [`PlaybackSnapshot`] 绑定到播放栏与全屏歌词页。
    pub fn bind_playback_snapshot(&self, snapshot: &PlaybackSnapshot) {
        let imp = self.imp();
        imp.player_bar.bind_snapshot(snapshot);
        imp.lyrics_page.bind_snapshot(snapshot);
        imp.settings_page
            .set_current_stream(&imp.player_bar.current_stream_description());
        imp.settings_page
            .set_output_status(&imp.player_bar.output_status());
        imp.settings_page
            .set_output_device(&snapshot.active_sink_name, snapshot.route_mode);

        let indicator = match snapshot.state {
            PlaybackState::Playing => Some(("media-playback-pause-symbolic", true)),
            PlaybackState::Paused => Some(("media-playback-start-symbolic", false)),
            PlaybackState::PreBuffering { .. }
            | PlaybackState::Seeking { .. }
            | PlaybackState::DrainingForRateSwitch { .. } => {
                Some(("media-playback-start-symbolic", false))
            }
            _ => None,
        };
        let is_buffering = matches!(
            snapshot.state,
            PlaybackState::PreBuffering { .. }
                | PlaybackState::Seeking { .. }
                | PlaybackState::DrainingForRateSwitch { .. }
        );
        if is_buffering {
            if let Some(track) = snapshot.current_track.as_ref() {
                self.set_loading_track_row(Some(track.track_id.as_str()));
            }
        } else {
            self.set_loading_track_row(None);
        }
        let tint_active = snapshot.current_track.is_some()
            && match snapshot.state {
                PlaybackState::Playing | PlaybackState::Paused => true,
                PlaybackState::Idle | PlaybackState::Error(_) => false,
                _ => imp.playback_tint_active.get(),
            };
        if imp.playback_tint_active.replace(tint_active) != tint_active {
            self.refresh_palettes();
        }
        self.set_track_row_indicator_state(
            snapshot
                .current_track
                .as_ref()
                .zip(indicator)
                .map(|(track, (icon, playing))| (track.track_id.as_str(), icon, playing)),
        );

        if let Some(lv) = self.lyrics_view() {
            lv.set_playing(matches!(snapshot.state, PlaybackState::Playing));
        }

        imp.settings_page
            .set_strict_bit_perfect(snapshot.strict_bit_perfect);
    }

    /// 刷新播放条与全屏歌词页当前时间与总时长（ms）。
    pub fn set_playback_position_ms(&self, position_ms: u64, duration_ms: u64) {
        let imp = self.imp();
        imp.player_bar.set_position_ms(position_ms, duration_ms);
        imp.lyrics_page.set_position_ms(position_ms, duration_ms);
    }

    /// 同步三独立播控（Shuffle / Repeat / ∞ Autoplay）至底栏、全屏歌词页与右侧抽屉胶囊。
    pub fn set_playback_controls(&self, controls: PlaybackControlState) {
        let imp = self.imp();
        imp.playback_controls.set(controls);
        imp.player_bar.set_playback_controls(controls);
        imp.lyrics_page.set_playback_controls(controls);

        let prev = imp.suppress_mode_sync.replace(true);
        imp.drawer_shuffle_btn.set_active(controls.shuffle);
        imp.drawer_shuffle_btn
            .set_tooltip_text(Some(if controls.shuffle {
                "Shuffle: On"
            } else {
                "Shuffle: Off"
            }));
        if controls.shuffle {
            imp.drawer_shuffle_btn.add_css_class("hesper-mode-active");
        } else {
            imp.drawer_shuffle_btn
                .remove_css_class("hesper-mode-active");
        }

        imp.drawer_repeat_icon
            .set_icon_name(Some(repeat_mode_icon_name(controls.repeat)));
        imp.drawer_repeat_label.set_label(match controls.repeat {
            RepeatMode::Off => "Repeat",
            RepeatMode::All => "All",
            RepeatMode::One => "One",
        });
        imp.drawer_repeat_btn
            .set_tooltip_text(Some(repeat_mode_tooltip(controls.repeat)));
        if controls.repeat == RepeatMode::Off {
            imp.drawer_repeat_btn.remove_css_class("hesper-mode-active");
        } else {
            imp.drawer_repeat_btn.add_css_class("hesper-mode-active");
        }

        imp.drawer_autoplay_btn.set_active(controls.autoplay);
        imp.drawer_autoplay_btn
            .set_tooltip_text(Some(if controls.autoplay {
                "∞ Autoplay: On"
            } else {
                "∞ Autoplay: Off"
            }));
        if controls.autoplay {
            imp.drawer_autoplay_btn.add_css_class("hesper-mode-active");
        } else {
            imp.drawer_autoplay_btn
                .remove_css_class("hesper-mode-active");
        }
        imp.suppress_mode_sync.set(prev);

        self.sync_drawer_subtitle();
    }

    pub fn set_fluid_settings(&self, settings: am_core::FluidSettings) {
        self.imp().settings_page.set_fluid_settings(settings);
        self.imp().lyrics_page.set_fluid_settings(settings);
    }

    pub fn set_long_title_scroll(&self, enabled: bool) {
        self.imp().long_title_scroll.set(enabled);
        self.imp().settings_page.set_long_title_scroll(enabled);
        self.imp().lyrics_page.set_long_title_scroll(enabled);
    }

    pub fn set_lyrics_blend_plus_lighter(&self, enabled: bool) {
        self.imp().settings_page.set_blend_plus_lighter(enabled);
        if let Some(lv) = self.lyrics_view() {
            lv.set_blend_plus_lighter(enabled);
        }
    }

    pub fn set_lyrics_show_translations(&self, show: bool) {
        self.imp().lyrics_page.set_show_translations(show);
        if let Some(lv) = self.lyrics_view() {
            lv.set_show_translations(show);
        }
    }

    pub fn set_has_lyrics(&self, has_lyrics: bool) {
        self.imp().lyrics_page.set_has_lyrics(has_lyrics);
    }

    /// 配置全屏歌词页 `⋮` 更多菜单已接通的能力集合（未接通项自动隐藏，不渲染空壳按钮）。
    pub fn set_track_menu_capabilities(&self, capabilities: TrackMenuCapabilities) {
        self.imp()
            .lyrics_page
            .set_track_menu_capabilities(capabilities);
    }

    pub fn track_menu_capabilities(&self) -> TrackMenuCapabilities {
        self.imp().lyrics_page.track_menu_capabilities()
    }

    /// 切歌时预同步当前曲目 ID 并立即重置 ⭐ 为未喜爱态，避免旧曲残留与快照回写竞态。
    pub fn set_active_track_id(&self, track_id: Option<&str>) {
        let imp = self.imp();
        // The snapshot travels on a separate channel. Clear the previous
        // station's tint and diagnostics before awaiting the new stream.
        if track_id.is_some_and(am_core::is_live_track_id) {
            self.set_palette_pair(None);
            imp.player_bar.begin_live_tuning();
        }
        imp.lyrics_page.set_active_track_id(track_id);
        self.bind_lyrics_motion(track_id);
        let library_id = track_id.and_then(|id| self.track_row_library_id(id));
        imp.lyrics_page.set_track_library_id(library_id.as_deref());
        let changed = imp
            .active_track_row
            .borrow()
            .as_ref()
            .is_some_and(|(id, _, _)| Some(id.as_str()) != track_id);
        if changed {
            self.set_track_row_indicator(None);
        }
    }

    /// 同步当前播放曲目的喜爱状态至全屏歌词页 ⭐ 按钮与 `⋮` 菜单。
    pub fn set_track_favorite(&self, favorite: bool) {
        self.imp().lyrics_page.set_track_favorite(favorite);
    }

    /// 同步当前播放曲目的「减少推荐」状态至全屏歌词页 `⋮` 菜单。
    pub fn set_track_disliked(&self, disliked: bool) {
        self.imp().lyrics_page.set_track_disliked(disliked);
    }

    /// 应用动态色板：同步窗口明暗类、刷新单个 `CssProvider` 并推送至 `LyricsView` 与全屏背景。
    pub fn set_palette(&self, palette: &DynamicPalette) {
        self.apply_global_palette(palette, palette);
        self.apply_lyrics_palette(palette);
    }

    fn apply_global_palette(&self, palette: &DynamicPalette, playback: &DynamicPalette) {
        let imp = self.imp();
        let same_global = imp.global_palette.borrow().as_ref() == Some(palette);
        if (!same_global || imp.lyrics_palette.borrow().as_ref() != Some(playback))
            && let Some(css) = imp.css_manager.get()
        {
            css.apply_palettes(palette, playback);
        }
        if same_global {
            return;
        }
        *imp.global_palette.borrow_mut() = Some(palette.clone());
        let (page, surface) = page_surfaces(palette);
        imp.page_luminance.set(luminance(page.r, page.g, page.b));
        let scrim = gdk::RGBA::new(surface.r, surface.g, surface.b, 1.0);
        imp.artist_artwork.set_bottom_scrim_color(Some(scrim));
        imp.artist_blurred_artwork
            .set_bottom_scrim_color(Some(scrim));
        sync_window_theme_class(self, palette.is_dark);
        imp.collection_tint.queue_draw();
        self.sync_content_header_foreground();
    }

    fn apply_lyrics_palette(&self, palette: &DynamicPalette) {
        let imp = self.imp();
        if imp.lyrics_palette.borrow().as_ref() != Some(palette) {
            *imp.lyrics_palette.borrow_mut() = Some(palette.clone());
            imp.lyrics_page.set_palette(palette);
            if let Some(lv) = self.lyrics_view() {
                lv.set_palette(palette);
            }
        }
    }

    /// Cache the current track's palette independently of the detail page.
    pub fn set_palette_pair(&self, pair: Option<PalettePair>) {
        *self.imp().playback_palette.borrow_mut() = pair;
        self.refresh_palettes();
    }

    /// Cache palette extraction by artwork URL and update the tint only for the visible detail.
    pub fn set_detail_artwork_palette(&self, url: &str, palette: PalettePair) {
        const DETAIL_PALETTE_CAPACITY: usize = 256;
        {
            let mut cache = self.imp().detail_artwork_palettes.borrow_mut();
            if let Some(index) = cache.iter().position(|(key, _)| key == url) {
                cache.remove(index);
            }
            cache.push_back((url.to_owned(), palette));
            if cache.len() > DETAIL_PALETTE_CAPACITY {
                cache.pop_front();
            }
        }
        self.refresh_palettes();
    }

    fn refresh_palettes(&self) {
        let imp = self.imp();
        let is_dark = adw::StyleManager::default().is_dark();
        let playback_palette = imp.playback_palette.borrow();
        let playback = playback_palette
            .as_ref()
            .filter(|_| imp.playback_tint_active.get())
            .map(|pair| pair.for_scheme(is_dark).clone())
            .unwrap_or_else(|| default_palette_for_scheme(is_dark));

        let artwork = match imp.content_stack.visible_child_name().as_deref() {
            Some("artist" | "artist_top_songs") => {
                Some((&imp.artist_stack, &imp.artist_artwork_url))
            }
            Some("collection") => Some((&imp.collection_stack, &imp.collection_artwork_url)),
            _ => None,
        };
        let global = if let Some((stack, url)) = artwork {
            let url = url.borrow();
            let visible_url = (stack.visible_child_name().as_deref() == Some("loaded"))
                .then_some(url.as_deref())
                .flatten();
            let mut cache = imp.detail_artwork_palettes.borrow_mut();
            let cached = cache
                .iter()
                .position(|(key, _)| Some(key.as_str()) == visible_url)
                .and_then(|index| cache.remove(index));
            if let Some(entry) = cached {
                let palette = entry.1.for_scheme(is_dark).clone();
                cache.push_back(entry);
                palette
            } else if stack == &imp.artist_stack {
                crate::palette::neutral_artist_palette(is_dark)
            } else {
                default_palette_for_scheme(is_dark)
            }
        } else {
            playback.clone()
        };

        self.apply_global_palette(&global, &playback);
        self.apply_lyrics_palette(&playback);
    }

    /// 设置高清封面纹理（底栏自动锁死 56×56 裁剪，全屏沉浸歌词页高清展示）。
    pub fn set_artwork_texture(&self, texture: Option<&gdk::Texture>) {
        let imp = self.imp();
        imp.player_bar.set_artwork_texture(texture);
        imp.lyrics_page.set_artwork_texture(texture);
    }

    /// Account replacement can change library membership even when both
    /// sessions are signed in. Invalidate the previous search in either case.
    pub fn apply_account_change(&self, signed_in: bool) {
        self.clear_track_row_state();
        self.imp().favorited_collection_ids.borrow_mut().clear();
        self.set_sidebar_playlists(&[]);
        self.update_signed_in(signed_in, true);
    }

    /// 同步登录态至各双态引导视图（Home / Library / Favorite Songs / Radio 提示横幅）。
    pub fn set_signed_in(&self, signed_in: bool) {
        self.update_signed_in(signed_in, false);
    }

    fn update_signed_in(&self, signed_in: bool, account_changed: bool) {
        let imp = self.imp();
        let was_signed_in = imp.signed_in.replace(signed_in);
        if account_changed || was_signed_in != signed_in {
            self.clear_artist_menu_state();
            if imp.search_library.is_active() || !imp.search_entry.text().trim().is_empty() {
                self.submit_search(true);
            }
        }
        if signed_in {
            if imp.home_shelves_box.first_child().is_some() || !imp.home_loaded_once.get() {
                imp.home_stack.set_visible_child_name("content");
            } else {
                imp.home_stack.set_visible_child_name("empty");
            }
            imp.library_stack.set_visible_child_name("tabs");
            imp.radio_guest_banner.set_visible(false);
        } else {
            if was_signed_in {
                self.reset_library_pagination();
            }
            if imp.library_artist_selection.borrow().is_some() {
                self.reset_library_artists();
            }
            imp.home_loaded_once.set(false);
            clear_box_children(&imp.home_shelves_box);
            imp.home_stack.set_visible_child_name("signed_out");
            imp.library_stack.set_visible_child_name("signed_out");
            if *imp.current_page.borrow() == SidebarPage::PlaylistsFavorites {
                imp.collection_stack.set_visible_child_name("signed_out");
            }
            if *imp.current_page.borrow() == SidebarPage::Radio
                || imp.radio_shelves_box.first_child().is_some()
            {
                imp.radio_guest_banner.set_visible(true);
            }
        }
    }

    pub fn has_user_navigated(&self) -> bool {
        self.imp().user_has_navigated.get()
    }

    fn wire_detail_headers(&self) {
        let imp = self.imp();
        let weak = self.downgrade();
        imp.collection_tint
            .set_draw_func(move |_, context, width, height| {
                if width <= 0 || height <= 0 {
                    return;
                }
                let Some(window) = weak.upgrade() else { return };
                let imp = window.imp();
                let color = imp.collection_artwork_color.get().or_else(|| {
                    let tint = imp.global_palette.borrow().as_ref()?.surface_tint;
                    Some((f64::from(tint.r), f64::from(tint.g), f64::from(tint.b)))
                });
                if let Some(rgb) = color
                    && let Err(err) = collection::paint_collection_tint(context, height, rgb)
                {
                    tracing::warn!(%err, "Could not draw collection backdrop");
                }
            });
        let weak = self.downgrade();
        imp.collection_complete_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(collection_id) = window.imp().collection_complete_album.borrow().clone()
            {
                window.emit_action(UiAction::OpenCollection { collection_id });
            }
        });
        let weak = self.downgrade();
        imp.collection_library_btn.connect_clicked(move |_| {
            let Some(window) = weak.upgrade() else { return };
            let imp = window.imp();
            let Some(collection_id) = imp.current_collection_id.borrow().clone() else {
                return;
            };
            if imp.current_collection_is_playlist.get() {
                if imp.current_collection_is_favorite_songs.get() {
                    return;
                }
                if imp.current_collection_in_library.get() {
                    if imp.current_collection_can_delete.get() == Some(true) {
                        window.emit_action(UiAction::RemovePlaylistFromLibrary {
                            playlist_id: collection_id,
                        });
                    }
                } else {
                    let playlist_id = imp
                        .current_collection_catalog_id
                        .borrow()
                        .clone()
                        .unwrap_or(collection_id);
                    window.emit_action(UiAction::AddPlaylistToLibrary { playlist_id });
                }
            } else {
                window.emit_album_library_action(&imp.collection_library_btn, collection_id);
            }
        });
        let weak = self.downgrade();
        imp.collection_more_btn.connect_clicked(move |btn| {
            if let Some(window) = weak.upgrade()
                && let Some(target) = window.current_collection_context_target()
            {
                window.open_entity_context_menu_for_widget(btn, target);
            }
        });
        self.attach_right_click_menu(&*imp.collection_header_content, move |win, rect| {
            if let Some(target) = win.current_collection_context_target() {
                win.open_entity_context_menu_at(rect, target);
            }
        });
        let weak = self.downgrade();
        imp.artist_scroll
            .vadjustment()
            .connect_value_changed(move |_| {
                if let Some(window) = weak.upgrade() {
                    window.sync_artist_scroll();
                }
            });
        let weak = self.downgrade();
        imp.artist_scroll
            .vadjustment()
            .connect_page_size_notify(move |adjustment| {
                if let Some(window) = weak.upgrade() {
                    let page_size = adjustment.page_size();
                    if page_size <= 1.0 {
                        return;
                    }
                    if window.imp().artist_scroll.is_mapped() {
                        let win_weak = window.downgrade();
                        glib::idle_add_local_once(move || {
                            if let Some(win) = win_weak.upgrade()
                                && win.sync_artist_hero_height(page_size)
                            {
                                win.imp().artist_hero.queue_resize();
                            }
                        });
                    } else {
                        window.sync_artist_hero_height(page_size);
                    }
                }
            });
        self.attach_right_click_menu(&*imp.artist_hero, move |win, rect| {
            if let Some(target) = win.current_artist_context_target() {
                win.open_entity_context_menu_at(rect, target);
            }
        });
        let weak = self.downgrade();
        imp.artist_bio_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(body) = window.imp().current_artist_bio.borrow().as_ref()
            {
                let title = window.imp().artist_title_label.label().to_string();
                let dialog = window.build_long_text_dialog(&title, None, body);
                dialog.present(Some(&window));
            }
        });
        let weak = self.downgrade();
        imp.artist_favorite_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(artist_id) = window.imp().current_artist_catalog_id.borrow().clone()
                && let Some(favorite) = window.imp().current_artist_favorite.get()
            {
                window.imp().artist_favorite_btn.set_sensitive(false);
                window.emit_action(UiAction::ToggleArtistFavorite {
                    artist_id,
                    favorite: !favorite,
                });
            }
        });
        let weak = self.downgrade();
        imp.artist_more_btn.connect_clicked(move |btn| {
            let Some(window) = weak.upgrade() else { return };
            let target = match window.imp().content_stack.visible_child_name().as_deref() {
                Some("collection") => window.current_collection_context_target(),
                Some("artist") => window.current_artist_context_target(),
                _ => None,
            };
            if let Some(target) = target {
                window.open_entity_context_menu_for_widget(btn, target);
            }
        });
        let weak = self.downgrade();
        imp.artist_top_songs_more_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.present_artist_top_songs();
            }
        });
        let weak = self.downgrade();
        imp.artist_scroll
            .hadjustment()
            .connect_page_size_notify(move |adjustment| {
                if let Some(window) = weak.upgrade() {
                    let page_size = adjustment.page_size();
                    if page_size <= 1.0 {
                        return;
                    }
                    if window.imp().artist_scroll.is_mapped() {
                        let win_weak = window.downgrade();
                        glib::idle_add_local_once(move || {
                            if let Some(win) = win_weak.upgrade() {
                                win.sync_artist_width(page_size as i32);
                                win.sync_artist_highlights_layout(
                                    page_size as i32 - 2 * TRACK_TABLE_CONTENT_MARGIN,
                                );
                                win.imp().artist_highlights.queue_resize();
                            }
                        });
                    } else {
                        window.sync_artist_width(page_size as i32);
                        window.sync_artist_highlights_layout(
                            page_size as i32 - 2 * TRACK_TABLE_CONTENT_MARGIN,
                        );
                    }
                }
            });
        let weak = self.downgrade();
        imp.artist_latest_album_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(album) = window.imp().current_artist_latest_album.borrow().clone()
            {
                window.emit_action(UiAction::OpenSearchResult(album));
            }
        });
        self.attach_right_click_menu(&*imp.artist_latest_card_box, move |win, rect| {
            if let Some(album) = win.imp().current_artist_latest_album.borrow().clone()
                && let Some(target) = win.entity_target_from_item(&album)
            {
                win.open_entity_context_menu_at(rect, target);
            }
        });
        let weak = self.downgrade();
        self.wire_detail_prefetch(&*imp.artist_latest_album_btn, move || {
            let window = weak.upgrade()?;
            let item = window.imp().current_artist_latest_album.borrow().clone()?;
            detail_prefetch_for_open(UiAction::OpenSearchResult(item))
        });
        let weak = self.downgrade();
        imp.artist_latest_library_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(album) = window.imp().current_artist_latest_album.borrow().as_ref()
            {
                window.emit_album_library_action(
                    &window.imp().artist_latest_library_btn,
                    album.id.clone(),
                );
            }
        });
    }

    fn create_bound_thumb(
        &self,
        artwork_url: Option<&str>,
        size_px: i32,
        css_class: &str,
    ) -> HesperArtworkFrame {
        self.create_bound_thumb_dimensions(artwork_url, size_px, size_px, css_class)
    }

    fn create_track_row_thumb(
        &self,
        track_id: &str,
        artwork_url: Option<&str>,
        wave: bool,
    ) -> gtk::Overlay {
        let art = self.create_bound_thumb(artwork_url, 40, "hesper-drawer-thumb");
        let thumb = gtk::Overlay::builder()
            .child(&art)
            .valign(gtk::Align::Center)
            .build();
        let indicator = crate::HesperEqIndicator::new();
        indicator.add_css_class("hesper-track-row-playback");
        self.register_track_row_indicator(track_id, &indicator, wave);
        thumb.add_overlay(&indicator);
        thumb
    }

    pub(super) fn register_track_row_widget(&self, track_id: &str, row: &gtk::Widget) {
        let imp = self.imp();
        if imp
            .active_track_row
            .borrow()
            .as_ref()
            .is_some_and(|(id, _, _)| id == track_id)
        {
            row.add_css_class("is-active-track");
        }
        if imp.loading_track_row.borrow().as_deref() == Some(track_id) {
            row.add_css_class("is-loading-track");
        }
        imp.track_row_widgets
            .borrow_mut()
            .entry(track_id.to_owned())
            .or_default()
            .push(row.downgrade());
    }

    pub(super) fn mark_track_loading(&self, track_id: &str) {
        self.set_loading_track_row(Some(track_id));
        self.set_status_text(am_core::tr("Loading track…"));
    }

    fn set_loading_track_row(&self, next: Option<&str>) {
        let imp = self.imp();
        let prev = {
            let mut slot = imp.loading_track_row.borrow_mut();
            if slot.as_deref() == next {
                return;
            }
            std::mem::replace(&mut *slot, next.map(str::to_owned))
        };
        let set_class = |id: &str, active: bool| {
            let rows: Vec<_> = imp
                .track_row_widgets
                .borrow()
                .get(id)
                .into_iter()
                .flatten()
                .filter_map(glib::WeakRef::upgrade)
                .collect();
            for row in rows {
                if active {
                    row.add_css_class("is-loading-track");
                } else {
                    row.remove_css_class("is-loading-track");
                }
            }
        };
        if let Some(prev_id) = prev {
            set_class(&prev_id, false);
        }
        if let Some(next_id) = next {
            set_class(next_id, true);
        }
    }

    fn register_track_row_indicator(
        &self,
        track_id: &str,
        indicator: &crate::HesperEqIndicator,
        wave: bool,
    ) {
        if wave {
            indicator.add_css_class("hesper-track-table-indicator");
        }
        let imp = self.imp();
        let state = imp
            .active_track_row
            .borrow()
            .as_ref()
            .and_then(|(id, icon, playing)| (id == track_id).then_some((*icon, *playing)));
        Self::update_track_row_indicator(indicator, state);
        imp.track_row_indicators
            .borrow_mut()
            .entry(track_id.to_owned())
            .or_default()
            .push(indicator.downgrade());
    }

    fn update_track_row_indicator(
        indicator: &crate::HesperEqIndicator,
        state: Option<(&str, bool)>,
    ) {
        let (icon, playing) = match state {
            Some((icon, playing)) => {
                let effective_icon = if indicator.has_css_class("hesper-track-table-indicator") {
                    Some(crate::TRACK_PLAYING_EQ_ICON)
                } else {
                    Some(icon)
                };
                (effective_icon, playing)
            }
            None => (None, false),
        };
        indicator.set_icon_name(icon);
        indicator.set_playing(playing);
        indicator.set_visible(icon.is_some());
    }

    fn set_track_row_indicator(&self, next: Option<(&str, &'static str)>) {
        self.set_track_row_indicator_state(
            next.map(|(id, icon)| (id, icon, icon == "media-playback-pause-symbolic")),
        );
    }

    fn set_track_row_indicator_state(&self, next: Option<(&str, &'static str, bool)>) {
        let imp = self.imp();
        let prev = {
            let mut active = imp.active_track_row.borrow_mut();
            if active
                .as_ref()
                .map(|(id, icon, playing)| (id.as_str(), *icon, *playing))
                == next
            {
                return;
            }
            std::mem::replace(
                &mut *active,
                next.map(|(id, icon, playing)| (id.to_owned(), icon, playing)),
            )
        };
        let update = |id: &str, state: Option<(&str, bool)>| {
            let indicators: Vec<_> = imp
                .track_row_indicators
                .borrow()
                .get(id)
                .into_iter()
                .flatten()
                .filter_map(glib::WeakRef::upgrade)
                .collect();
            for indicator in indicators {
                Self::update_track_row_indicator(&indicator, state);
            }
            let rows: Vec<_> = imp
                .track_row_widgets
                .borrow()
                .get(id)
                .into_iter()
                .flatten()
                .filter_map(glib::WeakRef::upgrade)
                .collect();
            for row in rows {
                if state.is_some() {
                    row.add_css_class("is-active-track");
                } else {
                    row.remove_css_class("is-active-track");
                }
            }
        };
        if let Some((id, _, _)) = prev
            && next.is_none_or(|(next_id, _, _)| next_id != id)
        {
            update(&id, None);
        }
        if let Some((id, icon, playing)) = next {
            update(id, Some((icon, playing)));
        }
    }

    fn prune_dead_track_row_refs(&self) {
        let imp = self.imp();
        imp.track_row_indicators.borrow_mut().retain(|_, list| {
            list.retain(|w| w.upgrade().is_some());
            !list.is_empty()
        });
        imp.track_row_widgets.borrow_mut().retain(|_, list| {
            list.retain(|w| w.upgrade().is_some());
            !list.is_empty()
        });
    }

    fn create_bound_thumb_dimensions(
        &self,
        artwork_url: Option<&str>,
        width_px: i32,
        height_px: i32,
        css_class: &str,
    ) -> HesperArtworkFrame {
        let frame = HesperArtworkFrame::new();
        frame.set_fixed_dimensions(width_px, height_px);
        if width_px.max(height_px) <= 48 {
            frame.set_transition_enabled(false);
        }
        frame.add_css_class(css_class);
        frame.set_valign(gtk::Align::Center);

        self.watch_thumbnail(&frame);
        let target_px = thumbnail_bucket_px(width_px, height_px);
        if let Some(url) = artwork_url.map(str::trim).filter(|s| !s.is_empty()) {
            self.bind_frame_to_url(&frame, url, target_px);
        }
        frame
    }

    fn bind_static_artwork_url(&self, frame: &HesperArtworkFrame, artwork_url: Option<&str>) {
        self.bind_static_artwork_url_with_size(frame, artwork_url, COLLECTION_ARTWORK_PX);
    }

    fn bind_static_artwork_url_with_size(
        &self,
        frame: &HesperArtworkFrame,
        artwork_url: Option<&str>,
        target_px: u32,
    ) {
        let imp = self.imp();
        let url = artwork_url.map(str::trim).filter(|s| !s.is_empty());
        let tint_source = if frame == &*imp.artist_artwork || frame == &*imp.artist_avatar {
            *imp.artist_artwork_keys.borrow_mut() = url.map(|url| {
                (
                    ThumbKey::new(url, ARTIST_HERO_THUMBNAIL_PX),
                    ThumbKey::new(url, ARTIST_BLUR_THUMBNAIL_PX),
                )
            });
            Some(&imp.artist_artwork_url)
        } else if frame == &*imp.collection_artwork {
            Some(&imp.collection_artwork_url)
        } else {
            None
        };
        if let Some(tint_source) = tint_source
            && tint_source.borrow().as_deref() != url
        {
            *tint_source.borrow_mut() = url.map(str::to_owned);
            self.refresh_palettes();
        }
        self.unbind_thumbnail(frame);
        if let Some(url) = url {
            self.bind_frame_to_url(frame, url, target_px);
        }
    }

    fn prune_dead_thumb_slots(&self) {
        self.prune_track_table_widgets();
        self.imp().thumbnails.prune_dead_slots();
        self.imp()
            .collection_thumb_slots
            .borrow_mut()
            .retain(|_, list| {
                list.retain(|weak| weak.upgrade().is_some());
                !list.is_empty()
            });
        self.imp()
            .track_row_indicators
            .borrow_mut()
            .retain(|_, indicators| {
                indicators.retain(|weak| weak.upgrade().is_some());
                !indicators.is_empty()
            });
        self.imp().track_row_widgets.borrow_mut().retain(|_, rows| {
            rows.retain(|weak| weak.upgrade().is_some());
            !rows.is_empty()
        });
    }

    fn sync_settings_account_summary(&self) {
        let imp = self.imp();
        let summary = crate::dialogs::format_settings_account_summary(
            &imp.auth_status.borrow(),
            &imp.wrapper_health.borrow(),
        );
        imp.settings_page.set_account_summary(&summary);
    }

    fn showing_account_subpage(&self) -> bool {
        let imp = self.imp();
        imp.content_stack.visible_child_name().as_deref() == Some("settings")
            && imp.settings_page.is_account_subpage_visible()
    }

    fn active_page_refresh_tooltip(&self) -> Option<&'static str> {
        let imp = self.imp();
        match imp.content_stack.visible_child_name().as_deref() {
            Some("home") if imp.home_stack.visible_child_name().as_deref() == Some("content") => {
                Some(am_core::tr("Refresh Home"))
            }
            Some("new") if imp.new_stack.visible_child_name().as_deref() == Some("content") => {
                Some(am_core::tr("Refresh New"))
            }
            Some("radio") if imp.radio_stack.visible_child_name().as_deref() == Some("content") => {
                Some(am_core::tr("Refresh Radio"))
            }
            Some("library")
                if imp.library_stack.visible_child_name().as_deref() == Some("tabs") =>
            {
                Some(am_core::tr("Refresh Library"))
            }
            _ => None,
        }
    }

    fn trigger_active_page_refresh(&self) {
        let imp = self.imp();
        match imp.content_stack.visible_child_name().as_deref() {
            Some("home") => self.emit_action(UiAction::LoadHome { force: true }),
            Some("new") => {
                let genre_id = imp.selected_new_genre_id.borrow().clone();
                self.emit_action(UiAction::LoadNew {
                    force: true,
                    genre_id,
                });
            }
            Some("radio") => self.emit_action(UiAction::LoadRadio { force: true }),
            Some("library") => {
                let tab = imp.active_library_tab.get();
                self.emit_action(UiAction::LoadLibrary { tab, reset: true });
            }
            _ => {}
        }
    }

    fn close_navigation_drawer(&self) {
        let split = &self.imp().split_view;
        if split.is_collapsed() {
            split.set_show_sidebar(false);
        }
    }

    fn sync_content_header(&self) {
        let imp = self.imp();
        let settings_visible =
            imp.content_stack.visible_child_name().as_deref() == Some("settings");
        let account_visible = settings_visible && imp.settings_page.is_account_subpage_visible();
        if account_visible {
            let title = imp
                .settings_page
                .account_page()
                .expect("embedded account subpage")
                .title();
            imp.header_title.set_title(&title);
            imp.header_title.set_subtitle("");
        } else if settings_visible {
            imp.header_title.set_title("Settings");
            imp.header_title.set_subtitle("Preferences");
        } else {
            let title = imp.content_nav_page.title();
            imp.header_title.set_title(if title.as_str() == "Hesper" {
                ""
            } else {
                &title
            });
        }
        let back_visible = account_visible || self.can_navigate_back();
        let menu_visible = imp.split_view.is_collapsed();
        imp.content_menu_button.set_visible(menu_visible);
        imp.content_back_button.set_visible(back_visible);
        if back_visible || menu_visible {
            imp.content_stack.add_css_class("hesper-has-top-back");
        } else {
            imp.content_stack.remove_css_class("hesper-has-top-back");
        }
        imp.content_back_button
            .set_tooltip_text(Some(if account_visible {
                am_core::tr("Back to Settings")
            } else {
                am_core::tr("Back")
            }));
        let artist_loaded = imp.content_stack.visible_child_name().as_deref() == Some("artist")
            && imp.artist_stack.visible_child_name().as_deref() == Some("loaded")
            && imp.current_artist_id.borrow().is_some();
        let collection_loaded = imp.content_stack.visible_child_name().as_deref()
            == Some("collection")
            && imp.collection_stack.visible_child_name().as_deref() == Some("loaded")
            && imp.current_collection_id.borrow().is_some();
        imp.artist_more_btn
            .set_visible(artist_loaded || collection_loaded);
        imp.artist_more_btn
            .set_tooltip_text(Some(if collection_loaded {
                am_core::tr("More Actions")
            } else {
                am_core::tr("More Artist Actions")
            }));
        if let Some(tooltip) = self.active_page_refresh_tooltip() {
            imp.content_refresh_btn.set_tooltip_text(Some(tooltip));
            imp.content_refresh_btn.set_visible(true);
        } else {
            imp.content_refresh_btn.set_visible(false);
        }
        self.sync_content_header_foreground();
    }

    fn can_navigate_back(&self) -> bool {
        let imp = self.imp();
        self.in_search_section()
            || !imp.nav_history.borrow().is_empty()
            || matches!(
                &*imp.current_page.borrow(),
                SidebarPage::Artist
                    | SidebarPage::ArtistTopSongs
                    | SidebarPage::Collection
                    | SidebarPage::BrowseDrilldown
                    | SidebarPage::PlaylistsFavorites
                    | SidebarPage::UserPlaylist(_)
            )
    }

    fn sync_content_header_foreground(&self) {
        let imp = self.imp();
        if !imp.content_toolbar_view.is_extend_content_to_top_edge() {
            imp.content_toolbar_view
                .set_extend_content_to_top_edge(true);
        }
        let page = imp.content_stack.visible_child_name();
        let over_artist = page.as_deref() == Some("artist")
            && imp.artist_stack.visible_child_name().as_deref() == Some("loaded");
        if over_artist {
            imp.content_header.add_css_class("over-artist");
        } else {
            imp.content_header.remove_css_class("over-artist");
        }

        // 全站保持通透无顶栏：不渲染实体底色横条与居中滚动标题，仅保留悬浮玻璃圆钮（< / ⋮ / ×）
        imp.content_header_backdrop.set_opacity(0.0);
        imp.content_header_backdrop.set_visible(false);
        imp.header_title.set_opacity(0.0);
        imp.header_title.set_visible(false);

        let brightness = if over_artist {
            // The artist stage stays dark, including under light window chrome.
            let background = imp.artist_artwork.bottom_scrim_color().map_or_else(
                || imp.page_luminance.get(),
                |c| luminance(c.red(), c.green(), c.blue()),
            );
            self.artist_header_luminance(background)
                .unwrap_or(background)
        } else {
            imp.page_luminance.get()
        };
        // A small dead band avoids changing the foreground repeatedly near a threshold.
        if imp.content_header.has_css_class("on-light") {
            if brightness < 0.49 {
                imp.content_header.remove_css_class("on-light");
            }
        } else if brightness >= 0.54 {
            imp.content_header.add_css_class("on-light");
        }
    }

    /// 绑定账号认证状态到内置设置页与 Account & Wrapper 子页面。
    pub fn set_auth_status(&self, status: &AuthStatus) {
        let imp = self.imp();
        *imp.auth_status.borrow_mut() = status.clone();
        self.sync_settings_account_summary();
        imp.settings_page.apply_auth_status(status);
    }

    /// 绑定 Wrapper v2 健康状态到内置设置页与 Account & Wrapper 子页面。
    pub fn set_wrapper_health(&self, health: &WrapperHealth) {
        let imp = self.imp();
        *imp.wrapper_health.borrow_mut() = health.clone();
        self.sync_settings_account_summary();
        imp.settings_page.apply_wrapper_health(health);
    }

    /// 绑定当前输出设备与模式的歌词延迟偏移。
    pub fn set_offset_state(&self, state: &OffsetState) {
        self.imp().settings_page.apply_offset_state(state);
        self.imp().lyrics_page.set_device_offset_ms(state.offset_ms);
    }

    /// 设置当前展示的持久化随机 `device_id`。
    pub fn set_device_id(&self, device_id: &str) {
        self.imp().settings_page.set_device_id(device_id);
    }

    /// 同步 Wayland `zwp_idle_inhibit_manager_v1` 防休眠开关。
    pub fn set_idle_inhibit_enabled(&self, enabled: bool) {
        self.imp().settings_page.set_idle_inhibit_enabled(enabled);
    }

    /// 同步在线音质优先级下拉框。
    pub fn set_audio_quality_priority(&self, priority: am_core::AudioQualityPriority) {
        self.imp()
            .settings_page
            .set_audio_quality_priority(priority);
    }

    /// 更新底部音质弹窗中的当前曲目临时音质切换器状态（不影响设置页全局音质优先级）。
    pub fn set_track_quality_state(&self, state: Option<&crate::TrackQualityState>) {
        let imp = self.imp();
        imp.player_bar.set_track_quality_state(state);
        imp.lyrics_page.set_track_quality_state(state);
        imp.settings_page
            .set_current_stream(&imp.player_bar.current_stream_description());
    }

    /// 同步设置页杜比全景声输出模式、自定义 `.sofa` HRTF 与自定义 `.yaml` 扬声器布局状态。
    pub fn set_atmos_output_config(
        &self,
        mode: am_core::AtmosOutputMode,
        custom_hrtf_name: Option<&str>,
        custom_speaker_layout_name: Option<&str>,
    ) {
        self.imp().settings_page.set_atmos_output_config(
            mode,
            custom_hrtf_name,
            custom_speaker_layout_name,
        );
    }

    /// 更新设置页 Atmos 渲染器可用状态提示。
    pub fn set_atmos_renderer_hint(&self, orender_ready: bool) {
        self.imp()
            .settings_page
            .set_atmos_renderer_hint(orender_ready);
    }

    /// M3：同步 HDMI IEC 61937 直通开关。
    pub fn set_hdmi_passthrough_enabled(&self, enabled: bool) {
        self.imp()
            .settings_page
            .set_hdmi_passthrough_enabled(enabled);
    }

    /// M3：按 PipeWire Sink 实时探测结果启用或置灰 HDMI IEC 61937 直通开关。
    pub fn set_hdmi_passthrough_supported(&self, supported: bool) {
        self.imp()
            .settings_page
            .set_hdmi_passthrough_supported(supported);
    }

    /// 同步设置页语言选择器并实时更新整棵 GTK4 控件树的界面文案。
    pub fn set_language(&self, lang: am_core::AppLanguage) {
        let imp = self.imp();
        if imp.applying_language.replace(true) {
            return;
        }
        let resolved = am_core::set_active_language(lang);
        sync_window_language_class(self, resolved);
        imp.settings_page.set_language(lang);
        imp.settings_page.with_signals_suppressed(|| {
            crate::i18n_ui::apply_widget_tree_translations(self, resolved);
            if let Some(account_page) = imp.settings_page.account_page() {
                crate::i18n_ui::apply_widget_tree_translations(account_page, resolved);
            }
            imp.settings_page.refresh_dynamic_translations();
            imp.player_bar.refresh_dynamic_translations();
            imp.settings_page
                .set_output_status(&imp.player_bar.output_status());
            imp.lyrics_page.refresh_dynamic_translations();
            self.sync_settings_account_summary();
            self.sync_drawer_subtitle();
            self.sync_content_header();
            let (meta_items, traits) = imp.current_collection_meta_items.borrow().clone();
            self.render_collection_metadata_flow(&meta_items, &traits);
            imp.collection_description_more_label
                .set_label(am_core::tr("More"));
            self.sync_collection_description_truncation();
        });
        imp.applying_language.set(false);
    }

    /// 更新设置面板的磁盘缓存体积与可清理状态。
    pub fn set_cache_summary(&self, summary: &str, can_clear: bool) {
        self.imp()
            .settings_page
            .set_cache_summary(summary, can_clear);
    }

    fn exit_lyrics_fullscreen(&self) -> bool {
        // 合成器可能还没确认进入全屏，此时第二次点击或 Esc 也要撤回请求。
        if self.imp().lyrics_requested_fullscreen.replace(false) || self.is_fullscreen() {
            self.unfullscreen();
            return true;
        }
        false
    }

    fn dismiss_lyrics_layer(&self) {
        if !self.exit_lyrics_fullscreen() {
            self.set_lyrics_open(false);
        }
    }

    /// 切换主窗口顶层 `GtkStack` 的全屏沉浸歌词页（彻底避免弹窗遮罩掉帧与高度塌陷）。
    pub fn set_lyrics_open(&self, open: bool) {
        let imp = self.imp();
        // 两页共用同一个弹窗及其音质选项、输出诊断和严格模式信号。
        let bar = imp.player_bar.quality_menu_button();
        let page = imp.lyrics_page.quality_badge_button();
        let (from, to) = if open { (bar, page) } else { (page, bar) };
        if let Some(popover) = from.popover() {
            from.popdown();
            from.set_popover(None::<&gtk::Popover>);
            to.set_popover(Some(&popover));
        }
        if open {
            imp.lyrics_page
                .prepare_for_window_size(self.width(), self.height());
            if let Some(lv) = imp.lyrics_view.get() {
                lv.notify_transition_started(380);
            }
        } else if imp.lyrics_requested_fullscreen.replace(false) {
            // 收起歌词时只还原由歌词按钮请求的全屏，保留进页前已有的全屏状态。
            self.unfullscreen();
        }
        imp.root_view_stack
            .set_visible_child_name(if open { "lyrics" } else { "main" });
    }

    pub fn is_lyrics_open(&self) -> bool {
        self.imp().root_view_stack.visible_child_name().as_deref() == Some("lyrics")
    }

    pub fn lyrics_page(&self) -> &HesperLyricsPage {
        &self.imp().lyrics_page
    }

    fn push_nav_history(&self, prev: SidebarPage) {
        let imp = self.imp();
        let entry = (prev, imp.current_detail.get());
        let mut history = imp.nav_history.borrow_mut();
        if history.last() == Some(&entry) {
            return;
        }
        if history.len() >= 32 {
            history.remove(0);
        }
        history.push(entry);
    }

    fn sync_sidebar_selection(&self, page: &SidebarPage) {
        let imp = self.imp();
        if *page != SidebarPage::Settings && imp.nav_settings_row.has_focus() {
            gtk::prelude::GtkWindowExt::set_focus(self, None::<&gtk::Widget>);
        }
        let target = match page {
            SidebarPage::Search => Some(imp.nav_search_row.get()),
            SidebarPage::Home => Some(imp.nav_home_row.get()),
            SidebarPage::New => Some(imp.nav_new_row.get()),
            SidebarPage::Radio => Some(imp.nav_radio_row.get()),
            SidebarPage::LibraryRecentlyAdded => Some(imp.nav_library_recently_added_row.get()),
            SidebarPage::LibraryArtists => Some(imp.nav_library_artists_row.get()),
            SidebarPage::LibraryAlbums => Some(imp.nav_library_albums_row.get()),
            SidebarPage::LibrarySongs => Some(imp.nav_library_songs_row.get()),
            SidebarPage::LibraryMadeForYou => Some(imp.nav_library_made_for_you_row.get()),
            SidebarPage::PlaylistsAll => Some(imp.nav_playlists_all_row.get()),
            SidebarPage::PlaylistsFavorites => Some(imp.nav_playlists_favorites_row.get()),
            SidebarPage::UserPlaylist(pid) => {
                let target_name = format!("user_playlist:{pid}");
                (0..)
                    .map_while(|i| imp.nav_playlists_user_list.row_at_index(i))
                    .find(|row| row.widget_name() == target_name)
            }
            SidebarPage::Settings => Some(imp.nav_settings_row.get()),
            SidebarPage::BrowseDrilldown => None,
            SidebarPage::Collection | SidebarPage::Artist | SidebarPage::ArtistTopSongs => {
                // Detail views retain the browsing selection, never Settings.
                if let Some(row) = imp.nav_footer_list.selected_row() {
                    imp.nav_footer_list.unselect_all();
                    row.set_selectable(false);
                }
                return;
            }
        };
        // An unchanged selection must survive refreshes without a transient
        // unselected state (and two row-selected notifications).
        for list in [
            &imp.nav_footer_list,
            &imp.nav_discovery_list,
            &imp.nav_library_list,
            &imp.nav_playlists_static_list,
            &imp.nav_playlists_user_list,
        ] {
            if let Some(row) = list.selected_row()
                && Some(&row) != target.as_ref()
            {
                list.unselect_all();
                row.set_selectable(false);
            }
        }
        if let Some(row) = target
            && !row.is_selected()
            && let Some(list) = row.parent().and_downcast::<gtk::ListBox>()
        {
            row.set_selectable(true);
            list.select_row(Some(&row));
        }
    }

    fn apply_page_transition(&self, page: SidebarPage, preserve_history: bool) {
        self.begin_detail_request();
        let imp = self.imp();
        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        if !preserve_history {
            match &page {
                SidebarPage::Collection
                | SidebarPage::Artist
                | SidebarPage::ArtistTopSongs
                | SidebarPage::BrowseDrilldown => {
                    if prev != page {
                        self.push_nav_history(prev);
                    }
                }
                SidebarPage::Settings => {
                    imp.nav_history.borrow_mut().clear();
                }
                other => {
                    imp.nav_history.borrow_mut().clear();
                    *imp.last_browse_page.borrow_mut() = other.clone();
                }
            }
        }

        imp.current_detail.set(None);
        match &page {
            SidebarPage::Search => {
                imp.content_stack.set_visible_child_name("search");
                imp.content_nav_page.set_title("Search");
                imp.header_title.set_subtitle(am_core::tr("Search"));
                if !preserve_history {
                    self.emit_action(UiAction::LoadSearchLanding { force: false });
                }
            }
            SidebarPage::Home => {
                self.set_signed_in(imp.signed_in.get());
                imp.content_stack.set_visible_child_name("home");
                imp.content_nav_page.set_title("Home");
                imp.header_title.set_subtitle("For You");
                if !preserve_history && imp.signed_in.get() {
                    self.emit_action(UiAction::LoadHome { force: false });
                }
            }
            SidebarPage::New => {
                imp.content_stack.set_visible_child_name("new");
                imp.content_nav_page.set_title("New");
                imp.header_title.set_subtitle("Browse Music");
                if !preserve_history {
                    let genre_id = imp.selected_new_genre_id.borrow().clone();
                    self.emit_action(UiAction::LoadNew {
                        force: false,
                        genre_id,
                    });
                }
            }
            SidebarPage::Radio => {
                imp.radio_guest_banner.set_visible(!imp.signed_in.get());
                imp.content_stack.set_visible_child_name("radio");
                imp.content_nav_page.set_title("Radio");
                imp.header_title.set_subtitle(am_core::tr("Stations"));
                if !preserve_history {
                    self.emit_action(UiAction::LoadRadio { force: false });
                }
            }
            SidebarPage::LibraryRecentlyAdded
            | SidebarPage::LibraryArtists
            | SidebarPage::LibraryAlbums
            | SidebarPage::LibrarySongs
            | SidebarPage::LibraryMadeForYou
            | SidebarPage::PlaylistsAll => {
                let tab = page.library_tab().expect("library tab");
                imp.content_stack.set_visible_child_name("library");
                imp.content_nav_page.set_title(tab.title());
                imp.header_title
                    .set_subtitle(if tab == LibraryTab::Playlists {
                        "Playlists"
                    } else {
                        "Personal Library"
                    });
                self.switch_library_tab_immediate(tab);
                if !preserve_history {
                    self.emit_action(UiAction::LoadLibrary { tab, reset: false });
                }
            }
            SidebarPage::PlaylistsFavorites => {
                if !imp.signed_in.get() {
                    imp.content_stack.set_visible_child_name("collection");
                    imp.content_nav_page.set_title("Favorite Songs");
                    imp.header_title.set_subtitle("Playlists");
                    imp.collection_stack.set_visible_child_name("signed_out");
                } else if !preserve_history {
                    self.emit_action(UiAction::OpenFavoriteSongs);
                }
            }
            SidebarPage::UserPlaylist(pid) => {
                let title = imp
                    .sidebar_playlists
                    .borrow()
                    .iter()
                    .find(|p| p.id == *pid)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "Playlist".to_string());
                if preserve_history {
                    imp.content_stack.set_visible_child_name("collection");
                    imp.content_nav_page.set_title(&title);
                    imp.header_title.set_subtitle("Playlist");
                } else {
                    self.emit_action(UiAction::OpenLibraryPlaylist {
                        playlist_id: pid.clone(),
                        title,
                    });
                }
            }
            SidebarPage::Artist => {
                switch_stack_page(&imp.content_stack, "artist", 200);
                if preserve_history && imp.current_artist_id.borrow().is_some() {
                    imp.content_nav_page
                        .set_title(&imp.artist_title_label.label());
                } else {
                    imp.content_nav_page.set_title("Artist");
                }
                imp.header_title.set_subtitle("Artist Detail");
            }
            SidebarPage::ArtistTopSongs => {
                switch_stack_page(&imp.content_stack, "artist_top_songs", 200);
                imp.content_nav_page.set_title(am_core::tr("Top Songs"));
                imp.header_title
                    .set_subtitle(imp.artist_title_label.label().as_str());
            }
            SidebarPage::Collection => {
                imp.content_stack.set_visible_child_name("collection");
                if preserve_history && imp.current_collection_id.borrow().is_some() {
                    imp.content_nav_page
                        .set_title(&imp.collection_title_label.label());
                } else {
                    imp.content_nav_page.set_title("Album / Playlist");
                }
                imp.header_title.set_subtitle("Collection");
            }
            SidebarPage::BrowseDrilldown => {
                imp.content_stack.set_visible_child_name("browse_drilldown");
                imp.content_nav_page.set_title("Browse");
                imp.header_title.set_subtitle("Discovery");
            }
            SidebarPage::Settings => {
                imp.settings_page.pop_to_root();
                imp.content_stack.set_visible_child_name("settings");
                imp.content_nav_page.set_title("Settings");
                self.emit_action(UiAction::RefreshCacheStats);
            }
        }

        *imp.current_page.borrow_mut() = page.clone();
        self.sync_sidebar_selection(&page);
        self.close_navigation_drawer();
        self.sync_content_header();
        if !imp.suppress_page_persist.get()
            && !preserve_history
            && let Some(key) = page.persist_key()
        {
            self.emit_action(UiAction::PersistLastPage(key.to_string()));
        }
    }

    /// 切换主内容区页面（记忆顶层大页供下次启动自动恢复）。
    pub fn navigate_to(&self, page: SidebarPage) {
        self.apply_page_transition(page, false);
    }

    pub fn begin_detail_request(&self) -> u64 {
        self.finish_detail_loading();
        self.imp().artist_top_songs_restore_request.set(None);
        let request = self.imp().detail_request.get().wrapping_add(1);
        self.imp().detail_request.set(request);
        request
    }

    pub fn is_detail_request_current(&self, request: u64) -> bool {
        self.imp().detail_request.get() == request
    }

    pub fn begin_detail_navigation(&self, page: &SidebarPage) -> u64 {
        let imp = self.imp();
        if imp.current_detail.get().is_some() && self.is_browsing_page(page) {
            self.push_nav_history(page.clone());
        }
        self.begin_detail_request()
    }

    pub fn remember_detail_navigation(&self, request: u64) {
        self.imp().current_detail.set(Some(request));
    }

    pub fn has_detail_history(&self, request: u64) -> bool {
        let imp = self.imp();
        imp.current_detail.get() == Some(request)
            || imp
                .nav_history
                .borrow()
                .iter()
                .any(|(_, previous)| *previous == Some(request))
    }

    pub fn is_browsing_page(&self, page: &SidebarPage) -> bool {
        *self.imp().current_page.borrow() == *page
    }

    pub fn set_detail_load_status(&self, message: &str) {
        self.finish_detail_loading();
        self.set_status_text(message);
        self.imp().header_title.set_subtitle(message);
        self.imp().artist_loading_spinner.set_visible(false);
        self.imp().collection_loading_spinner.set_visible(false);
    }

    pub fn finish_detail_loading(&self) {
        self.imp().detail_loading_pending.set(false);
    }

    pub fn present_empty_favorite_songs(&self) {
        let imp = self.imp();
        self.set_collection_empty_state(
            "starred-symbolic",
            am_core::tr("No Favorite Songs"),
            am_core::tr("Mark songs with ★ to create and populate your Favorite Songs playlist."),
        );
        imp.content_stack.set_visible_child_name("collection");
        imp.content_nav_page
            .set_title(am_core::tr("Favorite Songs"));
        imp.header_title.set_subtitle(am_core::tr("Playlists"));
        self.sync_content_header();
    }

    pub fn complete_album_preview(&self, id: &str) -> Option<SearchResultItem> {
        let imp = self.imp();
        if imp.collection_complete_album.borrow().as_deref() != Some(id) {
            return None;
        }
        Some(SearchResultItem {
            id: id.to_owned(),
            kind: SearchResultKind::Album,
            title: imp.collection_title_label.label().to_string(),
            subtitle: imp.collection_subtitle_label.label().to_string(),
            artwork_url: imp.collection_artwork_url.borrow().clone(),
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        })
    }

    pub fn present_detail_loading(&self, item: &SearchResultItem, target: SidebarPage) {
        let imp = self.imp();
        let request = imp.detail_request.get();
        let target = if target == SidebarPage::Artist
            && imp.artist_top_songs_restore_request.take() == Some(request)
        {
            SidebarPage::ArtistTopSongs
        } else {
            target
        };
        let artist = item.kind == SearchResultKind::Artist;
        let previous = imp.current_page.borrow().clone();
        if previous != target && matches!(target, SidebarPage::Artist | SidebarPage::Collection) {
            self.push_nav_history(previous);
        }
        *imp.current_page.borrow_mut() = target.clone();
        imp.detail_loading_pending.set(true);
        let title = item.title.clone();
        let weak = self.downgrade();
        glib::timeout_add_local_once(Duration::from_millis(120), move || {
            if let Some(win) = weak.upgrade()
                && win.is_detail_request_current(request)
                && win.imp().detail_loading_pending.get()
            {
                let imp = win.imp();
                let (stack, spinner, child) = if artist {
                    (&imp.artist_stack, &imp.artist_loading_spinner, "artist")
                } else {
                    (
                        &imp.collection_stack,
                        &imp.collection_loading_spinner,
                        "collection",
                    )
                };
                stack.set_transition_type(gtk::StackTransitionType::None);
                spinner.set_visible(true);
                stack.set_visible_child_name("loading");
                win.sync_sidebar_selection(&target);
                imp.content_nav_page.set_title(&title);
                imp.header_title.set_subtitle("");
                imp.content_stack.set_visible_child_name(child);
                win.close_navigation_drawer();
                win.sync_content_header();
            }
        });
    }

    pub fn last_page_key(&self) -> Option<&'static str> {
        let imp = self.imp();
        match &*imp.current_page.borrow() {
            SidebarPage::UserPlaylist(_) | SidebarPage::PlaylistsFavorites => {
                Some("playlist_detail")
            }
            SidebarPage::Collection if imp.current_collection_is_playlist.get() => {
                Some("playlist_detail")
            }
            page => page
                .persist_key()
                .or_else(|| imp.last_browse_page.borrow().persist_key()),
        }
    }

    fn open_sidebar_user_playlist(&self, playlist_id: String, _title: String) {
        self.navigate_to(SidebarPage::UserPlaylist(playlist_id));
    }

    /// 返回上一浏览页面（支持多级 `LibraryArtists -> Artist -> Collection` 返回栈）。
    pub fn navigate_back(&self) {
        let imp = self.imp();
        if self.in_search_section() {
            self.close_search_section();
            return;
        }
        let popped = imp.nav_history.borrow_mut().pop();
        if let Some((target, request)) = popped {
            let top_songs = target == SidebarPage::ArtistTopSongs;
            let artist_page = matches!(target, SidebarPage::Artist | SidebarPage::ArtistTopSongs);
            let artist_is_loaded = artist_page && request == imp.loaded_artist_history_id.get();
            if artist_page && request.is_some() && !artist_is_loaded {
                // Keep the visible page through the loading grace period until
                // the referenced artist can replace the shared detail widgets.
                *imp.current_page.borrow_mut() = target;
            } else {
                let prev = imp.suppress_page_persist.replace(true);
                if artist_is_loaded && imp.current_artist_id.borrow().is_some() {
                    imp.artist_stack.set_visible_child_name("loaded");
                }
                self.apply_page_transition(target, true);
                imp.suppress_page_persist.set(prev);
            }
            if let Some(history_id) = request {
                self.remember_detail_navigation(history_id);
                if !artist_is_loaded {
                    let request = self.begin_detail_request();
                    if top_songs {
                        imp.artist_top_songs_restore_request.set(Some(request));
                    }
                    self.emit_action(UiAction::RestoreDetail {
                        history_id,
                        request,
                    });
                }
            }
            return;
        }
        let current = self.imp().current_page.borrow().clone();
        let fallback = if matches!(
            current,
            SidebarPage::UserPlaylist(_) | SidebarPage::PlaylistsFavorites
        ) {
            SidebarPage::PlaylistsAll
        } else {
            let last = self.imp().last_browse_page.borrow().clone();
            if last == current {
                SidebarPage::Search
            } else {
                last
            }
        };
        let prev = self.imp().suppress_page_persist.replace(true);
        self.navigate_to(fallback);
        self.imp().suppress_page_persist.set(prev);
    }

    /// 启动时恢复上次关闭前所在的顶层页面（不会反写配置，也不锁定用户导航标志）。
    pub fn restore_startup_page(&self, page: SidebarPage) {
        let signed_in = self.imp().signed_in.get();
        let target = match page {
            SidebarPage::Collection
            | SidebarPage::Artist
            | SidebarPage::ArtistTopSongs
            | SidebarPage::UserPlaylist(_) => SidebarPage::for_startup(None, signed_in),
            other => other,
        };
        let prev = self.imp().suppress_page_persist.replace(true);
        self.navigate_to(target);
        self.imp().suppress_page_persist.set(prev);
    }

    /// 切换至主内容区 Settings 页并压入内置 `Account & Wrapper v2` 子页面（零全窗对话框遮罩）。
    pub fn navigate_to_account_settings(&self) {
        self.begin_detail_request();
        let imp = self.imp();
        self.set_lyrics_open(false);
        imp.nav_history.borrow_mut().clear();
        imp.current_detail.set(None);
        *imp.current_page.borrow_mut() = SidebarPage::Settings;
        imp.content_stack.set_visible_child_name("settings");
        imp.content_nav_page.set_title("Settings");
        self.sync_sidebar_selection(&SidebarPage::Settings);
        self.close_navigation_drawer();
        imp.settings_page.open_account_subpage();
    }

    /// 弹出 Strict Bit-Perfect `ClockMismatch` 错误及 `99-hesper-hires.conf` 配置引导弹窗。
    pub fn present_clock_mismatch_error(
        &self,
        requested_hz: u32,
        actual_hz: u32,
        reason: &NonBitPerfectReason,
    ) {
        let err = PlaybackError::ClockMismatch {
            requested_hz,
            actual_hz,
            reason: reason.clone(),
        };
        warn!(
            requested_hz,
            actual_hz,
            ?reason,
            "Strict Bit-Perfect ClockMismatch surfaced in UI"
        );
        self.imp().player_bar.set_playback_error_badge(&err);
        present_clock_mismatch_dialog(
            self,
            requested_hz,
            actual_hz,
            reason,
            Some(self.imp().action_tx.clone()),
        );
    }

    /// 显示非阻塞底部 Toast 通知（严格按纯文本渲染，防止 `&`/`<`/`>` 触发 Pango Markup 解析报错导致空白 Toast）。
    pub fn show_toast(&self, message: &str) {
        self.imp()
            .toast_overlay
            .add_toast(build_plain_toast(message));
    }

    pub fn player_bar(&self) -> &HesperPlayerBar {
        &self.imp().player_bar
    }
}

/// 构造禁用 Pango Markup 解析的纯文本 [`adw::Toast`]，确保含 `&`、`&` 与 `<`/`>` 的提示永不空白。
pub fn build_plain_toast(message: &str) -> adw::Toast {
    let toast = adw::Toast::new("");
    toast.set_use_markup(false);
    toast.set_title(message);
    toast
}

/// Clear `AdwHeaderBar`'s hardcoded 6px `GtkBox::spacing` on `.start`/`.end` so CSS `border-spacing: 8px` controls the exact gap.
fn clear_adw_header_box_spacing(root: &gtk::Widget) {
    if let Some(bx) = root.downcast_ref::<gtk::Box>()
        && (bx.has_css_class("start") || bx.has_css_class("end"))
    {
        bx.set_spacing(0);
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        clear_adw_header_box_spacing(&c);
        child = c.next_sibling();
    }
}

fn clear_list_box(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn clear_flow_box(flow: &gtk::FlowBox) {
    while let Some(child) = flow.first_child() {
        flow.remove(&child);
    }
}

fn clear_box_children(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn detail_prefetch_for_open(action: UiAction) -> Option<UiAction> {
    let (item, library) = match action {
        UiAction::OpenSearchResult(item) => (item, false),
        UiAction::OpenLibraryItem(item) => (item, true),
        UiAction::OpenDiscoveryItem(card) => {
            let kind = match card.kind {
                DiscoveryCardKind::Album => SearchResultKind::Album,
                DiscoveryCardKind::Artist => SearchResultKind::Artist,
                DiscoveryCardKind::Playlist => SearchResultKind::Playlist,
                DiscoveryCardKind::Song
                | DiscoveryCardKind::Station
                | DiscoveryCardKind::Browse(_)
                | DiscoveryCardKind::RadioEpisode(_)
                | DiscoveryCardKind::AppleMusic(_) => return None,
            };
            (
                SearchResultItem {
                    id: card.id,
                    kind,
                    title: card.title,
                    subtitle: card.subtitle,
                    artwork_url: card.artwork_url,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                },
                card.is_library,
            )
        }
        _ => return None,
    };
    (item.kind != SearchResultKind::Song).then_some(UiAction::PrefetchDetail { item, library })
}

fn sidebar_playlist_prefetch(id: String, title: String) -> UiAction {
    UiAction::PrefetchDetail {
        item: SearchResultItem {
            id,
            kind: SearchResultKind::Playlist,
            title,
            subtitle: String::new(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        },
        library: true,
    }
}

#[cfg(test)]
mod tests;
