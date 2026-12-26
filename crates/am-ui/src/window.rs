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
    page_background, sync_window_language_class, sync_window_theme_class,
};
use crate::player_bar::{
    HesperPlayerBar, OpticalCenterLayout, format_duration_ms, repeat_mode_icon_name,
    repeat_mode_tooltip,
};

mod context_menu;
mod cover_grid;
mod credits;
pub use credits::{TrackCreditGroup, TrackCredits, TrackCreditsUpdate};
mod library_artists;
mod library_pagination;
mod models;
pub use models::*;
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
use context_menu::{EntityContextMenuState, EntityContextTarget};
use cover_grid::{CoverGrid, CoverRail};
pub(crate) use track_table::track_table_header_text;
use track_table::{
    TRACK_TABLE_CONTENT_MARGIN, TRACK_TABLE_DIVIDER_END_IN_ROW, TRACK_TABLE_DIVIDER_START_IN_ROW,
    TRACK_TABLE_LIST_MARGIN_END, TRACK_TABLE_LIST_MARGIN_START, TrackTableLayout,
    album_track_number,
};
pub use widgets::{DescriptionRowLayout, OpticalTopAlignLayout, SymbolicAspectIcon};

pub const ARTIST_BLUR_THUMBNAIL_PX: u32 = 96;
pub const ARTIST_HERO_THUMBNAIL_PX: u32 = 1200;
/// 艺人 Hero 封面默认偏上裁剪锚点（Apple Music 肖像构图约 0.21，避免人像头部被切掉）。
const ARTIST_HERO_DEFAULT_FOCAL_Y: f32 = 0.21;
const ARTIST_HERO_PARALLAX_PX: i32 = 38;
const ARTIST_TOP_SONGS_PREVIEW: usize = 9;
const ARTIST_LATEST_COVER_PX: i32 = 156;
const ARTIST_HIGHLIGHTS_SIDE_BY_SIDE_PX: i32 = 940;
const ARTIST_TOP_SONGS_WIDE_PX: i32 = 820;
const ARTIST_TOP_SONGS_TWO_COLUMNS_MIN_PX: i32 = 280;
const ARTIST_HERO_MIN_HEIGHT: i32 = 240;
const ARTIST_HERO_MAX_HEIGHT: i32 = 702;
const ARTIST_HIGHLIGHTS_FOLD_RESERVE_PX: f64 = 262.0;
/// Navigation (docked or overlaid) and the library artist list use the same logical width.
const SIDEBAR_WIDTH_PX: i32 = 256;
/// A 220px pitch gives six regular or five artist covers at 1600px.
const COVER_CARD_PX: i32 = 192;
// Apple Music web uses different crops of the same 4:1 subscriptionHero artwork.
const CATEGORY_ARTWORK_ASPECT: f64 = 16.0 / 9.0;
const WIDE_ARTWORK_ASPECT: f64 = 68.0 / 39.0;
const WIDE_ARTWORK_HEIGHT: i32 = COVER_CARD_PX;
const WIDE_ARTWORK_WIDTH: i32 = (WIDE_ARTWORK_HEIGHT as f64 * WIDE_ARTWORK_ASPECT).round() as i32;
const COVER_MIN_SIDE: i32 = 100;
const COVER_CARD_SPACING: i32 = 16;
const COLLECTION_INITIAL_BATCH: usize = 36;
const COLLECTION_SCROLL_BATCH: usize = 36;
const TRACK_SCROLL_PREFETCH_PX: f64 = 640.0;

struct CollectionPendingRows {
    collection_id: String,
    album_number_width: Option<i32>,
    tracks: Vec<TrackListItem>,
    base_index: usize,
    next_index: usize,
}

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

fn artist_hero_target_height(viewport_height: f64) -> i32 {
    if !viewport_height.is_finite() || viewport_height <= 0.0 {
        return 402;
    }
    (viewport_height - ARTIST_HIGHLIGHTS_FOLD_RESERVE_PX)
        .round()
        .clamp(
            f64::from(ARTIST_HERO_MIN_HEIGHT),
            f64::from(ARTIST_HERO_MAX_HEIGHT),
        ) as i32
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
        pub collection_header: TemplateChild<gtk::Overlay>,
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
        pub collection_tracks_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub collection_loading_spinner: TemplateChild<adw::Spinner>,
        #[template_child]
        pub artist_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub artist_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub artist_hero: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub artist_scroll_shade: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_hero_controls: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_bio_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub artist_artwork: TemplateChild<HesperArtworkFrame>,
        #[template_child]
        pub artist_blurred_artwork: TemplateChild<HesperArtworkFrame>,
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
        pub artist_library_albums_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub artist_library_albums_grid: TemplateChild<CoverGrid>,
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
                collection_header: Default::default(),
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
                collection_tracks_list: Default::default(),
                collection_loading_spinner: Default::default(),
                artist_stack: Default::default(),
                artist_scroll: Default::default(),
                artist_hero: Default::default(),
                artist_scroll_shade: Default::default(),
                artist_hero_controls: Default::default(),
                artist_bio_btn: Default::default(),
                artist_artwork: Default::default(),
                artist_blurred_artwork: Default::default(),
                artist_title_label: Default::default(),
                artist_play_btn: Default::default(),
                artist_favorite_btn: Default::default(),
                artist_favorite_icon: Default::default(),
                artist_more_btn: Default::default(),
                artist_library_albums_section: Default::default(),
                artist_library_albums_grid: Default::default(),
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
        for frame in [
            &*imp.collection_artwork,
            &*imp.artist_artwork,
            &*imp.artist_blurred_artwork,
            &*imp.artist_latest_artwork,
        ] {
            window.watch_thumbnail(frame);
        }
        imp.collection_artwork.set_fixed_size(224);
        imp.collection_title_slot
            .set_layout_manager(Some(OpticalTopAlignLayout::new()));
        imp.collection_description_row
            .set_layout_manager(Some(DescriptionRowLayout::new()));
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
        imp.collection_footer
            .set_margin_start(TRACK_TABLE_DIVIDER_START_IN_ROW);
        imp.collection_footer
            .set_margin_end(TRACK_TABLE_DIVIDER_END_IN_ROW);
        imp.collection_header
            .set_measure_overlay(&*imp.collection_header_content, true);
        imp.collection_header
            .connect_get_child_position(|overlay, _| {
                let w = overlay.width();
                let h = overlay.height();
                (w > 0 && h > 0).then(|| gdk::Rectangle::new(0, 0, w, h))
            });
        for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
            artwork.set_responsive_dimensions(
                32,
                32,
                ARTIST_HERO_MIN_HEIGHT - 2,
                ARTIST_HERO_MIN_HEIGHT - 2,
                None,
            );
            artwork.set_vertical_focal_point(ARTIST_HERO_DEFAULT_FOCAL_Y);
        }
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
            if let Some(win) = win_weak.upgrade() {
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
        imp.lyrics_page.set_active_track_id(track_id);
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
        let page = page_background(palette);
        imp.page_luminance.set(luminance(page.r, page.g, page.b));
        let scrim = gdk::RGBA::new(page.r, page.g, page.b, 1.0);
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

    fn library_tab_widgets(
        &self,
        tab: LibraryTab,
    ) -> (&'static str, &gtk::Stack, LibraryContainer<'_>) {
        let imp = self.imp();
        match tab {
            LibraryTab::RecentlyAdded => (
                "recently_added",
                &imp.library_recently_added_stack,
                LibraryContainer::Grid(&imp.library_recently_added_grid),
            ),
            LibraryTab::Artists => (
                "artists",
                &imp.library_artists_stack,
                LibraryContainer::List(&imp.library_artists_list),
            ),
            LibraryTab::Albums => (
                "albums",
                &imp.library_albums_stack,
                LibraryContainer::Grid(&imp.library_albums_grid),
            ),
            LibraryTab::Songs => (
                "songs",
                &imp.library_songs_stack,
                LibraryContainer::List(&imp.library_songs_list),
            ),
            LibraryTab::MadeForYou => (
                "made_for_you",
                &imp.library_made_for_you_stack,
                LibraryContainer::Grid(&imp.library_made_for_you_grid),
            ),
            LibraryTab::Playlists => (
                "playlists",
                &imp.library_playlists_stack,
                LibraryContainer::Grid(&imp.library_playlists_grid),
            ),
        }
    }

    /// 切换 Library 子视图时 0ms 切页，保留各子页现有卡片/列表行与滚动位置。
    fn switch_library_tab_immediate(&self, tab: LibraryTab) {
        let imp = self.imp();
        imp.active_library_tab.set(tab);
        let (stack_name, _, _) = self.library_tab_widgets(tab);
        imp.library_heading_label
            .set_label(am_core::tr(tab.title()));
        imp.library_tabs_stack.set_visible_child_name(stack_name);
        if imp.signed_in.get() {
            imp.library_stack.set_visible_child_name("tabs");
        } else {
            imp.library_stack.set_visible_child_name("signed_out");
        }
        let summary = imp.library_tab_caches.borrow()[tab.index()].summary.clone();
        if summary.is_empty() {
            imp.library_summary_label
                .set_label(if tab == LibraryTab::Playlists {
                    am_core::tr("Playlists")
                } else {
                    am_core::tr("Personal Library")
                });
        } else {
            let display = am_core::translate_ui_text(&summary, am_core::active_language())
                .map(str::to_string)
                .or_else(|| am_core::translate_count_text(&summary, am_core::active_language()))
                .unwrap_or(summary);
            imp.library_summary_label.set_label(&display);
        }
    }

    /// 更新个人资料库视图（6 类独立子页、按差异增量更新，消除切换延迟与重建卡顿）。
    pub fn set_library(&self, vm: &LibraryViewModel) {
        let imp = self.imp();
        self.set_signed_in(vm.signed_in);

        let summary = if !vm.status_message.is_empty() {
            am_core::translate_ui_text(&vm.status_message, am_core::active_language())
                .map(str::to_string)
                .or_else(|| {
                    am_core::translate_count_text(&vm.status_message, am_core::active_language())
                })
                .unwrap_or_else(|| vm.status_message.clone())
        } else {
            let count = vm
                .total
                .map(|total| total as usize)
                .unwrap_or(vm.items.len());
            am_core::format_count(vm.tab.count_unit(), count)
        };

        let idx = vm.tab.index();
        let (stack_name, tab_stack, container) = self.library_tab_widgets(vm.tab);

        let mut ordered_items;
        let effective_items: &[SearchResultItem] = if vm.tab == LibraryTab::Artists {
            let pinned = imp.pinned_artist_ids.borrow();
            if !pinned.is_empty() {
                ordered_items = vm.items.clone();
                ordered_items.sort_by_key(|item| !pinned.contains(&item.id));
                &ordered_items
            } else {
                &vm.items
            }
        } else if vm.tab == LibraryTab::Albums {
            let pinned = imp.pinned_album_ids.borrow();
            if !pinned.is_empty() {
                ordered_items = vm.items.clone();
                ordered_items.sort_by_key(|item| !pinned.contains(&item.id));
                &ordered_items
            } else {
                &vm.items
            }
        } else if vm.tab == LibraryTab::Songs {
            let pinned = imp.pinned_song_ids.borrow();
            if !pinned.is_empty() {
                ordered_items = vm.items.clone();
                ordered_items.sort_by_key(|item| {
                    let library_id = item
                        .track_row
                        .as_ref()
                        .and_then(|row| row.row_metadata.library_id.as_deref())
                        .unwrap_or(&item.id);
                    !pinned.contains(library_id)
                });
                &ordered_items
            } else {
                &vm.items
            }
        } else {
            &vm.items
        };

        // 先检测与上次渲染列表的差异：一致则跳过重建，前缀追加则增量 append
        let previous_artist = imp
            .library_artist_selection
            .borrow()
            .as_ref()
            .map(|item| item.id.clone());
        let prev_items = imp.library_tab_caches.borrow()[idx].items.clone();
        let is_exact_same = prev_items == effective_items;
        let append_tail = if !is_exact_same
            && !prev_items.is_empty()
            && effective_items.len() > prev_items.len()
            && effective_items[..prev_items.len()] == prev_items[..]
        {
            Some(&effective_items[prev_items.len()..])
        } else {
            None
        };

        {
            let mut caches = imp.library_tab_caches.borrow_mut();
            caches[idx] = LibraryTabCacheSlot {
                items: effective_items.to_vec(),
                summary: summary.clone(),
            };
        }

        if !vm.signed_in {
            self.sync_library_pagination(vm);
            if imp.active_library_tab.get() == vm.tab {
                imp.library_heading_label
                    .set_label(am_core::tr(vm.tab.title()));
                imp.library_summary_label.set_label(&summary);
            }
            imp.library_stack.set_visible_child_name("signed_out");
            return;
        }

        imp.library_stack.set_visible_child_name("tabs");

        if effective_items.is_empty() {
            if vm.tab == LibraryTab::Songs {
                imp.library_songs_pending_rows.borrow_mut().clear();
            }
            match container {
                LibraryContainer::List(list_box) => clear_list_box(list_box),
                LibraryContainer::Grid(grid) => clear_box_children(grid.upcast_ref()),
            }
            tab_stack.set_visible_child_name(if vm.has_more || vm.page_failed {
                "list"
            } else {
                "empty"
            });
            if vm.tab == LibraryTab::Artists {
                self.select_library_artist(None);
            }
        } else {
            let items_to_render = if let Some(tail) = append_tail {
                Some(tail)
            } else if !is_exact_same {
                if vm.tab == LibraryTab::Songs {
                    imp.library_songs_pending_rows.borrow_mut().clear();
                }
                match container {
                    LibraryContainer::List(list_box) => clear_list_box(list_box),
                    LibraryContainer::Grid(grid) => clear_box_children(grid.upcast_ref()),
                }
                Some(effective_items)
            } else {
                None
            };
            if let Some(render_items) = items_to_render {
                self.prune_dead_thumb_slots();
                match container {
                    LibraryContainer::List(list_box) if vm.tab == LibraryTab::Songs => {
                        self.enqueue_library_track_rows(list_box, render_items);
                    }
                    LibraryContainer::List(_) => self.append_library_artist_rows(render_items),
                    LibraryContainer::Grid(grid) => {
                        self.append_square_cover_cards(
                            grid,
                            render_items,
                            UiAction::OpenLibraryItem,
                        );
                    }
                }
            }
            tab_stack.set_visible_child_name("list");
            if vm.tab == LibraryTab::Artists && imp.library_artists_list.selected_row().is_none() {
                let index = effective_items
                    .iter()
                    .position(|item| Some(&item.id) == previous_artist.as_ref())
                    .unwrap_or(0);
                imp.library_artists_list
                    .select_row(imp.library_artists_list.row_at_index(index as i32).as_ref());
            }
        }

        if imp.active_library_tab.get() == vm.tab {
            imp.library_heading_label
                .set_label(am_core::tr(vm.tab.title()));
            imp.library_summary_label.set_label(&summary);
            imp.library_tabs_stack.set_visible_child_name(stack_name);
        }
        self.sync_library_pagination(vm);
    }

    /// 同步登录态至各双态引导视图（Home / Library / Favorite Songs / Radio 提示横幅）。
    pub fn set_signed_in(&self, signed_in: bool) {
        let imp = self.imp();
        let was_signed_in = imp.signed_in.replace(signed_in);
        if was_signed_in != signed_in {
            self.clear_artist_menu_state();
            if imp.search_library.is_active() {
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

    /// 绑定并渲染「主页（Home）」个性化推荐货架（首栏 Hero 竖版海报 + 其余方卡货架）。
    pub fn set_home_data(&self, vm: &HomePageViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        clear_box_children(&imp.home_shelves_box);
        imp.home_loaded_once.set(true);
        imp.home_status_label.set_label(&vm.status_message);

        if !vm.signed_in && !imp.signed_in.get() {
            imp.home_stack.set_visible_child_name("signed_out");
            return;
        }
        if vm.shelves.is_empty() {
            imp.home_stack.set_visible_child_name("empty");
            return;
        }
        self.populate_discovery_shelves(&imp.home_shelves_box, &vm.shelves);
        imp.home_stack.set_visible_child_name("content");
    }

    /// 绑定并渲染「新发现（New）」流派筛选胶囊、编辑精选货架及 Top Songs/Albums/Playlists 榜单。
    pub fn set_new_data(&self, vm: &NewPageViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        *imp.selected_new_genre_id.borrow_mut() = vm.selected_genre_id.clone();
        imp.new_status_label.set_label(&vm.status_message);

        clear_box_children(&imp.new_genres_box);
        let has_genres = !vm.genres.is_empty();
        imp.new_genres_section.set_visible(has_genres);
        if has_genres {
            let append_genre_chip = |label: &str, gid: Option<String>, selected: bool| {
                let btn = gtk::Button::builder()
                    .label(label)
                    .focus_on_click(false)
                    .build();
                btn.add_css_class("flat");
                btn.add_css_class("hesper-genre-chip");
                if selected {
                    btn.add_css_class("is-selected");
                }
                let tx = imp.action_tx.clone();
                let target_gid = gid;
                btn.connect_clicked(move |_| {
                    let _ = tx.try_send(UiAction::LoadNew {
                        force: false,
                        genre_id: target_gid.clone(),
                    });
                });
                imp.new_genres_box.append(&btn);
            };
            append_genre_chip(
                am_core::tr("All Genres"),
                None,
                vm.selected_genre_id.is_none(),
            );
            for g in &vm.genres {
                let selected = vm.selected_genre_id.as_deref() == Some(g.id.as_str());
                append_genre_chip(&g.name, Some(g.id.clone()), selected);
            }
        }

        clear_box_children(&imp.new_shelves_box);
        self.populate_discovery_shelves(&imp.new_shelves_box, &vm.shelves);

        clear_list_box(&imp.new_top_songs_list);
        imp.new_top_songs_section
            .set_visible(!vm.top_songs.is_empty());
        for (idx, track) in vm.top_songs.iter().enumerate() {
            let row = build_track_list_row(
                track,
                self,
                self.create_track_row_thumb(&track.track_id, track.artwork_url.as_deref()),
                UiAction::PlayNewChartSongs { start_index: idx },
            );
            imp.new_top_songs_list.append(&row);
        }

        clear_box_children(imp.new_top_albums_box.upcast_ref());
        imp.new_top_albums_section
            .set_visible(!vm.top_albums.is_empty());
        if !vm.top_albums.is_empty() {
            self.append_horizontal_discovery_cards(
                imp.new_top_albums_box.upcast_ref(),
                &vm.top_albums,
                false,
                false,
            );
        }

        clear_box_children(imp.new_top_playlists_box.upcast_ref());
        imp.new_top_playlists_section
            .set_visible(!vm.top_playlists.is_empty());
        if !vm.top_playlists.is_empty() {
            self.append_horizontal_discovery_cards(
                imp.new_top_playlists_box.upcast_ref(),
                &vm.top_playlists,
                false,
                false,
            );
        }

        let is_empty = vm.shelves.is_empty()
            && vm.top_songs.is_empty()
            && vm.top_albums.is_empty()
            && vm.top_playlists.is_empty();
        imp.new_stack
            .set_visible_child_name(if is_empty { "empty" } else { "content" });
    }

    /// 绑定并渲染「广播（Radio — 仅点播）」热门电台与风格电台货架。
    pub fn set_radio_data(&self, vm: &RadioPageViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        imp.radio_status_label.set_label(&vm.status_message);
        imp.radio_guest_banner
            .set_visible(!vm.signed_in && !imp.signed_in.get());

        clear_box_children(&imp.radio_shelves_box);
        self.populate_discovery_shelves(&imp.radio_shelves_box, &vm.shelves);

        let is_empty = vm.shelves.is_empty();
        imp.radio_stack
            .set_visible_child_name(if is_empty { "empty" } else { "content" });
    }

    /// 搜索页独立的类别浏览网格，按可用宽度排列，最多五列。
    pub fn set_search_landing(&self, vm: &SearchLandingViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        imp.search_landing_status_label
            .set_label(&vm.status_message);
        imp.search_landing_status_label
            .set_visible(vm.categories.is_empty());

        clear_flow_box(&imp.search_categories_grid);
        imp.search_categories_grid
            .add_css_class("hesper-cover-grid");
        imp.search_categories_section
            .set_visible(!vm.categories.is_empty());
        for cat in &vm.categories {
            let btn = self.build_category_card_button(cat);
            imp.search_categories_grid.insert(&btn, -1);
            if let Some(fb_child) = btn.parent().and_downcast::<gtk::FlowBoxChild>() {
                fb_child.set_focusable(false);
                fb_child.set_halign(gtk::Align::Fill);
                fb_child.set_hexpand(true);
            }
        }

        if imp.search_entry.text().trim().is_empty() {
            imp.search_results_stack.set_visible_child_name("landing");
        }
    }

    /// 绑定并推入 Search 分类下钻详情页（Curator / Editorial Grouping / Genre Charts）。
    pub fn present_browse_drilldown(&self, vm: &BrowseDrilldownViewModel) {
        self.begin_detail_request();
        let imp = self.imp();
        self.prune_dead_thumb_slots();

        imp.browse_drilldown_title_label.set_label(&vm.title);
        imp.browse_drilldown_subtitle_label.set_label(&vm.subtitle);
        imp.browse_drilldown_subtitle_label
            .set_visible(!vm.subtitle.trim().is_empty());

        clear_box_children(&imp.browse_drilldown_shelves_box);
        self.populate_discovery_shelves(&imp.browse_drilldown_shelves_box, &vm.shelves);

        clear_list_box(&imp.browse_drilldown_songs_list);
        imp.browse_drilldown_songs_section
            .set_visible(!vm.songs.is_empty());
        for (idx, track) in vm.songs.iter().enumerate() {
            let row = build_track_list_row(
                track,
                self,
                self.create_track_row_thumb(&track.track_id, track.artwork_url.as_deref()),
                UiAction::PlayDrilldownSongs { start_index: idx },
            );
            imp.browse_drilldown_songs_list.append(&row);
        }

        let is_empty = vm.shelves.is_empty() && vm.songs.is_empty();
        if is_empty {
            imp.browse_drilldown_empty_status.set_title(&vm.title);
            imp.browse_drilldown_stack.set_visible_child_name("empty");
        } else {
            imp.browse_drilldown_stack.set_visible_child_name("content");
        }

        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        if prev != SidebarPage::BrowseDrilldown {
            self.push_nav_history(prev);
        }
        imp.current_detail.set(None);
        *imp.current_page.borrow_mut() = SidebarPage::BrowseDrilldown;
        self.sync_sidebar_selection(&SidebarPage::BrowseDrilldown);
        imp.content_stack.set_visible_child_name("browse_drilldown");
        imp.content_nav_page.set_title(&vm.title);
        imp.header_title.set_subtitle(&vm.subtitle);
        self.close_navigation_drawer();
        self.sync_content_header();
    }

    pub fn has_user_navigated(&self) -> bool {
        self.imp().user_has_navigated.get()
    }

    /// 动态填充侧边栏「Playlists」区用户自定义歌单列表（置顶置空去重「喜爱歌曲」）。
    pub fn set_sidebar_playlists(&self, items: &[SidebarPlaylistItem]) {
        let imp = self.imp();
        clear_list_box(&imp.nav_playlists_user_list);

        let fav_id = items
            .iter()
            .find(|it| it.is_favorite_songs && !it.id.trim().is_empty())
            .map(|it| it.id.clone());
        *imp.favorite_playlist_id.borrow_mut() = fav_id;

        let mut seen = HashSet::new();
        let mut user_items = Vec::new();
        for it in items {
            let trimmed_id = it.id.trim();
            if it.is_favorite_songs || trimmed_id.is_empty() || !seen.insert(trimmed_id.to_string())
            {
                continue;
            }
            user_items.push(SidebarPlaylistItem {
                id: trimmed_id.to_string(),
                name: it.name.clone(),
                description: it.description.clone(),
                is_favorite_songs: false,
                can_edit: it.can_edit,
                can_delete: it.can_delete,
                catalog_id: it.catalog_id.clone(),
            });
        }
        {
            let pinned = imp.pinned_playlist_ids.borrow();
            user_items.sort_by_key(|it| !pinned.contains(&it.id));
        }
        for normalized in &user_items {
            let is_pinned = self.is_playlist_pinned(&normalized.id);
            let row = build_sidebar_user_playlist_row(normalized, is_pinned);
            row.set_selectable(false);
            let (id, name) = (normalized.id.clone(), normalized.name.clone());
            self.wire_detail_prefetch(&row, {
                let id = id.clone();
                let name = name.clone();
                move || Some(sidebar_playlist_prefetch(id.clone(), name.clone()))
            });
            self.attach_right_click_menu(&row, move |win, rect| {
                win.open_entity_context_menu_at(
                    rect,
                    EntityContextTarget::Playlist {
                        id: id.clone(),
                        title: name.clone(),
                        is_library_playlist: id.starts_with("p."),
                        is_favorite_songs: false,
                        show_open_playlist: true,
                    },
                );
            });
            imp.nav_playlists_user_list.append(&row);
        }
        *imp.sidebar_playlists.borrow_mut() = user_items;
        self.refresh_track_menu_playlists();

        let current = imp.current_page.borrow().clone();
        if matches!(current, SidebarPage::UserPlaylist(_)) {
            self.sync_sidebar_selection(&current);
        }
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
                let Some((r, g, b)) = window.imp().collection_artwork_color.get() else {
                    return;
                };
                let gradient = gtk::cairo::LinearGradient::new(0.0, 0.0, 0.0, f64::from(height));
                gradient.add_color_stop_rgba(0.0, r, g, b, 0.16);
                gradient.add_color_stop_rgba(1.0, r, g, b, 0.0);
                if context.set_source(&gradient).is_ok() {
                    let _ = context.paint();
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
        self.attach_right_click_menu(&*imp.collection_header, move |win, rect| {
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
                                win.sync_artist_highlights_layout(
                                    page_size as i32 - 2 * TRACK_TABLE_CONTENT_MARGIN,
                                );
                                win.imp().artist_highlights.queue_resize();
                            }
                        });
                    } else {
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

    fn set_collection_header(&self, col: &CollectionViewModel) {
        let imp = self.imp();
        let show_subtitle = !self.set_collection_artist_links(col);
        let mut metadata: Vec<String> = Vec::new();
        if show_subtitle {
            let localized_sub =
                am_core::translate_ui_text(&col.subtitle, am_core::active_language())
                    .unwrap_or(&col.subtitle);
            if !localized_sub.trim().is_empty() {
                metadata.push(localized_sub.to_owned());
            }
        }
        if let Some(album) = col.album.as_ref() {
            if let Some(genre) = album.genre.as_deref()
                && !genre.trim().is_empty()
            {
                metadata.push(genre.trim().to_owned());
            }
            if let Some(year) = album.year.as_deref()
                && !year.trim().is_empty()
            {
                metadata.push(year.trim().to_owned());
            }
        } else {
            let track_count = col.tracks.len();
            if track_count > 0 {
                metadata.push(am_core::format_song_count(track_count));
            }
            let total_duration_ms = col.tracks.iter().try_fold(0_u64, |total, track| {
                (track.duration_ms > 0).then(|| total.saturating_add(track.duration_ms))
            });
            if let Some(duration_ms) = total_duration_ms.filter(|&d| d > 0) {
                metadata.push(format_collection_duration_ms(duration_ms));
            }
        }
        imp.collection_subtitle_label
            .set_label(&metadata.join(" · "));
        imp.collection_subtitle_label.set_visible(false);

        let traits = collect_collection_audio_traits(col);
        *imp.current_collection_meta_items.borrow_mut() = (metadata.clone(), traits.clone());
        self.render_collection_metadata_flow(&metadata, &traits);
        imp.collection_info_scroll.vadjustment().set_value(0.0);
        imp.collection_info_scroll.set_visible(
            imp.collection_metadata_flow.get_visible() || imp.collection_artist_links.get_visible(),
        );

        let description = col
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        self.update_collection_description(description);

        if let Some(album) = &col.album {
            imp.collection_library_btn.set_visible(true);
            imp.collection_library_btn.set_sensitive(true);
            Self::sync_album_library_button(&imp.collection_library_btn, album.in_library);
        } else {
            let in_library = imp.current_collection_in_library.get();
            let is_fav_playlist = imp.current_collection_is_favorite_songs.get();
            let can_remove = col.can_delete == Some(true) && !is_fav_playlist;
            imp.collection_library_btn.set_visible(!is_fav_playlist);
            imp.collection_library_btn
                .set_sensitive(!in_library || can_remove);
            Self::sync_playlist_library_button(&imp.collection_library_btn, in_library, can_remove);
        }

        imp.collection_artwork_color
            .set(col.album.as_ref().and_then(|album| {
                let color = album.artwork_color.as_deref()?;
                if color.len() != 6 {
                    return None;
                }
                let rgb = u32::from_str_radix(color, 16).ok()?;
                Some((
                    f64::from(rgb >> 16) / 255.0,
                    f64::from((rgb >> 8) & 255) / 255.0,
                    f64::from(rgb & 255) / 255.0,
                ))
            }));
        imp.collection_tint.queue_draw();
    }

    fn render_collection_metadata_flow(&self, text_items: &[String], traits: &[String]) {
        let flow = &self.imp().collection_metadata_flow;
        clear_flow_box(flow);
        let lang = am_core::active_language();
        let badges = resolve_collection_audio_badges(traits);
        let total_items = text_items.len() + badges.len();
        let mut item_idx = 0usize;

        let append_entry = |widget: &gtk::Widget, idx: usize| {
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            cell.set_valign(gtk::Align::Center);
            cell.append(widget);
            if idx + 1 < total_items {
                let sep = gtk::Label::builder()
                    .label(" · ")
                    .single_line_mode(true)
                    .valign(gtk::Align::Center)
                    .build();
                sep.add_css_class("hesper-collection-meta-sep");
                cell.append(&sep);
            }
            flow.insert(&cell, -1);
            if let Some(child) = cell.parent().and_downcast::<gtk::FlowBoxChild>() {
                child.set_focusable(false);
            }
        };

        for text in text_items {
            let lbl = gtk::Label::builder()
                .label(text)
                .single_line_mode(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .valign(gtk::Align::Center)
                .build();
            lbl.add_css_class("hesper-collection-meta-item");
            append_entry(lbl.upcast_ref(), item_idx);
            item_idx += 1;
        }

        for kind in &badges {
            let item = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            item.set_valign(gtk::Align::Center);
            item.add_css_class("hesper-collection-audio-badge");

            let (icon_w, icon_h) = kind.icon_size();
            let icon = SymbolicAspectIcon::new(kind.icon_name(), icon_w, icon_h);
            item.append(&icon);

            let label = gtk::Label::builder()
                .label(kind.label_for(lang))
                .single_line_mode(true)
                .valign(gtk::Align::Center)
                .build();
            item.append(&label);

            append_entry(item.upcast_ref(), item_idx);
            item_idx += 1;
        }

        flow.set_visible(total_items > 0);
    }

    fn update_collection_description(&self, description: Option<&str>) {
        let imp = self.imp();
        let trimmed = description.map(str::trim).filter(|s| !s.is_empty());
        let Some(full_text) = trimmed else {
            imp.collection_description_expandable.set(false);
            imp.collection_description_label.set_label("");
            imp.collection_description_label.set_visible(false);
            imp.collection_description_more_label.set_visible(false);
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            imp.collection_description_row.set_tooltip_text(None);
            imp.collection_description_row.set_visible(false);
            self.sync_collection_description_truncation();
            return;
        };

        let preview: String = full_text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        imp.collection_description_label.set_label(&preview);
        imp.collection_description_label.set_visible(true);
        imp.collection_description_more_label
            .set_label(am_core::tr("More"));
        imp.collection_description_row.set_visible(true);
        self.sync_collection_description_truncation();

        let win_weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(win) = win_weak.upgrade() {
                win.sync_collection_description_truncation();
            }
        });
    }

    // Re-evaluate the full text on viewport or content changes so a wider window
    // restores the preview. Keep the artists and audio badges reachable even
    // when a long list cannot fit between a single-line title and the actions.
    fn fit_collection_header(&self, width: i32) {
        if width <= 0 {
            return;
        }
        let imp = self.imp();
        let info = &imp.collection_info_scroll;
        let column = &imp.collection_meta_column;
        let height = imp.collection_artwork.height_request();
        info.set_max_content_height(-1);
        info.set_vscrollbar_policy(gtk::PolicyType::External);
        for (title_lines, desc_lines, gap) in [(2, 2, 6), (2, 1, 3), (1, 2, 6), (1, 1, 2)] {
            imp.collection_title_label.set_lines(title_lines);
            imp.collection_description_label.set_lines(desc_lines);
            column.set_spacing(gap);
            if column.measure(gtk::Orientation::Vertical, width).1 <= height {
                return;
            }
        }
        let overflow = column.measure(gtk::Orientation::Vertical, width).1 - height;
        let rows = info.measure(gtk::Orientation::Vertical, width).1;
        info.set_max_content_height((rows - overflow).max(1));
        info.set_vscrollbar_policy(gtk::PolicyType::Automatic);
    }

    pub(crate) fn sync_collection_description_truncation(&self) {
        let imp = self.imp();
        self.fit_collection_header(imp.collection_meta_column.width());
        if !imp.collection_description_row.get_visible() {
            imp.collection_description_expandable.set(false);
            imp.collection_description_more_label.set_visible(false);
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            return;
        }
        let preview = imp.collection_description_label.label();
        if preview.is_empty() {
            imp.collection_description_expandable.set(false);
            imp.collection_description_more_label.set_visible(false);
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            return;
        }

        let avail_w = imp
            .collection_meta_column
            .width()
            .max(imp.collection_description_label.width());
        let preview_truncated = if avail_w > 24 {
            let layout = imp
                .collection_description_label
                .create_pango_layout(Some(preview.as_str()));
            layout.set_width(avail_w * gtk::pango::SCALE);
            layout.set_wrap(gtk::pango::WrapMode::WordChar);
            layout.line_count() > imp.collection_description_label.lines()
        } else {
            preview.chars().count() > 110
                || imp
                    .current_collection_description
                    .borrow()
                    .as_deref()
                    .is_some_and(|s| s.contains('\n'))
        };

        imp.collection_description_expandable.set(preview_truncated);
        imp.collection_description_more_label
            .set_visible(preview_truncated);
        if preview_truncated {
            imp.collection_description_row
                .add_css_class("is-expandable");
            imp.collection_description_row
                .set_cursor_from_name(Some("pointer"));
            imp.collection_description_row
                .set_tooltip_text(Some(am_core::tr("More")));
        } else {
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            imp.collection_description_row.set_tooltip_text(None);
        }
    }

    pub(crate) fn build_long_text_dialog(
        &self,
        title: &str,
        subtitle: Option<&str>,
        full_text: &str,
    ) -> adw::Dialog {
        let win_h = self.height().max(520);
        let target_w = (self.width() - 48).clamp(320, 540);
        let max_dialog_h = ((f64::from(win_h) * 0.70).round() as i32).clamp(260, 560);

        let dialog = adw::Dialog::builder().content_width(target_w).build();
        dialog.add_css_class("hesper-description-dialog");
        dialog.add_css_class("hesper-m3-dialog");

        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.add_css_class("hesper-dialog-sheet-content");

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let title_col = gtk::Box::new(gtk::Orientation::Vertical, 3);
        title_col.set_hexpand(true);
        let title_lbl = gtk::Label::builder()
            .label(title)
            .tooltip_text(title)
            .width_chars(1)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .lines(2)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .build();
        title_lbl.add_css_class("hesper-dialog-title");
        title_col.append(&title_lbl);
        if let Some(sub) = subtitle.map(str::trim).filter(|s| !s.is_empty()) {
            let sub_lbl = gtk::Label::builder()
                .label(sub)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            sub_lbl.add_css_class("hesper-dialog-subtitle");
            title_col.append(&sub_lbl);
        }
        header.append(&title_col);

        let close_btn = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(am_core::tr("Close"))
            .valign(gtk::Align::Start)
            .focus_on_click(false)
            .build();
        close_btn.add_css_class("flat");
        close_btn.add_css_class("circular");
        close_btn.add_css_class("hesper-dialog-close-btn");
        let dialog_weak = dialog.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(d) = dialog_weak.upgrade() {
                d.close();
            }
        });
        header.append(&close_btn);
        root.append(&header);

        let body_lbl = gtk::Label::builder()
            .label(full_text)
            .xalign(0.0)
            .yalign(0.0)
            .valign(gtk::Align::Start)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .margin_end(12)
            .margin_top(2)
            .margin_bottom(2)
            .selectable(true)
            .build();
        body_lbl.add_css_class("hesper-dialog-body");

        // Album dialogs add a subtitle and can wrap their title. Reserve the
        // measured header, 24px sheet padding and 12px gap before capping the body.
        let content_width = target_w - 48;
        let header_h = header.measure(gtk::Orientation::Vertical, content_width).0;
        let viewport = gtk::Viewport::builder()
            .scroll_to_focus(false)
            .child(&body_lbl)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height((max_dialog_h - 48 - 12 - header_h).max(120))
            .overlay_scrolling(true)
            .hexpand(true)
            .child(&viewport)
            .build();
        root.append(&scroll);

        dialog.set_child(Some(&root));
        dialog.set_focus(Some(&close_btn));
        dialog
    }

    pub(crate) fn build_collection_description_dialog(&self) -> Option<adw::Dialog> {
        let imp = self.imp();
        let full_text = imp
            .current_collection_description
            .borrow()
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let title = imp.collection_title_label.label().to_string();
        let subtitle = imp.collection_subtitle_label.label().to_string();
        Some(self.build_long_text_dialog(&title, Some(&subtitle), &full_text))
    }

    fn present_collection_description_dialog(&self) {
        if let Some(dialog) = self.build_collection_description_dialog() {
            dialog.present(Some(self));
        }
    }

    fn set_collection_artist_links(&self, col: &CollectionViewModel) -> bool {
        let links = &self.imp().collection_artist_links;
        clear_flow_box(links);
        if let Some(album) = &col.album {
            for (index, artist) in album.artists.iter().enumerate() {
                let separator = match album.artists.len() - index {
                    1 => "",
                    2 => " & ",
                    _ => ", ",
                };
                let fallback = if album.artists.len() == 1 {
                    &col.subtitle
                } else {
                    &artist.id
                };
                self.append_collection_artist_link(
                    artist.label(fallback),
                    separator,
                    artist.open(fallback),
                );
            }
            if album.artists.is_empty()
                && let Some(track) = col.tracks.first()
            {
                self.append_collection_artist_link(
                    &col.subtitle,
                    "",
                    UiAction::OpenTrackRelated {
                        track_id: track.track_id.clone(),
                        kind: SearchResultKind::Artist,
                        title: col.subtitle.clone(),
                        artist: col.subtitle.clone(),
                    },
                );
            }
        }
        let has_links = links.first_child().is_some();
        links.set_visible(has_links);
        has_links
    }

    fn append_collection_artist_link(&self, title: &str, separator: &str, action: UiAction) {
        let label = gtk::Label::builder()
            .label(title)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let button = gtk::Button::builder()
            .child(&label)
            .focus_on_click(false)
            .css_classes(["flat", "hesper-album-artist"])
            .tooltip_text(title)
            .build();
        let weak = self.downgrade();
        button.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade() {
                win.emit_action(action.clone());
            }
        });
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.append(&button);
        if !separator.is_empty() {
            row.append(&gtk::Label::new(Some(separator)));
        }
        let links = &self.imp().collection_artist_links;
        links.insert(&row, -1);
        if let Some(child) = row.parent().and_downcast::<gtk::FlowBoxChild>() {
            child.set_focusable(false);
        }
    }

    fn set_collection_footer(&self, col: &CollectionViewModel) {
        let imp = self.imp();
        let album = col.album.as_ref();
        let release_date = album.and_then(|album| album.release_date.as_deref());
        let copyright = album.and_then(|album| album.copyright.as_deref());
        let track_count = album
            .and_then(|album| album.track_count)
            .map_or(col.tracks.len(), |count| count as usize);
        let duration_ms = col.tracks.iter().try_fold(0_u64, |total, track| {
            (track.duration_ms > 0).then(|| total.saturating_add(track.duration_ms))
        });
        let mut summary = am_core::format_song_count(track_count);
        if track_count == col.tracks.len()
            && let Some(duration_ms) = duration_ms.filter(|&duration| duration > 0)
        {
            summary.push_str(" · ");
            summary.push_str(&format_duration_ms(duration_ms));
        }
        let metadata = [
            release_date,
            (track_count != 0).then_some(summary.as_str()),
            copyright,
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
        imp.collection_footer_meta.set_label(&metadata);
        imp.collection_footer_meta.set_visible(!metadata.is_empty());
        let complete = album.and_then(|album| album.complete_album_id.clone());
        imp.collection_complete_btn.set_visible(complete.is_some());
        *imp.collection_complete_album.borrow_mut() = complete;
    }

    pub fn set_album_in_library(&self, album_id: &str, in_library: bool) {
        let imp = self.imp();
        if imp.current_collection_id.borrow().as_deref() == Some(album_id) {
            Self::sync_album_library_button(&imp.collection_library_btn, in_library);
        }
        if imp
            .current_artist_latest_album
            .borrow()
            .as_ref()
            .is_some_and(|album| album.id == album_id)
        {
            Self::sync_album_library_button(&imp.artist_latest_library_btn, in_library);
        }
    }

    fn sync_album_library_button(button: &gtk::Button, in_library: bool) {
        button.set_icon_name(if in_library {
            "object-select-symbolic"
        } else {
            "list-add-symbolic"
        });
        button.set_tooltip_text(Some(if in_library {
            "Remove Album from Library"
        } else {
            "Add Album to Library"
        }));
        if in_library {
            button.add_css_class("is-in-library");
        } else {
            button.remove_css_class("is-in-library");
        }
    }

    fn sync_playlist_library_button(button: &gtk::Button, in_library: bool, can_remove: bool) {
        button.set_icon_name(if in_library {
            "object-select-symbolic"
        } else {
            "list-add-symbolic"
        });
        button.set_tooltip_text(Some(if in_library {
            "Remove Playlist from Library"
        } else {
            "Add Playlist to Library"
        }));
        if in_library {
            button.add_css_class("is-in-library");
            button.set_sensitive(can_remove);
        } else {
            button.remove_css_class("is-in-library");
        }
    }

    fn emit_album_library_action(&self, button: &gtk::Button, album_id: String) {
        self.emit_action(if button.has_css_class("is-in-library") {
            UiAction::RemoveAlbumFromLibrary { album_id }
        } else {
            UiAction::AddAlbumToLibrary { album_id }
        });
    }

    fn sync_artist_highlights_layout(&self, width: i32) {
        let imp = self.imp();
        let songs = &imp.artist_top_songs_list;
        let columns = match width {
            ARTIST_TOP_SONGS_WIDE_PX.. => 3,
            ARTIST_TOP_SONGS_TWO_COLUMNS_MIN_PX.. => 2,
            _ => 1,
        };
        let child_count = songs.observe_children().n_items() as usize;
        let min_columns = if columns == 2 && child_count > 1 {
            2
        } else {
            1
        };
        if songs.max_children_per_line() != columns {
            songs.set_max_children_per_line(columns);
        }
        if songs.min_children_per_line() != min_columns {
            songs.set_min_children_per_line(min_columns);
        }
        if child_count > 0 {
            // 窄屏 2 列时若为奇数首（如 9 首），隐藏最后 1 首呈现工整的 2×4（8 首），避免右下角缺角。
            let visible_count = if columns == 2 && child_count > 1 && child_count % 2 == 1 {
                child_count - 1
            } else {
                child_count
            };
            for index in 0..child_count {
                let Some(child) = songs.child_at_index(index as i32) else {
                    continue;
                };
                let visible = index < visible_count;
                if child.get_visible() != visible {
                    child.set_visible(visible);
                }
                if visible && index + columns as usize >= visible_count {
                    child.add_css_class("hesper-artist-top-songs-last-row");
                } else {
                    child.remove_css_class("hesper-artist-top-songs-last-row");
                }
            }
        }

        let grid = &imp.artist_highlights;
        let wide = width >= ARTIST_HIGHLIGHTS_SIDE_BY_SIDE_PX
            && imp.artist_latest_release_section.get_visible()
            && imp.artist_top_songs_section.get_visible();
        let layout = grid
            .layout_manager()
            .expect("artist highlights grid layout");
        let top_cell = layout
            .layout_child(&*imp.artist_top_songs_section)
            .downcast::<gtk::GridLayoutChild>()
            .expect("top songs grid layout");
        let top_row = i32::from(!wide);
        let latest_width = if wide {
            ((width as f32 * 0.33).round() as i32).clamp(316, 412)
        } else {
            -1
        };
        imp.artist_latest_release_section
            .set_width_request(latest_width);
        if top_cell.row() == top_row {
            return;
        }
        let latest_cell = layout
            .layout_child(&*imp.artist_latest_release_section)
            .downcast::<gtk::GridLayoutChild>()
            .expect("latest release grid layout");
        latest_cell.set_column_span(if wide { 1 } else { 2 });
        top_cell.set_column(if wide { 1 } else { 0 });
        top_cell.set_column_span(if wide { 1 } else { 2 });
        top_cell.set_row(top_row);
    }

    fn current_artist_viewport_size(&self) -> (i32, f64) {
        let imp = self.imp();
        let adj_w = imp.artist_scroll.hadjustment().page_size().round() as i32;
        let width = if adj_w > 1 {
            adj_w
        } else if imp.artist_scroll.width() > 1 {
            imp.artist_scroll.width()
        } else if imp.artist_stack.width() > 1 {
            imp.artist_stack.width()
        } else if imp.content_stack.width() > 1 {
            imp.content_stack.width()
        } else {
            (self.width() - 250).max(480)
        };

        let adj_h = imp.artist_scroll.vadjustment().page_size();
        let height = if adj_h > 1.0 {
            adj_h
        } else if imp.artist_scroll.height() > 1 {
            f64::from(imp.artist_scroll.height())
        } else if imp.artist_stack.height() > 1 {
            f64::from(imp.artist_stack.height())
        } else if imp.content_stack.height() > 1 {
            f64::from(imp.content_stack.height())
        } else {
            f64::from((self.height() - 84).max(ARTIST_HERO_MIN_HEIGHT))
        };
        (width, height)
    }

    fn sync_artist_hero_height(&self, viewport_height: f64) -> bool {
        let hero = &self.imp().artist_hero;
        let height = artist_hero_target_height(viewport_height);
        if hero.height_request() != height {
            hero.set_height_request(height);
            self.sync_artist_scroll();
            true
        } else {
            false
        }
    }

    fn sync_artist_scroll(&self) {
        let imp = self.imp();
        let offset = imp.artist_scroll.vadjustment().value();
        let height = f64::from(imp.artist_hero.height_request().max(ARTIST_HERO_MIN_HEIGHT));
        let progress = (offset / height).clamp(0.0, 1.0);
        let ease = |value: f64| {
            let t = value.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let parallax = (progress * f64::from(ARTIST_HERO_PARALLAX_PX)) as f32;
        for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
            artwork.set_vertical_parallax(parallax, ARTIST_HERO_PARALLAX_PX);
        }
        imp.artist_blurred_artwork
            .set_opacity(ease(progress / 0.68));
        imp.artist_scroll_shade
            .set_opacity(ease((progress - 0.10) / 0.90));
        let controls = 1.0 - ease(progress / 0.88);
        imp.artist_hero_controls.set_opacity(controls);
        imp.artist_hero_controls.set_can_target(controls > 0.0);
        self.sync_content_header_foreground();
    }

    /// Update the artist favorite control when the corresponding result arrives.
    pub fn set_artist_favorite(&self, artist_id: &str, favorite: Option<bool>) {
        let imp = self.imp();
        let catalog_id = self.artist_catalog_id_for_menu(artist_id);
        let favorite = favorite
            .or_else(|| self.artist_favorite_for_menu(artist_id, catalog_id.as_deref(), None));
        if let Some(favorite) = favorite {
            let aliases = imp
                .artist_catalog_mappings
                .borrow()
                .iter()
                .filter(|(_, mapped)| Some(mapped.as_str()) == catalog_id.as_deref())
                .map(|(alias, _)| alias.clone())
                .collect::<Vec<_>>();
            let mut states = imp.artist_favorite_states.borrow_mut();
            states.insert(artist_id.to_owned(), favorite);
            if let Some(catalog_id) = &catalog_id {
                states.insert(catalog_id.clone(), favorite);
            }
            for alias in aliases {
                states.insert(alias, favorite);
            }
        }
        if imp.library_artist_catalog_id.borrow().as_deref() == catalog_id.as_deref()
            && catalog_id.is_some()
        {
            self.set_library_artist_favorite(favorite);
        }
        if imp.current_artist_catalog_id.borrow().as_deref() == catalog_id.as_deref()
            && catalog_id.is_some()
        {
            self.sync_artist_favorite_button(favorite);
        }
        self.refresh_artist_context_menu(artist_id, catalog_id.as_deref());
    }

    pub fn set_artist_favorite_state(
        &self,
        artist_id: &str,
        catalog_id: Option<&str>,
        favorite: Option<bool>,
    ) {
        let imp = self.imp();
        imp.artist_favorite_pending.borrow_mut().remove(artist_id);
        if let Some(catalog_id) = catalog_id {
            imp.artist_favorite_pending.borrow_mut().remove(catalog_id);
        }
        if favorite.is_none() {
            return;
        }
        if let Some(catalog_id) =
            catalog_id.filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        {
            imp.artist_favorite_pending.borrow_mut().remove(catalog_id);
            imp.artist_catalog_mappings
                .borrow_mut()
                .insert(artist_id.to_owned(), catalog_id.to_owned());
        }
        self.set_artist_favorite(artist_id, favorite);
    }

    pub fn clear_artist_menu_state(&self) {
        let imp = self.imp();
        imp.artist_favorite_states.borrow_mut().clear();
        imp.artist_catalog_mappings.borrow_mut().clear();
        imp.artist_favorite_pending.borrow_mut().clear();
        self.sync_artist_favorite_button(None);
        self.set_library_artist_favorite(None);
        self.refresh_artist_context_menu("", None);
    }

    pub(super) fn artist_catalog_id_for_menu(&self, artist_id: &str) -> Option<String> {
        if !artist_id.is_empty() && artist_id.bytes().all(|byte| byte.is_ascii_digit()) {
            Some(artist_id.to_owned())
        } else {
            self.imp()
                .artist_catalog_mappings
                .borrow()
                .get(artist_id)
                .cloned()
        }
    }

    pub(super) fn artist_favorite_for_menu(
        &self,
        artist_id: &str,
        catalog_id: Option<&str>,
        fallback: Option<bool>,
    ) -> Option<bool> {
        let imp = self.imp();
        let mapped = self.artist_catalog_id_for_menu(artist_id);
        let catalog_id = catalog_id.or(mapped.as_deref());
        let states = imp.artist_favorite_states.borrow();
        let favorite = catalog_id
            .and_then(|id| states.get(id))
            .or_else(|| states.get(artist_id))
            .copied();
        drop(states);
        favorite
            .or_else(|| {
                (catalog_id.is_some()
                    && imp.library_artist_catalog_id.borrow().as_deref() == catalog_id)
                    .then(|| imp.library_artist_is_favorite.get())
                    .flatten()
            })
            .or_else(|| {
                (catalog_id.is_some()
                    && imp.current_artist_catalog_id.borrow().as_deref() == catalog_id)
                    .then(|| imp.current_artist_favorite.get())
                    .flatten()
            })
            .or(fallback)
    }

    pub(super) fn ensure_artist_favorite_state(&self, artist_id: &str, catalog_id: Option<&str>) {
        let imp = self.imp();
        if !imp.signed_in.get() || artist_id.is_empty() || artist_id.contains(['/', '?', '#']) {
            return;
        }
        let catalog_id = catalog_id
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
            .map(ToOwned::to_owned)
            .or_else(|| self.artist_catalog_id_for_menu(artist_id));
        if let Some(catalog_id) = &catalog_id {
            imp.artist_catalog_mappings
                .borrow_mut()
                .insert(artist_id.to_owned(), catalog_id.clone());
        }
        if self
            .artist_favorite_for_menu(artist_id, catalog_id.as_deref(), None)
            .is_some()
            || (catalog_id.is_none() && !artist_id.starts_with("r."))
        {
            return;
        }
        let key = catalog_id.as_deref().unwrap_or(artist_id).to_owned();
        if !imp.artist_favorite_pending.borrow_mut().insert(key) {
            return;
        }
        self.emit_action(UiAction::LoadArtistFavorite {
            artist_id: artist_id.to_owned(),
            catalog_id,
        });
    }

    fn sync_artist_favorite_button(&self, favorite: Option<bool>) {
        let imp = self.imp();
        imp.current_artist_favorite.set(favorite);
        let selected = favorite == Some(true);
        imp.artist_favorite_icon.set_icon_name(Some(if selected {
            "starred-symbolic"
        } else {
            "hesper-artist-star-outline-symbolic"
        }));
        if selected {
            imp.artist_favorite_btn.add_css_class("is-favorited");
        } else {
            imp.artist_favorite_btn.remove_css_class("is-favorited");
        }
        imp.artist_favorite_btn.set_sensitive(favorite.is_some());
        imp.artist_favorite_btn.set_tooltip_text(Some(if selected {
            am_core::tr("Unfavorite Artist")
        } else {
            am_core::tr("Favorite Artist")
        }));
    }

    fn artist_action_button(
        &self,
        icon_name: &str,
        label: &'static str,
        style: &str,
    ) -> gtk::Button {
        let label = am_core::tr(label);
        let contents = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(16);
        contents.append(&icon);
        contents.append(&gtk::Label::new(Some(label)));
        let button = gtk::Button::builder()
            .child(&contents)
            .tooltip_text(label)
            .focus_on_click(false)
            .build();
        button.add_css_class("pill");
        button.add_css_class(style);
        button
    }

    fn present_artist_top_songs(&self) {
        if !self.is_browsing_page(&SidebarPage::Artist)
            || self.imp().current_artist_top_songs.borrow().is_empty()
        {
            return;
        }
        self.push_nav_history(SidebarPage::Artist);
        self.show_artist_top_songs();
    }

    fn show_artist_top_songs(&self) {
        let imp = self.imp();
        let Some(artist_id) = imp.current_artist_id.borrow().clone() else {
            return;
        };
        let artist_name = imp.artist_title_label.label().to_string();
        if imp.artist_top_songs_page.borrow().is_none() {
            let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
            page.add_css_class("hesper-artist-surface");

            let scroll = gtk::ScrolledWindow::builder()
                .vexpand(true)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .build();
            let weak_scroll = self.downgrade();
            scroll.vadjustment().connect_value_changed(move |_| {
                if let Some(win) = weak_scroll.upgrade() {
                    win.sync_content_header_foreground();
                }
            });
            let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
            content.set_margin_top(56);
            content.set_margin_bottom(24);
            content.set_margin_start(TRACK_TABLE_LIST_MARGIN_START);
            content.set_margin_end(TRACK_TABLE_LIST_MARGIN_END);

            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 16);
            heading.set_margin_start(TRACK_TABLE_DIVIDER_START_IN_ROW);
            heading.set_margin_end(TRACK_TABLE_DIVIDER_END_IN_ROW);
            let title_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
            title_box.set_hexpand(true);
            let title = gtk::Label::new(Some(am_core::tr("Top Songs")));
            title.set_xalign(0.0);
            title.add_css_class("title-1");
            let subtitle = gtk::Label::new(Some(&artist_name));
            subtitle.set_xalign(0.0);
            subtitle.add_css_class("dim-label");
            title_box.append(&title);
            title_box.append(&subtitle);
            *imp.artist_top_songs_artist_label.borrow_mut() = Some(subtitle);
            heading.append(&title_box);

            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            actions.set_valign(gtk::Align::Center);
            for (icon, label, style, shuffle) in [
                (
                    "media-playback-start-symbolic",
                    "Play",
                    "suggested-action",
                    false,
                ),
                ("media-playlist-shuffle-symbolic", "Shuffle", "flat", true),
            ] {
                let button = self.artist_action_button(icon, label, style);
                let weak = self.downgrade();
                button.connect_clicked(move |_| {
                    if let Some(win) = weak.upgrade()
                        && let Some(artist_id) = win.imp().current_artist_id.borrow().clone()
                    {
                        win.emit_action(UiAction::PlayArtistTopSongsPage {
                            artist_id,
                            request: win.imp().artist_top_songs_request.get(),
                            shuffle,
                            track_index: None,
                        });
                    }
                });
                actions.append(&button);
            }
            heading.append(&actions);
            content.append(&heading);

            let status = gtk::Label::builder().wrap(true).xalign(0.0).build();
            status.set_margin_start(TRACK_TABLE_DIVIDER_START_IN_ROW);
            status.set_margin_end(TRACK_TABLE_DIVIDER_END_IN_ROW);
            status.add_css_class("dim-label");
            content.append(&status);
            let table = gtk::ListBox::new();
            table.set_selection_mode(gtk::SelectionMode::None);
            table.add_css_class("hesper-track-table");
            scroll.set_child(Some(&content));
            content.append(&table);
            page.append(&scroll);
            imp.content_stack.add_named(&page, Some("artist_top_songs"));
            *imp.artist_top_songs_page.borrow_mut() = Some(page);
            *imp.artist_top_songs_scroll.borrow_mut() = Some(scroll);
            *imp.artist_top_songs_table.borrow_mut() = Some(table);
            *imp.artist_top_songs_actions.borrow_mut() = Some(actions);
            *imp.artist_top_songs_status.borrow_mut() = Some(status);
        }

        if let Some(scroll) = imp.artist_top_songs_scroll.borrow().as_ref() {
            scroll.vadjustment().set_value(0.0);
        }

        if let Some(label) = imp.artist_top_songs_artist_label.borrow().as_ref() {
            label.set_label(&artist_name);
        }
        *imp.current_page.borrow_mut() = SidebarPage::ArtistTopSongs;
        imp.content_nav_page.set_title(am_core::tr("Top Songs"));
        imp.header_title.set_subtitle(&artist_name);
        switch_stack_page(&imp.content_stack, "artist_top_songs", 200);
        self.sync_sidebar_selection(&SidebarPage::ArtistTopSongs);
        self.close_navigation_drawer();
        self.sync_content_header();

        let request = imp.artist_top_songs_request.get().wrapping_add(1);
        imp.artist_top_songs_request.set(request);
        self.render_artist_top_songs(&artist_id, request, &[], Some("Loading top songs…"));
        if let Some(catalog_id) = imp.current_artist_catalog_id.borrow().clone() {
            self.emit_action(UiAction::LoadArtistTopSongs {
                artist_id,
                artist_name,
                catalog_id,
                request,
            });
        } else {
            self.set_artist_top_songs(&artist_id, request, None);
        }
    }

    pub fn set_artist_top_songs(
        &self,
        artist_id: &str,
        request: u64,
        tracks: Option<&[TrackListItem]>,
    ) -> bool {
        let imp = self.imp();
        if imp.artist_top_songs_request.get() != request
            || imp.current_artist_id.borrow().as_deref() != Some(artist_id)
        {
            return false;
        }
        let status = match tracks {
            None => Some("Top songs could not be loaded."),
            Some([]) => Some("No top songs available."),
            Some(_) => None,
        };
        self.render_artist_top_songs(artist_id, request, tracks.unwrap_or_default(), status);
        true
    }

    fn render_artist_top_songs(
        &self,
        artist_id: &str,
        request: u64,
        tracks: &[TrackListItem],
        status: Option<&'static str>,
    ) {
        let imp = self.imp();
        if let Some(actions) = imp.artist_top_songs_actions.borrow().as_ref() {
            actions.set_sensitive(!tracks.is_empty());
        }
        if let Some(label) = imp.artist_top_songs_status.borrow().as_ref() {
            label.set_visible(status.is_some());
            label.set_label(status.map(am_core::tr).unwrap_or_default());
        }
        if let Some(table) = imp.artist_top_songs_table.borrow().as_ref() {
            clear_list_box(table);
            self.prune_dead_thumb_slots();
            self.prune_track_table_widgets();
            self.prune_dead_track_row_refs();
            if !tracks.is_empty() {
                self.append_artist_top_songs_header(table);
            }
            for (track_index, track) in tracks.iter().enumerate() {
                table.append(&self.build_track_table_row(
                    track.into(),
                    TrackTableLayout::ArtistTopSongs,
                    UiAction::PlayArtistTopSongsPage {
                        artist_id: artist_id.to_owned(),
                        request,
                        shuffle: false,
                        track_index: Some(track_index),
                    },
                ));
            }
        }
    }

    /// 更新专辑/歌单详情视图（点播列表内任一曲目自动将该合集余曲加入队列）。
    ///
    /// 对大歌单采用首屏同步挂载（36 行）+ 滚动按需增量挂载（每批 36 行），彻底消除冷进入时的主线程空转与掉帧。
    pub fn set_collection(&self, collection: Option<&CollectionViewModel>) {
        let imp = self.imp();
        let render_gen = imp.collection_render_gen.get().wrapping_add(1);
        imp.collection_render_gen.set(render_gen);
        *imp.collection_pending_rows.borrow_mut() = None;
        imp.collection_library_btn.set_sensitive(true);
        clear_list_box(&imp.collection_tracks_list);
        self.prune_dead_thumb_slots();
        self.prune_track_table_widgets();
        self.prune_dead_track_row_refs();

        let Some(col) = collection else {
            *imp.current_collection_id.borrow_mut() = None;
            imp.current_collection_is_playlist.set(false);
            imp.current_collection_in_library.set(false);
            imp.current_collection_can_edit.set(None);
            imp.current_collection_can_delete.set(None);
            *imp.current_collection_catalog_id.borrow_mut() = None;
            *imp.current_collection_description.borrow_mut() = None;
            imp.current_collection_is_favorite_songs.set(false);
            imp.collection_library_btn.set_visible(false);
            imp.collection_more_btn.set_visible(false);
            self.update_collection_description(None);
            imp.collection_subtitle_label.set_visible(false);
            *imp.current_collection_meta_items.borrow_mut() = (Vec::new(), Vec::new());
            clear_flow_box(&imp.collection_metadata_flow);
            imp.collection_metadata_flow.set_visible(false);
            self.bind_static_artwork_url(&imp.collection_artwork, None);
            imp.collection_play_all_btn.set_sensitive(false);
            imp.collection_shuffle_btn.set_sensitive(false);
            imp.collection_queue_all_btn.set_sensitive(false);
            switch_stack_page(&imp.collection_stack, "empty", 0);
            return;
        };

        if imp.current_collection_id.borrow().as_deref() != Some(col.id.as_str()) {
            imp.collection_scroll.vadjustment().set_value(0.0);
        }
        *imp.current_collection_id.borrow_mut() = Some(col.id.clone());
        imp.current_collection_is_playlist.set(col.album.is_none());
        imp.current_collection_in_library.set(
            col.id.starts_with("l.")
                || col.id.starts_with("p.")
                || col.album.as_ref().is_some_and(|a| a.in_library),
        );
        imp.current_collection_can_edit.set(col.can_edit);
        imp.current_collection_can_delete.set(col.can_delete);
        *imp.current_collection_catalog_id.borrow_mut() = col.catalog_id.clone();
        *imp.current_collection_description.borrow_mut() = col.description.clone();
        if col.album.is_none() {
            let mut updated = false;
            if let Some(entry) = imp
                .sidebar_playlists
                .borrow_mut()
                .iter_mut()
                .find(|item| item.id == col.id)
            {
                if col.can_edit.is_some() && entry.can_edit != col.can_edit {
                    entry.can_edit = col.can_edit;
                    updated = true;
                }
                if col.can_delete.is_some() && entry.can_delete != col.can_delete {
                    entry.can_delete = col.can_delete;
                    updated = true;
                }
                if col.catalog_id.is_some() && entry.catalog_id != col.catalog_id {
                    entry.catalog_id.clone_from(&col.catalog_id);
                    updated = true;
                }
            }
            if updated {
                self.refresh_track_menu_playlists();
            }
        }
        let is_fav_playlist = col.is_favorite_songs
            || imp.favorite_playlist_id.borrow().as_deref() == Some(col.id.as_str())
            || matches!(
                col.title.trim().to_ascii_lowercase().as_str(),
                "favorite songs" | "favourite songs" | "喜爱歌曲" | "喜爱的歌曲" | "喜愛的歌曲"
            );
        imp.current_collection_is_favorite_songs
            .set(is_fav_playlist);
        imp.collection_more_btn.set_visible(false);
        self.bind_static_artwork_url(&imp.collection_artwork, col.artwork_url.as_deref());
        let display_title = if is_fav_playlist {
            am_core::tr("Favorite Songs")
        } else {
            col.title.as_str()
        };
        imp.collection_title_label.set_label(display_title);
        imp.collection_title_label
            .set_tooltip_text(Some(display_title));
        self.set_collection_header(col);
        self.set_collection_footer(col);

        let has_tracks = !col.tracks.is_empty();
        imp.collection_play_all_btn.set_sensitive(has_tracks);
        imp.collection_shuffle_btn.set_sensitive(has_tracks);
        imp.collection_queue_all_btn.set_sensitive(has_tracks);

        let album_number_width = col.album.as_ref().map(|_| {
            let max_number = col
                .tracks
                .iter()
                .enumerate()
                .map(|(idx, track)| album_track_number(track, idx))
                .max()
                .unwrap_or_default();
            self.album_number_width(max_number)
        });
        if has_tracks {
            if let Some(width) = album_number_width {
                self.append_album_track_table_header(&imp.collection_tracks_list, width);
            } else {
                self.append_track_table_header(&imp.collection_tracks_list);
            }
        }
        let initial_end = col.tracks.len().min(COLLECTION_INITIAL_BATCH);
        for (idx, track) in col.tracks[..initial_end].iter().enumerate() {
            let row = self.build_track_table_row(
                track.into(),
                album_number_width.map_or(TrackTableLayout::Songs, |width| {
                    TrackTableLayout::Album {
                        number: album_track_number(track, idx),
                        width,
                    }
                }),
                UiAction::PlayCollectionTrack {
                    collection_id: col.id.clone(),
                    track_index: idx,
                },
            );
            imp.collection_tracks_list.append(&row);
        }
        if col.tracks.len() > initial_end {
            *imp.collection_pending_rows.borrow_mut() = Some(CollectionPendingRows {
                collection_id: col.id.clone(),
                album_number_width,
                tracks: col.tracks.clone(),
                base_index: 0,
                next_index: initial_end,
            });
        }
        switch_stack_page(&imp.collection_stack, "loaded", 140);
    }

    /// Append a fetched collection page without clearing mounted rows or moving
    /// the collection scroll position. The existing idle batcher still mounts
    /// rows in fixed-size groups.
    pub fn append_collection_tracks(
        &self,
        collection_id: &str,
        start_index: usize,
        tracks: &[TrackListItem],
    ) {
        let imp = self.imp();
        if imp.current_collection_id.borrow().as_deref() != Some(collection_id) {
            return;
        }
        if tracks.is_empty() {
            return;
        }
        let mapped_start = imp
            .collection_pending_rows
            .borrow()
            .as_ref()
            .filter(|pending| pending.collection_id == collection_id)
            .map_or(start_index, |pending| {
                pending.base_index + pending.tracks.len()
            });
        if mapped_start != start_index {
            return;
        }
        let album_number_width = if imp.current_collection_is_playlist.get() {
            None
        } else {
            let max_number = tracks
                .iter()
                .enumerate()
                .map(|(offset, track)| album_track_number(track, start_index + offset))
                .max()
                .unwrap_or_default();
            Some(self.album_number_width(max_number))
        };
        {
            let mut pending = imp.collection_pending_rows.borrow_mut();
            if let Some(pending) = pending.as_mut()
                && pending.collection_id == collection_id
                && pending.base_index + pending.tracks.len() == start_index
            {
                pending.tracks.extend_from_slice(tracks);
            } else {
                if imp.collection_tracks_list.first_child().is_none() {
                    if let Some(width) = album_number_width {
                        self.append_album_track_table_header(&imp.collection_tracks_list, width);
                    } else {
                        self.append_track_table_header(&imp.collection_tracks_list);
                    }
                }
                *pending = Some(CollectionPendingRows {
                    collection_id: collection_id.to_owned(),
                    album_number_width,
                    tracks: tracks.to_vec(),
                    base_index: start_index,
                    next_index: 0,
                });
            }
        }
        self.schedule_collection_rows_append();
    }

    fn schedule_collection_rows_append(&self) {
        let imp = self.imp();
        if imp.collection_pending_rows.borrow().is_none()
            || imp.collection_append_queued.replace(true)
        {
            return;
        }
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(win) = weak.upgrade() {
                win.imp().collection_append_queued.set(false);
                win.maybe_append_collection_rows();
            }
        });
    }

    fn maybe_append_collection_rows(&self) -> usize {
        let imp = self.imp();
        if imp.collection_pending_rows.borrow().is_none() {
            return 0;
        }
        let adj = imp.collection_scroll.vadjustment();
        if adj.page_size() <= 0.0
            || adj.upper() - (adj.value() + adj.page_size()) > TRACK_SCROLL_PREFETCH_PX
        {
            return 0;
        }
        self.append_next_collection_rows_batch()
    }

    fn append_next_collection_rows_batch(&self) -> usize {
        let imp = self.imp();
        let (collection_id, album_number_width, base_index, start_idx, batch) = {
            let mut slot = imp.collection_pending_rows.borrow_mut();
            let Some(pending) = slot.as_mut() else {
                return 0;
            };
            let start = pending.next_index;
            let end = (start + COLLECTION_SCROLL_BATCH).min(pending.tracks.len());
            let batch = pending.tracks[start..end].to_vec();
            pending.next_index = end;
            let cid = pending.collection_id.clone();
            let width = pending.album_number_width;
            let base_index = pending.base_index;
            if pending.next_index >= pending.tracks.len() {
                *slot = None;
            }
            (cid, width, base_index, start, batch)
        };
        let list = &imp.collection_tracks_list;
        for (offset, track) in batch.iter().enumerate() {
            let global_idx = base_index + start_idx + offset;
            let row = self.build_track_table_row(
                track.into(),
                album_number_width.map_or(TrackTableLayout::Songs, |width| {
                    TrackTableLayout::Album {
                        number: album_track_number(track, global_idx),
                        width,
                    }
                }),
                UiAction::PlayCollectionTrack {
                    collection_id: collection_id.clone(),
                    track_index: global_idx,
                },
            );
            list.append(&row);
        }
        batch.len()
    }

    fn enqueue_library_track_rows(&self, list: &gtk::ListBox, items: &[SearchResultItem]) {
        let imp = self.imp();
        {
            let mut pending = imp.library_songs_pending_rows.borrow_mut();
            pending.extend(items.iter().cloned());
        }
        let existing_rows = list.observe_children().n_items();
        if existing_rows == 0 {
            self.append_next_library_songs_batch(COLLECTION_INITIAL_BATCH);
        } else {
            self.maybe_append_library_songs_rows();
        }
    }

    pub(super) fn has_pending_library_songs_rows(&self) -> bool {
        !self.imp().library_songs_pending_rows.borrow().is_empty()
    }

    pub(super) fn maybe_append_library_songs_rows(&self) -> usize {
        let imp = self.imp();
        if imp.library_songs_pending_rows.borrow().is_empty() {
            return 0;
        }
        let adj = imp.library_songs_scroll.vadjustment();
        if adj.page_size() <= 0.0
            || adj.upper() - (adj.value() + adj.page_size()) > TRACK_SCROLL_PREFETCH_PX
        {
            return 0;
        }
        self.append_next_library_songs_batch(COLLECTION_SCROLL_BATCH)
    }

    fn append_next_library_songs_batch(&self, limit: usize) -> usize {
        let imp = self.imp();
        let batch: Vec<SearchResultItem> = {
            let mut pending = imp.library_songs_pending_rows.borrow_mut();
            let count = pending.len().min(limit);
            pending.drain(..count).collect()
        };
        if batch.is_empty() {
            return 0;
        }
        self.append_library_track_rows(&imp.library_songs_list, &batch);
        batch.len()
    }

    /// 设置集合详情空状态文案（用于「喜爱歌曲」缺省等优雅占位，严禁复用全局无选中文案）。
    pub fn set_collection_empty_state(&self, icon_name: &str, title: &str, description: &str) {
        let imp = self.imp();
        *imp.current_collection_id.borrow_mut() = None;
        self.bind_static_artwork_url(&imp.collection_artwork, None);
        imp.collection_empty_status.set_icon_name(Some(icon_name));
        imp.collection_empty_status.set_title(title);
        imp.collection_empty_status
            .set_description(Some(description));
        imp.collection_stack.set_visible_child_name("empty");
    }

    /// 绑定并展示已加载的专辑/歌单详情页，按 `target_page` 维护导航返回栈与侧边栏选中态。
    pub fn present_loaded_collection(&self, col: &CollectionViewModel, target_page: SidebarPage) {
        let imp = self.imp();
        self.set_collection(Some(col));
        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        match &target_page {
            SidebarPage::Collection => {
                if prev != SidebarPage::Collection {
                    self.push_nav_history(prev);
                }
            }
            SidebarPage::PlaylistsFavorites | SidebarPage::UserPlaylist(_) => {
                *imp.last_browse_page.borrow_mut() = target_page.clone();
            }
            _ => {}
        }
        *imp.current_page.borrow_mut() = target_page.clone();
        imp.content_stack.set_visible_child_name("collection");
        imp.content_nav_page.set_title(&col.title);
        imp.header_title.set_subtitle(&col.subtitle);
        self.sync_sidebar_selection(&target_page);
        self.close_navigation_drawer();
        self.sync_content_header();
        if !imp.suppress_page_persist.get()
            && let Some(key) = target_page.persist_key()
        {
            self.emit_action(UiAction::PersistLastPage(key.to_string()));
        }
    }

    /// 更新艺人详情页（资料库内专辑 + 热门歌曲 + Catalog 专辑 + 单曲）。
    pub fn set_artist_detail(&self, detail: Option<&ArtistDetailViewModel>) {
        let imp = self.imp();
        imp.loaded_artist_history_id
            .set(detail.and(imp.current_detail.get()));
        clear_box_children(imp.artist_library_albums_grid.upcast_ref());
        clear_flow_box(&imp.artist_top_songs_list);
        clear_box_children(imp.artist_catalog_albums_grid.upcast_ref());
        clear_box_children(imp.artist_singles_grid.upcast_ref());
        clear_box_children(imp.artist_appears_on_grid.upcast_ref());
        self.prune_dead_thumb_slots();
        self.set_artist_latest_release(detail);

        let Some(artist) = detail else {
            *imp.current_artist_id.borrow_mut() = None;
            *imp.current_artist_catalog_id.borrow_mut() = None;
            imp.current_artist_bio.borrow_mut().take();
            imp.current_artist_top_songs.borrow_mut().clear();
            self.bind_static_artwork_url(&imp.artist_artwork, None);
            self.bind_static_artwork_url(&imp.artist_blurred_artwork, None);
            imp.artist_play_btn.set_sensitive(false);
            self.sync_artist_favorite_button(None);
            imp.artist_stack.set_visible_child_name("empty");
            return;
        };

        if imp.current_artist_id.borrow().as_deref() != Some(artist.id.as_str()) {
            imp.artist_scroll.vadjustment().set_value(0.0);
        }
        let (viewport_w, viewport_h) = self.current_artist_viewport_size();
        self.sync_artist_hero_height(viewport_h);
        self.sync_artist_scroll();
        *imp.current_artist_id.borrow_mut() = Some(artist.id.clone());
        let catalog_id = artist.catalog_id.as_ref().or_else(|| {
            (!artist.id.is_empty() && artist.id.bytes().all(|byte| byte.is_ascii_digit()))
                .then_some(&artist.id)
        });
        if imp.current_artist_catalog_id.borrow().as_ref() != catalog_id {
            self.sync_artist_favorite_button(None);
        }
        *imp.current_artist_catalog_id.borrow_mut() = catalog_id.cloned();
        *imp.current_artist_bio.borrow_mut() = artist.biography.clone();
        imp.current_artist_top_songs
            .replace(artist.top_songs.clone());
        let focal_y = artist
            .artwork_focal_y_permille
            .map_or(ARTIST_HERO_DEFAULT_FOCAL_Y, |permille| {
                (f32::from(permille.min(1000)) / 1000.0).clamp(0.0, 1.0)
            });
        for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
            artwork.set_vertical_focal_point(focal_y);
        }
        self.bind_static_artwork_url_with_size(
            &imp.artist_artwork,
            artist.artwork_url.as_deref(),
            ARTIST_HERO_THUMBNAIL_PX,
        );
        self.bind_static_artwork_url_with_size(
            &imp.artist_blurred_artwork,
            artist.artwork_url.as_deref(),
            ARTIST_BLUR_THUMBNAIL_PX,
        );
        imp.artist_title_label.set_label(&artist.name);
        imp.artist_bio_btn.set_sensitive(artist.biography.is_some());

        let has_top_songs = !artist.top_songs.is_empty();
        imp.artist_play_btn.set_sensitive(has_top_songs);

        imp.artist_library_albums_section
            .set_visible(!artist.library_albums.is_empty());
        if !artist.library_albums.is_empty() {
            self.append_square_cover_cards(
                &imp.artist_library_albums_grid,
                &artist.library_albums,
                UiAction::OpenLibraryItem,
            );
        }

        imp.artist_top_songs_section.set_visible(has_top_songs);
        imp.artist_highlights
            .set_visible(has_top_songs || artist.latest_release.is_some());
        for (idx, track) in artist
            .top_songs
            .iter()
            .take(ARTIST_TOP_SONGS_PREVIEW)
            .enumerate()
        {
            let row = self.build_compact_track(
                track,
                UiAction::PlayArtistTrack {
                    artist_id: artist.id.clone(),
                    track_index: idx,
                },
            );
            imp.artist_top_songs_list.insert(&row, -1);
            if let Some(child) = row.parent().and_downcast::<gtk::FlowBoxChild>() {
                child.set_focusable(false);
            }
        }
        self.sync_artist_highlights_layout(viewport_w - 2 * TRACK_TABLE_CONTENT_MARGIN);

        imp.artist_catalog_albums_section
            .set_visible(!artist.catalog_albums.is_empty());
        if !artist.catalog_albums.is_empty() {
            self.append_square_cover_cards(
                &imp.artist_catalog_albums_grid,
                &artist.catalog_albums,
                UiAction::OpenSearchResult,
            );
        }

        imp.artist_singles_section
            .set_visible(!artist.singles.is_empty());
        if !artist.singles.is_empty() {
            self.append_square_cover_cards(
                &imp.artist_singles_grid,
                &artist.singles,
                UiAction::OpenSearchResult,
            );
        }

        imp.artist_appears_on_section
            .set_visible(!artist.appears_on.is_empty());
        self.append_square_cover_cards(
            &imp.artist_appears_on_grid,
            &artist.appears_on,
            UiAction::OpenSearchResult,
        );

        let all_empty = artist.library_albums.is_empty()
            && artist.top_songs.is_empty()
            && artist.catalog_albums.is_empty()
            && artist.singles.is_empty()
            && artist.latest_release.is_none()
            && artist.appears_on.is_empty();
        imp.artist_empty_content_status.set_visible(all_empty);
        switch_stack_page(&imp.artist_stack, "loaded", 140);
    }

    fn set_artist_latest_release(&self, artist: Option<&ArtistDetailViewModel>) {
        let imp = self.imp();
        let release = artist.and_then(|artist| artist.latest_release.as_ref());
        *imp.current_artist_latest_album.borrow_mut() =
            release.map(|release| release.album.clone());
        imp.artist_latest_release_section
            .set_visible(release.is_some());
        if let Some(release) = release {
            imp.artist_latest_album_btn
                .set_tooltip_text(Some(&release.album.title));
            imp.artist_latest_title.set_label(&release.album.title);
            imp.artist_latest_explicit.set_visible(release.is_explicit);
            imp.artist_latest_date
                .set_label(release.release_date.as_deref().unwrap_or_default());
            imp.artist_latest_date
                .set_visible(release.release_date.is_some());
            let count = release
                .track_count
                .map(|count| am_core::format_song_count(count as usize))
                .unwrap_or_default();
            imp.artist_latest_track_count.set_label(&count);
            imp.artist_latest_track_count
                .set_visible(release.track_count.is_some());
            imp.artist_latest_meta_row
                .set_visible(release.is_explicit || release.track_count.is_some());
            Self::sync_album_library_button(&imp.artist_latest_library_btn, release.in_library);
        }
        self.bind_static_artwork_url_with_size(
            &imp.artist_latest_artwork,
            release.and_then(|release| release.album.artwork_url.as_deref()),
            thumbnail_bucket_px(ARTIST_LATEST_COVER_PX, ARTIST_LATEST_COVER_PX),
        );
    }

    /// 绑定并导航至艺人详情页，将上一页压入 `nav_history` 返回栈（保留当前侧边栏高亮）。
    pub fn present_artist_detail(&self, detail: &ArtistDetailViewModel) {
        let imp = self.imp();
        self.set_artist_detail(Some(detail));
        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        if prev == SidebarPage::ArtistTopSongs {
            self.show_artist_top_songs();
            return;
        }
        if prev != SidebarPage::Artist {
            self.push_nav_history(prev);
        }
        *imp.current_page.borrow_mut() = SidebarPage::Artist;
        self.sync_sidebar_selection(&SidebarPage::Artist);
        imp.content_stack.set_visible_child_name("artist");
        imp.content_nav_page.set_title(&detail.name);
        imp.header_title
            .set_subtitle(if detail.genre.trim().is_empty() {
                "Artist"
            } else {
                &detail.genre
            });
        self.close_navigation_drawer();
        let (viewport_w, viewport_h) = self.current_artist_viewport_size();
        self.sync_artist_hero_height(viewport_h);
        self.sync_artist_highlights_layout(viewport_w - 2 * TRACK_TABLE_CONTENT_MARGIN);
        self.sync_content_header();
    }

    /// 同步待播队列至右侧柔和抽屉 Up Next 视图（含来源标题与 `∞` 自动推荐分割行）。
    pub fn set_queue(&self, tracks: &[TrackListItem], source_header: Option<&str>) {
        let imp = self.imp();
        let has_manual = tracks.iter().any(|track| !track.is_autoplay);
        let has_autoplay = tracks.iter().any(|track| track.is_autoplay);
        imp.queue_count.set(tracks.len());
        imp.queue_has_manual.set(has_manual);
        imp.queue_has_autoplay.set(has_autoplay);
        *imp.queue_source_header.borrow_mut() = if has_manual {
            source_header
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        } else {
            None
        };
        // A successful reorder is already visible. Acknowledge it without
        // unparenting rows, rebinding thumbnails or resetting the scroll position.
        let can_drag = !imp.playback_controls.get().shuffle;
        if can_drag
            && imp
                .active_queue_drag_group
                .borrow()
                .as_ref()
                .is_some_and(|group| group.matches_tracks(tracks))
        {
            self.sync_drawer_subtitle();
            return;
        }
        if let Some(scroller) = imp.queue_drag_scroller.get() {
            scroller.stop();
        }
        if let Some(group) = imp.active_queue_drag_group.take() {
            group.finish_drag();
        }
        clear_list_box(&imp.drawer_up_next_list);
        self.prune_dead_thumb_slots();

        if tracks.is_empty() {
            imp.drawer_up_next_stack.set_visible_child_name("empty");
        } else {
            let scroll_stop: Option<Rc<dyn Fn()>> = imp.queue_drag_scroller.get().map(|scroller| {
                let scroller = Rc::clone(scroller);
                Rc::new(move || scroller.stop()) as Rc<dyn Fn()>
            });
            let drag_group = Rc::new(QueueDragGroup::new(
                tracks.to_vec(),
                scroll_stop,
                &imp.drawer_up_next_list,
            ));
            let mut autoplay_divider_inserted = false;
            for track in tracks {
                // A manual “Play Next” can follow an autoplay current track.
                // In that case the divider belongs to the upcoming recommendations.
                if track.is_autoplay
                    && !(track.is_current && has_manual)
                    && !autoplay_divider_inserted
                {
                    autoplay_divider_inserted = true;
                    let divider = build_drawer_autoplay_divider_row();
                    drag_group.register(
                        &divider,
                        Rc::new(Cell::new(QueueDropRowKind::AutoplayDivider {
                            first_autoplay_index: track.queue_index,
                        })),
                    );
                    imp.drawer_up_next_list.append(&divider);
                }
                let thumb = self.create_bound_thumb(
                    track.artwork_url.as_deref(),
                    40,
                    "hesper-drawer-thumb",
                );
                let kind = Rc::new(Cell::new(if track.is_current {
                    QueueDropRowKind::Current {
                        queue_index: track.queue_index,
                    }
                } else {
                    QueueDropRowKind::Track {
                        queue_index: track.queue_index,
                        is_autoplay: track.is_autoplay,
                    }
                }));
                let drawer_row = build_drawer_queue_row(track, self, thumb, &drag_group, &kind);
                drag_group.register(&drawer_row, kind);
                imp.drawer_up_next_list.append(&drawer_row);
            }
            if can_drag {
                *imp.active_queue_drag_group.borrow_mut() = Some(drag_group);
            }
            imp.drawer_up_next_stack.set_visible_child_name("list");
        }
        self.sync_drawer_subtitle();
    }

    /// 同步播放历史列表到右侧轻量抽屉 History 视图（支持一键重播、入队与移除）。
    pub fn set_history(&self, tracks: &[TrackListItem]) {
        let imp = self.imp();
        imp.history_count.set(tracks.len());
        clear_list_box(&imp.drawer_history_list);
        self.prune_dead_thumb_slots();

        if tracks.is_empty() {
            imp.drawer_history_stack.set_visible_child_name("empty");
        } else {
            for (idx, track) in tracks.iter().enumerate() {
                let thumb = self.create_bound_thumb(
                    track.artwork_url.as_deref(),
                    40,
                    "hesper-drawer-thumb",
                );
                let row = build_drawer_history_row(idx, track, self, thumb);
                imp.drawer_history_list.append(&row);
            }
            imp.drawer_history_stack.set_visible_child_name("list");
        }
        self.sync_drawer_subtitle();
    }

    /// 详情页成功拉取到专辑/歌单封面后，同步回填资料库内存缓存并刷新对应网格卡片封面。
    pub fn backfill_collection_artwork(&self, collection_id: &str, artwork_url: &str) {
        let cid = collection_id.trim();
        let url = artwork_url.trim();
        if cid.is_empty() || url.is_empty() {
            return;
        }
        let imp = self.imp();
        {
            let mut caches = imp.library_tab_caches.borrow_mut();
            for slot in caches.iter_mut() {
                for item in &mut slot.items {
                    if item.id == cid && item.artwork_url.as_deref() != Some(url) {
                        item.artwork_url = Some(url.to_owned());
                    }
                }
            }
        }
        let live_frames: Vec<HesperArtworkFrame> = {
            let mut map = imp.collection_thumb_slots.borrow_mut();
            if let Some(slots) = map.get_mut(cid) {
                let mut frames = Vec::new();
                slots.retain(|weak| {
                    if let Some(frame) = weak.upgrade() {
                        frames.push(frame);
                        true
                    } else {
                        false
                    }
                });
                frames
            } else {
                Vec::new()
            }
        };
        for frame in live_frames {
            self.unbind_thumbnail(&frame);
            self.bind_frame_to_url(
                &frame,
                url,
                thumbnail_bucket_px(COVER_CARD_PX, COVER_CARD_PX),
            );
        }
    }

    fn create_bound_thumb(
        &self,
        artwork_url: Option<&str>,
        size_px: i32,
        css_class: &str,
    ) -> HesperArtworkFrame {
        self.create_bound_thumb_dimensions(artwork_url, size_px, size_px, css_class)
    }

    fn create_track_row_thumb(&self, track_id: &str, artwork_url: Option<&str>) -> gtk::Overlay {
        let art = self.create_bound_thumb(artwork_url, 40, "hesper-drawer-thumb");
        let thumb = gtk::Overlay::builder()
            .child(&art)
            .valign(gtk::Align::Center)
            .build();
        let indicator = crate::HesperEqIndicator::new();
        indicator.add_css_class("hesper-track-row-playback");
        self.register_track_row_indicator(track_id, &indicator, false);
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
        let tint_source = if frame == &*imp.artist_artwork {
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

    fn sync_drawer_subtitle(&self) {
        let imp = self.imp();
        let src_header = imp.queue_source_header.borrow().clone();
        let q_n = imp.queue_count.get();
        let h_n = imp.history_count.get();
        let autoplay_only = q_n > 0 && !imp.queue_has_manual.get() && imp.queue_has_autoplay.get();

        // 同步「待播清单」ScrolledWindow 内的来源/计数行
        if autoplay_only {
            imp.drawer_meta_box.set_visible(false);
            imp.drawer_source_label.set_visible(false);
        } else {
            imp.drawer_meta_box.set_visible(true);
            let count_label = if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
                format!("{q_n} 首歌曲")
            } else {
                let noun = if q_n == 1 { "track" } else { "tracks" };
                format!("{q_n} {noun}")
            };
            if let Some(src) = src_header {
                imp.drawer_source_label.set_label(&src);
                imp.drawer_source_label.set_visible(true);
                imp.drawer_subtitle_label
                    .set_label(&format!(" · {count_label}"));
            } else {
                imp.drawer_source_label.set_visible(false);
                imp.drawer_subtitle_label.set_label(&count_label);
            }
        }

        // 同步「播放历史」ScrolledWindow 内的计数行（与待播清单完全对称）
        let history_label = if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
            format!("{h_n} 条播放历史")
        } else {
            let noun = if h_n == 1 { "track" } else { "tracks" };
            format!("{h_n} {noun} in History")
        };
        imp.drawer_history_subtitle_label.set_label(&history_label);
        imp.drawer_history_meta_box.set_visible(h_n > 0);

        match imp.active_drawer_tab.get() {
            DrawerTab::UpNext => {
                imp.drawer_clear_btn.set_sensitive(q_n > 0);
                imp.drawer_clear_btn
                    .set_tooltip_text(Some(am_core::tr("Clear Up Next")));
            }
            DrawerTab::History => {
                imp.drawer_clear_btn.set_sensitive(h_n > 0);
                imp.drawer_clear_btn
                    .set_tooltip_text(Some(am_core::tr("Clear History")));
            }
        }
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

        let background = imp.page_luminance.get();
        let brightness = if over_artist {
            self.artist_header_luminance(background)
                .unwrap_or(background)
        } else {
            background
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

    fn artist_header_luminance(&self, background: f32) -> Option<f32> {
        let imp = self.imp();
        let keys = imp.artist_artwork_keys.borrow();
        let (sharp_key, blur_key) = keys.as_ref()?;
        let mut profiles = imp.thumbnails.cache.borrow_mut();
        let sharp = profiles.get(sharp_key)?.luminance.as_ref()?;
        let adjustment = imp.artist_scroll.vadjustment();
        let scroll = adjustment.value() as f32;
        let allocated_height = imp.artist_artwork.height();
        let height = if allocated_height > 1 {
            allocated_height
        } else {
            imp.artist_hero.height_request().max(ARTIST_HERO_MIN_HEIGHT)
        } as f32;
        let width = imp.artist_artwork.width().max(1) as f32;
        let progress = (scroll / height).clamp(0.0, 1.0);
        let overscan = (ARTIST_HERO_PARALLAX_PX as f32).min(height - 1.0);
        let header_height = imp.content_header.height().max(32) as f32;
        let focal_y = imp.artist_artwork.vertical_focal_point();
        let sample = |profile: &ArtworkLuminance| {
            profile.behind_header(
                width,
                height,
                overscan,
                scroll,
                progress,
                header_height,
                focal_y,
                background,
            )
        };
        let sharp_luminance = sample(sharp);
        let blurred_luminance = profiles
            .get(blur_key)
            .and_then(|v| v.luminance.as_ref())
            .map_or(sharp_luminance, sample);
        let blurred = imp.artist_blurred_artwork.opacity() as f32;
        let image = sharp_luminance + (blurred_luminance - sharp_luminance) * blurred;
        let fade_progress = ((scroll + header_height * 0.5) / height - 0.45) / 0.55;
        let fade_progress = fade_progress.clamp(0.0, 1.0);
        let gradient = fade_progress * fade_progress * (3.0 - 2.0 * fade_progress);
        let shade = imp.artist_scroll_shade.opacity() as f32;
        let shade = shade + (1.0 - shade) * gradient;
        Some(image + (background - image) * shade)
    }

    /// 同步用户置顶播放列表 ID 集合并刷新侧边栏顺序与置顶图标。
    pub fn set_pinned_playlists(&self, ids: &[String]) {
        let imp = self.imp();
        *imp.pinned_playlist_ids.borrow_mut() = ids.iter().cloned().collect();
        let existing: Vec<SidebarPlaylistItem> = imp.sidebar_playlists.borrow().clone();
        if !existing.is_empty() {
            let mut full = Vec::with_capacity(existing.len() + 1);
            if let Some(fav_id) = imp.favorite_playlist_id.borrow().clone() {
                full.push(SidebarPlaylistItem {
                    id: fav_id,
                    name: "Favorite Songs".to_string(),
                    description: None,
                    is_favorite_songs: true,
                    can_edit: Some(false),
                    can_delete: Some(false),
                    catalog_id: None,
                });
            }
            full.extend(existing);
            self.set_sidebar_playlists(&full);
        }
    }

    pub(super) fn playlist_metadata(
        &self,
        playlist_id: &str,
    ) -> Option<(Option<bool>, Option<bool>, Option<String>)> {
        let imp = self.imp();
        if imp.current_collection_is_playlist.get()
            && imp.current_collection_id.borrow().as_deref() == Some(playlist_id)
        {
            return Some((
                imp.current_collection_can_edit.get(),
                imp.current_collection_can_delete.get(),
                imp.current_collection_catalog_id.borrow().clone(),
            ));
        }
        imp.sidebar_playlists
            .borrow()
            .iter()
            .find(|item| item.id == playlist_id)
            .map(|item| (item.can_edit, item.can_delete, item.catalog_id.clone()))
    }

    pub(super) fn playlist_description(&self, playlist_id: &str) -> Option<String> {
        let imp = self.imp();
        if imp.current_collection_is_playlist.get()
            && imp.current_collection_id.borrow().as_deref() == Some(playlist_id)
        {
            return imp.current_collection_description.borrow().clone();
        }
        imp.sidebar_playlists
            .borrow()
            .iter()
            .find(|item| item.id == playlist_id)
            .and_then(|item| item.description.clone())
    }

    pub(super) fn current_collection_catalog_id(&self) -> Option<String> {
        self.imp().current_collection_catalog_id.borrow().clone()
    }

    pub fn apply_playlist_edit(&self, playlist_id: &str, name: &str, description: &str) {
        let imp = self.imp();
        let mut items = imp.sidebar_playlists.borrow().clone();
        if let Some(item) = items.iter_mut().find(|item| item.id == playlist_id) {
            item.name = name.to_owned();
            item.description = Some(description.to_owned());
        }
        self.set_sidebar_playlists(&items);
        if imp.current_collection_id.borrow().as_deref() == Some(playlist_id) {
            imp.collection_title_label.set_label(name);
            let trimmed = description.trim();
            *imp.current_collection_description.borrow_mut() =
                (!trimmed.is_empty()).then(|| trimmed.to_owned());
            self.update_collection_description((!trimmed.is_empty()).then_some(trimmed));
        }
    }

    pub fn remove_playlist_from_library(&self, playlist_id: &str) {
        let imp = self.imp();
        let items: Vec<_> = imp
            .sidebar_playlists
            .borrow()
            .iter()
            .filter(|item| item.id != playlist_id)
            .cloned()
            .collect();
        let pinned: Vec<_> = imp
            .pinned_playlist_ids
            .borrow()
            .iter()
            .filter(|id| id.as_str() != playlist_id)
            .cloned()
            .collect();
        self.set_pinned_playlists(&pinned);
        self.set_sidebar_playlists(&items);
        if imp.current_collection_id.borrow().as_deref() == Some(playlist_id) {
            self.navigate_to(SidebarPage::PlaylistsAll);
        }
    }

    pub fn is_playlist_pinned(&self, playlist_id: &str) -> bool {
        self.imp()
            .pinned_playlist_ids
            .borrow()
            .contains(playlist_id)
    }

    /// 同步用户置顶艺人 ID 集合并立即重排资料库艺人列表顺序与置顶标记。
    pub fn set_pinned_artists(&self, ids: &[String]) {
        let imp = self.imp();
        *imp.pinned_artist_ids.borrow_mut() = ids.iter().cloned().collect();
        let existing = imp.library_tab_caches.borrow()[LibraryTab::Artists.index()]
            .items
            .clone();
        if existing.is_empty() {
            return;
        }
        let previous_artist = imp
            .library_artist_selection
            .borrow()
            .as_ref()
            .map(|item| item.id.clone());
        let mut reordered = existing;
        {
            let pinned = imp.pinned_artist_ids.borrow();
            reordered.sort_by_key(|item| !pinned.contains(&item.id));
        }
        imp.library_tab_caches.borrow_mut()[LibraryTab::Artists.index()].items = reordered.clone();
        clear_list_box(&imp.library_artists_list);
        self.prune_dead_thumb_slots();
        self.append_library_artist_rows(&reordered);
        let index = reordered
            .iter()
            .position(|item| Some(&item.id) == previous_artist.as_ref())
            .unwrap_or(0);
        imp.library_artists_list
            .select_row(imp.library_artists_list.row_at_index(index as i32).as_ref());
    }

    pub fn is_artist_pinned(&self, artist_id: &str) -> bool {
        self.imp().pinned_artist_ids.borrow().contains(artist_id)
    }

    /// 同步用户置顶专辑 ID 集合并立即重排资料库专辑网格顺序。
    pub fn set_pinned_albums(&self, ids: &[String]) {
        let imp = self.imp();
        *imp.pinned_album_ids.borrow_mut() = ids.iter().cloned().collect();
        let existing = imp.library_tab_caches.borrow()[LibraryTab::Albums.index()]
            .items
            .clone();
        if existing.is_empty() {
            return;
        }
        let mut reordered = existing;
        {
            let pinned = imp.pinned_album_ids.borrow();
            reordered.sort_by_key(|item| !pinned.contains(&item.id));
        }
        imp.library_tab_caches.borrow_mut()[LibraryTab::Albums.index()].items = reordered.clone();
        clear_box_children(imp.library_albums_grid.upcast_ref());
        self.prune_dead_thumb_slots();
        self.append_square_cover_cards(
            &imp.library_albums_grid,
            &reordered,
            UiAction::OpenLibraryItem,
        );
    }

    pub fn is_album_pinned(&self, album_id: &str) -> bool {
        self.imp().pinned_album_ids.borrow().contains(album_id)
    }

    pub fn set_pinned_songs(&self, ids: &[String]) {
        let imp = self.imp();
        *imp.pinned_song_ids.borrow_mut() = ids.iter().cloned().collect();
        let mut items = imp.library_tab_caches.borrow()[LibraryTab::Songs.index()]
            .items
            .clone();
        if items.is_empty() {
            return;
        }
        {
            let pinned = imp.pinned_song_ids.borrow();
            items.sort_by_key(|item| {
                let library_id = item
                    .track_row
                    .as_ref()
                    .and_then(|row| row.row_metadata.library_id.as_deref())
                    .unwrap_or(&item.id);
                !pinned.contains(library_id)
            });
        }
        imp.library_tab_caches.borrow_mut()[LibraryTab::Songs.index()].items = items.clone();
        imp.library_songs_pending_rows.borrow_mut().clear();
        clear_list_box(&imp.library_songs_list);
        self.prune_dead_thumb_slots();
        self.enqueue_library_track_rows(&imp.library_songs_list, &items);
    }

    pub fn is_song_pinned(&self, song_id: &str) -> bool {
        self.imp().pinned_song_ids.borrow().contains(song_id)
    }

    /// 更新专辑/歌单的个人喜爱状态，供右键与 `...` 菜单同步显示「喜爱 / 取消喜爱」。
    pub fn set_collection_favorite(&self, id: &str, favorite: bool) {
        let mut set = self.imp().favorited_collection_ids.borrow_mut();
        if favorite {
            set.insert(id.to_owned());
        } else {
            set.remove(id);
        }
    }

    pub fn is_collection_favorited(&self, id: &str) -> bool {
        self.imp().favorited_collection_ids.borrow().contains(id)
    }

    fn current_artist_context_target(&self) -> Option<EntityContextTarget> {
        let imp = self.imp();
        let id = imp.current_artist_id.borrow().clone()?;
        let catalog_id = imp.current_artist_catalog_id.borrow().clone();
        let title = imp.artist_title_label.label().to_string();
        let is_favorite = imp.current_artist_favorite.get();
        Some(EntityContextTarget::Artist {
            id,
            catalog_id,
            title,
            is_favorite,
            show_play_actions: false,
            show_go_to_artist: false,
            show_suggest_less: true,
        })
    }

    fn current_collection_context_target(&self) -> Option<EntityContextTarget> {
        let imp = self.imp();
        let id = imp.current_collection_id.borrow().clone()?;
        let title = imp.collection_title_label.label().to_string();
        let subtitle = imp.collection_subtitle_label.label().to_string();
        if imp.current_collection_is_playlist.get() {
            let is_favorite_songs = imp.current_collection_is_favorite_songs.get()
                || imp.favorite_playlist_id.borrow().as_deref() == Some(id.as_str());
            Some(EntityContextTarget::Playlist {
                is_library_playlist: id.starts_with("p."),
                is_favorite_songs,
                show_open_playlist: false,
                id,
                title,
            })
        } else {
            Some(EntityContextTarget::Album {
                in_library: imp.current_collection_in_library.get() || id.starts_with("l."),
                show_go_to_album: false,
                id,
                title,
                subtitle,
            })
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

    /// 展开或收起主窗口右侧 `AdwOverlaySplitView` 播放列表/历史抽屉。
    pub fn set_queue_drawer_open(&self, open: bool) {
        let imp = self.imp();
        let prev = imp.suppress_drawer_sync.replace(true);
        imp.queue_drawer_split.set_show_sidebar(open);
        imp.player_bar.set_queue_drawer_open(open);
        imp.lyrics_page.set_queue_drawer_open(open);
        imp.suppress_drawer_sync.set(prev);
    }

    pub fn is_queue_drawer_open(&self) -> bool {
        self.imp().queue_drawer_split.shows_sidebar()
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
        let clear = |list: &gtk::ListBox| {
            // GTK 不会因为 selectable 变为 false 自动清除已选行。
            if let Some(row) = list.selected_row() {
                list.unselect_all();
                row.set_selectable(false);
            }
        };
        clear(&imp.nav_footer_list);
        if *page != SidebarPage::Settings && imp.nav_settings_row.has_focus() {
            gtk::prelude::GtkWindowExt::set_focus(self, None::<&gtk::Widget>);
        }
        if matches!(
            page,
            SidebarPage::Collection | SidebarPage::Artist | SidebarPage::ArtistTopSongs
        ) {
            return;
        }
        for lb in [
            &imp.nav_discovery_list,
            &imp.nav_library_list,
            &imp.nav_playlists_static_list,
            &imp.nav_playlists_user_list,
        ] {
            clear(lb);
        }
        let select = |list: &gtk::ListBox, row: &gtk::ListBoxRow| {
            row.set_selectable(true);
            list.select_row(Some(row));
        };
        match page {
            SidebarPage::Search => select(&imp.nav_discovery_list, &imp.nav_search_row),
            SidebarPage::Home => select(&imp.nav_discovery_list, &imp.nav_home_row),
            SidebarPage::New => select(&imp.nav_discovery_list, &imp.nav_new_row),
            SidebarPage::Radio => select(&imp.nav_discovery_list, &imp.nav_radio_row),
            SidebarPage::LibraryRecentlyAdded => {
                select(&imp.nav_library_list, &imp.nav_library_recently_added_row)
            }
            SidebarPage::LibraryArtists => {
                select(&imp.nav_library_list, &imp.nav_library_artists_row)
            }
            SidebarPage::LibraryAlbums => {
                select(&imp.nav_library_list, &imp.nav_library_albums_row)
            }
            SidebarPage::LibrarySongs => select(&imp.nav_library_list, &imp.nav_library_songs_row),
            SidebarPage::LibraryMadeForYou => {
                select(&imp.nav_library_list, &imp.nav_library_made_for_you_row)
            }
            SidebarPage::PlaylistsAll => {
                select(&imp.nav_playlists_static_list, &imp.nav_playlists_all_row)
            }
            SidebarPage::PlaylistsFavorites => select(
                &imp.nav_playlists_static_list,
                &imp.nav_playlists_favorites_row,
            ),
            SidebarPage::UserPlaylist(pid) => {
                let target_name = format!("user_playlist:{pid}");
                let mut idx = 0i32;
                while let Some(row) = imp.nav_playlists_user_list.row_at_index(idx) {
                    if row.widget_name() == target_name {
                        select(&imp.nav_playlists_user_list, &row);
                        break;
                    }
                    idx += 1;
                }
            }
            SidebarPage::Settings => select(&imp.nav_footer_list, &imp.nav_settings_row),
            SidebarPage::Collection
            | SidebarPage::Artist
            | SidebarPage::ArtistTopSongs
            | SidebarPage::BrowseDrilldown => {}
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
                imp.header_title.set_subtitle("On-Demand Radio");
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

enum LibraryContainer<'a> {
    List(&'a gtk::ListBox),
    Grid(&'a CoverGrid),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardGeometry {
    GridSquare,
    HeroPoster,
    HeroSquareComposite,
    WideHero,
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
                DiscoveryCardKind::Song | DiscoveryCardKind::Station => return None,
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

fn shelf_click_step_px(page_size: f64) -> f64 {
    (page_size * 0.45).clamp(240.0, 440.0)
}

fn radial_pager_alpha(
    pointer: Option<(f64, f64)>,
    center: Option<(f64, f64)>,
    can_scroll_dir: bool,
) -> f64 {
    if !can_scroll_dir {
        return 0.0;
    }
    let (Some((mx, my)), Some((bx, by))) = (pointer, center) else {
        return 0.0;
    };
    const R_OUT: f64 = 140.0;
    const R_IN: f64 = 36.0;
    let d = ((mx - bx).powi(2) + (my - by).powi(2)).sqrt();
    let t = ((R_OUT - d) / (R_OUT - R_IN)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hold_scroll_step(
    cur: f64,
    lower: f64,
    max_val: f64,
    direction: f64,
    dt_sec: f64,
) -> Option<(f64, bool)> {
    if dt_sec <= 0.0 {
        return None;
    }
    let next = (cur + direction * 720.0 * dt_sec).clamp(lower, max_val);
    let at_edge =
        (direction < 0.0 && next <= lower + 0.5) || (direction > 0.0 && next >= max_val - 0.5);
    Some((next, at_edge))
}

fn attach_horizontal_edge_pagers(
    overlay: &gtk::Overlay,
    scroll: &gtk::ScrolledWindow,
    compact: bool,
) {
    let build_btn = |is_start: bool| -> gtk::Button {
        let btn = gtk::Button::builder()
            .icon_name(if is_start {
                "go-previous-symbolic"
            } else {
                "go-next-symbolic"
            })
            .tooltip_text(if is_start { "Previous" } else { "Next" })
            .halign(if is_start {
                gtk::Align::Start
            } else {
                gtk::Align::End
            })
            .valign(gtk::Align::Center)
            .opacity(0.0)
            .can_target(false)
            .focus_on_click(false)
            .focusable(false)
            .build();
        if is_start {
            btn.set_margin_start(12);
        } else {
            // 右侧避让主页面纵向滚动条
            btn.set_margin_end(12);
        }
        if !compact {
            // 卡片货架按钮垂直对齐封面视觉中心
            btn.set_margin_bottom(36);
        }
        btn.add_css_class("flat");
        btn.add_css_class("circular");
        btn.add_css_class("hesper-shelf-pager-btn");
        btn.add_css_class(if is_start {
            "hesper-shelf-pager-start"
        } else {
            "hesper-shelf-pager-end"
        });
        if compact {
            btn.add_css_class("hesper-shelf-pager-btn-compact");
        }
        btn
    };

    overlay.add_css_class("hesper-horizontal-pager");
    let prev_btn = build_btn(true);
    let next_btn = build_btn(false);
    overlay.add_overlay(&prev_btn);
    overlay.add_overlay(&next_btn);

    let hadj = scroll.hadjustment();
    let pointer_pos: std::rc::Rc<std::cell::Cell<Option<(f64, f64)>>> =
        std::rc::Rc::new(std::cell::Cell::new(None));
    let prev_pressed = std::rc::Rc::new(std::cell::Cell::new(false));
    let next_pressed = std::rc::Rc::new(std::cell::Cell::new(false));
    let prev_target_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let prev_current_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let next_target_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let next_current_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let fade_tick_active = std::rc::Rc::new(std::cell::Cell::new(false));

    let button_center = |btn: &gtk::Button, ov: &gtk::Overlay| -> Option<(f64, f64)> {
        let bounds = btn.compute_bounds(ov)?;
        let w = bounds.width() as f64;
        let h = bounds.height() as f64;
        if w > 0.0 && h > 0.0 {
            Some((bounds.x() as f64 + w * 0.5, bounds.y() as f64 + h * 0.5))
        } else {
            None
        }
    };

    let sync_buttons = {
        let overlay_w = overlay.downgrade();
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let prev_pressed_c = std::rc::Rc::clone(&prev_pressed);
        let next_pressed_c = std::rc::Rc::clone(&next_pressed);
        let prev_target_c = std::rc::Rc::clone(&prev_target_alpha);
        let prev_curr_c = std::rc::Rc::clone(&prev_current_alpha);
        let next_target_c = std::rc::Rc::clone(&next_target_alpha);
        let next_curr_c = std::rc::Rc::clone(&next_current_alpha);
        let fade_active_c = std::rc::Rc::clone(&fade_tick_active);
        let adj_c = hadj.clone();
        let prev_c = prev_btn.clone();
        let next_c = next_btn.clone();
        move || {
            let max_val = (adj_c.upper() - adj_c.page_size()).max(adj_c.lower());
            let scrollable = max_val > adj_c.lower() + 2.0;
            let can_left = scrollable && adj_c.value() > adj_c.lower() + 1.0;
            let can_right = scrollable && adj_c.value() + adj_c.page_size() < adj_c.upper() - 1.0;

            let ov_opt = overlay_w.upgrade();
            let (left_center, right_center) = if let Some(ref ov) = ov_opt {
                (button_center(&prev_c, ov), button_center(&next_c, ov))
            } else {
                (None, None)
            };

            let ptr = pointer_c.get();
            let left_alpha = if can_left && prev_pressed_c.get() {
                1.0
            } else {
                radial_pager_alpha(ptr, left_center, can_left)
            };
            let right_alpha = if can_right && next_pressed_c.get() {
                1.0
            } else {
                radial_pager_alpha(ptr, right_center, can_right)
            };

            prev_target_c.set(left_alpha);
            next_target_c.set(right_alpha);
            prev_c.set_can_target(left_alpha > 0.05);
            next_c.set_can_target(right_alpha > 0.05);

            if (prev_curr_c.get() - left_alpha).abs() <= 0.005
                && (next_curr_c.get() - right_alpha).abs() <= 0.005
            {
                prev_curr_c.set(left_alpha);
                next_curr_c.set(right_alpha);
                prev_c.set_opacity(left_alpha);
                next_c.set_opacity(right_alpha);
                return;
            }

            if !fade_active_c.get()
                && let Some(ov) = ov_opt
            {
                fade_active_c.set(true);
                let prev_w = prev_c.downgrade();
                let next_w = next_c.downgrade();
                let pt_c = std::rc::Rc::clone(&prev_target_c);
                let pc_c = std::rc::Rc::clone(&prev_curr_c);
                let nt_c = std::rc::Rc::clone(&next_target_c);
                let nc_c = std::rc::Rc::clone(&next_curr_c);
                let active_c = std::rc::Rc::clone(&fade_active_c);
                let last_time: std::cell::Cell<Option<i64>> = std::cell::Cell::new(None);
                ov.add_tick_callback(move |ov, clock| {
                    let (Some(pb), Some(nb)) = (prev_w.upgrade(), next_w.upgrade()) else {
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    };
                    if !ov.is_mapped() {
                        let p_val = pt_c.get();
                        let n_val = nt_c.get();
                        pc_c.set(p_val);
                        nc_c.set(n_val);
                        pb.set_opacity(p_val);
                        nb.set_opacity(n_val);
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    }
                    let now = clock.frame_time();
                    let prev_t = match last_time.get() {
                        Some(t) => t,
                        None => {
                            last_time.set(Some(now));
                            return glib::ControlFlow::Continue;
                        }
                    };
                    last_time.set(Some(now));
                    let dt_sec = ((now - prev_t) as f64 / 1_000_000.0).clamp(0.0, 0.05);
                    if dt_sec <= 0.0 {
                        return glib::ControlFlow::Continue;
                    }
                    let k = 1.0 - (-dt_sec / 0.045).exp();
                    let step_alpha =
                        |curr_cell: &std::cell::Cell<f64>, target: f64| -> (f64, bool) {
                            let cur = curr_cell.get();
                            let next_val = cur + (target - cur) * k;
                            if (target - next_val).abs() <= 0.005 {
                                curr_cell.set(target);
                                (target, true)
                            } else {
                                curr_cell.set(next_val);
                                (next_val, false)
                            }
                        };
                    let (p_val, p_done) = step_alpha(&pc_c, pt_c.get());
                    let (n_val, n_done) = step_alpha(&nc_c, nt_c.get());
                    pb.set_opacity(p_val);
                    nb.set_opacity(n_val);
                    if p_done && n_done {
                        active_c.set(false);
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                });
            }
        }
    };
    sync_buttons();

    {
        let sync_c = sync_buttons.clone();
        hadj.connect_changed(move |_| sync_c());
    }
    {
        let sync_c = sync_buttons.clone();
        hadj.connect_value_changed(move |_| sync_c());
    }

    let motion = gtk::EventControllerMotion::new();
    motion.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let sync_c = sync_buttons.clone();
        motion.connect_enter(move |_, x, y| {
            pointer_c.set(Some((x, y)));
            sync_c();
        });
    }
    {
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let sync_c = sync_buttons.clone();
        motion.connect_motion(move |_, x, y| {
            pointer_c.set(Some((x, y)));
            sync_c();
        });
    }
    {
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let sync_c = sync_buttons;
        motion.connect_leave(move |_| {
            pointer_c.set(None);
            sync_c();
        });
    }
    overlay.add_controller(motion);

    let anim_gen = std::rc::Rc::new(std::cell::Cell::new(0u64));
    let wire_step = |btn: &gtk::Button,
                     direction: f64,
                     press_active: std::rc::Rc<std::cell::Cell<bool>>| {
        let is_holding = std::rc::Rc::new(std::cell::Cell::new(false));
        let hold_timer: std::rc::Rc<std::cell::RefCell<Option<glib::SourceId>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));

        let gesture = gtk::GestureClick::new();
        gesture.set_button(1);
        gesture.set_propagation_phase(gtk::PropagationPhase::Capture);

        let make_stop_hold = || {
            let press_c = std::rc::Rc::clone(&press_active);
            let hold_c = std::rc::Rc::clone(&is_holding);
            let timer_c = std::rc::Rc::clone(&hold_timer);
            let gen_c = std::rc::Rc::clone(&anim_gen);
            let btn_w = btn.downgrade();
            move || {
                press_c.set(false);
                if let Some(b) = btn_w.upgrade() {
                    b.remove_css_class("is-pressed");
                }
                if let Some(id) = timer_c.borrow_mut().take() {
                    id.remove();
                }
                if hold_c.replace(false) {
                    gen_c.set(gen_c.get().wrapping_add(1));
                }
            }
        };

        {
            let scroll_w = scroll.downgrade();
            let adj_c = hadj.clone();
            let gen_c = std::rc::Rc::clone(&anim_gen);
            let press_c = std::rc::Rc::clone(&press_active);
            let hold_c = std::rc::Rc::clone(&is_holding);
            let timer_c = std::rc::Rc::clone(&hold_timer);
            let btn_w = btn.downgrade();
            gesture.connect_pressed(move |g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
                press_c.set(true);
                hold_c.set(false);
                if let Some(b) = btn_w.upgrade() {
                    b.add_css_class("is-pressed");
                }
                if let Some(id) = timer_c.borrow_mut().take() {
                    id.remove();
                }

                let scroll_w2 = scroll_w.clone();
                let adj2 = adj_c.clone();
                let gen2 = std::rc::Rc::clone(&gen_c);
                let press2 = std::rc::Rc::clone(&press_c);
                let hold2 = std::rc::Rc::clone(&hold_c);
                let timer2 = std::rc::Rc::clone(&timer_c);
                let btn_w2 = btn_w.clone();

                let sid = glib::timeout_add_local_once(
                    std::time::Duration::from_millis(220),
                    move || {
                        *timer2.borrow_mut() = None;
                        let (Some(sc), Some(b)) = (scroll_w2.upgrade(), btn_w2.upgrade()) else {
                            press2.set(false);
                            return;
                        };
                        if !press2.get() || !b.can_target() {
                            return;
                        }
                        hold2.set(true);
                        let my_gen = gen2.get().wrapping_add(1);
                        gen2.set(my_gen);
                        let last_time: std::cell::Cell<Option<i64>> = std::cell::Cell::new(None);
                        let btn_tick_w = btn_w2.clone();
                        sc.add_tick_callback(move |sc, clock| {
                            if !sc.is_mapped()
                                || !press2.get()
                                || !hold2.get()
                                || gen2.get() != my_gen
                            {
                                press2.set(false);
                                hold2.set(false);
                                if let Some(b) = btn_tick_w.upgrade() {
                                    b.remove_css_class("is-pressed");
                                }
                                return glib::ControlFlow::Break;
                            }
                            let now = clock.frame_time();
                            let prev_t = match last_time.get() {
                                Some(t) => t,
                                None => {
                                    last_time.set(Some(now));
                                    return glib::ControlFlow::Continue;
                                }
                            };
                            last_time.set(Some(now));
                            let dt_sec = ((now - prev_t) as f64 / 1_000_000.0).clamp(0.0, 0.05);
                            let lower = adj2.lower();
                            let max_val = (adj2.upper() - adj2.page_size()).max(lower);
                            let cur = adj2.value();
                            let Some((next, at_edge)) =
                                hold_scroll_step(cur, lower, max_val, direction, dt_sec)
                            else {
                                return glib::ControlFlow::Continue;
                            };
                            adj2.set_value(next);
                            if at_edge {
                                press2.set(false);
                                hold2.set(false);
                                if let Some(b) = btn_tick_w.upgrade() {
                                    b.remove_css_class("is-pressed");
                                }
                                glib::ControlFlow::Break
                            } else {
                                glib::ControlFlow::Continue
                            }
                        });
                    },
                );
                *timer_c.borrow_mut() = Some(sid);
            });
        }

        {
            let stop = make_stop_hold();
            let hold_c = std::rc::Rc::clone(&is_holding);
            let scroll_w = scroll.downgrade();
            let adj_c = hadj.clone();
            let gen_c = std::rc::Rc::clone(&anim_gen);
            let btn_w = btn.downgrade();
            gesture.connect_released(move |_, _, x, y| {
                let was_holding = hold_c.get();
                stop();
                if was_holding {
                    return;
                }
                let Some(b) = btn_w.upgrade() else {
                    return;
                };
                if x < 0.0 || y < 0.0 || x > b.width() as f64 || y > b.height() as f64 {
                    return;
                }
                let Some(sc) = scroll_w.upgrade() else {
                    return;
                };
                let start = adj_c.value();
                let step = shelf_click_step_px(adj_c.page_size());
                let max_val = (adj_c.upper() - adj_c.page_size()).max(adj_c.lower());
                let target = (start + direction * step).clamp(adj_c.lower(), max_val);
                if (target - start).abs() < 0.5 {
                    return;
                }
                let my_gen = gen_c.get().wrapping_add(1);
                gen_c.set(my_gen);
                let start_time: std::cell::Cell<Option<i64>> = std::cell::Cell::new(None);
                let adj_anim = adj_c.clone();
                let gen_anim = std::rc::Rc::clone(&gen_c);
                sc.add_tick_callback(move |sc, clock| {
                    if !sc.is_mapped() || gen_anim.get() != my_gen {
                        return glib::ControlFlow::Break;
                    }
                    let now = clock.frame_time();
                    let t0 = match start_time.get() {
                        Some(v) => v,
                        None => {
                            start_time.set(Some(now));
                            now
                        }
                    };
                    let progress = ((now - t0) as f64 / 220_000.0).clamp(0.0, 1.0);
                    let eased = 1.0 - (1.0 - progress).powi(3);
                    adj_anim.set_value(start + (target - start) * eased);
                    if progress >= 1.0 {
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                });
            });
        }
        {
            let stop = make_stop_hold();
            gesture.connect_unpaired_release(move |_, _, _, _, _| stop());
        }
        {
            let stop = make_stop_hold();
            gesture.connect_cancel(move |_, _| stop());
        }
        {
            let stop = make_stop_hold();
            btn.connect_unmap(move |_| stop());
        }
        btn.add_controller(gesture);
    };
    wire_step(&prev_btn, -1.0, prev_pressed);
    wire_step(&next_btn, 1.0, next_pressed);
}

fn build_horizontal_edge_pager_overlay(
    scroll: &gtk::ScrolledWindow,
    compact: bool,
) -> gtk::Overlay {
    let overlay = gtk::Overlay::builder().child(scroll).build();
    attach_horizontal_edge_pagers(&overlay, scroll, compact);
    overlay
}

fn build_sidebar_user_playlist_row(item: &SidebarPlaylistItem, is_pinned: bool) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_widget_name(&format!("user_playlist:{}", item.id));

    let hbox = glib::Object::new::<nav_row::NavRowBox>();
    hbox.set_spacing(10);
    hbox.set_valign(gtk::Align::Center);

    let icon = gtk::Image::from_icon_name("folder-music-symbolic");
    icon.set_pixel_size(16);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    icon.add_css_class("hesper-nav-icon");

    let label = gtk::Label::new(Some(&item.name));
    label.set_hexpand(true);
    label.set_xalign(0.0);
    label.set_valign(gtk::Align::Center);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_single_line_mode(true);
    label.add_css_class("hesper-nav-label");

    hbox.append(&icon);
    hbox.append(&label);
    if is_pinned {
        let pin = gtk::Image::from_icon_name("view-pin-symbolic");
        pin.set_pixel_size(12);
        pin.set_valign(gtk::Align::Center);
        pin.add_css_class("dim-label");
        hbox.append(&pin);
    }
    row.set_child(Some(&hbox));
    row
}

impl HesperWindow {
    fn append_catalog_result_rows(
        &self,
        list: &gtk::ListBox,
        items: &[SearchResultItem],
        make_action: fn(SearchResultItem) -> UiAction,
    ) {
        let tx = &self.imp().action_tx;
        for item in items {
            // 必须先关闭 use_markup 再设置 title/subtitle，防止含 `&` 的艺人/曲目名触发 Pango 解析错误并变空白
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(&item.title);
            row.set_subtitle(&item.subtitle);
            row.set_activatable(true);

            if item.kind == SearchResultKind::Song {
                row.add_css_class("hesper-song-action-row");
                row.set_title_lines(1);
                row.set_subtitle_lines(1);
                if let Some(header) = row.first_child() {
                    let mut sibling = header.first_child();
                    while let Some(part) = sibling {
                        sibling = part.next_sibling();
                        if part.has_css_class("title") {
                            let mut child = part.first_child();
                            while let Some(node) = child {
                                child = node.next_sibling();
                                if let Some(label) = node.downcast_ref::<gtk::Label>() {
                                    label.set_single_line_mode(true);
                                    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                                    label.set_wrap(false);
                                    label.set_lines(1);
                                }
                            }
                            break;
                        }
                    }
                }
                self.register_track_row_widget(&item.id, row.upcast_ref());
                let thumb = self.create_track_row_thumb(&item.id, item.artwork_url.as_deref());
                row.add_prefix(&thumb);
            } else if item.artwork_url.is_some() {
                let thumb =
                    self.create_bound_thumb(item.artwork_url.as_deref(), 40, "hesper-drawer-thumb");
                row.add_prefix(&thumb);
            } else {
                let icon_name = match item.kind {
                    SearchResultKind::Song => "audio-x-generic-symbolic",
                    SearchResultKind::Album => "media-optical-symbolic",
                    SearchResultKind::Playlist => "view-list-symbolic",
                    SearchResultKind::Artist => "audio-input-microphone-symbolic",
                };
                row.add_prefix(&gtk::Image::from_icon_name(icon_name));
            }

            if let Some(dur) = item.duration_ms {
                let dur_label = gtk::Label::builder()
                    .label(format_duration_ms(dur))
                    .valign(gtk::Align::Center)
                    .build();
                dur_label.add_css_class("caption");
                dur_label.add_css_class("dim-label");
                row.add_suffix(&dur_label);
            }
            if item.preview_only {
                let badge = gtk::Label::builder()
                    .label(am_core::tr("Preview"))
                    .valign(gtk::Align::Center)
                    .halign(gtk::Align::Center)
                    .vexpand(false)
                    .hexpand(false)
                    .build();
                badge.add_css_class("hesper-preview-badge");
                row.add_suffix(&badge);
            }

            if item.kind == SearchResultKind::Song {
                let default_metadata = TrackRowMetadata::default();
                let target = self.track_menu_target(&track_table::TrackTableRow {
                    track_id: &item.id,
                    title: &item.title,
                    artist: &item.subtitle,
                    album: item.track_row.as_ref().map_or("", |r| r.album.as_str()),
                    duration_ms: item.duration_ms,
                    artwork_url: item.artwork_url.as_deref(),
                    metadata: item
                        .track_row
                        .as_ref()
                        .map_or(&default_metadata, |r| &r.row_metadata),
                });
                let more_btn = self.build_track_menu(target.clone(), None);
                row.add_suffix(&more_btn);
                let row_weak = row.downgrade();
                self.attach_right_click_menu(&row, move |win, rect| {
                    let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
                    win.open_track_menu_at(anchor.as_ref(), rect, &target);
                });
            } else {
                let ctx_item = item.clone();
                self.attach_right_click_menu(&row, move |win, rect| {
                    if let Some(target) = win.entity_target_from_item(&ctx_item) {
                        win.open_entity_context_menu_at(rect, target);
                    }
                });
            }

            if item.kind != SearchResultKind::Song {
                let action_btn = gtk::Button::builder()
                    .icon_name("go-next-symbolic")
                    .valign(gtk::Align::Center)
                    .focus_on_click(false)
                    .build();
                action_btn.add_css_class("flat");
                action_btn.add_css_class("circular");
                action_btn.add_css_class("hesper-utility-btn");
                row.add_suffix(&action_btn);

                let tx_btn = tx.clone();
                let item_btn = item.clone();
                action_btn.connect_clicked(move |_| {
                    let _ = tx_btn.try_send(make_action(item_btn.clone()));
                });
            }

            if let Some(prefetch) = detail_prefetch_for_open(make_action(item.clone())) {
                self.wire_detail_prefetch(&row, move || Some(prefetch.clone()));
            }
            let tx_row = tx.clone();
            let item_row = item.clone();
            row.connect_activated(move |_| {
                let _ = tx_row.try_send(make_action(item_row.clone()));
            });

            list.append(&row);
        }
    }

    fn build_cover_card_button<F>(
        &self,
        artwork_url: Option<&str>,
        title: &str,
        subtitle: &str,
        geometry: CardGeometry,
        make_action: F,
    ) -> gtk::Button
    where
        F: Fn() -> UiAction + 'static,
    {
        self.build_cover_card_button_with_frame(artwork_url, title, subtitle, geometry, make_action)
            .0
    }

    fn build_cover_card_button_with_frame<F>(
        &self,
        artwork_url: Option<&str>,
        title: &str,
        subtitle: &str,
        geometry: CardGeometry,
        make_action: F,
    ) -> (gtk::Button, HesperArtworkFrame)
    where
        F: Fn() -> UiAction + 'static,
    {
        let (art_w, art_h, art_css, max_chars) = match geometry {
            CardGeometry::GridSquare => (COVER_CARD_PX, COVER_CARD_PX, "hesper-cover-card-art", 18),
            CardGeometry::HeroPoster => (224, 298, "hesper-hero-card-art", 22),
            CardGeometry::HeroSquareComposite => (224, 224, "hesper-hero-composite-art", 20),
            CardGeometry::WideHero => (
                WIDE_ARTWORK_WIDTH,
                WIDE_ARTWORK_HEIGHT,
                "hesper-wide-hero-art",
                32,
            ),
        };

        let is_grid = geometry == CardGeometry::GridSquare;
        let is_wide_hero = geometry == CardGeometry::WideHero;
        let is_flexible = is_grid || is_wide_hero;
        let is_composite = geometry == CardGeometry::HeroSquareComposite;
        let card_box = gtk::Box::new(gtk::Orientation::Vertical, if is_composite { 0 } else { 8 });
        if !is_flexible {
            card_box.set_size_request(art_w, -1);
            card_box.set_halign(gtk::Align::Start);
            card_box.set_hexpand(false);
        }
        if is_composite {
            card_box.add_css_class("hesper-hero-composite-card");
        }

        let thumb = self.create_bound_thumb_dimensions(artwork_url, art_w, art_h, art_css);
        if is_grid {
            thumb.set_responsive_dimensions(
                COVER_MIN_SIDE,
                art_w,
                COVER_MIN_SIDE,
                art_h,
                Some(1.0),
            );
            thumb.set_halign(gtk::Align::Fill);
            thumb.set_valign(gtk::Align::Start);
        } else if is_wide_hero {
            thumb.set_responsive_dimensions(160, art_w, 1, art_h, Some(WIDE_ARTWORK_ASPECT));
            thumb.set_halign(gtk::Align::Fill);
            thumb.set_valign(gtk::Align::Start);
        } else {
            thumb.set_halign(gtk::Align::Start);
        }
        card_box.append(&thumb);

        let text_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        if is_composite {
            text_box.add_css_class("hesper-hero-composite-footer");
        }

        let title_lbl = gtk::Label::new(Some(title));
        title_lbl.set_xalign(0.0);
        title_lbl.set_halign(gtk::Align::Fill);
        title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_lbl.set_single_line_mode(true);
        title_lbl.set_width_chars(1);
        title_lbl.set_max_width_chars(if is_flexible { 1 } else { max_chars });
        title_lbl.add_css_class("hesper-card-title");
        text_box.append(&title_lbl);

        if !subtitle.trim().is_empty() {
            let localized_sub = am_core::translate_ui_text(subtitle, am_core::active_language())
                .unwrap_or(subtitle);
            let sub_lbl = gtk::Label::new(Some(localized_sub));
            sub_lbl.set_xalign(0.0);
            sub_lbl.set_halign(gtk::Align::Fill);
            sub_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            sub_lbl.set_single_line_mode(true);
            sub_lbl.set_width_chars(1);
            sub_lbl.set_max_width_chars(if is_flexible { 1 } else { max_chars });
            sub_lbl.add_css_class("hesper-card-subtitle");
            text_box.append(&sub_lbl);
        }

        card_box.append(&text_box);

        let btn = gtk::Button::builder()
            .focus_on_click(false)
            .valign(gtk::Align::Start)
            .build();
        if is_flexible {
            btn.set_child(Some(&card_box));
        } else {
            let clamped = adw::Clamp::builder()
                .maximum_size(art_w)
                .tightening_threshold(art_w)
                .halign(gtk::Align::Start)
                .hexpand(false)
                .child(&card_box)
                .build();
            btn.set_child(Some(&clamped));
            btn.set_halign(gtk::Align::Start);
            btn.set_hexpand(false);
        }
        btn.add_css_class("flat");
        btn.add_css_class("hesper-cover-card");
        match geometry {
            CardGeometry::GridSquare => {}
            CardGeometry::HeroPoster | CardGeometry::WideHero => {
                btn.add_css_class("hesper-cover-card-hero");
            }
            CardGeometry::HeroSquareComposite => {
                btn.add_css_class("hesper-cover-card-composite");
            }
        }

        if let Some(prefetch) = detail_prefetch_for_open(make_action()) {
            self.wire_detail_prefetch(&btn, move || Some(prefetch.clone()));
        }
        let tx_btn = self.imp().action_tx.clone();
        btn.connect_clicked(move |_| {
            let _ = tx_btn.try_send(make_action());
        });
        (btn, thumb)
    }

    fn build_category_card_button(&self, cat: &BrowseCategoryViewModel) -> gtk::Button {
        let frame = HesperArtworkFrame::new();
        frame.set_responsive_dimensions(132, 208, 74, 117, Some(CATEGORY_ARTWORK_ASPECT));
        frame.add_css_class("hesper-category-card-frame");
        frame.set_hexpand(true);
        frame.set_halign(gtk::Align::Fill);
        frame.set_valign(gtk::Align::Fill);
        if let Some(url) = cat
            .artwork_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.watch_thumbnail(&frame);
            // The five-column FlowBox can stretch a category to 424lp at
            // 2304lp content width. Keep its full 640×360sr source at 150%.
            self.bind_frame_to_url(&frame, url, 640);
        }

        let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
        scrim.set_valign(gtk::Align::Fill);
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        scrim.set_can_target(false);
        scrim.add_css_class("hesper-category-card-scrim");

        let title_lbl = gtk::Label::new(Some(&cat.name));
        title_lbl.set_xalign(0.0);
        title_lbl.set_halign(gtk::Align::Fill);
        title_lbl.set_valign(gtk::Align::End);
        title_lbl.set_vexpand(true);
        title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_lbl.set_single_line_mode(true);
        title_lbl.set_width_chars(1);
        title_lbl.add_css_class("hesper-category-card-title");
        scrim.append(&title_lbl);

        let overlay = gtk::Overlay::new();
        overlay.set_overflow(gtk::Overflow::Hidden);
        overlay.set_hexpand(true);
        overlay.set_child(Some(&frame));
        overlay.add_overlay(&scrim);
        // Keep the inset stroke above both the artwork and the title gradient.
        let rim = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        rim.set_can_target(false);
        rim.add_css_class("hesper-category-card-rim");
        overlay.add_overlay(&rim);

        let btn = gtk::Button::builder()
            .child(&overlay)
            .focus_on_click(false)
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        btn.add_css_class("flat");
        btn.add_css_class("hesper-category-card");
        btn.set_overflow(gtk::Overflow::Hidden);

        let tx_btn = self.imp().action_tx.clone();
        let title = cat.name.clone();
        let target = cat.target.clone();
        btn.connect_clicked(move |_| {
            let _ = tx_btn.try_send(UiAction::OpenBrowseCategory {
                title: title.clone(),
                target: target.clone(),
            });
        });
        btn
    }

    fn build_wide_square_composite_card(&self, item: &DiscoveryCardItem) -> gtk::Button {
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 8);
        outer.set_halign(gtk::Align::Fill);
        outer.set_hexpand(true);

        let banner_wrap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        banner_wrap.set_layout_manager(Some(glib::Object::new::<cover_grid::WideBannerLayout>()));
        banner_wrap.set_halign(gtk::Align::Fill);
        banner_wrap.set_hexpand(true);
        banner_wrap.set_valign(gtk::Align::Start);

        let banner = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        banner.set_halign(gtk::Align::Fill);
        banner.set_hexpand(true);
        banner.set_valign(gtk::Align::Fill);
        banner.set_vexpand(true);
        banner.add_css_class("hesper-wide-composite-banner");

        let thumb = self.create_bound_thumb_dimensions(
            item.artwork_url.as_deref(),
            175,
            175,
            "hesper-wide-composite-art",
        );
        // The artwork slot must shrink with the 68:39 banner. A fixed
        // 175px thumbnail overflows the banner on smaller screens.
        thumb.set_responsive_size(COVER_MIN_SIDE, 175);
        thumb.set_halign(gtk::Align::Fill);
        thumb.set_valign(gtk::Align::Fill);
        let slot = gtk::AspectFrame::new(0.0, 0.5, 1.0, false);
        slot.set_child(Some(&thumb));
        banner.append(&slot);

        let meta_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        meta_box.set_hexpand(true);
        meta_box.set_valign(gtk::Align::Center);

        let localized_item_subtitle =
            am_core::translate_ui_text(&item.subtitle, am_core::active_language())
                .unwrap_or(&item.subtitle);
        if !localized_item_subtitle.trim().is_empty() {
            let badge_lbl = gtk::Label::new(Some(localized_item_subtitle));
            badge_lbl.set_xalign(0.0);
            badge_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            badge_lbl.set_single_line_mode(true);
            badge_lbl.set_width_chars(1);
            badge_lbl.add_css_class("hesper-wide-composite-badge");
            meta_box.append(&badge_lbl);
        }

        let inner_title = gtk::Label::new(Some(&item.title));
        inner_title.set_xalign(0.0);
        inner_title.set_wrap(true);
        inner_title.set_lines(2);
        inner_title.set_width_chars(1);
        inner_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        inner_title.add_css_class("hesper-card-title");
        meta_box.append(&inner_title);

        banner.append(&meta_box);
        banner_wrap.append(&banner);
        outer.append(&banner_wrap);

        let caption_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let caption_title = gtk::Label::new(Some(&item.title));
        caption_title.set_xalign(0.0);
        caption_title.set_halign(gtk::Align::Fill);
        caption_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        caption_title.set_single_line_mode(true);
        caption_title.set_width_chars(1);
        caption_title.set_max_width_chars(1);
        caption_title.add_css_class("hesper-card-title");
        caption_box.append(&caption_title);

        if !localized_item_subtitle.trim().is_empty() {
            let caption_sub = gtk::Label::new(Some(localized_item_subtitle));
            caption_sub.set_xalign(0.0);
            caption_sub.set_halign(gtk::Align::Fill);
            caption_sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
            caption_sub.set_single_line_mode(true);
            caption_sub.set_width_chars(1);
            caption_sub.set_max_width_chars(1);
            caption_sub.add_css_class("hesper-card-subtitle");
            caption_box.append(&caption_sub);
        }
        outer.append(&caption_box);

        let btn = gtk::Button::builder()
            .child(&outer)
            .focus_on_click(false)
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        btn.add_css_class("flat");
        btn.add_css_class("hesper-cover-card");
        btn.add_css_class("hesper-cover-card-wide-composite");

        let tx_btn = self.imp().action_tx.clone();
        let item_clone = item.clone();
        if let Some(prefetch) = detail_prefetch_for_open(UiAction::OpenDiscoveryItem(item.clone()))
        {
            self.wire_detail_prefetch(&btn, move || Some(prefetch.clone()));
        }
        btn.connect_clicked(move |_| {
            let _ = tx_btn.try_send(UiAction::OpenDiscoveryItem(item_clone.clone()));
        });
        self.attach_discovery_card_context_menu(&btn, item);
        btn
    }

    fn append_horizontal_discovery_cards(
        &self,
        container: &gtk::Box,
        items: &[DiscoveryCardItem],
        is_hero: bool,
        is_wide_hero: bool,
    ) {
        for item in items {
            if is_wide_hero && !item.has_wide_artwork {
                container.append(&self.build_wide_square_composite_card(item));
                continue;
            }
            let geom = if is_wide_hero {
                CardGeometry::WideHero
            } else if is_hero {
                if item.has_portrait_artwork {
                    CardGeometry::HeroPoster
                } else {
                    CardGeometry::HeroSquareComposite
                }
            } else {
                CardGeometry::GridSquare
            };
            let item_clone = item.clone();
            let btn = self.build_cover_card_button(
                item.artwork_url.as_deref(),
                &item.title,
                &item.subtitle,
                geom,
                move || UiAction::OpenDiscoveryItem(item_clone.clone()),
            );
            self.attach_discovery_card_context_menu(&btn, item);
            container.append(&btn);
        }
    }

    fn populate_discovery_shelves(
        &self,
        container: &gtk::Box,
        shelves: &[DiscoveryShelfViewModel],
    ) {
        for shelf in shelves {
            if shelf.items.is_empty() {
                continue;
            }
            let section = gtk::Box::new(gtk::Orientation::Vertical, 10);
            let shelf_title = am_core::translate_ui_text(&shelf.title, am_core::active_language())
                .unwrap_or(&shelf.title);
            let title_lbl = gtk::Label::new(Some(shelf_title));
            title_lbl.set_xalign(0.0);
            title_lbl.set_valign(gtk::Align::Center);
            title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            title_lbl.set_width_chars(1);
            title_lbl.set_max_width_chars(48);
            title_lbl.add_css_class("hesper-shelf-title");
            section.append(&title_lbl);

            let scroll = if shelf.is_wide_hero {
                let rail = CoverRail::new();
                rail.set_wide(true);
                self.append_horizontal_discovery_cards(
                    rail.upcast_ref(),
                    &shelf.items,
                    shelf.is_hero,
                    true,
                );
                let scroll = gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::External)
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .child(&rail)
                    .build();
                rail.bind_scrolled_window(&scroll);
                scroll
            } else if shelf.is_hero {
                let row_box = gtk::Box::new(
                    gtk::Orientation::Horizontal,
                    cover_grid::COVER_CARD_COLUMN_SPACING,
                );
                self.append_horizontal_discovery_cards(
                    &row_box,
                    &shelf.items,
                    shelf.is_hero,
                    false,
                );
                gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::External)
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .child(&row_box)
                    .build()
            } else {
                let rail = CoverRail::new();
                self.append_horizontal_discovery_cards(
                    rail.upcast_ref(),
                    &shelf.items,
                    false,
                    false,
                );
                let scroll = gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::External)
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .child(&rail)
                    .build();
                rail.bind_scrolled_window(&scroll);
                scroll
            };
            let overlay = build_horizontal_edge_pager_overlay(&scroll, false);
            overlay.add_css_class("hesper-cover-rail");
            section.append(&overlay);
            container.append(&section);
        }
    }

    fn append_square_cover_cards(
        &self,
        grid: &CoverGrid,
        items: &[SearchResultItem],
        make_action: fn(SearchResultItem) -> UiAction,
    ) {
        grid.add_css_class("hesper-cover-grid");
        self.append_cover_buttons(grid.upcast_ref(), items, make_action);
    }

    fn append_cover_buttons(
        &self,
        grid: &gtk::Box,
        items: &[SearchResultItem],
        make_action: fn(SearchResultItem) -> UiAction,
    ) {
        for item in items {
            let item_clone = item.clone();
            let (btn, thumb) = self.build_cover_card_button_with_frame(
                item.artwork_url.as_deref(),
                &item.title,
                &item.subtitle,
                CardGeometry::GridSquare,
                move || make_action(item_clone.clone()),
            );
            if item.kind == SearchResultKind::Artist {
                thumb.add_css_class("hesper-search-avatar");
            }
            if matches!(
                item.kind,
                SearchResultKind::Album | SearchResultKind::Playlist
            ) {
                self.imp()
                    .collection_thumb_slots
                    .borrow_mut()
                    .entry(item.id.clone())
                    .or_default()
                    .push(thumb.downgrade());
            }
            let ctx_item = item.clone();
            self.attach_right_click_menu(&btn, move |win, rect| {
                if let Some(target) = win.entity_target_from_item(&ctx_item) {
                    win.open_entity_context_menu_at(rect, target);
                }
            });
            grid.append(&btn);
        }
    }
}

fn build_track_list_row(
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: gtk::Overlay,
    activate_action: UiAction,
) -> adw::ActionRow {
    let rate_khz = if track.sample_rate_hz == 0 {
        String::new()
    } else if track.sample_rate_hz.is_multiple_of(1000) {
        format!(
            " · {} {}bit/{} kHz",
            track.codec,
            track.bit_depth,
            track.sample_rate_hz / 1000
        )
    } else {
        format!(
            " · {} {}bit/{:.1} kHz",
            track.codec,
            track.bit_depth,
            track.sample_rate_hz as f64 / 1000.0
        )
    };
    let subtitle = format!("{} — {}{}", track.artist, track.album, rate_khz);

    // 必须先关闭 use_markup 再设置 title/subtitle，防止 `&` 被当作 Pango 实体解析
    let row = adw::ActionRow::new();
    row.add_css_class("hesper-song-action-row");
    row.set_use_markup(false);
    row.set_title(&track.title);
    row.set_subtitle(&subtitle);
    row.set_activatable(true);

    row.add_prefix(&win.build_track_star_lead(&track.track_id, &thumb));

    let dur_label = gtk::Label::new(Some(&format_duration_ms(track.duration_ms)));
    dur_label.add_css_class("caption");
    dur_label.add_css_class("dim-label");
    row.add_suffix(&dur_label);

    let queue_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(am_core::tr("Add to Queue"))
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .build();
    queue_btn.add_css_class("flat");
    queue_btn.add_css_class("circular");
    queue_btn.add_css_class("hesper-utility-btn");
    let tx_q = win.imp().action_tx.clone();
    let id_q = track.track_id.clone();
    queue_btn.connect_clicked(move |_| {
        let _ = tx_q.try_send(UiAction::EnqueueTrack {
            track_id: id_q.clone(),
        });
    });
    row.add_suffix(&queue_btn);

    win.register_track_row_widget(&track.track_id, row.upcast_ref());
    let menu_target = win.track_menu_target(&track.into());
    let more_btn = win.build_track_menu(menu_target.clone(), None);
    row.add_suffix(&more_btn);
    let row_weak = row.downgrade();
    win.attach_right_click_menu(&row, move |win, rect| {
        let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
        win.open_track_menu_at(anchor.as_ref(), rect, &menu_target);
    });
    let tx = win.imp().action_tx.clone();
    let win_weak = win.downgrade();
    let clicked_track_id = track.track_id.clone();
    row.connect_activated(move |_| {
        if let Some(win) = win_weak.upgrade() {
            win.mark_track_loading(&clicked_track_id);
        }
        let _ = tx.try_send(activate_action.clone());
    });

    row
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CollectionAudioBadgeKind {
    DolbyAtmos,
    HiResLossless,
    Lossless,
}

impl CollectionAudioBadgeKind {
    fn icon_name(self) -> &'static str {
        match self {
            Self::DolbyAtmos => "hesper-dolby-atmos-symbolic",
            Self::HiResLossless | Self::Lossless => "hesper-lossless-symbolic",
        }
    }

    fn icon_size(self) -> (i32, i32) {
        match self {
            Self::DolbyAtmos => (17, 12),
            Self::HiResLossless | Self::Lossless => (19, 12),
        }
    }

    fn label_for(self, lang: am_core::ResolvedLanguage) -> &'static str {
        match self {
            Self::DolbyAtmos => "Dolby Atmos",
            Self::HiResLossless => match lang {
                am_core::ResolvedLanguage::ZhCn => "高解析度无损",
                am_core::ResolvedLanguage::En => "Hi-Res Lossless",
            },
            Self::Lossless => match lang {
                am_core::ResolvedLanguage::ZhCn => "无损",
                am_core::ResolvedLanguage::En => "Lossless",
            },
        }
    }
}

fn collect_collection_audio_traits(col: &CollectionViewModel) -> Vec<String> {
    let Some(album) = col.album.as_ref() else {
        return Vec::new();
    };
    let mut traits = Vec::new();
    let mut push_unique = |trait_name: &str| {
        let trimmed = trait_name.trim();
        if !trimmed.is_empty() && !traits.iter().any(|existing: &String| existing == trimmed) {
            traits.push(trimmed.to_owned());
        }
    };
    for trait_name in &album.audio_traits {
        push_unique(trait_name);
    }
    for track in &col.tracks {
        for trait_name in &track.row_metadata.audio_traits {
            push_unique(trait_name);
        }
    }
    traits
}

fn resolve_collection_audio_badges(traits: &[String]) -> Vec<CollectionAudioBadgeKind> {
    let mut has_atmos = false;
    let mut has_hi_res = false;
    let mut has_lossless = false;
    for trait_name in traits {
        match trait_name.as_str() {
            "atmos" => has_atmos = true,
            "hi-res-lossless" => has_hi_res = true,
            "lossless" => has_lossless = true,
            _ => {}
        }
    }
    let mut badges = Vec::new();
    if has_atmos {
        badges.push(CollectionAudioBadgeKind::DolbyAtmos);
    }
    if has_hi_res {
        badges.push(CollectionAudioBadgeKind::HiResLossless);
    } else if has_lossless {
        badges.push(CollectionAudioBadgeKind::Lossless);
    }
    badges
}

fn format_collection_duration_ms(ms: u64) -> String {
    let total_mins = (ms + 30_000) / 60_000;
    if total_mins == 0 {
        return format_duration_ms(ms);
    }
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
        if hours > 0 && mins > 0 {
            format!("{hours} 小时 {mins} 分钟")
        } else if hours > 0 {
            format!("{hours} 小时")
        } else {
            format!("{mins} 分钟")
        }
    } else if hours > 0 && mins > 0 {
        format!("{hours} hr {mins} min")
    } else if hours > 0 {
        format!("{hours} hr")
    } else {
        format!("{mins} min")
    }
}

fn build_drawer_autoplay_divider_row() -> gtk::ListBoxRow {
    let row = QueueRow::create();
    row.set_activatable(false);
    row.set_selectable(false);
    row.add_css_class("hesper-drawer-divider");

    let box_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    box_row.set_valign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name("hesper-autoplay-symbolic");
    icon.set_pixel_size(14);
    icon.set_valign(gtk::Align::Center);
    icon.add_css_class("hesper-drawer-autoplay-icon");
    let label = gtk::Label::new(Some(am_core::tr("Continue Playing Similar Music")));
    label.set_xalign(0.0);
    label.set_yalign(0.5);
    label.set_valign(gtk::Align::Center);
    label.set_single_line_mode(true);
    label.add_css_class("caption-heading");
    label.add_css_class("dim-label");
    label.add_css_class("hesper-drawer-divider-label");
    let label_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    label_slot.append(&label);
    label_slot.set_layout_manager(Some(glib::Object::new::<OpticalCenterLayout>()));
    let rule = gtk::Separator::new(gtk::Orientation::Horizontal);
    rule.set_hexpand(true);
    rule.set_valign(gtk::Align::Center);
    rule.add_css_class("hesper-drawer-divider-rule");
    box_row.append(&icon);
    box_row.append(&label_slot);
    box_row.append(&rule);
    row.set_child(Some(&box_row));
    row
}

fn build_drawer_track_row(
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: HesperArtworkFrame,
    drag_group: Option<&Rc<QueueDragGroup>>,
    actions_widget: &impl IsA<gtk::Widget>,
    on_activate: impl Fn() + 'static,
) -> gtk::ListBoxRow {
    let row = if drag_group.is_some() {
        QueueRow::create()
    } else {
        gtk::ListBoxRow::new()
    };
    row.set_activatable(true);
    row.set_selectable(false);
    row.add_css_class("hesper-drawer-row");
    if track.is_current {
        row.add_css_class("hesper-drawer-row-current");
    }

    let outer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    outer.add_css_class("hesper-drawer-row-content");
    outer.set_valign(gtk::Align::Center);
    thumb.set_valign(gtk::Align::Center);
    outer.append(&thumb);

    let meta_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    meta_box.add_css_class("hesper-drawer-meta");
    meta_box.set_hexpand(true);
    meta_box.set_valign(gtk::Align::Center);

    let title =
        track_table::track_title_cell(&track.title, track.row_metadata.explicit, Some("heading"));

    let artist_lbl = gtk::Label::new(Some(&track.artist));
    artist_lbl.set_xalign(0.0);
    artist_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    artist_lbl.set_single_line_mode(true);
    artist_lbl.add_css_class("caption");
    artist_lbl.add_css_class("dim-label");

    meta_box.append(&title);
    meta_box.append(&artist_lbl);
    outer.append(&meta_box);

    let trail_stack = gtk::Stack::new();
    let is_queue_row = drag_group.is_some();
    trail_stack.set_hhomogeneous(is_queue_row);
    trail_stack.set_vhomogeneous(true);
    if is_queue_row {
        trail_stack.set_width_request(38);
    }
    trail_stack.set_halign(gtk::Align::End);
    trail_stack.set_valign(gtk::Align::Center);
    trail_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    trail_stack.set_transition_duration(110);

    let dur_label = gtk::Label::new(Some(&format_duration_ms(track.duration_ms)));
    dur_label.set_width_request(38);
    dur_label.set_halign(gtk::Align::End);
    dur_label.set_valign(gtk::Align::Center);
    dur_label.set_xalign(1.0);
    dur_label.add_css_class("caption");
    dur_label.add_css_class("numeric");
    dur_label.add_css_class("dim-label");
    dur_label.add_css_class("hesper-drawer-duration");
    trail_stack.add_named(&dur_label, Some("duration"));

    actions_widget.as_ref().set_halign(gtk::Align::End);
    actions_widget.as_ref().set_valign(gtk::Align::Center);
    trail_stack.add_named(actions_widget, Some("actions"));
    trail_stack.set_visible_child_name("duration");
    outer.append(&trail_stack);

    let motion = gtk::EventControllerMotion::new();
    let menu_open = Rc::new(Cell::new(false));
    let pointer_inside = Rc::new(Cell::new(false));
    let drag_group_hover = drag_group.cloned();
    let sync_hover: Rc<dyn Fn()> = Rc::new({
        let row_weak = row.downgrade();
        let stack_weak = trail_stack.downgrade();
        let menu_open = Rc::clone(&menu_open);
        let pointer_inside = Rc::clone(&pointer_inside);
        move || {
            let dragging = drag_group_hover
                .as_ref()
                .is_some_and(|g| g.is_dragging.get());
            let held = menu_open.get() && !dragging;
            let hovered = pointer_inside.get() && !dragging;
            let active = held || hovered;
            if let Some(row) = row_weak.upgrade() {
                if hovered {
                    row.add_css_class("is-hovered");
                } else {
                    row.remove_css_class("is-hovered");
                }
                if held {
                    row.add_css_class("is-menu-open");
                } else {
                    row.remove_css_class("is-menu-open");
                }
            }
            if let Some(s) = stack_weak.upgrade() {
                s.set_visible_child_name(if active { "actions" } else { "duration" });
            }
        }
    });
    motion.connect_enter({
        let pointer_inside = Rc::clone(&pointer_inside);
        let sync = Rc::clone(&sync_hover);
        move |_, _, _| {
            pointer_inside.set(true);
            sync();
        }
    });
    motion.connect_leave({
        let pointer_inside = Rc::clone(&pointer_inside);
        let sync = Rc::clone(&sync_hover);
        move |_| {
            pointer_inside.set(false);
            sync();
        }
    });
    let motion_weak = motion.downgrade();
    row.add_controller(motion);

    row.set_child(Some(&outer));
    let hover_hold = track_table::RowHoverHold {
        menu_open,
        pointer_inside,
        motion: motion_weak,
        sync: sync_hover,
    };
    let menu_target = win.track_menu_target(&track.into());
    let row_weak = row.downgrade();
    win.attach_right_click_menu(&row, move |win, rect| {
        let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
        win.open_track_menu_at_with_hold(
            anchor.as_ref(),
            rect,
            &menu_target,
            Some(hover_hold.clone()),
        );
    });

    let activate_cb = std::rc::Rc::new(on_activate);
    let dbl_click = gtk::GestureClick::builder().button(1).build();
    let trail_for_click = trail_stack.downgrade();
    let row_for_click = row.downgrade();
    let dbl_cb = std::rc::Rc::clone(&activate_cb);
    dbl_click.connect_pressed(move |gesture, n_press, x, y| {
        if n_press != 2 {
            return;
        }
        if let (Some(row_w), Some(trail_w)) = (row_for_click.upgrade(), trail_for_click.upgrade())
            && let Some(picked) = row_w.pick(x, y, gtk::PickFlags::DEFAULT)
            && (picked == *trail_w.upcast_ref::<gtk::Widget>() || picked.is_ancestor(&trail_w))
        {
            return;
        }
        gesture.set_state(gtk::EventSequenceState::Claimed);
        dbl_cb();
    });
    row.add_controller(dbl_click);

    row.connect_activate(move |_| {
        activate_cb();
    });
    row
}

fn build_drawer_queue_row(
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: HesperArtworkFrame,
    drag_group: &Rc<QueueDragGroup>,
    kind: &Rc<Cell<QueueDropRowKind>>,
) -> gtk::ListBoxRow {
    let remove_btn = gtk::Button::builder()
        .icon_name("list-remove-symbolic")
        .tooltip_text(am_core::tr("Remove from Up Next"))
        .valign(gtk::Align::Center)
        .halign(gtk::Align::End)
        .focus_on_click(false)
        .width_request(28)
        .height_request(28)
        .build();
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");
    remove_btn.add_css_class("hesper-drawer-action-btn");
    remove_btn.set_cursor_from_name(Some("default"));
    let remove = Rc::clone(kind);
    let tx_rm = win.imp().action_tx.clone();
    remove_btn.connect_clicked(move |_| {
        let _ = tx_rm.try_send(UiAction::RemoveQueueIndex(remove.get().queue_index()));
    });
    let activate_tx = win.imp().action_tx.clone();
    let activate = Rc::clone(kind);
    let row = build_drawer_track_row(
        track,
        win,
        thumb,
        Some(drag_group),
        &remove_btn,
        move || {
            let _ = activate_tx.try_send(UiAction::PlayQueueIndex(activate.get().queue_index()));
        },
    );
    if !win.imp().playback_controls.get().shuffle && !track.is_current {
        let surface = row.child().unwrap();
        surface.set_cursor_from_name(Some("grab"));
        attach_queue_drag_source(&row, &surface, kind, drag_group);
    }
    row
}

fn build_drawer_history_row(
    index: usize,
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: HesperArtworkFrame,
) -> gtk::ListBoxRow {
    let tx = win.imp().action_tx.clone();
    let actions_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    actions_box.set_halign(gtk::Align::End);
    let enqueue_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(am_core::tr("Add to Up Next"))
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .width_request(28)
        .height_request(28)
        .build();
    enqueue_btn.add_css_class("flat");
    enqueue_btn.add_css_class("circular");
    enqueue_btn.add_css_class("hesper-drawer-action-btn");
    let tx_enq = tx.clone();
    let tid_enq = track.track_id.clone();
    enqueue_btn.connect_clicked(move |_| {
        let _ = tx_enq.try_send(UiAction::EnqueueTrack {
            track_id: tid_enq.clone(),
        });
    });
    actions_box.append(&enqueue_btn);

    let remove_btn = gtk::Button::builder()
        .icon_name("list-remove-symbolic")
        .tooltip_text(am_core::tr("Remove from History"))
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .width_request(28)
        .height_request(28)
        .build();
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");
    remove_btn.add_css_class("hesper-drawer-action-btn");
    remove_btn.set_cursor_from_name(Some("default"));
    let tx_rm = tx.clone();
    remove_btn.connect_clicked(move |_| {
        let _ = tx_rm.try_send(UiAction::RemoveHistoryIndex(index));
    });
    actions_box.append(&remove_btn);

    let tid_row = track.track_id.clone();
    build_drawer_track_row(track, win, thumb, None, &actions_box, move || {
        let _ = tx.try_send(UiAction::ReplayHistoryTrack {
            track_id: tid_row.clone(),
        });
    })
}

#[cfg(test)]
mod tests;
