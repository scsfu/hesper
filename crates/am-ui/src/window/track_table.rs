use super::*;
use crate::eq_indicator::HesperEqIndicator;

const PLAY_ICON: &str = "media-playback-start-symbolic";
const TRACK_PLAYING_ICON: &str = crate::eq_indicator::TRACK_PLAYING_EQ_ICON;
const SONG_COLUMN_MIN_WIDTH: i32 = 96;
const SONG_COLUMN_NAT_WIDTH: i32 = 640;
const ARTIST_COLUMN_MIN_WIDTH: i32 = 64;
const ARTIST_COLUMN_NAT_WIDTH: i32 = 420;
const ALBUM_COLUMN_MIN_WIDTH: i32 = 72;
const ALBUM_COLUMN_NAT_WIDTH: i32 = 570;
const COLUMN_GAP: i32 = 10;
const LEAD_GAP: i32 = 10;
const PLAYLIST_COVER_WIDTH: i32 = 36;
const COMPACT_COVER_WIDTH: i32 = 44;
const STAR_WIDTH: i32 = 14;
/// 星标外槽右沿与曲目行悬停框左沿之间的留白（`4px` + `ROW_INSET 6px` = 保持星标到封面/序号 `10px` 间距）。
const STAR_TO_HOVER_GAP: i32 = 4;
/// 曲目行悬停/播放框上、下、左三边等距内边距（与 6px 内封面圆角构成严格同心外圆角 `6 + 6 = 12px`）。
pub(super) const ROW_INSET: i32 = 6;
/// 28px 的圆形按钮已经给居中的 16px 图标留出了与行左侧一致的 6px。
const MENU_WIDTH: i32 = 28;
/// 三点图案距中心线最远 2px，余下的透明区域仍可点击。
pub(super) const MENU_ICON_RIGHT_INSET: i32 = MENU_WIDTH / 2 - 2;
pub(super) const STAR_GUTTER_WIDTH: i32 = STAR_WIDTH + STAR_TO_HOVER_GAP;
/// 全站曲目列表统一水平边距（与一级页面 36px 主轴线对齐，且按视觉实体边界严格左右等距）：
/// - 左侧视觉边距（侧边栏分隔线 → 大标题/小封面/序号/专辑大封面/分割线左沿）：
///   `TRACK_TABLE_LIST_MARGIN_START (12) + STAR_GUTTER_WIDTH (18) + ROW_INSET (6) = 36px`
/// - 右侧视觉边距（`⋮` 三点图标视觉右沿/分割线右沿 → 窗口右沿）：
///   `TRACK_TABLE_LIST_MARGIN_END (24) + MENU_ICON_RIGHT_INSET (12) = 36px`
pub(super) const TRACK_TABLE_CONTENT_MARGIN: i32 = 36;
pub(super) const TRACK_TABLE_HOVER_MARGIN: i32 = TRACK_TABLE_CONTENT_MARGIN - ROW_INSET;
pub(super) const TRACK_TABLE_LIST_MARGIN_START: i32 = TRACK_TABLE_HOVER_MARGIN - STAR_GUTTER_WIDTH;
pub(super) const TRACK_TABLE_LIST_MARGIN_END: i32 =
    TRACK_TABLE_CONTENT_MARGIN - MENU_ICON_RIGHT_INSET;
pub(super) const TRACK_TABLE_DIVIDER_START_IN_ROW: i32 = STAR_GUTTER_WIDTH + ROW_INSET;
pub(super) const TRACK_TABLE_DIVIDER_END_IN_ROW: i32 = MENU_ICON_RIGHT_INSET;
const ALBUM_NUMBER_WIDTH: i32 = 18;
const ALBUM_PLAY_ICON_PX: i32 = 12;
const DURATION_WIDTH: i32 = 44;
const SONG_LEAD_WIDTH: i32 = PLAYLIST_COVER_WIDTH;
const LEAD_COLUMN: i32 = 1;
const SONG_COLUMN: i32 = 2;
const ARTIST_COLUMN: i32 = 3;
const ALBUM_COLUMN: i32 = 4;
const DURATION_COLUMN: i32 = 5;
const MENU_COLUMN: i32 = 6;

mod track_column_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct TrackColumnLayout {
        pub min_width: Cell<i32>,
        pub nat_width: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TrackColumnLayout {
        const NAME: &'static str = "HesperTrackColumnLayout";
        type Type = super::TrackColumnLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for TrackColumnLayout {}

    impl LayoutManagerImpl for TrackColumnLayout {
        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                let min = self.min_width.get().max(1);
                let nat = self.nat_width.get().max(min);
                return (min, nat, -1, -1);
            }
            let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else {
                return (0, 0, -1, -1);
            };
            let clamped_for_size = if for_size >= 0 {
                let (child_min_w, _, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
                for_size.max(child_min_w)
            } else {
                for_size
            };
            child.measure(orientation, clamped_for_size)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(child) = widget.first_child().filter(WidgetExt::should_layout) {
                let w = width.max(0);
                let (child_min_w, _, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
                let (min_h, _, _, _) =
                    child.measure(gtk::Orientation::Vertical, w.max(child_min_w).max(-1));
                let h = height.max(min_h).max(0);
                child.allocate(w, h, baseline, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct TrackColumnLayout(ObjectSubclass<track_column_layout_imp::TrackColumnLayout>)
        @extends gtk::LayoutManager;
}

impl TrackColumnLayout {
    fn new(min_width: i32, nat_width: i32) -> Self {
        let layout: Self = glib::Object::new();
        layout.imp().min_width.set(min_width);
        layout.imp().nat_width.set(nat_width);
        layout
    }
}

#[derive(Clone, Copy)]
enum TrackColumnSpec {
    Song,
    Artist,
    Album,
}

impl TrackColumnSpec {
    const fn widths(self) -> (i32, i32) {
        match self {
            Self::Song => (SONG_COLUMN_MIN_WIDTH, SONG_COLUMN_NAT_WIDTH),
            Self::Artist => (ARTIST_COLUMN_MIN_WIDTH, ARTIST_COLUMN_NAT_WIDTH),
            Self::Album => (ALBUM_COLUMN_MIN_WIDTH, ALBUM_COLUMN_NAT_WIDTH),
        }
    }
}

pub(crate) fn track_table_header_text(
    col_key: &str,
    lang: am_core::ResolvedLanguage,
) -> &'static str {
    let zh = lang == am_core::ResolvedLanguage::ZhCn;
    match col_key {
        "hesper-col-song" => {
            if zh {
                "歌曲"
            } else {
                "Song"
            }
        }
        "hesper-col-artist" => {
            if zh {
                "艺人"
            } else {
                "Artist"
            }
        }
        "hesper-col-album" => {
            if zh {
                "专辑"
            } else {
                "Album"
            }
        }
        "hesper-col-time" => {
            if zh {
                "时长"
            } else {
                "Time"
            }
        }
        _ => "",
    }
}

#[derive(Clone)]
pub(in crate::window) struct RowHoverHold {
    pub menu_open: Rc<Cell<bool>>,
    pub pointer_inside: Rc<Cell<bool>>,
    pub motion: glib::WeakRef<gtk::EventControllerMotion>,
    pub sync: Rc<dyn Fn()>,
}

#[derive(Default)]
pub(in crate::window) struct TrackTableState {
    compact: Cell<bool>,
    album_columns: RefCell<Vec<glib::WeakRef<gtk::Widget>>>,
    favorites: RefCell<HashSet<String>>,
    favorite_stars: RefCell<HashMap<String, Vec<glib::WeakRef<gtk::Image>>>>,
    library_ids: RefCell<HashMap<String, Option<String>>>,
    song_column: OnceCell<gtk::SizeGroup>,
    artist_column: OnceCell<gtk::SizeGroup>,
    album_column: OnceCell<gtk::SizeGroup>,
    duration_column: OnceCell<gtk::SizeGroup>,
    menu_column: OnceCell<gtk::SizeGroup>,
    menu: OnceCell<TrackMenu>,
    artist_picker: OnceCell<gtk::Popover>,
}

impl TrackTableState {
    #[cfg(test)]
    pub(in crate::window) fn playlist_popover_valign(&self) -> Option<gtk::Align> {
        self.menu.get().map(|menu| menu.playlist_popover.valign())
    }
}

#[derive(Clone)]
pub(in crate::window) struct TrackMenuTarget {
    pub id: String,
    pub fallback_library_id: Option<String>,
    pub artist_action: Option<UiAction>,
    pub album_action: Option<UiAction>,
    pub playlist_remove: Option<(String, usize)>,
}

struct TrackMenu {
    popover: gtk::Popover,
    playlist_popover: gtk::Popover,
    stack: gtk::Stack,
    playlists: gtk::Box,
    cascading_playlists: gtk::Box,
    signed_in_actions: Vec<gtk::Button>,
    library_btn: gtk::Button,
    add_playlist_btn: gtk::Button,
    remove_from_playlist_btn: gtk::Button,
    remove_from_playlist_label: gtk::Label,
    pin_song_btn: gtk::Button,
    pin_song_label: gtk::Label,
    back_label: gtk::Label,
    play_next_label: gtk::Label,
    play_last_label: gtk::Label,
    add_playlist_label: gtk::Label,
    station_btn: gtk::Button,
    station_label: gtk::Label,
    favorite: gtk::Label,
    favorite_icon: gtk::Image,
    suggest_less_btn: gtk::Button,
    suggest_less_label: gtk::Label,
    library: gtk::Label,
    library_icon: gtk::Image,
    artist_btn: gtk::Button,
    artist_label: gtk::Label,
    album_btn: gtk::Button,
    album_label: gtk::Label,
    credits_label: gtk::Label,
    copy_btn: gtk::Button,
    copy_label: gtk::Label,
    target: RefCell<Option<TrackMenuTarget>>,
    anchor: glib::WeakRef<gtk::Widget>,
    active_hover_hold: RefCell<Option<RowHoverHold>>,
}

#[derive(Clone, Copy)]
enum TrackMenuEntry {
    RemoveFromPlaylist,
    PinSong,
    Next,
    Last,
    Playlist,
    Station,
    Favorite,
    SuggestLess,
    Library,
    GoToArtist,
    GoToAlbum,
    ViewCredits,
    Copy,
}

#[derive(Copy, Clone)]
pub(super) enum TrackTableLayout {
    Songs,
    SearchSongs,
    ArtistTopSongs,
    Album { number: usize, width: i32 },
    Compact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrackGridColumns {
    lead: i32,
    song: i32,
    artist: Option<i32>,
    album: Option<i32>,
    duration: Option<i32>,
    menu: i32,
}

impl TrackGridColumns {
    const fn catalog(include_artist: bool) -> Self {
        if include_artist {
            Self {
                lead: LEAD_COLUMN,
                song: SONG_COLUMN,
                artist: Some(ARTIST_COLUMN),
                album: Some(ALBUM_COLUMN),
                duration: Some(DURATION_COLUMN),
                menu: MENU_COLUMN,
            }
        } else {
            Self {
                lead: LEAD_COLUMN,
                song: SONG_COLUMN,
                artist: None,
                album: Some(ARTIST_COLUMN),
                duration: Some(ALBUM_COLUMN),
                menu: DURATION_COLUMN,
            }
        }
    }

    const fn for_layout(layout: TrackTableLayout) -> Self {
        match layout {
            TrackTableLayout::Songs | TrackTableLayout::SearchSongs => Self::catalog(true),
            TrackTableLayout::ArtistTopSongs => Self::catalog(false),
            TrackTableLayout::Album { .. } => Self {
                lead: LEAD_COLUMN,
                song: SONG_COLUMN,
                artist: None,
                album: None,
                duration: Some(DURATION_COLUMN),
                menu: MENU_COLUMN,
            },
            TrackTableLayout::Compact => Self {
                lead: LEAD_COLUMN,
                song: SONG_COLUMN,
                artist: None,
                album: None,
                duration: None,
                menu: MENU_COLUMN,
            },
        }
    }
}

pub(super) fn album_track_number(track: &TrackListItem, index: usize) -> usize {
    track
        .row_metadata
        .track_number
        .filter(|&number| number > 0)
        .map_or(index + 1, |number| number as usize)
}

pub(super) struct TrackTableRow<'a> {
    pub track_id: &'a str,
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    pub duration_ms: Option<u64>,
    pub artwork_url: Option<&'a str>,
    pub metadata: &'a TrackRowMetadata,
}

impl TrackTableRow<'_> {
    // A missing relationship can be resolved from the song ID by the backend.
    pub(super) fn open_album(&self) -> UiAction {
        if let Some(album_id) = self
            .metadata
            .album_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        {
            let item = SearchResultItem {
                id: album_id.to_owned(),
                kind: SearchResultKind::Album,
                title: self.album.to_owned(),
                subtitle: self.artist.to_owned(),
                artwork_url: self.artwork_url.map(str::to_owned),
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            };
            if album_id.starts_with("l.") {
                UiAction::OpenLibraryItem(item)
            } else {
                UiAction::OpenSearchResult(item)
            }
        } else {
            UiAction::OpenTrackRelated {
                track_id: self.track_id.to_owned(),
                kind: SearchResultKind::Album,
                title: self.album.to_owned(),
                artist: self.artist.to_owned(),
            }
        }
    }
}

impl<'a> From<&'a TrackListItem> for TrackTableRow<'a> {
    fn from(track: &'a TrackListItem) -> Self {
        Self {
            track_id: &track.track_id,
            title: &track.title,
            artist: &track.artist,
            album: &track.album,
            duration_ms: Some(track.duration_ms),
            artwork_url: track.artwork_url.as_deref(),
            metadata: &track.row_metadata,
        }
    }
}

impl HesperWindow {
    pub(super) fn set_track_columns_compact(&self, compact: bool) {
        let state = &self.imp().track_table_state;
        state.compact.set(compact);
        if compact {
            self.imp()
                .collection_header_content
                .add_css_class("hesper-collection-compact");
        } else {
            self.imp()
                .collection_header_content
                .remove_css_class("hesper-collection-compact");
        }
        self.imp().collection_play_all_btn.queue_resize();
        state.album_columns.borrow_mut().retain(|column| {
            let Some(column) = column.upgrade() else {
                return false;
            };
            column.set_visible(!compact);
            true
        });
    }

    pub(super) fn prune_track_table_widgets(&self) {
        let state = &self.imp().track_table_state;
        state
            .album_columns
            .borrow_mut()
            .retain(|column| column.upgrade().is_some());
        state.favorite_stars.borrow_mut().retain(|_, stars| {
            stars.retain(|star| star.upgrade().is_some());
            !stars.is_empty()
        });
    }

    pub fn set_track_row_favorites(&self, favorites: &[(String, bool)]) {
        for (track_id, favorite) in favorites {
            self.set_track_row_favorite(track_id, *favorite);
        }
    }

    pub fn set_track_row_favorite(&self, track_id: &str, favorite: bool) {
        let state = &self.imp().track_table_state;
        if favorite {
            state.favorites.borrow_mut().insert(track_id.to_owned());
        } else {
            state.favorites.borrow_mut().remove(track_id);
        }
        if let Some(stars) = state.favorite_stars.borrow().get(track_id) {
            for star in stars.iter().filter_map(glib::WeakRef::upgrade) {
                star.set_opacity(if favorite { 1.0 } else { 0.0 });
            }
        }
    }

    pub fn set_track_row_library_id(&self, track_id: &str, library_id: Option<&str>) {
        self.imp()
            .track_table_state
            .library_ids
            .borrow_mut()
            .insert(track_id.to_owned(), library_id.map(str::to_owned));
        self.sync_search_add(SearchResultKind::Song, track_id, library_id.is_some());
        if self.imp().lyrics_page.current_track_id().as_deref() == Some(track_id) {
            self.imp().lyrics_page.set_track_library_id(library_id);
        }
    }

    pub(super) fn track_row_library_id(&self, track_id: &str) -> Option<String> {
        self.imp()
            .track_table_state
            .library_ids
            .borrow()
            .get(track_id)
            .cloned()
            .unwrap_or_else(|| track_id.starts_with("i.").then(|| track_id.to_owned()))
    }

    pub fn clear_track_row_state(&self) {
        let state = &self.imp().track_table_state;
        state.favorites.borrow_mut().clear();
        state.library_ids.borrow_mut().clear();
        for star in state
            .favorite_stars
            .borrow()
            .values()
            .flatten()
            .filter_map(glib::WeakRef::upgrade)
        {
            star.set_opacity(0.0);
        }
    }

    pub(super) fn append_track_table_header(&self, list: &gtk::ListBox) {
        self.append_track_table_header_for_artist(list, true);
    }

    pub(super) fn append_artist_top_songs_header(&self, list: &gtk::ListBox) {
        self.append_track_table_header_for_artist(list, false);
    }

    pub(super) fn append_album_track_table_header(&self, list: &gtk::ListBox, number_width: i32) {
        let columns = TrackGridColumns::for_layout(TrackTableLayout::Album {
            number: 1,
            width: number_width,
        });
        let row = gtk::ListBoxRow::builder()
            .activatable(false)
            .selectable(false)
            .focusable(false)
            .build();
        row.add_css_class("hesper-track-table-header");
        let lang = am_core::active_language();
        let grid = track_table_grid();

        let lead_width = number_width.max(ALBUM_NUMBER_WIDTH);
        let lead_space = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        lead_space.set_width_request(lead_width);

        let heading = track_label(track_table_header_text("hesper-col-song", lang));
        heading.set_widget_name("hesper-col-song");
        heading.set_hexpand(true);
        heading.set_valign(gtk::Align::Center);

        let duration = gtk::Label::builder()
            .label(track_table_header_text("hesper-col-time", lang))
            .halign(gtk::Align::Fill)
            .xalign(1.0)
            .valign(gtk::Align::Center)
            .build();
        duration.set_widget_name("hesper-col-time");
        self.group_track_duration(&duration);

        let menu_gap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        self.group_track_menu(&menu_gap);

        grid.attach(&lead_space, columns.lead, 0, 1, 1);
        grid.attach(&heading, columns.song, 0, 1, 1);
        grid.attach(
            &duration,
            columns.duration.expect("album header has duration column"),
            0,
            1,
            1,
        );
        grid.attach(&menu_gap, columns.menu, 0, 1, 1);
        let star_gutter = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        star_gutter.set_width_request(STAR_GUTTER_WIDTH);
        let outer = wrap_track_table_with_gutter(&star_gutter, &grid);
        row.set_child(Some(&outer));
        list.append(&row);
    }

    fn append_track_table_header_for_artist(&self, list: &gtk::ListBox, include_artist: bool) {
        let columns = TrackGridColumns::catalog(include_artist);
        let row = gtk::ListBoxRow::builder()
            .activatable(false)
            .selectable(false)
            .focusable(false)
            .build();
        row.add_css_class("hesper-track-table-header");
        let lang = am_core::active_language();
        let grid = track_table_grid();

        // 星标 gutter 独立置于悬停框左侧，表格内前置占位严格等于封面缩略图宽，确保「歌曲」表头与曲目标题起始位垂直对齐。
        let lead_space = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        lead_space.set_width_request(SONG_LEAD_WIDTH);

        let heading = track_column_label(track_table_header_text("hesper-col-song", lang));
        heading.set_widget_name("hesper-col-song");
        let song_cell = self.track_column_cell(&heading, TrackColumnSpec::Song);

        let album_lbl = track_column_label(track_table_header_text("hesper-col-album", lang));
        album_lbl.set_widget_name("hesper-col-album");
        let album = self.track_column_cell(&album_lbl, TrackColumnSpec::Album);
        self.register_album_column(album.upcast_ref());

        let duration = gtk::Label::builder()
            .label(track_table_header_text("hesper-col-time", lang))
            .halign(gtk::Align::Fill)
            .xalign(1.0)
            .valign(gtk::Align::Center)
            .build();
        duration.set_widget_name("hesper-col-time");
        self.group_track_duration(&duration);

        let menu_gap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        self.group_track_menu(&menu_gap);

        grid.attach(&lead_space, columns.lead, 0, 1, 1);
        grid.attach(&song_cell, columns.song, 0, 1, 1);
        if let Some(artist_column) = columns.artist {
            let artist_lbl = track_column_label(track_table_header_text("hesper-col-artist", lang));
            artist_lbl.set_widget_name("hesper-col-artist");
            let artist = self.track_column_cell(&artist_lbl, TrackColumnSpec::Artist);
            grid.attach(&artist, artist_column, 0, 1, 1);
        }
        grid.attach(
            &album,
            columns.album.expect("catalog header has album column"),
            0,
            1,
            1,
        );
        grid.attach(
            &duration,
            columns
                .duration
                .expect("catalog header has duration column"),
            0,
            1,
            1,
        );
        grid.attach(&menu_gap, columns.menu, 0, 1, 1);
        let star_gutter = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        star_gutter.set_width_request(STAR_GUTTER_WIDTH);
        let outer = wrap_track_table_with_gutter(&star_gutter, &grid);
        row.set_child(Some(&outer));
        list.append(&row);
    }

    pub(super) fn build_track_table_row(
        &self,
        track: TrackTableRow<'_>,
        layout: TrackTableLayout,
        activate_action: UiAction,
    ) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::builder()
            .activatable(true)
            .selectable(false)
            .build();
        row.add_css_class("hesper-track-table-row");
        let columns = TrackGridColumns::for_layout(layout);
        let grid = track_table_grid();
        let compact = matches!(layout, TrackTableLayout::Compact);
        let (cover, hover_play, indicator) = self.build_track_table_lead(&track, layout);
        if compact {
            grid.add_css_class("hesper-artist-track-content");
        }
        let search = matches!(layout, TrackTableLayout::SearchSongs);
        if search {
            let play = self.search_play_button(&cover, track.track_id, activate_action.clone());
            grid.attach(&play, columns.lead, 0, 1, 1);
        } else {
            grid.attach(&cover, columns.lead, 0, 1, 1);
        }
        let motion = gtk::EventControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        let menu_open = Rc::new(Cell::new(false));
        let pointer_inside = Rc::new(Cell::new(false));
        let hidden_above: Rc<RefCell<Option<glib::WeakRef<gtk::Widget>>>> =
            Rc::new(RefCell::new(None));
        let sync_hover: Rc<dyn Fn()> = Rc::new({
            let hover_play = hover_play.clone();
            let indicator = indicator.clone();
            let menu_open = Rc::clone(&menu_open);
            let pointer_inside = Rc::clone(&pointer_inside);
            let hidden_above = Rc::clone(&hidden_above);
            let row_weak = row.downgrade();
            move || {
                let held = menu_open.get();
                let hovered = pointer_inside.get();
                let active = held || hovered;
                hover_play.set_visible(!indicator.get_visible() && active);
                if let Some(prev) = hidden_above
                    .borrow_mut()
                    .take()
                    .and_then(|weak| weak.upgrade())
                {
                    prev.remove_css_class("hesper-hide-bottom-divider");
                }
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
                    if active {
                        let above = if compact {
                            row.parent()
                                .and_then(|list| list.parent())
                                .and_then(|child| child.downcast::<gtk::FlowBoxChild>().ok())
                                .and_then(|fb_child| {
                                    let flowbox = fb_child
                                        .parent()
                                        .and_then(|p| p.downcast::<gtk::FlowBox>().ok())?;
                                    if let Some(my_bounds) = fb_child.compute_bounds(&flowbox)
                                        && my_bounds.y() > 0.5
                                    {
                                        let mut best: Option<(f32, gtk::Widget)> = None;
                                        let mut idx = 0;
                                        while let Some(cand) = flowbox.child_at_index(idx) {
                                            idx += 1;
                                            if !cand.get_visible() || cand == fb_child {
                                                continue;
                                            }
                                            if let Some(b) = cand.compute_bounds(&flowbox)
                                                && (b.x() - my_bounds.x()).abs() <= 2.0
                                                && b.y() < my_bounds.y() - 0.5
                                                && best.as_ref().is_none_or(|(y, _)| b.y() > *y)
                                            {
                                                best = Some((b.y(), cand.upcast::<gtk::Widget>()));
                                            }
                                        }
                                        if let Some((_, widget)) = best {
                                            return Some(widget);
                                        }
                                    }
                                    let cols = flowbox.max_children_per_line().max(1) as i32;
                                    let above_index = fb_child.index() - cols;
                                    if above_index >= 0 {
                                        flowbox
                                            .child_at_index(above_index)
                                            .map(|c| c.upcast::<gtk::Widget>())
                                    } else {
                                        None
                                    }
                                })
                        } else {
                            row.prev_sibling()
                        };
                        if let Some(above_widget) = above {
                            above_widget.add_css_class("hesper-hide-bottom-divider");
                            *hidden_above.borrow_mut() = Some(above_widget.downgrade());
                        }
                    }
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
        motion.connect_contains_pointer_notify({
            let pointer_inside = Rc::clone(&pointer_inside);
            let sync = Rc::clone(&sync_hover);
            move |controller| {
                pointer_inside.set(controller.contains_pointer());
                sync();
            }
        });
        row.connect_unmap({
            let pointer_inside = Rc::clone(&pointer_inside);
            let menu_open = Rc::clone(&menu_open);
            let sync = Rc::clone(&sync_hover);
            move |_| {
                pointer_inside.set(false);
                menu_open.set(false);
                sync();
            }
        });
        indicator.connect_visible_notify({
            let sync = Rc::clone(&sync_hover);
            move |_| sync()
        });
        let motion_weak = motion.downgrade();
        row.add_controller(motion);
        self.register_track_row_indicator(track.track_id, &indicator, true);

        let title = track_title_cell(track.title, track.metadata.explicit, None);
        if compact {
            let star = self.build_track_star(track.track_id);
            star.set_width_request(-1);
            title.append(&star);
            let labels = gtk::Box::new(gtk::Orientation::Vertical, 2);
            labels.set_hexpand(true);
            labels.set_valign(gtk::Align::Center);
            labels.append(&title);
            let subtitle = [Some(track.album), track.metadata.release_year.as_deref()]
                .into_iter()
                .flatten()
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            if !subtitle.is_empty() {
                let subtitle_label = track_label(&subtitle);
                subtitle_label.add_css_class("hesper-artist-track-subtitle");
                labels.append(&subtitle_label);
            }
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            cell.set_hexpand(true);
            cell.set_valign(gtk::Align::Center);
            cell.set_layout_manager(Some(TrackColumnLayout::new(36, 100)));
            cell.append(&labels);
            grid.attach(&cell, columns.song, 0, 1, 1);
        } else if matches!(
            layout,
            TrackTableLayout::Songs
                | TrackTableLayout::SearchSongs
                | TrackTableLayout::ArtistTopSongs
        ) {
            title.set_valign(gtk::Align::Center);
            let cell = self.track_column_cell(&title, TrackColumnSpec::Song);
            grid.attach(&cell, columns.song, 0, 1, 1);
        } else {
            title.set_hexpand(true);
            title.set_valign(gtk::Align::Center);
            grid.attach(&title, columns.song, 0, 1, 1);
        }

        if let Some(artist_column) = columns.artist {
            let artist = if search {
                self.track_column_cell(&track_column_label(track.artist), TrackColumnSpec::Artist)
            } else {
                self.build_track_column(&track, SearchResultKind::Artist)
            };
            grid.attach(&artist, artist_column, 0, 1, 1);
        }
        if let Some(album_column) = columns.album {
            let album = if search {
                self.track_column_cell(&track_column_label(track.album), TrackColumnSpec::Album)
            } else {
                self.build_track_column(&track, SearchResultKind::Album)
            };
            self.register_album_column(album.upcast_ref());
            grid.attach(&album, album_column, 0, 1, 1);
        }

        if let Some(duration_column) = columns.duration {
            let duration = gtk::Label::builder()
                .halign(gtk::Align::Fill)
                .xalign(1.0)
                .valign(gtk::Align::Center)
                .build();
            if let Some(duration_ms) = track.duration_ms {
                duration.set_label(&format_duration_ms(duration_ms));
            }
            self.group_track_duration(&duration);
            duration.add_css_class("hesper-track-duration");
            grid.attach(&duration, duration_column, 0, 1, 1);
        }
        let hover_hold = RowHoverHold {
            menu_open: Rc::clone(&menu_open),
            pointer_inside: Rc::clone(&pointer_inside),
            motion: motion_weak,
            sync: Rc::clone(&sync_hover),
        };
        let mut target = self.track_menu_target(&track);
        if let UiAction::PlayCollectionTrack {
            collection_id,
            track_index,
        } = &activate_action
            && self.imp().current_collection_is_playlist.get()
            && self.imp().current_collection_id.borrow().as_deref() == Some(collection_id)
            && self.imp().current_collection_can_edit.get() == Some(true)
            && !self.imp().current_collection_is_favorite_songs.get()
        {
            target.playlist_remove = Some((collection_id.clone(), *track_index));
        }
        if matches!(layout, TrackTableLayout::Album { .. }) {
            // 专辑详情页内的曲目行不再展示冗余的“前往专辑”
            target.album_action = None;
        }
        if matches!(
            layout,
            TrackTableLayout::Compact | TrackTableLayout::ArtistTopSongs
        ) {
            let current_id = self.imp().current_artist_id.borrow();
            let current_catalog_id = self.imp().current_artist_catalog_id.borrow();
            let points_to_current_artist = track.metadata.artists.first().is_none_or(|first| {
                current_id.as_deref() == Some(first.id.as_str())
                    || current_catalog_id.as_deref() == Some(first.id.as_str())
            });
            if track.metadata.artists.len() <= 1 || points_to_current_artist {
                // 艺人详情页 / 艺人歌曲排行内指向当前艺人的曲目行不再展示冗余的“前往艺人”
                target.artist_action = None;
            }
        }
        let menu = self.build_track_menu(target.clone(), Some(hover_hold.clone()));
        grid.attach(&menu, columns.menu, 0, 1, 1);
        if compact {
            row.set_child(Some(&grid));
        } else {
            let star_gutter = self.build_track_star_gutter(track.track_id);
            let outer = wrap_track_table_with_gutter(&star_gutter, &grid);
            row.set_child(Some(&outer));
        }
        self.register_track_row_widget(track.track_id, row.upcast_ref());
        let row_weak = row.downgrade();
        self.attach_right_click_menu(&row, move |win, rect| {
            let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
            win.open_track_menu_at_with_hold(
                anchor.as_ref(),
                rect,
                &target,
                Some(hover_hold.clone()),
            );
        });
        let tx = self.imp().action_tx.clone();
        let win_weak = self.downgrade();
        let clicked_track_id = track.track_id.to_owned();
        let (name, activate_action) = if search {
            ("open-album", track.open_album())
        } else {
            ("play", activate_action)
        };
        let activate = gio::SimpleAction::new(name, None);
        activate.connect_activate(move |_, _| {
            if !search && let Some(win) = win_weak.upgrade() {
                win.mark_track_loading(&clicked_track_id);
            }
            let _ = tx.try_send(activate_action.clone());
        });
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&activate);
        row.insert_action_group("track", Some(&actions));
        row.set_action_name(Some(&format!("track.{name}")));
        row
    }

    pub(super) fn append_library_track_rows(
        &self,
        list: &gtk::ListBox,
        items: &[SearchResultItem],
    ) {
        if list.first_child().is_none() {
            self.append_track_table_header(list);
        }
        let default_metadata = TrackRowMetadata::default();
        for item in items {
            list.append(
                &self.build_track_table_row(
                    TrackTableRow {
                        track_id: &item.id,
                        title: &item.title,
                        artist: &item.subtitle,
                        album: item.track_row.as_ref().map_or("", |row| row.album.as_str()),
                        duration_ms: item.duration_ms,
                        artwork_url: item.artwork_url.as_deref(),
                        metadata: item
                            .track_row
                            .as_ref()
                            .map_or(&default_metadata, |row| &row.row_metadata),
                    },
                    TrackTableLayout::Songs,
                    UiAction::OpenLibraryItem(item.clone()),
                ),
            );
        }
    }

    pub(super) fn build_compact_track(
        &self,
        track: &TrackListItem,
        action: UiAction,
    ) -> gtk::ListBox {
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("hesper-track-table");
        list.append(&self.build_track_table_row(track.into(), TrackTableLayout::Compact, action));
        list
    }

    fn register_album_column(&self, column: &gtk::Widget) {
        let state = &self.imp().track_table_state;
        column.add_css_class("hesper-track-album-column");
        column.set_visible(!state.compact.get());
        state.album_columns.borrow_mut().push(column.downgrade());
    }

    fn build_track_star_gutter(&self, track_id: &str) -> gtk::Box {
        let gutter = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        gutter.set_width_request(STAR_GUTTER_WIDTH);
        gutter.set_halign(gtk::Align::Start);
        gutter.set_valign(gtk::Align::Center);
        let star = self.build_track_star(track_id);
        star.set_halign(gtk::Align::Start);
        gutter.append(&star);
        gutter
    }

    pub(super) fn build_track_star_lead(
        &self,
        track_id: &str,
        cover: &impl IsA<gtk::Widget>,
    ) -> gtk::Box {
        let lead = gtk::Box::new(gtk::Orientation::Horizontal, LEAD_GAP);
        lead.set_valign(gtk::Align::Center);
        lead.append(&self.build_track_star(track_id));
        lead.append(cover);
        lead
    }

    fn build_track_star(&self, track_id: &str) -> gtk::Image {
        let star = gtk::Image::from_icon_name("starred-symbolic");
        star.set_pixel_size(12);
        star.set_width_request(STAR_WIDTH);
        star.set_can_target(false);
        star.set_valign(gtk::Align::Center);
        star.add_css_class("hesper-track-star");
        let state = &self.imp().track_table_state;
        star.set_opacity(if state.favorites.borrow().contains(track_id) {
            1.0
        } else {
            0.0
        });
        state
            .favorite_stars
            .borrow_mut()
            .entry(track_id.to_owned())
            .or_default()
            .push(star.downgrade());
        star
    }

    fn build_track_table_lead(
        &self,
        track: &TrackTableRow<'_>,
        layout: TrackTableLayout,
    ) -> (gtk::Overlay, gtk::Image, HesperEqIndicator) {
        let overlay = gtk::Overlay::builder().valign(gtk::Align::Center).build();
        let hover = overlay_image(PLAY_ICON);
        let indicator = HesperEqIndicator::new();
        indicator.set_icon_name(Some(TRACK_PLAYING_ICON));
        indicator.set_visible(false);
        match layout {
            TrackTableLayout::Album { number, width } => {
                let slot_width = width.max(ALBUM_NUMBER_WIDTH);
                let number = gtk::Label::builder()
                    .label(number.to_string())
                    .xalign(0.0)
                    .halign(gtk::Align::Start)
                    .valign(gtk::Align::Center)
                    .width_request(slot_width)
                    .build();
                number.add_css_class("hesper-track-number");
                hover.set_pixel_size(ALBUM_PLAY_ICON_PX);
                hover.set_halign(gtk::Align::Start);
                hover.set_valign(gtk::Align::Center);
                indicator.set_halign(gtk::Align::Start);
                indicator.set_valign(gtk::Align::Center);
                indicator.add_css_class("hesper-track-number-indicator");
                hover.add_css_class("hesper-track-number-indicator");
                let number_weak = number.downgrade();
                let hover_weak = hover.downgrade();
                indicator.connect_visible_notify(move |indicator| {
                    if let (Some(number), Some(hover)) =
                        (number_weak.upgrade(), hover_weak.upgrade())
                    {
                        number.set_opacity(if indicator.get_visible() || hover.get_visible() {
                            0.0
                        } else {
                            1.0
                        });
                    }
                });
                let number_weak = number.downgrade();
                let indicator_weak = indicator.downgrade();
                hover.connect_visible_notify(move |hover| {
                    if let (Some(number), Some(indicator)) =
                        (number_weak.upgrade(), indicator_weak.upgrade())
                    {
                        number.set_opacity(if indicator.get_visible() || hover.get_visible() {
                            0.0
                        } else {
                            1.0
                        });
                    }
                });
                overlay.set_child(Some(&number));
            }
            TrackTableLayout::Songs
            | TrackTableLayout::SearchSongs
            | TrackTableLayout::ArtistTopSongs => {
                let cover = self.create_bound_thumb(
                    track.artwork_url,
                    PLAYLIST_COVER_WIDTH,
                    "hesper-drawer-thumb",
                );
                overlay.set_child(Some(&cover));
                hover.add_css_class("hesper-track-row-playback");
                indicator.add_css_class("hesper-track-row-playback");
            }
            TrackTableLayout::Compact => {
                let cover = self.create_bound_thumb(
                    track.artwork_url,
                    COMPACT_COVER_WIDTH,
                    "hesper-drawer-thumb",
                );
                overlay.set_child(Some(&cover));
                hover.add_css_class("hesper-track-row-playback");
                indicator.add_css_class("hesper-track-row-playback");
            }
        }
        overlay.add_overlay(&hover);
        overlay.add_overlay(&indicator);
        (overlay, hover, indicator)
    }

    fn build_track_column(&self, track: &TrackTableRow<'_>, kind: SearchResultKind) -> gtk::Box {
        let artists = &track.metadata.artists;
        let (title, id) = if kind == SearchResultKind::Artist {
            (track.artist, None)
        } else {
            (track.album, track.metadata.album_id.as_deref())
        };
        let spec = if kind == SearchResultKind::Artist {
            TrackColumnSpec::Artist
        } else {
            TrackColumnSpec::Album
        };
        let label = track_column_label(title);
        if title.trim().is_empty() && (kind != SearchResultKind::Artist || artists.is_empty()) {
            return self.track_column_cell(&label, spec);
        }
        let button = gtk::Button::builder()
            .child(&label)
            .halign(gtk::Align::Fill)
            .focus_on_click(false)
            .css_classes(["flat", "hesper-track-column-link"])
            .tooltip_text(title)
            .build();
        if kind == SearchResultKind::Artist && artists.len() > 1 {
            let weak = self.downgrade();
            let artists = artists.clone();
            button.connect_clicked(move |button| {
                if let Some(win) = weak.upgrade() {
                    win.open_track_artist_picker(button, &artists);
                }
            });
            return self.track_column_cell(&button, spec);
        }
        let action = if kind == SearchResultKind::Artist
            && let [artist] = artists.as_slice()
        {
            artist.open(title)
        } else if let Some(id) = id {
            let item = SearchResultItem {
                id: id.to_owned(),
                kind,
                title: title.to_owned(),
                subtitle: String::new(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            };
            if id.starts_with("r.") || id.starts_with("l.") {
                UiAction::OpenLibraryItem(item)
            } else {
                UiAction::OpenSearchResult(item)
            }
        } else {
            UiAction::OpenTrackRelated {
                track_id: track.track_id.to_owned(),
                kind,
                title: title.to_owned(),
                artist: track.artist.to_owned(),
            }
        };
        let tx = self.imp().action_tx.clone();
        button.connect_clicked(move |_| {
            let _ = tx.try_send(action.clone());
        });
        self.track_column_cell(&button, spec)
    }

    fn open_track_artist_picker(&self, button: &gtk::Button, artists: &[ArtistLink]) {
        let imp = self.imp();
        let Some(bounds) = button.compute_bounds(&*imp.track_menu_overlay) else {
            return;
        };
        let picker = imp.track_table_state.artist_picker.get_or_init(|| {
            let popover = gtk::Popover::new();
            popover.set_has_arrow(false);
            popover.set_position(gtk::PositionType::Bottom);
            popover.add_css_class("hesper-context-menu");
            imp.track_menu_overlay.add_overlay(&popover);
            popover
        });
        let choices = gtk::Box::new(gtk::Orientation::Vertical, 0);
        choices.add_css_class("hesper-context-menu");
        for artist in artists {
            let label = track_menu_label(artist.label(&artist.id));
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(30);
            let choice = track_menu_button(&label);
            let action = artist.open(&artist.id);
            let weak = picker.downgrade();
            let tx = imp.action_tx.clone();
            choice.connect_clicked(move |_| {
                if let Some(picker) = weak.upgrade() {
                    picker.popdown();
                }
                let _ = tx.try_send(action.clone());
            });
            choices.append(&choice);
        }
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(260)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .child(&choices)
            .build();
        picker.set_child(Some(&scroll));
        picker.set_pointing_to(Some(&gdk::Rectangle::new(
            bounds.x().round() as i32,
            bounds.y().round() as i32,
            bounds.width().round() as i32,
            bounds.height().round() as i32,
        )));
        picker.popup();
    }

    fn track_column_cell(&self, child: &impl IsA<gtk::Widget>, spec: TrackColumnSpec) -> gtk::Box {
        let (min_w, nat_w) = spec.widths();
        let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        cell.set_layout_manager(Some(TrackColumnLayout::new(min_w, nat_w)));
        cell.set_valign(gtk::Align::Center);
        cell.set_hexpand(true);
        if !matches!(spec, TrackColumnSpec::Song) {
            cell.add_css_class("hesper-track-metadata-column");
        }
        child.set_hexpand(true);
        cell.append(child);
        let state = &self.imp().track_table_state;
        let group = match spec {
            TrackColumnSpec::Song => &state.song_column,
            TrackColumnSpec::Artist => &state.artist_column,
            TrackColumnSpec::Album => &state.album_column,
        };
        group
            .get_or_init(|| gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal))
            .add_widget(&cell);
        cell
    }

    fn group_track_duration(&self, widget: &impl IsA<gtk::Widget>) {
        widget.set_width_request(DURATION_WIDTH);
        self.imp()
            .track_table_state
            .duration_column
            .get_or_init(|| gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal))
            .add_widget(widget);
    }

    fn group_track_menu(&self, widget: &impl IsA<gtk::Widget>) {
        widget.set_width_request(MENU_WIDTH);
        self.imp()
            .track_table_state
            .menu_column
            .get_or_init(|| gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal))
            .add_widget(widget);
    }

    pub(super) fn album_number_width(&self, max_number: usize) -> i32 {
        let layout = self
            .imp()
            .collection_tracks_list
            .create_pango_layout(Some(&max_number.to_string()));
        let attrs = gtk::pango::AttrList::new();
        attrs.insert(gtk::pango::AttrFontFeatures::new("tnum"));
        layout.set_attributes(Some(&attrs));
        layout.pixel_size().0.max(ALBUM_NUMBER_WIDTH)
    }

    pub(super) fn track_menu_target(&self, track: &TrackTableRow<'_>) -> TrackMenuTarget {
        let artist_action = if let Some(first) = track.metadata.artists.first() {
            Some(first.open(track.artist))
        } else if !track.artist.trim().is_empty() {
            Some(UiAction::OpenTrackRelated {
                track_id: track.track_id.to_owned(),
                kind: SearchResultKind::Artist,
                title: track.artist.to_owned(),
                artist: track.artist.to_owned(),
            })
        } else {
            None
        };
        let album_action = (track.metadata.album_id.is_some() || !track.album.trim().is_empty())
            .then(|| track.open_album());
        TrackMenuTarget {
            id: track.track_id.to_owned(),
            fallback_library_id: track.metadata.library_id.clone().or_else(|| {
                track
                    .track_id
                    .starts_with("i.")
                    .then(|| track.track_id.to_owned())
            }),
            artist_action,
            album_action,
            playlist_remove: None,
        }
    }

    pub(super) fn open_track_menu_at(
        &self,
        anchor: Option<&gtk::Widget>,
        rect: gdk::Rectangle,
        target: &TrackMenuTarget,
    ) {
        self.open_track_menu_at_with_hold(anchor, rect, target, None);
    }

    pub(super) fn open_track_menu_at_with_hold(
        &self,
        anchor: Option<&gtk::Widget>,
        rect: gdk::Rectangle,
        target: &TrackMenuTarget,
        hover_hold: Option<RowHoverHold>,
    ) {
        let menu = self
            .imp()
            .track_table_state
            .menu
            .get_or_init(|| TrackMenu::new(self));
        menu.open_at(self, anchor, rect, target, hover_hold);
    }

    pub(super) fn build_track_menu(
        &self,
        target: TrackMenuTarget,
        hover_hold: Option<RowHoverHold>,
    ) -> gtk::Button {
        let button = gtk::Button::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(am_core::tr("More track actions"))
            .valign(gtk::Align::Center)
            .focus_on_click(false)
            .build();
        self.group_track_menu(&button);
        button.add_css_class("flat");
        button.add_css_class("hesper-track-menu");
        let win = self.downgrade();
        button.connect_clicked(move |button| {
            if let Some(win) = win.upgrade() {
                let menu = win
                    .imp()
                    .track_table_state
                    .menu
                    .get_or_init(|| TrackMenu::new(&win));
                menu.open(&win, button, &target, hover_hold.clone());
            }
        });
        let win = self.downgrade();
        button.connect_unmap(move |button| {
            if let Some(win) = win.upgrade()
                && let Some(menu) = win.imp().track_table_state.menu.get()
                && menu.anchor.upgrade().as_ref() == Some(button.upcast_ref::<gtk::Widget>())
            {
                menu.popover.popdown();
                menu.anchor.set(None);
            }
        });
        button
    }

    pub(super) fn refresh_track_menu_playlists(&self) {
        if let Some(menu) = self.imp().track_table_state.menu.get() {
            menu.set_playlists(self);
        }
    }

    #[cfg(test)]
    pub(super) fn is_track_menu_initialized(&self) -> bool {
        self.imp().track_table_state.menu.get().is_some()
    }

    #[cfg(test)]
    pub(super) fn track_menu_popover(&self) -> gtk::Popover {
        self.imp()
            .track_table_state
            .menu
            .get_or_init(|| TrackMenu::new(self))
            .popover
            .clone()
    }

    #[cfg(test)]
    pub(super) fn track_menu_cascade_playlists(&self) -> gtk::Box {
        let menu = self
            .imp()
            .track_table_state
            .menu
            .get_or_init(|| TrackMenu::new(self));
        menu.set_playlists(self);
        menu.cascading_playlists.clone()
    }

    #[cfg(test)]
    pub(super) fn track_artist_picker(&self) -> Option<&gtk::Popover> {
        self.imp().track_table_state.artist_picker.get()
    }
}

impl TrackMenu {
    fn new(win: &HesperWindow) -> Self {
        let popover = gtk::Popover::new();
        popover.set_has_arrow(false);
        popover.set_position(gtk::PositionType::Bottom);
        popover.add_css_class("hesper-context-menu");
        let stack = gtk::Stack::builder()
            .hhomogeneous(false)
            .vhomogeneous(false)
            .build();
        let actions = gtk::Box::new(gtk::Orientation::Vertical, 0);
        actions.add_css_class("hesper-context-menu");
        let playlist_popover = gtk::Popover::new();
        playlist_popover.set_has_arrow(false);
        playlist_popover.set_position(gtk::PositionType::Right);
        playlist_popover.set_valign(gtk::Align::Start);
        playlist_popover.add_css_class("hesper-context-menu");
        let dismiss_submenu_on_hover = {
            let picker_weak = playlist_popover.downgrade();
            move |button: &gtk::Button| {
                let picker_weak = picker_weak.clone();
                let motion = gtk::EventControllerMotion::new();
                motion.connect_enter(move |_, _, _| {
                    if let Some(picker) = picker_weak.upgrade()
                        && picker.is_visible()
                    {
                        picker.popdown();
                    }
                });
                button.add_controller(motion);
            }
        };
        let remove_from_playlist_label =
            context_menu::context_menu_label(am_core::tr("Remove from Playlist"));
        let remove_icon = context_menu::context_menu_icon("list-remove-symbolic");
        let remove_from_playlist_btn =
            context_menu::context_menu_action_button(&remove_from_playlist_label, &remove_icon);
        remove_from_playlist_btn.set_visible(false);
        dismiss_submenu_on_hover(&remove_from_playlist_btn);
        remove_from_playlist_btn.connect_clicked({
            let weak = win.downgrade();
            move |_| {
                if let Some(win) = weak.upgrade()
                    && let Some(menu) = win.imp().track_table_state.menu.get()
                {
                    menu.activate(&win, TrackMenuEntry::RemoveFromPlaylist);
                }
            }
        });
        actions.append(&remove_from_playlist_btn);
        let pin_song_label = context_menu::context_menu_label(am_core::tr("Pin Song"));
        let pin_song_icon = context_menu::context_menu_icon("view-pin-symbolic");
        let pin_song_btn =
            context_menu::context_menu_action_button(&pin_song_label, &pin_song_icon);
        pin_song_btn.set_visible(false);
        dismiss_submenu_on_hover(&pin_song_btn);
        pin_song_btn.connect_clicked({
            let weak = win.downgrade();
            move |_| {
                if let Some(win) = weak.upgrade()
                    && let Some(menu) = win.imp().track_table_state.menu.get()
                {
                    menu.activate(&win, TrackMenuEntry::PinSong);
                }
            }
        });
        actions.append(&pin_song_btn);
        let play_next_label = context_menu::context_menu_label(am_core::tr("Play Next"));
        let play_last_label = context_menu::context_menu_label(am_core::tr("Play Last"));
        let add_playlist_label = context_menu::context_menu_label(am_core::tr("Add to Playlist"));
        let station_label = context_menu::context_menu_label(am_core::tr("Create Station"));
        let favorite = context_menu::context_menu_label(am_core::tr("Favorite"));
        let favorite_icon = context_menu::context_menu_icon("hesper-artist-star-outline-symbolic");
        let suggest_less_label = context_menu::context_menu_label(am_core::tr("Suggest Less"));
        let library = context_menu::context_menu_label(am_core::tr("Add to Library"));
        let library_icon = context_menu::context_menu_icon("list-add-symbolic");
        let artist_label = context_menu::context_menu_label(am_core::tr("Go to Artist"));
        let album_label = context_menu::context_menu_label(am_core::tr("Go to Album"));
        let credits_label = context_menu::context_menu_label(am_core::tr("View Credits"));
        let copy_label = context_menu::context_menu_label(am_core::tr("Copy Link"));
        let mut signed_in_actions = Vec::new();
        let mut library_btn = None;
        let mut station_btn = None;
        let mut suggest_less_btn = None;
        let mut add_playlist_btn = None;
        let mut artist_btn = None;
        let mut album_btn = None;
        let mut copy_btn = None;
        // 严格对齐 Apple Music 官网曲目菜单顺序（零分割线）：
        // [从播放列表移除] → [置顶歌曲] → 添加到/从资料库删除 → 添加到歌单 → 插播 → 最后播放 → 创建电台 → 个人收藏/取消收藏 → [减少推荐] → [前往艺人] → [前往专辑] → 查看制作人员 → [拷贝链接]
        for (entry, label, icon) in [
            (
                TrackMenuEntry::Library,
                library.clone(),
                library_icon.clone(),
            ),
            (
                TrackMenuEntry::Playlist,
                add_playlist_label.clone(),
                context_menu::context_menu_icon("go-next-symbolic"),
            ),
            (
                TrackMenuEntry::Next,
                play_next_label.clone(),
                context_menu::context_menu_icon("hesper-play-next-symbolic"),
            ),
            (
                TrackMenuEntry::Last,
                play_last_label.clone(),
                context_menu::context_menu_icon("hesper-play-last-symbolic"),
            ),
            (
                TrackMenuEntry::Station,
                station_label.clone(),
                context_menu::context_menu_icon("hesper-station-symbolic"),
            ),
            (
                TrackMenuEntry::Favorite,
                favorite.clone(),
                favorite_icon.clone(),
            ),
            (
                TrackMenuEntry::SuggestLess,
                suggest_less_label.clone(),
                context_menu::context_menu_icon("hesper-suggest-less-symbolic"),
            ),
            (
                TrackMenuEntry::GoToArtist,
                artist_label.clone(),
                context_menu::context_menu_icon("audio-input-microphone-symbolic"),
            ),
            (
                TrackMenuEntry::GoToAlbum,
                album_label.clone(),
                context_menu::context_menu_icon("media-optical-symbolic"),
            ),
            (
                TrackMenuEntry::ViewCredits,
                credits_label.clone(),
                context_menu::context_menu_icon("hesper-credits-symbolic"),
            ),
            (
                TrackMenuEntry::Copy,
                copy_label.clone(),
                context_menu::context_menu_icon("hesper-link-symbolic"),
            ),
        ] {
            let button = context_menu::context_menu_action_button(&label, &icon);
            let weak = win.downgrade();
            button.connect_clicked(move |_| {
                if let Some(win) = weak.upgrade()
                    && let Some(menu) = win.imp().track_table_state.menu.get()
                {
                    menu.activate(&win, entry);
                }
            });
            match entry {
                TrackMenuEntry::Library => library_btn = Some(button.clone()),
                TrackMenuEntry::Playlist
                | TrackMenuEntry::Next
                | TrackMenuEntry::Last
                | TrackMenuEntry::Favorite => signed_in_actions.push(button.clone()),
                _ => {}
            }
            if matches!(entry, TrackMenuEntry::Station) {
                station_btn = Some(button.clone());
                dismiss_submenu_on_hover(&button);
            } else if matches!(entry, TrackMenuEntry::SuggestLess) {
                suggest_less_btn = Some(button.clone());
                dismiss_submenu_on_hover(&button);
            } else if matches!(entry, TrackMenuEntry::Playlist) {
                add_playlist_btn = Some(button.clone());
                let weak = win.downgrade();
                let motion = gtk::EventControllerMotion::new();
                motion.connect_enter(move |_, _, _| {
                    if let Some(win) = weak.upgrade()
                        && let Some(menu) = win.imp().track_table_state.menu.get()
                    {
                        context_menu::show_playlist_picker(
                            &win,
                            &menu.popover,
                            &menu.playlist_popover,
                            &menu.stack,
                            &menu.add_playlist_btn,
                        );
                    }
                });
                button.add_controller(motion);
            } else if matches!(entry, TrackMenuEntry::GoToArtist) {
                artist_btn = Some(button.clone());
                dismiss_submenu_on_hover(&button);
            } else if matches!(entry, TrackMenuEntry::GoToAlbum) {
                album_btn = Some(button.clone());
                dismiss_submenu_on_hover(&button);
            } else if matches!(entry, TrackMenuEntry::Copy) {
                copy_btn = Some(button.clone());
                dismiss_submenu_on_hover(&button);
            } else {
                dismiss_submenu_on_hover(&button);
            }
            actions.append(&button);
        }
        stack.add_named(&actions, Some("actions"));
        let picker = gtk::Box::new(gtk::Orientation::Vertical, 0);
        picker.add_css_class("hesper-context-menu");
        let back_label = context_menu::context_menu_label(am_core::tr("‹  Track Actions"));
        let back = context_menu::context_menu_plain_button(&back_label);
        back.connect_clicked({
            let weak = stack.downgrade();
            move |_| {
                if let Some(stack) = weak.upgrade() {
                    stack.set_visible_child_name("actions");
                }
            }
        });
        picker.append(&back);
        let playlists = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(260)
            .propagate_natural_height(true)
            .child(&playlists)
            .build();
        picker.append(&scroll);
        stack.add_named(&picker, Some("playlists"));
        let cascading_playlists = gtk::Box::new(gtk::Orientation::Vertical, 0);
        cascading_playlists.add_css_class("hesper-context-menu");
        let cascade_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(260)
            .propagate_natural_height(true)
            .child(&cascading_playlists)
            .build();
        playlist_popover.set_child(Some(&cascade_scroll));
        let menu_overlay = gtk::Overlay::new();
        menu_overlay.set_child(Some(&stack));
        menu_overlay.add_overlay(&playlist_popover);
        popover.set_child(Some(&menu_overlay));
        let cascade_weak = playlist_popover.downgrade();
        popover.connect_closed(move |_| {
            if let Some(popover) = cascade_weak.upgrade() {
                popover.popdown();
            }
        });
        let win_weak = win.downgrade();
        popover.connect_closed(move |_| {
            if let Some(win) = win_weak.upgrade()
                && let Some(menu) = win.imp().track_table_state.menu.get()
                && let Some(hold) = menu.active_hover_hold.borrow_mut().take()
            {
                hold.menu_open.set(false);
                hold.pointer_inside.set(
                    hold.motion
                        .upgrade()
                        .is_some_and(|controller| controller.contains_pointer()),
                );
                (hold.sync)();
            }
        });
        // The popup has one stable parent, outside every track row and size group.
        win.imp().track_menu_overlay.add_overlay(&popover);
        let menu = Self {
            popover,
            playlist_popover,
            stack,
            playlists,
            cascading_playlists,
            signed_in_actions,
            library_btn: library_btn.expect("library button"),
            add_playlist_btn: add_playlist_btn.expect("add playlist button"),
            remove_from_playlist_btn,
            remove_from_playlist_label,
            pin_song_btn,
            pin_song_label,
            back_label,
            play_next_label,
            play_last_label,
            add_playlist_label,
            station_btn: station_btn.expect("station button"),
            station_label,
            favorite,
            favorite_icon,
            suggest_less_btn: suggest_less_btn.expect("suggest less button"),
            suggest_less_label,
            library,
            library_icon,
            artist_btn: artist_btn.expect("go to artist button"),
            artist_label,
            album_btn: album_btn.expect("go to album button"),
            album_label,
            credits_label,
            copy_btn: copy_btn.expect("copy button"),
            copy_label,
            target: Default::default(),
            anchor: Default::default(),
            active_hover_hold: RefCell::new(None),
        };
        menu.set_playlists(win);
        menu
    }

    fn open(
        &self,
        win: &HesperWindow,
        button: &gtk::Button,
        target: &TrackMenuTarget,
        hover_hold: Option<RowHoverHold>,
    ) {
        let Some(bounds) = button.compute_bounds(&*win.imp().track_menu_overlay) else {
            return;
        };
        let rect = gdk::Rectangle::new(
            bounds.x().round() as i32,
            bounds.y().round() as i32,
            bounds.width().round() as i32,
            bounds.height().round() as i32,
        );
        self.open_at(win, Some(button.upcast_ref()), rect, target, hover_hold);
    }

    fn open_at(
        &self,
        win: &HesperWindow,
        anchor: Option<&gtk::Widget>,
        rect: gdk::Rectangle,
        target: &TrackMenuTarget,
        hover_hold: Option<RowHoverHold>,
    ) {
        if let Some(prev) = self.active_hover_hold.borrow_mut().take() {
            prev.menu_open.set(false);
            prev.pointer_inside.set(
                prev.motion
                    .upgrade()
                    .is_some_and(|controller| controller.contains_pointer()),
            );
            (prev.sync)();
        }
        if let Some(hold) = hover_hold {
            hold.menu_open.set(true);
            (hold.sync)();
            *self.active_hover_hold.borrow_mut() = Some(hold);
        }
        let state = &win.imp().track_table_state;
        let favorite = state.favorites.borrow().contains(&target.id);
        let library_id = target.library_id(state);
        let in_library = library_id.is_some();
        let public_catalog_id = target.public_catalog_id(state);
        let is_library_only_without_catalog =
            target.id.starts_with("i.") && public_catalog_id.is_none();
        let is_library_songs_page =
            matches!(*win.imp().current_page.borrow(), SidebarPage::LibrarySongs);
        let guest = win.search_guest();
        for button in &self.signed_in_actions {
            button.set_visible(!guest);
        }
        // Search may know the track is saved before its opaque library id is resolved.
        self.library_btn.set_visible(
            !guest && (in_library || !win.search_saved(SearchResultKind::Song, &target.id)),
        );
        self.play_next_label.set_label(am_core::tr("Play Next"));
        self.play_last_label.set_label(am_core::tr("Play Last"));
        self.add_playlist_label
            .set_label(am_core::tr("Add to Playlist"));
        self.station_label.set_label(am_core::tr("Create Station"));
        self.station_btn
            .set_visible(!guest && !is_library_only_without_catalog);
        self.favorite.set_label(if favorite {
            am_core::tr("Undo Favorite")
        } else {
            am_core::tr("Favorite")
        });
        self.favorite_icon.set_icon_name(Some(if favorite {
            "starred-symbolic"
        } else {
            "hesper-artist-star-outline-symbolic"
        }));
        self.suggest_less_label
            .set_label(am_core::tr("Suggest Less"));
        // 资料库-歌曲页（/library/songs）严格保留官网 8 项（置顶、删除、添加到歌单、插播、最后播放、创建电台、收藏/取消收藏、查看制作人员）；
        // 搜索结果行本身已打开专辑，菜单不另列前往艺人或专辑。
        self.suggest_less_btn
            .set_visible(!guest && !favorite && (!in_library || !is_library_songs_page));
        self.library.set_label(if in_library {
            am_core::tr("Remove from Library")
        } else {
            am_core::tr("Add to Library")
        });
        self.library_icon.set_icon_name(Some(if in_library {
            "user-trash-symbolic"
        } else {
            "list-add-symbolic"
        }));
        let show_navigation = !is_library_songs_page
            && !matches!(*win.imp().current_page.borrow(), SidebarPage::Search);
        self.artist_label.set_label(am_core::tr("Go to Artist"));
        self.artist_btn
            .set_visible(show_navigation && target.artist_action.is_some());
        self.album_label.set_label(am_core::tr("Go to Album"));
        self.album_btn
            .set_visible(show_navigation && target.album_action.is_some());
        self.credits_label.set_label(am_core::tr("View Credits"));
        self.copy_label.set_label(am_core::tr("Copy Link"));
        self.copy_btn
            .set_visible(public_catalog_id.is_some() && (!in_library || !is_library_songs_page));
        self.remove_from_playlist_label
            .set_label(am_core::tr("Remove from Playlist"));
        self.remove_from_playlist_btn
            .set_visible(target.playlist_remove.is_some());
        self.pin_song_btn.set_visible(!guest && in_library);
        self.pin_song_label.set_label(am_core::tr(
            if library_id
                .as_deref()
                .is_some_and(|id| win.is_song_pinned(id))
            {
                "Unpin Song"
            } else {
                "Pin Song"
            },
        ));
        self.back_label.set_label(am_core::tr("‹  Track Actions"));
        self.stack.set_visible_child_name("actions");
        *self.target.borrow_mut() = Some(target.clone());
        self.anchor.set(anchor);
        self.set_playlists(win);
        self.popover.set_pointing_to(Some(&rect));
        self.popover.popup();
    }

    fn set_playlists(&self, win: &HesperWindow) {
        while let Some(child) = self.playlists.first_child() {
            self.playlists.remove(&child);
        }
        while let Some(child) = self.cascading_playlists.first_child() {
            self.cascading_playlists.remove(&child);
        }
        let new_playlist = context_menu::context_menu_action_button(
            &context_menu::context_menu_label(am_core::tr("New Playlist")),
            &context_menu::context_menu_icon("list-add-symbolic"),
        );
        let win_weak = win.downgrade();
        let main_pop_weak = self.popover.downgrade();
        new_playlist.connect_clicked(move |_| {
            if let Some(popover) = main_pop_weak.upgrade() {
                popover.popdown();
            }
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let track_id = win.imp().track_table_state.menu.get().and_then(|menu| {
                menu.target
                    .borrow()
                    .as_ref()
                    .map(|target| target.id.clone())
            });
            let Some(track_id) = track_id else {
                return;
            };
            context_menu::present_new_playlist_dialog(&win, move |name, description| {
                UiAction::CreatePlaylistWithTracks {
                    name,
                    description,
                    track_ids: vec![track_id],
                }
            });
        });
        self.playlists.append(&new_playlist);
        let cascade_new_playlist = context_menu::context_menu_action_button(
            &context_menu::context_menu_label(am_core::tr("New Playlist")),
            &context_menu::context_menu_icon("list-add-symbolic"),
        );
        let win_weak = win.downgrade();
        let main_pop_weak = self.popover.downgrade();
        let playlist_popover_weak = self.playlist_popover.downgrade();
        cascade_new_playlist.connect_clicked(move |_| {
            if let Some(popover) = playlist_popover_weak.upgrade() {
                popover.popdown();
            }
            if let Some(popover) = main_pop_weak.upgrade() {
                popover.popdown();
            }
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let track_id = win.imp().track_table_state.menu.get().and_then(|menu| {
                menu.target
                    .borrow()
                    .as_ref()
                    .map(|target| target.id.clone())
            });
            let Some(track_id) = track_id else {
                return;
            };
            context_menu::present_new_playlist_dialog(&win, move |name, description| {
                UiAction::CreatePlaylistWithTracks {
                    name,
                    description,
                    track_ids: vec![track_id],
                }
            });
        });
        self.cascading_playlists.append(&cascade_new_playlist);
        let editable_playlists = context_menu::collect_editable_playlist_targets(win);
        if editable_playlists.is_empty() {
            self.playlists
                .append(&context_menu::context_menu_placeholder_label(am_core::tr(
                    "No playlists available",
                )));
            self.cascading_playlists
                .append(&context_menu::context_menu_placeholder_label(am_core::tr(
                    "No playlists available",
                )));
            return;
        }
        for (playlist_id, playlist_name) in editable_playlists {
            let label = track_menu_label(&playlist_name);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(30);
            let button = track_menu_button(&label);
            let pid = playlist_id.clone();
            let pname = playlist_name.clone();
            let weak = win.downgrade();
            button.connect_clicked(move |_| {
                if let Some(win) = weak.upgrade()
                    && let Some(menu) = win.imp().track_table_state.menu.get()
                    && let Some(target) = menu.target.borrow().as_ref()
                {
                    win.emit_action(UiAction::AddTrackToPlaylistTarget {
                        track_id: target.id.clone(),
                        playlist_id: pid.clone(),
                        playlist_name: pname.clone(),
                    });
                    menu.popover.popdown();
                }
            });
            self.playlists.append(&button);
            let cascade_label = track_menu_label(&playlist_name);
            cascade_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            cascade_label.set_max_width_chars(30);
            let cascade_button = track_menu_button(&cascade_label);
            let weak = win.downgrade();
            let popover_weak = self.playlist_popover.downgrade();
            cascade_button.connect_clicked(move |_| {
                if let Some(win) = weak.upgrade()
                    && let Some(menu) = win.imp().track_table_state.menu.get()
                    && let Some(target) = menu.target.borrow().as_ref()
                {
                    win.emit_action(UiAction::AddTrackToPlaylistTarget {
                        track_id: target.id.clone(),
                        playlist_id: playlist_id.clone(),
                        playlist_name: playlist_name.clone(),
                    });
                    menu.popover.popdown();
                    if let Some(popover) = popover_weak.upgrade() {
                        popover.popdown();
                    }
                }
            });
            self.cascading_playlists.append(&cascade_button);
        }
    }

    fn activate(&self, win: &HesperWindow, entry: TrackMenuEntry) {
        let target = self.target.borrow();
        let Some(target) = target.as_ref() else {
            return;
        };
        let state = &win.imp().track_table_state;
        let track_id = target.id.clone();
        let action = match entry {
            TrackMenuEntry::RemoveFromPlaylist => {
                let Some((playlist_id, position)) = target.playlist_remove.as_ref() else {
                    self.popover.popdown();
                    return;
                };
                UiAction::RemoveTrackFromPlaylist {
                    playlist_id: playlist_id.clone(),
                    track_id,
                    position: *position,
                }
            }
            TrackMenuEntry::PinSong => {
                let Some(song_id) = target.library_id(state) else {
                    self.popover.popdown();
                    return;
                };
                UiAction::TogglePinSong {
                    pinned: !win.is_song_pinned(&song_id),
                    song_id,
                }
            }
            TrackMenuEntry::Next => UiAction::EnqueueTrackNext { track_id },
            TrackMenuEntry::Last => UiAction::EnqueueTrack { track_id },
            TrackMenuEntry::Playlist => {
                context_menu::show_playlist_picker(
                    win,
                    &self.popover,
                    &self.playlist_popover,
                    &self.stack,
                    &self.add_playlist_btn,
                );
                return;
            }
            TrackMenuEntry::Station => UiAction::CreateTrackStation { track_id },
            TrackMenuEntry::Favorite => UiAction::SetTrackFavoriteFromList {
                favorite: !state.favorites.borrow().contains(&track_id),
                track_id,
            },
            TrackMenuEntry::SuggestLess => UiAction::SetTrackDisliked {
                track_id,
                disliked: true,
            },
            TrackMenuEntry::Library => match target.library_id(state) {
                Some(library_id) => UiAction::RemoveTrackFromLibrary {
                    track_id,
                    library_id,
                },
                None => UiAction::AddTrackToLibrary { track_id },
            },
            TrackMenuEntry::GoToArtist => {
                let Some(action) = target.artist_action.clone() else {
                    self.popover.popdown();
                    return;
                };
                action
            }
            TrackMenuEntry::GoToAlbum => {
                let Some(action) = target.album_action.clone() else {
                    self.popover.popdown();
                    return;
                };
                action
            }
            TrackMenuEntry::ViewCredits => UiAction::OpenTrackInfo { track_id },
            TrackMenuEntry::Copy => {
                let Some(track_id) = target.public_catalog_id(state) else {
                    self.popover.popdown();
                    return;
                };
                UiAction::CopyTrackLink { track_id }
            }
        };
        win.emit_action(action);
        self.popover.popdown();
    }
}

impl TrackMenuTarget {
    pub(super) fn library_id(&self, state: &TrackTableState) -> Option<String> {
        state
            .library_ids
            .borrow()
            .get(&self.id)
            .cloned()
            .unwrap_or_else(|| self.fallback_library_id.clone())
    }

    fn public_catalog_id(&self, state: &TrackTableState) -> Option<String> {
        if !self.id.is_empty() && self.id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Some(self.id.clone());
        }
        if !self.id.starts_with("i.") {
            return None;
        }
        let mappings = state.library_ids.borrow();
        let mut matches = mappings
            .iter()
            .filter(|(catalog_id, library_id)| {
                library_id.as_deref() == Some(self.id.as_str())
                    && !catalog_id.is_empty()
                    && catalog_id.bytes().all(|byte| byte.is_ascii_digit())
            })
            .map(|(catalog_id, _)| catalog_id.clone());
        let catalog_id = matches.next()?;
        matches.next().is_none().then_some(catalog_id)
    }
}

fn track_menu_label(text: &str) -> gtk::Label {
    context_menu::context_menu_label(text)
}

fn track_menu_button(label: &gtk::Label) -> gtk::Button {
    context_menu::context_menu_plain_button(label)
}

fn overlay_image(icon: &str) -> gtk::Image {
    gtk::Image::builder()
        .icon_name(icon)
        .pixel_size(16)
        .visible(false)
        .can_target(false)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build()
}

fn wrap_track_table_with_gutter(gutter: &impl IsA<gtk::Widget>, grid: &gtk::Grid) -> gtk::Box {
    let outer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    outer.add_css_class("hesper-track-table-outer");
    grid.set_hexpand(true);
    outer.append(gutter);
    outer.append(grid);
    outer
}

fn track_table_grid() -> gtk::Grid {
    gtk::Grid::builder()
        .column_spacing(COLUMN_GAP)
        .css_classes(["hesper-track-table-line"])
        .build()
}

fn track_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .single_line_mode(true)
        .build()
}

pub(super) fn track_title_cell(text: &str, explicit: bool, style: Option<&str>) -> gtk::Box {
    let title = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    let label = track_label(text);
    label.set_valign(gtk::Align::Center);
    label.set_tooltip_text(Some(text));
    if let Some(style) = style {
        label.add_css_class(style);
    } else {
        label.add_css_class("hesper-track-title");
    }
    title.append(&label);
    if explicit {
        let badge = gtk::Image::builder()
            .icon_name("hesper-explicit-symbolic")
            .pixel_size(12)
            .tooltip_text(am_core::tr("Explicit"))
            .valign(gtk::Align::Center)
            .build();
        badge.add_css_class("hesper-track-explicit");
        title.append(&badge);
    }
    title
}

fn track_column_label(text: &str) -> gtk::Label {
    let label = track_label(text);
    // The shared column width drives ellipsizing. Long names must not affect the
    // grid's natural width or move that row's column boundaries.
    label.set_max_width_chars(1);
    label
}

#[cfg(test)]
mod column_layout_tests {
    use super::*;

    #[test]
    fn table_headers_and_rows_use_the_same_column_positions() {
        let songs = TrackGridColumns::catalog(true);
        assert_eq!(songs, TrackGridColumns::for_layout(TrackTableLayout::Songs));
        assert_eq!(
            songs,
            TrackGridColumns::for_layout(TrackTableLayout::SearchSongs)
        );

        let artist_top_songs = TrackGridColumns::catalog(false);
        assert_eq!(
            artist_top_songs,
            TrackGridColumns::for_layout(TrackTableLayout::ArtistTopSongs)
        );
        assert_eq!(
            (
                artist_top_songs.album,
                artist_top_songs.duration,
                artist_top_songs.menu
            ),
            (Some(ARTIST_COLUMN), Some(ALBUM_COLUMN), DURATION_COLUMN)
        );

        let album = TrackGridColumns::for_layout(TrackTableLayout::Album {
            number: 1,
            width: ALBUM_NUMBER_WIDTH,
        });
        assert_eq!(
            (album.lead, album.song, album.duration, album.menu),
            (LEAD_COLUMN, SONG_COLUMN, Some(DURATION_COLUMN), MENU_COLUMN)
        );
        assert_eq!((album.artist, album.album), (None, None));

        let compact = TrackGridColumns::for_layout(TrackTableLayout::Compact);
        assert_eq!(
            (compact.lead, compact.song, compact.duration, compact.menu),
            (LEAD_COLUMN, SONG_COLUMN, None, MENU_COLUMN)
        );
    }

    #[test]
    fn library_track_embed_requires_a_unique_public_catalog_mapping() {
        let state = TrackTableState::default();
        let target = |id: &str| TrackMenuTarget {
            id: id.to_owned(),
            fallback_library_id: Some(id.to_owned()),
            artist_action: None,
            album_action: None,
            playlist_remove: None,
        };

        assert_eq!(
            target("12345").public_catalog_id(&state).as_deref(),
            Some("12345")
        );
        assert_eq!(target("").public_catalog_id(&state), None);
        assert_eq!(target("i.private").public_catalog_id(&state), None);

        state
            .library_ids
            .borrow_mut()
            .insert("67890".to_owned(), Some("i.public-song".to_owned()));
        assert_eq!(
            target("i.public-song").public_catalog_id(&state).as_deref(),
            Some("67890")
        );
        state
            .library_ids
            .borrow_mut()
            .insert("67891".to_owned(), Some("i.public-song".to_owned()));
        assert_eq!(target("i.public-song").public_catalog_id(&state), None);
    }
}
