use super::*;

const PLAY_ICON: &str = "media-playback-start-symbolic";
const TRACK_PLAYING_ICON: &str = "hesper-track-playing-symbolic";
const SONG_COLUMN_WIDTH: i32 = 96;
const COLUMN_AVAILABLE_WIDTH: i32 = 72;
const COLUMN_GAP: i32 = 10;
const COVER_WIDTH: i32 = 40;
const STAR_WIDTH: i32 = 14;
const DURATION_WIDTH: i32 = 42;
const MENU_WIDTH: i32 = 32;

#[derive(Default)]
pub(in crate::window) struct TrackTableState {
    compact: Cell<bool>,
    album_columns: RefCell<Vec<glib::WeakRef<gtk::Widget>>>,
    favorites: RefCell<HashSet<String>>,
    favorite_stars: RefCell<HashMap<String, Vec<glib::WeakRef<gtk::Image>>>>,
    library_ids: RefCell<HashMap<String, Option<String>>>,
    metadata_columns: OnceCell<gtk::SizeGroup>,
    duration_column: OnceCell<gtk::SizeGroup>,
    menu_column: OnceCell<gtk::SizeGroup>,
}

#[derive(Copy, Clone)]
pub(super) enum TrackTableLayout {
    Songs,
    Album(usize),
    Compact,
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
        let row = gtk::ListBoxRow::builder()
            .activatable(false)
            .selectable(false)
            .focusable(false)
            .build();
        row.add_css_class("hesper-track-table-header");
        let grid = gtk::Grid::builder().column_spacing(COLUMN_GAP).build();
        let title = track_column_label("Song");
        title.set_width_request(SONG_COLUMN_WIDTH);
        title.set_hexpand(true);
        let artist = self.track_column_cell(&track_column_label("Artist"));
        let album = self.track_column_cell(&track_column_label("Album"));
        self.register_album_column(album.upcast_ref());
        let duration = gtk::Label::builder().label("Time").xalign(1.0).build();
        self.group_track_duration(&duration);
        let menu_gap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        self.group_track_menu(&menu_gap);
        let star_space = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        star_space.set_width_request(STAR_WIDTH);
        let cover_space = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        cover_space.set_width_request(COVER_WIDTH);
        grid.attach(&star_space, 0, 0, 1, 1);
        grid.attach(&cover_space, 1, 0, 1, 1);
        grid.attach(&title, 2, 0, 1, 1);
        grid.attach(&artist, 3, 0, 1, 1);
        grid.attach(&album, 4, 0, 1, 1);
        grid.attach(&duration, 5, 0, 1, 1);
        grid.attach(&menu_gap, 6, 0, 1, 1);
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
        let grid = gtk::Grid::builder().column_spacing(COLUMN_GAP).build();
        let star = self.build_track_star(track.track_id);
        grid.attach(&star, 0, 0, 1, 1);

        let (cover, hover_play, indicator) = self.build_track_table_lead(&track, layout);
        grid.attach(&cover, 1, 0, 1, 1);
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

        let title = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let title_label = if matches!(layout, TrackTableLayout::Songs) {
            title.set_width_request(SONG_COLUMN_WIDTH);
            let label = track_column_label(track.title);
            label.set_hexpand(true);
            label
        } else {
            track_label(track.title)
        };
        title_label.set_tooltip_text(Some(track.title));
        title.append(&title_label);
        if track.metadata.explicit {
            let explicit = gtk::Label::new(Some("E"));
            explicit.add_css_class("hesper-track-explicit");
            explicit.set_tooltip_text(Some("Explicit"));
            title.append(&explicit);
        }
        if matches!(layout, TrackTableLayout::Compact) {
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
        }

        if !matches!(layout, TrackTableLayout::Compact) {
            let duration = gtk::Label::builder().xalign(1.0).build();
            if let Some(duration_ms) = track.duration_ms {
                duration.set_label(&format_duration_ms(duration_ms));
            }
            if matches!(layout, TrackTableLayout::Songs) {
                self.group_track_duration(&duration);
            } else {
                duration.set_width_request(DURATION_WIDTH);
            }
            duration.add_css_class("hesper-track-duration");
            grid.attach(&duration, 5, 0, 1, 1);
        }
        let menu = self.build_track_menu(&track);
        if matches!(layout, TrackTableLayout::Songs) {
            self.group_track_menu(&menu);
        }
        grid.attach(&menu, 6, 0, 1, 1);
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
    ) -> (gtk::Overlay, gtk::Image, gtk::Image) {
        let overlay = gtk::Overlay::builder().valign(gtk::Align::Center).build();
        let hover = overlay_image(PLAY_ICON);
        let indicator = overlay_image(TRACK_PLAYING_ICON);
        match layout {
            TrackTableLayout::Album(number) => {
                let number = gtk::Label::new(Some(&number.to_string()));
                number.set_width_request(30);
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
            TrackTableLayout::Songs | TrackTableLayout::Compact => {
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
        let (title, id) = if kind == SearchResultKind::Artist {
            (track.artist, track.metadata.artist_id.as_deref())
        } else {
            (track.album, track.metadata.album_id.as_deref())
        };
        let label = track_column_label(title);
        if title.trim().is_empty() {
            return self.track_column_cell(&label);
        }
        let action = if let Some(id) = id {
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
        let button = gtk::Button::builder()
            .child(&label)
            .focus_on_click(false)
            .build();
        button.add_css_class("flat");
        button.add_css_class("hesper-track-column-link");
        button.set_tooltip_text(Some(title));
        let tx = self.imp().action_tx.clone();
        button.connect_clicked(move |_| {
            let _ = tx.try_send(action.clone());
        });
        self.track_column_cell(&button)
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

    fn group_track_menu(&self, widget: &impl IsA<gtk::Widget>) {
        widget.set_width_request(MENU_WIDTH);
        self.imp()
            .track_table_state
            .menu_column
            .get_or_init(|| gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal))
            .add_widget(widget);
    }

    fn build_track_menu(&self, track: &TrackTableRow<'_>) -> gtk::MenuButton {
        let button = gtk::MenuButton::builder()
            .tooltip_text("More track actions")
            .valign(gtk::Align::Center)
            .focus_on_click(false)
            .build();
        button.set_child(Some(&gtk::Label::new(Some("⋯"))));
        button.add_css_class("flat");
        button.add_css_class("hesper-track-menu");
        let id = track.track_id.to_owned();
        let fallback_id = track
            .metadata
            .library_id
            .clone()
            .or_else(|| id.starts_with("i.").then(|| id.clone()));
        let win = self.downgrade();
        button.set_create_popup_func(move |button| {
            let Some(win) = win.upgrade() else {
                return;
            };
            let state = &win.imp().track_table_state;
            let favorite = state.favorites.borrow().contains(&id);
            let library_id = state
                .library_ids
                .borrow()
                .get(&id)
                .cloned()
                .unwrap_or_else(|| fallback_id.clone());
            let library_action = if let Some(library_id) = library_id {
                (
                    "Remove from Library",
                    UiAction::RemoveTrackFromLibrary {
                        track_id: id.clone(),
                        library_id,
                    },
                )
            } else {
                (
                    "Add to Library",
                    UiAction::AddTrackToLibrary {
                        track_id: id.clone(),
                    },
                )
            };
            let actions = [
                (
                    "Play Next",
                    UiAction::EnqueueTrackNext {
                        track_id: id.clone(),
                    },
                ),
                (
                    "Play Last",
                    UiAction::EnqueueTrack {
                        track_id: id.clone(),
                    },
                ),
                (
                    "Add to Playlist",
                    UiAction::AddTrackToPlaylist {
                        track_id: id.clone(),
                    },
                ),
                (
                    "Create Station",
                    UiAction::CreateTrackStation {
                        track_id: id.clone(),
                    },
                ),
                (
                    if favorite {
                        "Undo Favorite"
                    } else {
                        "Favorite"
                    },
                    UiAction::SetTrackFavoriteFromList {
                        track_id: id.clone(),
                        favorite: !favorite,
                    },
                ),
                library_action,
                (
                    "Copy Link",
                    UiAction::CopyTrackLink {
                        track_id: id.clone(),
                    },
                ),
            ];
            // A row allocates its popover only when opened, including on later opens after mutations.
            let popover = gtk::Popover::new();
            let items = gtk::Box::new(gtk::Orientation::Vertical, 0);
            for (label, action) in actions {
                let label = gtk::Label::builder().label(label).xalign(0.0).build();
                let item = gtk::Button::builder().child(&label).build();
                item.add_css_class("flat");
                let tx = win.imp().action_tx.clone();
                let popover = popover.downgrade();
                item.connect_clicked(move |_| {
                    let _ = tx.try_send(action.clone());
                    if let Some(popover) = popover.upgrade() {
                        popover.popdown();
                    }
                });
                items.append(&item);
            }
            popover.set_child(Some(&items));
            let button_weak = button.downgrade();
            popover.connect_closed(move |this| {
                let button_weak = button_weak.clone();
                let this = this.downgrade();
                glib::idle_add_local_once(move || {
                    if let (Some(button), Some(this)) = (button_weak.upgrade(), this.upgrade())
                        && !button.is_active()
                        && button.popover().as_ref() == Some(&this)
                    {
                        button.set_popover(gtk::Popover::NONE);
                    }
                });
            });
            button.set_popover(Some(&popover));
        });
        button
    }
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

fn track_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .single_line_mode(true)
        .build()
}

fn track_column_label(text: &str) -> gtk::Label {
    let label = track_label(text);
    // The shared column width drives ellipsizing. Long names must not affect the
    // grid's natural width or move that row's column boundaries.
    label.set_max_width_chars(1);
    label
}
