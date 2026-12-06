use super::*;

const PLAY_ICON: &str = "media-playback-start-symbolic";
const TRACK_PLAYING_ICON: &str = "hesper-track-playing-symbolic";
const SONG_COLUMN_WIDTH: i32 = 96;
const COLUMN_AVAILABLE_WIDTH: i32 = 72;
const COLUMN_GAP: i32 = 10;
const LEAD_GAP: i32 = 8;
const COVER_WIDTH: i32 = 40;
const STAR_WIDTH: i32 = 16;
const ROW_INSET: i32 = 8;
const ALBUM_NUMBER_WIDTH: i32 = 20;
const DURATION_WIDTH: i32 = 42;
const MENU_WIDTH: i32 = 32;

pub(super) const COLLECTION_LEAD_OFFSET: i32 = ROW_INSET + STAR_WIDTH + LEAD_GAP;

#[derive(Default)]
pub(in crate::window) struct TrackTableState {
    compact: Cell<bool>,
    album_columns: RefCell<Vec<glib::WeakRef<gtk::Widget>>>,
    favorites: RefCell<HashSet<String>>,
    favorite_stars: RefCell<HashMap<String, Vec<glib::WeakRef<gtk::Image>>>>,
    library_ids: RefCell<HashMap<String, Option<String>>>,
    metadata_columns: OnceCell<gtk::SizeGroup>,
    duration_column: OnceCell<gtk::SizeGroup>,
    menu: OnceCell<TrackMenu>,
    artist_picker: OnceCell<gtk::Popover>,
}

#[derive(Clone)]
struct TrackMenuTarget {
    id: String,
    fallback_library_id: Option<String>,
}

struct TrackMenu {
    popover: gtk::Popover,
    stack: gtk::Stack,
    playlists: gtk::Box,
    favorite: gtk::Label,
    library: gtk::Label,
    target: RefCell<Option<TrackMenuTarget>>,
    anchor: glib::WeakRef<gtk::Button>,
}

#[derive(Clone, Copy)]
enum TrackMenuEntry {
    Next,
    Last,
    Playlist,
    Station,
    Favorite,
    Library,
    Copy,
}

#[derive(Copy, Clone)]
pub(super) enum TrackTableLayout {
    Songs,
    ArtistTopSongs,
    Album { number: usize, width: i32 },
    Compact,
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

    fn append_track_table_header_for_artist(&self, list: &gtk::ListBox, include_artist: bool) {
        let row = gtk::ListBoxRow::builder()
            .activatable(false)
            .selectable(false)
            .focusable(false)
            .build();
        row.add_css_class("hesper-track-table-header");
        let grid = track_table_grid();
        let title_space = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        title_space.set_width_request(SONG_COLUMN_WIDTH);
        title_space.set_hexpand(true);
        let album = self.track_column_cell(&track_column_label("Album"));
        self.register_album_column(album.upcast_ref());
        let duration = gtk::Label::builder().label("Time").xalign(1.0).build();
        self.group_track_duration(&duration);
        let menu_gap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        menu_gap.set_width_request(MENU_WIDTH);
        let star_space = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        star_space.set_width_request(STAR_WIDTH);
        let heading = track_label("Song");
        heading.set_width_request(COVER_WIDTH);
        let star_and_heading = gtk::Box::new(gtk::Orientation::Horizontal, LEAD_GAP);
        star_and_heading.append(&star_space);
        star_and_heading.append(&heading);
        grid.attach(&star_and_heading, 1, 0, 1, 1);
        grid.attach(&title_space, 2, 0, 1, 1);
        if include_artist {
            let artist = self.track_column_cell(&track_column_label("Artist"));
            grid.attach(&artist, 3, 0, 1, 1);
            grid.attach(&album, 4, 0, 1, 1);
            grid.attach(&duration, 5, 0, 1, 1);
            grid.attach(&menu_gap, 6, 0, 1, 1);
        } else {
            grid.attach(&album, 3, 0, 1, 1);
            grid.attach(&duration, 4, 0, 1, 1);
            grid.attach(&menu_gap, 5, 0, 1, 1);
        }
        row.set_child(Some(&grid));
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
        let grid = track_table_grid();
        let compact = matches!(layout, TrackTableLayout::Compact);
        let (cover, hover_play, indicator) = self.build_track_table_lead(&track, layout);
        if compact {
            grid.add_css_class("hesper-artist-track-content");
            grid.attach(&cover, 1, 0, 1, 1);
        } else {
            let lead = self.build_track_star_lead(track.track_id, &cover);
            grid.attach(&lead, 1, 0, 1, 1);
        }
        let motion = gtk::EventControllerMotion::new();
        motion.connect_enter({
            let hover_play = hover_play.clone();
            let indicator = indicator.clone();
            move |_, _, _| hover_play.set_visible(!indicator.get_visible())
        });
        motion.connect_leave({
            let hover_play = hover_play.clone();
            move |_| hover_play.set_visible(false)
        });
        let motion_weak = motion.downgrade();
        indicator.connect_visible_notify(move |indicator| {
            hover_play.set_visible(
                !indicator.get_visible()
                    && motion_weak
                        .upgrade()
                        .is_some_and(|motion| motion.contains_pointer()),
            );
        });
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
            grid.attach(&labels, 2, 0, 1, 1);
        } else if matches!(
            layout,
            TrackTableLayout::Songs | TrackTableLayout::ArtistTopSongs
        ) {
            let space = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            space.set_width_request(SONG_COLUMN_WIDTH);
            let cell = gtk::Overlay::builder().child(&space).hexpand(true).build();
            title.set_valign(gtk::Align::Center);
            cell.add_overlay(&title);
            grid.attach(&cell, 2, 0, 1, 1);
        } else {
            title.set_hexpand(true);
            title.set_valign(gtk::Align::Center);
            grid.attach(&title, 2, 0, 1, 1);
        }

        if matches!(layout, TrackTableLayout::Songs) {
            let artist = self.build_track_column(&track, SearchResultKind::Artist);
            let album = self.build_track_column(&track, SearchResultKind::Album);
            self.register_album_column(album.upcast_ref());
            grid.attach(&artist, 3, 0, 1, 1);
            grid.attach(&album, 4, 0, 1, 1);
        } else if matches!(layout, TrackTableLayout::ArtistTopSongs) {
            let album = self.build_track_column(&track, SearchResultKind::Album);
            self.register_album_column(album.upcast_ref());
            grid.attach(&album, 3, 0, 1, 1);
        }

        if !compact {
            let duration = gtk::Label::builder()
                .xalign(1.0)
                .valign(gtk::Align::Center)
                .build();
            if let Some(duration_ms) = track.duration_ms {
                duration.set_label(&format_duration_ms(duration_ms));
            }
            if matches!(
                layout,
                TrackTableLayout::Songs | TrackTableLayout::ArtistTopSongs
            ) {
                self.group_track_duration(&duration);
            } else {
                duration.set_width_request(DURATION_WIDTH);
            }
            duration.add_css_class("hesper-track-duration");
            let duration_column = if matches!(layout, TrackTableLayout::ArtistTopSongs) {
                4
            } else {
                5
            };
            grid.attach(&duration, duration_column, 0, 1, 1);
        }
        let menu = self.build_track_menu(&track);
        let menu_column = if matches!(layout, TrackTableLayout::ArtistTopSongs) {
            5
        } else {
            6
        };
        grid.attach(&menu, menu_column, 0, 1, 1);
        row.set_child(Some(&grid));
        let tx = self.imp().action_tx.clone();
        let activate = gio::SimpleAction::new("play", None);
        activate.connect_activate(move |_, _| {
            let _ = tx.try_send(activate_action.clone());
        });
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&activate);
        row.insert_action_group("track", Some(&actions));
        row.set_action_name(Some("track.play"));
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
        star.set_pixel_size(10);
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
    ) -> (gtk::Overlay, gtk::Image, gtk::Image) {
        let overlay = gtk::Overlay::builder().valign(gtk::Align::Center).build();
        let hover = overlay_image(PLAY_ICON);
        let indicator = overlay_image(TRACK_PLAYING_ICON);
        match layout {
            TrackTableLayout::Album { number, width } => {
                let number = gtk::Label::builder()
                    .label(number.to_string())
                    .xalign(0.0)
                    .valign(gtk::Align::Center)
                    .width_request(width)
                    .build();
                number.add_css_class("hesper-track-number");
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
            | TrackTableLayout::ArtistTopSongs
            | TrackTableLayout::Compact => {
                let cover =
                    self.create_bound_thumb(track.artwork_url, COVER_WIDTH, "hesper-drawer-thumb");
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
        let label = track_column_label(title);
        if title.trim().is_empty() && (kind != SearchResultKind::Artist || artists.is_empty()) {
            return self.track_column_cell(&label);
        }
        let button = gtk::Button::builder()
            .child(&label)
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
            return self.track_column_cell(&button);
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
        self.track_column_cell(&button)
    }

    fn open_track_artist_picker(&self, button: &gtk::Button, artists: &[ArtistLink]) {
        let imp = self.imp();
        let Some(bounds) = button.compute_bounds(&*imp.track_menu_overlay) else {
            return;
        };
        let picker = imp.track_table_state.artist_picker.get_or_init(|| {
            let popover = gtk::Popover::new();
            popover.set_position(gtk::PositionType::Bottom);
            imp.track_menu_overlay.add_overlay(&popover);
            popover
        });
        let choices = gtk::Box::new(gtk::Orientation::Vertical, 0);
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

    fn track_column_cell(&self, child: &impl IsA<gtk::Widget>) -> gtk::Box {
        let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        cell.set_width_request(COLUMN_AVAILABLE_WIDTH);
        cell.set_homogeneous(true);
        cell.set_valign(gtk::Align::Center);
        cell.set_hexpand(true);
        cell.add_css_class("hesper-track-metadata-column");
        child.set_hexpand(true);
        cell.append(child);
        self.imp()
            .track_table_state
            .metadata_columns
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

    fn build_track_menu(&self, track: &TrackTableRow<'_>) -> gtk::Button {
        self.imp()
            .track_table_state
            .menu
            .get_or_init(|| TrackMenu::new(self));
        let button = gtk::Button::builder()
            .label("⋯")
            .tooltip_text("More track actions")
            .valign(gtk::Align::Center)
            .focus_on_click(false)
            .width_request(MENU_WIDTH)
            .build();
        button.add_css_class("flat");
        button.add_css_class("hesper-track-menu");
        let target = TrackMenuTarget {
            id: track.track_id.to_owned(),
            fallback_library_id: track.metadata.library_id.clone().or_else(|| {
                track
                    .track_id
                    .starts_with("i.")
                    .then(|| track.track_id.to_owned())
            }),
        };
        let win = self.downgrade();
        button.connect_clicked(move |button| {
            if let Some(win) = win.upgrade()
                && let Some(menu) = win.imp().track_table_state.menu.get()
            {
                menu.open(&win, button, &target);
            }
        });
        let win = self.downgrade();
        button.connect_unmap(move |button| {
            if let Some(win) = win.upgrade()
                && let Some(menu) = win.imp().track_table_state.menu.get()
                && menu.anchor.upgrade().as_ref() == Some(button)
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
    pub(super) fn track_menu_popover(&self) -> gtk::Popover {
        self.imp()
            .track_table_state
            .menu
            .get()
            .unwrap()
            .popover
            .clone()
    }

    #[cfg(test)]
    pub(super) fn track_artist_picker(&self) -> Option<&gtk::Popover> {
        self.imp().track_table_state.artist_picker.get()
    }
}

impl TrackMenu {
    fn new(win: &HesperWindow) -> Self {
        let popover = gtk::Popover::new();
        popover.set_position(gtk::PositionType::Bottom);
        let stack = gtk::Stack::builder()
            .hhomogeneous(false)
            .vhomogeneous(false)
            .build();
        let actions = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let favorite = gtk::Label::builder().xalign(0.0).build();
        let library = gtk::Label::builder().xalign(0.0).build();
        for (entry, label) in [
            (TrackMenuEntry::Next, track_menu_label("Play Next")),
            (TrackMenuEntry::Last, track_menu_label("Play Last")),
            (
                TrackMenuEntry::Playlist,
                track_menu_label("Add to Playlist"),
            ),
            (TrackMenuEntry::Station, track_menu_label("Create Station")),
            (TrackMenuEntry::Favorite, favorite.clone()),
            (TrackMenuEntry::Library, library.clone()),
            (TrackMenuEntry::Copy, track_menu_label("Copy Link")),
        ] {
            let button = track_menu_button(&label);
            let weak = win.downgrade();
            button.connect_clicked(move |_| {
                if let Some(win) = weak.upgrade()
                    && let Some(menu) = win.imp().track_table_state.menu.get()
                {
                    menu.activate(&win, entry);
                }
            });
            actions.append(&button);
        }
        stack.add_named(&actions, Some("actions"));
        let picker = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let back = track_menu_button(&track_menu_label("‹  Track Actions"));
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
        popover.set_child(Some(&stack));
        // The popup has one stable parent, outside every track row and size group.
        win.imp().track_menu_overlay.add_overlay(&popover);
        let menu = Self {
            popover,
            stack,
            playlists,
            favorite,
            library,
            target: Default::default(),
            anchor: Default::default(),
        };
        menu.set_playlists(win);
        menu
    }

    fn open(&self, win: &HesperWindow, button: &gtk::Button, target: &TrackMenuTarget) {
        let Some(bounds) = button.compute_bounds(&*win.imp().track_menu_overlay) else {
            return;
        };
        let state = &win.imp().track_table_state;
        let favorite = state.favorites.borrow().contains(&target.id);
        self.favorite.set_label(if favorite {
            "Undo Favorite"
        } else {
            "Favorite"
        });
        self.library
            .set_label(if target.library_id(state).is_some() {
                "Remove from Library"
            } else {
                "Add to Library"
            });
        self.stack.set_visible_child_name("actions");
        *self.target.borrow_mut() = Some(target.clone());
        self.anchor.set(Some(button));
        self.popover.set_pointing_to(Some(&gdk::Rectangle::new(
            bounds.x().round() as i32,
            bounds.y().round() as i32,
            bounds.width().round() as i32,
            bounds.height().round() as i32,
        )));
        self.popover.popup();
    }

    fn set_playlists(&self, win: &HesperWindow) {
        while let Some(child) = self.playlists.first_child() {
            self.playlists.remove(&child);
        }
        let playlists = win.imp().sidebar_playlists.borrow();
        if playlists.is_empty() {
            let label = track_menu_label("No playlists available");
            label.add_css_class("dim-label");
            self.playlists.append(&label);
        }
        for playlist in playlists.iter() {
            let label = track_menu_label(&playlist.name);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(30);
            let button = track_menu_button(&label);
            let playlist_id = playlist.id.clone();
            let playlist_name = playlist.name.clone();
            let weak = win.downgrade();
            button.connect_clicked(move |_| {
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
                }
            });
            self.playlists.append(&button);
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
            TrackMenuEntry::Next => UiAction::EnqueueTrackNext { track_id },
            TrackMenuEntry::Last => UiAction::EnqueueTrack { track_id },
            TrackMenuEntry::Playlist => {
                self.stack.set_visible_child_name("playlists");
                return;
            }
            TrackMenuEntry::Station => UiAction::CreateTrackStation { track_id },
            TrackMenuEntry::Favorite => UiAction::SetTrackFavoriteFromList {
                favorite: !state.favorites.borrow().contains(&track_id),
                track_id,
            },
            TrackMenuEntry::Library => match target.library_id(state) {
                Some(library_id) => UiAction::RemoveTrackFromLibrary {
                    track_id,
                    library_id,
                },
                None => UiAction::AddTrackToLibrary { track_id },
            },
            TrackMenuEntry::Copy => UiAction::CopyTrackLink { track_id },
        };
        win.emit_action(action);
        self.popover.popdown();
    }
}

impl TrackMenuTarget {
    fn library_id(&self, state: &TrackTableState) -> Option<String> {
        state
            .library_ids
            .borrow()
            .get(&self.id)
            .cloned()
            .unwrap_or_else(|| self.fallback_library_id.clone())
    }
}

fn track_menu_label(text: &str) -> gtk::Label {
    gtk::Label::builder().label(text).xalign(0.0).build()
}

fn track_menu_button(label: &gtk::Label) -> gtk::Button {
    let button = gtk::Button::builder().child(label).build();
    button.add_css_class("flat");
    button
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
    let title = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let label = track_label(text);
    label.set_valign(gtk::Align::Center);
    label.set_tooltip_text(Some(text));
    if let Some(style) = style {
        label.add_css_class(style);
    }
    title.append(&label);
    if explicit {
        let badge = gtk::Label::new(Some("E"));
        badge.add_css_class("hesper-track-explicit");
        badge.set_tooltip_text(Some("Explicit"));
        badge.set_valign(gtk::Align::Center);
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
