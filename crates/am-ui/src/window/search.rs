//! Search keeps the overview mounted while a single category is open.
//! This also preserves each rail's scroll position when navigating back.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchSection {
    Top,
    Artists,
    Albums,
    Songs,
    Playlists,
    Stations,
    RadioEpisodes,
    RadioShows,
    Curators,
    Categories,
    RecordLabels,
}

impl SearchSection {
    const FALLBACK_ORDER: [Self; 11] = [
        Self::Top,
        Self::Artists,
        Self::Albums,
        Self::Songs,
        Self::Playlists,
        Self::RadioEpisodes,
        Self::Stations,
        Self::RadioShows,
        Self::Curators,
        Self::Categories,
        Self::RecordLabels,
    ];

    fn title(self) -> &'static str {
        am_core::tr(match self {
            Self::Top => "Top Results",
            Self::Artists => "Artists",
            Self::Albums => "Albums",
            Self::Songs => "Songs",
            Self::Playlists => "Playlists",
            Self::Stations => "Stations",
            Self::RadioEpisodes => "Radio Episodes",
            Self::RadioShows => "Radio Shows",
            Self::Curators => "Curators",
            Self::Categories => "Categories",
            Self::RecordLabels => "Record Labels",
        })
    }

    pub fn kind(self) -> Option<SearchResultKind> {
        match self {
            Self::Artists => Some(SearchResultKind::Artist),
            Self::Albums => Some(SearchResultKind::Album),
            Self::Songs => Some(SearchResultKind::Song),
            Self::Playlists => Some(SearchResultKind::Playlist),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRequest {
    pub query: String,
    pub library: bool,
    pub section: Option<SearchSection>,
    pub offset: u32,
    pub request_id: Uuid,
}

#[derive(Debug)]
pub struct SearchMedia {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub artwork_url: Option<String>,
    pub url: Option<String>,
    pub playable: bool,
    pub browse_target: Option<BrowseCategoryTargetUi>,
}

#[derive(Default, Debug)]
pub struct SearchPage {
    pub section_order: Vec<SearchSection>,
    pub items: Vec<SearchResultItem>,
    pub top: Vec<(SearchSection, String)>,
    pub in_library: HashMap<(SearchResultKind, String), bool>,
    pub media: HashMap<SearchSection, Vec<SearchMedia>>,
    pub next: HashMap<SearchSection, u32>,
}

impl SearchResultItem {
    pub(super) fn search_track<'a>(
        &'a self,
        fallback: &'a TrackRowMetadata,
    ) -> track_table::TrackTableRow<'a> {
        let track = self.track_row.as_ref();
        let album = track.map_or("", |r| r.album.as_str());
        let artist = self
            .subtitle
            .strip_suffix(album)
            .and_then(|s| s.strip_suffix(" — "))
            .unwrap_or(&self.subtitle);
        track_table::TrackTableRow {
            track_id: &self.id,
            title: &self.title,
            artist,
            album,
            duration_ms: self.duration_ms,
            artwork_url: self.artwork_url.as_deref(),
            metadata: track.map_or(fallback, |r| &r.row_metadata),
        }
    }
}

enum SearchHit<'a> {
    Item(&'a SearchResultItem),
    Station(&'a SearchMedia, SearchSection),
}

impl SearchPage {
    fn sections(&self) -> impl Iterator<Item = SearchSection> + '_ {
        self.section_order
            .iter()
            .copied()
            .chain(
                SearchSection::FALLBACK_ORDER
                    .into_iter()
                    .filter(|s| !self.section_order.contains(s)),
            )
            .filter(|&s| self.has(s))
    }

    fn top_hits(&self, query: &str) -> Vec<SearchHit<'_>> {
        let mut seen = HashSet::new();
        let mut hits = Vec::new();
        for (section, id) in &self.top {
            if let Some(kind) = section.kind() {
                if let Some(item) = self.items.iter().find(|i| i.kind == kind && i.id == *id)
                    && seen.insert((item.kind, &item.id))
                {
                    hits.push(SearchHit::Item(item));
                }
            } else if matches!(
                section,
                SearchSection::Stations | SearchSection::RadioEpisodes
            ) && let Some(station) = self.media.get(section).and_then(|items| {
                items
                    .iter()
                    .find(|s| am_core::live_station_id(&s.id).unwrap_or(&s.id) == id)
            }) {
                hits.push(SearchHit::Station(station, *section));
            }
        }
        // Library and some storefronts return only per-type rankings. Break
        // ties by exact title match, then interleave equal ranks across types.
        if hits.len() < 6 {
            let query = query.to_lowercase();
            let mut ranked = Vec::new();
            for kind in [
                SearchResultKind::Song,
                SearchResultKind::Artist,
                SearchResultKind::Album,
                SearchResultKind::Playlist,
            ] {
                for (rank, item) in self.items.iter().filter(|i| i.kind == kind).enumerate() {
                    ranked.push(((item.title.to_lowercase() != query, rank), item));
                }
            }
            ranked.sort_by_key(|(key, _)| *key);
            for (_, item) in ranked {
                if seen.insert((item.kind, &item.id)) {
                    hits.push(SearchHit::Item(item));
                }
            }
        }
        hits
    }

    fn has(&self, section: SearchSection) -> bool {
        if section == SearchSection::Top {
            return !self.items.is_empty() || !self.top.is_empty();
        }
        self.items.iter().any(|i| Some(i.kind) == section.kind())
            || self.media.get(&section).is_some_and(|v| !v.is_empty())
    }
}

#[derive(Default)]
struct RowMembership {
    saved: Option<bool>,
    buttons: Vec<glib::WeakRef<gtk::Button>>,
}

#[derive(Default)]
pub(super) struct SearchState {
    query: RefCell<String>,
    overview: RefCell<SearchPage>,
    section: Cell<Option<SearchSection>>,
    pending: Cell<Option<Uuid>>,
    next: Cell<Option<u32>>,
    shown: RefCell<HashSet<String>>,
    membership: RefCell<HashMap<(SearchResultKind, String), RowMembership>>,
}

impl HesperWindow {
    pub(super) fn wire_search(&self) {
        let imp = self.imp();
        let weak = self.downgrade();
        imp.search_entry.connect_search_changed(move |_| {
            if let Some(win) = weak.upgrade() {
                win.submit_search(false);
            }
        });
        let weak = self.downgrade();
        imp.search_entry.connect_activate(move |_| {
            if let Some(win) = weak.upgrade() {
                win.submit_search(true);
            }
        });
        let weak = self.downgrade();
        imp.search_submit_button.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade() {
                win.submit_search(true);
            }
        });
        let weak = self.downgrade();
        imp.search_library.connect_toggled(move |button| {
            if let Some(win) = weak.upgrade() {
                win.imp()
                    .search_entry
                    .set_placeholder_text(Some(am_core::tr(if button.is_active() {
                        "Search Your Library"
                    } else {
                        "Search Apple Music catalog (songs, albums, playlists, artists)..."
                    })));
                win.submit_search(true);
            }
        });
        let weak = self.downgrade();
        imp.search_more.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade()
                && let Some(offset) = win.imp().search.next.get()
            {
                win.request_search_page(offset);
            }
        });
    }

    pub(super) fn submit_search(&self, force: bool) {
        let imp = self.imp();
        let query = imp.search_entry.text().trim().to_owned();
        if !force && !query.is_empty() && *imp.search.query.borrow() == query {
            return;
        }
        *imp.search.query.borrow_mut() = query.clone();
        imp.search.pending.set(None);
        imp.search.section.set(None);
        imp.search.shown.borrow_mut().clear();
        imp.search.next.set(None);
        imp.search.membership.borrow_mut().clear();
        clear_box_children(&imp.search_section_body);
        clear_box_children(&imp.search_results_cards_box);
        *imp.search.overview.borrow_mut() = SearchPage::default();
        self.prune_dead_thumb_slots();
        if query.is_empty() {
            imp.search_results_stack.set_visible_child_name("landing");
        } else if imp.search_library.is_active() && !imp.signed_in.get() {
            imp.search_results_stack.set_visible_child_name("sign-in");
        } else {
            imp.search_results_stack.set_visible_child_name("loading");
            self.request_search_page(0);
        }
    }

    fn request_search_page(&self, offset: u32) {
        let imp = self.imp();
        if imp.search.pending.get().is_some()
            || imp.search_entry.text().trim() != *imp.search.query.borrow()
        {
            return;
        }
        let request_id = Uuid::new_v4();
        imp.search.pending.set(Some(request_id));
        imp.search_more.set_sensitive(false);
        imp.search_more.set_label(am_core::tr("Searching…"));
        self.emit_action(UiAction::SearchSubmitted(SearchRequest {
            query: imp.search.query.borrow().clone(),
            library: imp.search_library.is_active(),
            section: imp.search.section.get(),
            offset,
            request_id,
        }));
    }

    pub fn complete_search(
        &self,
        request_id: [u8; 16],
        result: Result<SearchPage, String>,
    ) -> bool {
        let imp = self.imp();
        if imp.search.pending.get() != Some(Uuid::from_bytes(request_id)) {
            return false;
        }
        imp.search.pending.set(None);
        if imp.search_entry.text().trim() != *imp.search.query.borrow() {
            // A change inside the debounce interval may be undone by the user.
            imp.search.query.borrow_mut().clear();
            return false;
        }
        if imp.signed_in.get()
            && let Ok(page) = &result
        {
            let mut membership = imp.search.membership.borrow_mut();
            for (key, &saved) in &page.in_library {
                membership
                    .entry(key.clone())
                    .or_default()
                    .saved
                    .get_or_insert(saved);
            }
        }
        match (imp.search.section.get(), result) {
            (None, Ok(page)) => self.show_search_overview(page),
            (Some(section), Ok(page)) => {
                self.append_search_section(&page, section, true);
                self.set_search_next(page.next.get(&section).copied());
            }
            (section, Err(message)) => {
                self.show_toast(&message);
                if section.is_some() {
                    self.set_search_next(imp.search.next.get());
                    imp.search_more.set_label(am_core::tr("Retry Loading"));
                } else {
                    imp.search_results_stack.set_visible_child_name("error");
                }
            }
        }
        true
    }

    fn set_search_next(&self, next: Option<u32>) {
        let imp = self.imp();
        imp.search.next.set(next);
        imp.search_more.set_visible(next.is_some());
        imp.search_more.set_sensitive(true);
        imp.search_more.set_label(am_core::tr("Show More Results"));
    }

    pub(super) fn in_search_section(&self) -> bool {
        let imp = self.imp();
        imp.search.section.get().is_some() && *imp.current_page.borrow() == SidebarPage::Search
    }

    pub(super) fn close_search_section(&self) {
        let imp = self.imp();
        imp.search.pending.set(None);
        imp.search.section.set(None);
        imp.search.shown.borrow_mut().clear();
        imp.search_results_stack.set_visible_child_name("list");
        clear_box_children(&imp.search_section_body);
        // Cards outside the first six top hits have no persistent add
        // button. Keep their membership until the query changes.
        for state in imp.search.membership.borrow_mut().values_mut() {
            state.buttons.retain(|b| b.upgrade().is_some());
        }
        self.prune_dead_thumb_slots();
    }

    fn open_search_section(&self, section: SearchSection) {
        let imp = self.imp();
        let page = imp.search.overview.borrow();
        imp.search.section.set(Some(section));
        imp.search.shown.borrow_mut().clear();
        imp.search_section_title.set_label(section.title());
        let (left, right) = if section == SearchSection::Songs {
            (TRACK_TABLE_LIST_MARGIN_START, TRACK_TABLE_LIST_MARGIN_END)
        } else {
            (TRACK_TABLE_CONTENT_MARGIN, TRACK_TABLE_CONTENT_MARGIN)
        };
        imp.search_section_body.set_margin_start(left);
        imp.search_section_body.set_margin_end(right);
        clear_box_children(&imp.search_section_body);
        self.append_search_section(&page, section, true);
        self.set_search_next(page.next.get(&section).copied());
        imp.search_section_scroll.vadjustment().set_value(0.0);
        imp.search_results_stack.set_visible_child_name("section");
    }

    #[cfg(test)]
    pub(super) fn set_search_results(&self, items: &[SearchResultItem]) {
        self.show_search_overview(SearchPage {
            items: items.to_vec(),
            ..Default::default()
        });
    }

    fn show_search_overview(&self, page: SearchPage) {
        let imp = self.imp();
        clear_box_children(&imp.search_results_cards_box);
        for section in page.sections() {
            self.append_search_section(&page, section, false);
        }
        *imp.search.overview.borrow_mut() = page;
        imp.search_results_scroll.vadjustment().set_value(0.0);
        imp.search_results_stack.set_visible_child_name(
            if imp.search_results_cards_box.first_child().is_some() {
                "list"
            } else {
                "empty"
            },
        );
    }

    fn search_shelf(&self, section: SearchSection) -> gtk::Box {
        let shelf = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let heading = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let label = gtk::Label::new(Some(section.title()));
        label.add_css_class("hesper-shelf-title");
        heading.append(&label);
        heading.append(&gtk::Image::from_icon_name("go-next-symbolic"));
        let button = gtk::Button::builder()
            .child(&heading)
            .halign(gtk::Align::Start)
            .css_classes(["flat", "hesper-search-heading"])
            .build();
        let weak = self.downgrade();
        button.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade() {
                win.open_search_section(section);
            }
        });
        shelf.append(&button);
        self.imp().search_results_cards_box.append(&shelf);
        shelf
    }

    fn append_search_section(&self, page: &SearchPage, section: SearchSection, full: bool) {
        let imp = self.imp();
        let container = if full {
            imp.search_section_body.get()
        } else {
            self.search_shelf(section)
        };
        let action: fn(SearchResultItem) -> UiAction = if imp.search_library.is_active() {
            UiAction::OpenLibraryItem
        } else {
            UiAction::OpenSearchResult
        };
        let existing = if full { container.first_child() } else { None };
        if section == SearchSection::Top {
            let grid: CoverGrid = glib::Object::builder()
                .property("min-column-width", 272)
                .property("max-columns", 3)
                .build();
            for item in page
                .top_hits(&imp.search.query.borrow())
                .into_iter()
                .take(if full { usize::MAX } else { 6 })
            {
                grid.append(&self.search_hit(item, action));
            }
            container.append(&grid);
            return;
        }
        // Top hits can also turn up on a later page of a typed result.
        let unseen = |id: &str| !full || imp.search.shown.borrow_mut().insert(id.to_owned());
        let items: Vec<_> = page
            .items
            .iter()
            .filter(|i| Some(i.kind) == section.kind() && unseen(&i.id))
            .cloned()
            .collect();
        if section == SearchSection::Songs {
            if full {
                let list = existing.and_downcast::<gtk::ListBox>().unwrap_or_else(|| {
                    let list = gtk::ListBox::builder()
                        .selection_mode(gtk::SelectionMode::None)
                        .css_classes(["hesper-track-table"])
                        .build();
                    self.append_track_table_header(&list);
                    container.append(&list);
                    list
                });
                let fallback = TrackRowMetadata::default();
                for item in &items {
                    list.append(&self.build_track_table_row(
                        item.search_track(&fallback),
                        TrackTableLayout::SearchSongs,
                        action(item.clone()),
                    ));
                }
            } else {
                let grid: CoverGrid = glib::Object::builder()
                    .property("min-column-width", 408)
                    .property("max-columns", if items.len() > 3 { 2 } else { 1 })
                    .property("column-spacing", 24)
                    .build();
                for block in items.chunks(3).take(2) {
                    let list = gtk::ListBox::builder()
                        .selection_mode(gtk::SelectionMode::None)
                        .css_classes(["hesper-search-results"])
                        .build();
                    self.append_catalog_result_rows(&list, block, action);
                    grid.append(&list);
                }
                container.append(&grid);
            }
            return;
        }
        let cards: gtk::Box = if full {
            existing.and_downcast::<gtk::Box>().unwrap_or_else(|| {
                let grid: CoverGrid = glib::Object::new();
                grid.add_css_class("hesper-cover-grid");
                container.append(&grid);
                grid.upcast()
            })
        } else {
            let rail = CoverRail::new();
            let scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::External)
                .vscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .child(&rail)
                .build();
            rail.bind_scrolled_window(&scroll);
            let overlay = build_horizontal_edge_pager_overlay(&scroll, false);
            overlay.add_css_class("hesper-cover-rail");
            container.append(&overlay);
            rail.upcast()
        };
        self.append_cover_buttons(&cards, &items, action);
        if let Some(media) = page.media.get(&section) {
            for item in media.iter().filter(|m| unseen(&m.id)) {
                cards.append(&self.search_media_card(item, section));
            }
        }
    }

    pub(super) fn search_result_cover(
        &self,
        row: &impl IsA<gtk::Widget>,
        art: &impl IsA<gtk::Widget>,
        track_id: &str,
        play: UiAction,
    ) -> gtk::Button {
        self.register_track_row_widget(track_id, row.as_ref());
        let cover = gtk::Overlay::builder().child(art).build();
        let hover = gtk::Image::builder()
            .icon_name("media-playback-start-symbolic")
            .pixel_size(16)
            .can_target(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .css_classes(["hesper-track-row-playback", "hesper-search-play-hint"])
            .build();
        cover.add_overlay(&hover);
        let indicator = crate::HesperEqIndicator::new();
        indicator.add_css_class("hesper-track-row-playback");
        self.register_track_row_indicator(track_id, &indicator, true);
        cover.add_overlay(&indicator);
        self.search_play_button(&cover, track_id, play)
    }

    pub(super) fn search_play_button(
        &self,
        cover: &impl IsA<gtk::Widget>,
        track_id: &str,
        play: UiAction,
    ) -> gtk::Button {
        let button = gtk::Button::builder()
            .child(cover)
            .valign(gtk::Align::Center)
            .focus_on_click(false)
            .tooltip_text(am_core::tr("Play"))
            .css_classes(["flat", "hesper-search-open", "hesper-search-play"])
            .build();
        let weak = self.downgrade();
        let id = track_id.to_owned();
        button.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade() {
                win.mark_track_loading(&id);
                win.emit_action(play.clone());
            }
        });
        button
    }

    fn search_hit(&self, hit: SearchHit<'_>, action: fn(SearchResultItem) -> UiAction) -> gtk::Box {
        // Keep the primary hit and its actions as sibling buttons. A menu
        // click must never also play the track or navigate to the detail.
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.add_css_class("hesper-search-hit");
        let (title, subtitle, artwork, is_artist, open) = match hit {
            SearchHit::Item(item) => (
                &item.title,
                &item.subtitle,
                &item.artwork_url,
                item.kind == SearchResultKind::Artist,
                action(item.clone()),
            ),
            SearchHit::Station(media, section) => (
                &media.title,
                &media.subtitle,
                &media.artwork_url,
                false,
                Self::search_media_action(media, section),
            ),
        };
        let body = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let art = self.create_bound_thumb(artwork.as_deref(), 60, "hesper-cover-card-art");
        if is_artist {
            art.add_css_class("hesper-search-avatar");
        }
        let open = if let SearchHit::Item(item) = hit
            && item.kind == SearchResultKind::Song
        {
            row.append(&self.search_result_cover(&row, &art, &item.id, open));
            item.search_track(&TrackRowMetadata::default()).open_album()
        } else {
            body.append(&art);
            open
        };
        let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        for (value, class) in [
            (title, "hesper-card-title"),
            (subtitle, "hesper-card-subtitle"),
        ] {
            let label = gtk::Label::builder()
                .label(value)
                .xalign(0.0)
                .single_line_mode(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .width_chars(1)
                .max_width_chars(1)
                .build();
            label.add_css_class(class);
            text.append(&label);
        }
        body.append(&text);
        let btn = gtk::Button::builder()
            .child(&body)
            .hexpand(true)
            .focus_on_click(false)
            .css_classes(["flat", "hesper-search-open"])
            .build();
        if let Some(prefetch) = detail_prefetch_for_open(open.clone()) {
            self.wire_detail_prefetch(&btn, move || Some(prefetch.clone()));
        }
        let tx = self.imp().action_tx.clone();
        btn.connect_clicked(move |_| {
            let _ = tx.try_send(open.clone());
        });
        row.append(&btn);
        match hit {
            SearchHit::Item(item) => row.append(&self.search_row_actions(&row, item)),
            SearchHit::Station(media, _) => {
                let target = Self::station_target(media);
                if context_menu::is_public_station_catalog_id(&media.id)
                    || matches!(&target, EntityContextTarget::Station { url: Some(_), .. })
                {
                    row.append(&self.search_entity_more(&row, move |_| Some(target.clone())));
                }
            }
        }
        row
    }

    fn search_entity_more(
        &self,
        row: &impl IsA<gtk::Widget>,
        target: impl Fn(&Self) -> Option<EntityContextTarget> + Clone + 'static,
    ) -> gtk::Button {
        let more = search_action_button("view-more-symbolic", am_core::tr("More"));
        let weak = self.downgrade();
        let for_button = target.clone();
        more.connect_clicked(move |button| {
            if let Some(win) = weak.upgrade()
                && let Some(target) = for_button(&win)
            {
                win.open_entity_context_menu_for_widget(button, target);
            }
        });
        self.attach_right_click_menu(row, move |win, rect| {
            if let Some(target) = target(win) {
                win.open_entity_context_menu_at(rect, target);
            }
        });
        more
    }

    pub(super) fn search_row_actions(
        &self,
        row: &impl IsA<gtk::Widget>,
        item: &SearchResultItem,
    ) -> gtk::Box {
        let group = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        group.add_css_class("hesper-search-actions");
        group.set_valign(gtk::Align::Center);
        let imp = self.imp();
        let track_target = (item.kind == SearchResultKind::Song)
            .then(|| self.track_menu_target(&item.search_track(&TrackRowMetadata::default())));
        if imp.signed_in.get()
            && !imp.search_library.is_active()
            && item.kind != SearchResultKind::Artist
        {
            let id = item.id.clone();
            let (saved, action) = match item.kind {
                SearchResultKind::Song => (
                    track_target
                        .as_ref()
                        .is_some_and(|t| t.library_id(&imp.track_table_state).is_some()),
                    UiAction::AddTrackToLibrary {
                        track_id: id.clone(),
                    },
                ),
                SearchResultKind::Album => (
                    id.starts_with("l."),
                    UiAction::AddAlbumToLibrary {
                        album_id: id.clone(),
                    },
                ),
                SearchResultKind::Playlist => (
                    self.search_playlist_library_id(&id).is_some(),
                    UiAction::AddPlaylistToLibrary {
                        playlist_id: id.clone(),
                    },
                ),
                SearchResultKind::Artist => unreachable!(),
            };
            let add = search_action_button("list-add-symbolic", am_core::tr("Add to Library"));
            add.add_css_class("hesper-search-add");
            let mut membership = imp.search.membership.borrow_mut();
            let state = membership.entry((item.kind, id)).or_default();
            add.set_visible(!state.saved.unwrap_or(saved));
            state.buttons.push(add.downgrade());
            let tx = imp.action_tx.clone();
            add.connect_clicked(move |_| {
                let _ = tx.try_send(action.clone());
            });
            group.append(&add);
        }
        let more = if let Some(target) = track_target {
            let button = self.build_track_menu(target.clone(), None);
            let weak = row.as_ref().downgrade();
            self.attach_right_click_menu(row, move |win, rect| {
                win.open_track_menu_at(weak.upgrade().as_ref(), rect, &target);
            });
            button
        } else {
            let item = item.clone();
            self.search_entity_more(row, move |win| win.entity_target_from_item(&item))
        };
        group.append(&more);
        group
    }

    pub(super) fn search_guest(&self) -> bool {
        !self.imp().signed_in.get() && *self.imp().current_page.borrow() == SidebarPage::Search
    }

    pub(super) fn search_saved(&self, kind: SearchResultKind, id: &str) -> bool {
        self.imp()
            .search
            .membership
            .borrow()
            .get(&(kind, id.to_owned()))
            .is_some_and(|state| state.saved == Some(true))
    }

    pub fn sync_search_add(&self, kind: SearchResultKind, id: &str, saved: bool) {
        let mut membership = self.imp().search.membership.borrow_mut();
        if !membership.is_empty()
            && let Some(state) = membership.get_mut(&(kind, id.to_owned()))
        {
            state.saved = Some(saved);
            for add in state.buttons.iter().filter_map(glib::WeakRef::upgrade) {
                add.set_visible(!saved);
            }
        }
    }

    pub(super) fn search_playlist_library_id(&self, id: &str) -> Option<String> {
        self.imp()
            .sidebar_playlists
            .borrow()
            .iter()
            .find(|p| p.id == id || p.catalog_id.as_deref() == Some(id))
            .map(|p| p.id.clone())
    }

    pub(super) fn sync_search_playlists(&self) {
        for ((kind, id), state) in self.imp().search.membership.borrow_mut().iter_mut() {
            if *kind == SearchResultKind::Playlist && self.search_playlist_library_id(id).is_some()
            {
                state.saved = Some(true);
                for add in state.buttons.iter().filter_map(glib::WeakRef::upgrade) {
                    add.set_visible(false);
                }
            }
        }
    }

    fn station_target(item: &SearchMedia) -> EntityContextTarget {
        EntityContextTarget::Station {
            id: item.id.clone(),
            url: item
                .url
                .clone()
                .filter(|u| u.starts_with("https://music.apple.com/")),
        }
    }

    fn search_media_action(item: &SearchMedia, section: SearchSection) -> UiAction {
        let apple_music_url = || {
            item.url
                .as_deref()
                .filter(|u| u.starts_with("https://music.apple.com/"))
                .map(str::to_owned)
        };
        if item.playable
            && matches!(
                section,
                SearchSection::Stations | SearchSection::RadioEpisodes
            )
        {
            UiAction::OpenDiscoveryItem(DiscoveryCardItem {
                badge: None,
                station_url: apple_music_url(),
                id: item.id.clone(),
                kind: DiscoveryCardKind::Station,
                title: item.title.clone(),
                subtitle: item.subtitle.clone(),
                artwork_url: item.artwork_url.clone(),
                is_library: false,
                has_portrait_artwork: false,
                has_wide_artwork: false,
            })
        } else if section == SearchSection::RadioEpisodes {
            UiAction::OpenRadioEpisode {
                title: item.title.clone(),
                url: apple_music_url(),
            }
        } else if let Some(target) = &item.browse_target {
            UiAction::OpenBrowseCategory {
                title: item.title.clone(),
                target: target.clone(),
            }
        } else {
            let url = apple_music_url().unwrap_or_else(|| {
                format!(
                    "https://music.apple.com/search?term={}",
                    glib::Uri::escape_string(&item.title, None, false)
                )
            });
            UiAction::OpenAppleMusic(url)
        }
    }

    fn search_media_card(&self, item: &SearchMedia, section: SearchSection) -> gtk::Button {
        let action = Self::search_media_action(item, section);
        let external = matches!(action, UiAction::OpenAppleMusic(_));
        let (button, _frame) = self.build_cover_card_button_with_frame(
            item.artwork_url.as_deref(),
            &item.title,
            &item.subtitle,
            CardGeometry::GridSquare,
            move || action.clone(),
        );
        if matches!(
            section,
            SearchSection::Stations | SearchSection::RadioEpisodes
        ) {
            let target = Self::station_target(item);
            self.attach_right_click_menu(&button, move |win, rect| {
                win.open_entity_context_menu_at(rect, target.clone());
            });
        }
        if external {
            button.set_tooltip_text(Some(am_core::tr("Open in Apple Music")));
        }
        button
    }
}

fn search_action_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .css_classes(["flat", "hesper-track-menu"])
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use SearchResultKind::*;

    fn item(kind: SearchResultKind, id: &str) -> SearchResultItem {
        SearchResultItem {
            kind,
            id: id.into(),
            title: format!("Title & {id}"),
            subtitle: "Artist".into(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        }
    }

    fn song_with_album(song: &str, album: &str) -> SearchResultItem {
        SearchResultItem {
            subtitle: "Artist — Record".into(),
            duration_ms: Some(185_000),
            track_row: Some(LibraryTrackRowMetadata {
                album: "Record".into(),
                row_metadata: TrackRowMetadata {
                    album_id: Some(album.into()),
                    ..Default::default()
                },
            }),
            ..item(Song, song)
        }
    }

    fn overview() -> SearchPage {
        let mut items: Vec<_> = (0..8).map(|id| item(Song, &id.to_string())).collect();
        items.extend([
            item(Artist, "artist"),
            item(Album, "album"),
            item(Playlist, "playlist"),
        ]);
        let media = [
            SearchSection::Stations,
            SearchSection::RadioEpisodes,
            SearchSection::RadioShows,
            SearchSection::Curators,
            SearchSection::Categories,
            SearchSection::RecordLabels,
        ]
        .into_iter()
        .map(|section| {
            let browse_target = matches!(
                section,
                SearchSection::RadioShows | SearchSection::Curators | SearchSection::Categories
            )
            .then(|| BrowseCategoryTargetUi::Curator(format!("c-{section:?}")));
            (
                section,
                vec![SearchMedia {
                    id: format!("media-{section:?}"),
                    title: "Item".into(),
                    subtitle: String::new(),
                    artwork_url: None,
                    url: None,
                    playable: section == SearchSection::Stations,
                    browse_target,
                }],
            )
        })
        .collect();
        SearchPage {
            section_order: Vec::new(),
            in_library: HashMap::new(),
            items,
            media,
            top: vec![
                (SearchSection::Artists, "artist".into()),
                (SearchSection::Songs, "2".into()),
            ],
            next: HashMap::from([(SearchSection::Songs, 8)]),
        }
    }

    #[test]
    fn overview_respects_explicit_order_and_keeps_unranked_groups() {
        use SearchSection::{RadioEpisodes, Stations, Top};
        let mut page = overview();
        assert!(
            page.sections().position(|s| s == RadioEpisodes)
                < page.sections().position(|s| s == Stations)
        );
        page.section_order = vec![Top, Stations, RadioEpisodes];
        assert_eq!(
            page.sections().take(3).collect::<Vec<_>>(),
            [Top, Stations, RadioEpisodes]
        );
        assert_eq!(page.sections().count(), 11);
    }

    #[test]
    fn ranking_keeps_api_order_and_interleaves_unranked_types() {
        fn items(page: &SearchPage) -> Vec<&SearchResultItem> {
            page.top_hits("title & album")
                .into_iter()
                .map(|hit| {
                    let SearchHit::Item(item) = hit else {
                        panic!("unexpected station")
                    };
                    item
                })
                .collect()
        }
        let mut page = overview();
        let hits = items(&page);
        assert_eq!(hits.len(), 11);
        assert_eq!(
            (&*hits[0].id, &*hits[1].id, &*hits[2].id),
            ("artist", "2", "album")
        );
        page.top.clear();
        let hits = items(&page);
        assert_eq!(
            (hits[0].kind, hits[1].kind, hits[2].kind, hits[3].kind),
            (Album, Song, Artist, Playlist)
        );
    }

    #[test]
    fn top_hits_paint_distinct_hover_and_press_in_both_grids() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperTopHitFeedbackTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(am_core::AtomicClockStore::new()));
            let imp = win.imp();
            win.navigate_to(SidebarPage::Search);
            win.show_search_overview(overview());
            let shelf = imp.search_results_cards_box.first_child().unwrap();
            let check = |grid: gtk::Widget| {
                grid.parent()
                    .and_downcast::<gtk::Box>()
                    .unwrap()
                    .remove(&grid);
                let idle = grid.first_child().unwrap();
                let hovered = idle.next_sibling().unwrap();
                let pressed = hovered.next_sibling().unwrap();
                hovered.set_state_flags(gtk::StateFlags::PRELIGHT, false);
                pressed.set_state_flags(gtk::StateFlags::PRELIGHT | gtk::StateFlags::ACTIVE, false);
                let host = gtk::Window::builder().child(&grid).build();
                host.add_css_class("hesper-window");
                host.present();
                grid.allocate(1120, 760, -1, None);
                // Sample the card's top padding, outside artwork, text and menu buttons.
                let alpha = |hit: &gtk::Widget| {
                    let bounds = hit.compute_bounds(&grid).unwrap();
                    let snap = gtk::Snapshot::new();
                    grid.snapshot_child(hit, &snap);
                    let mut mask =
                        gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, 1, 1).unwrap();
                    {
                        let cr = gtk::cairo::Context::new(&mask).unwrap();
                        cr.translate(
                            -f64::from(bounds.center().x()),
                            -f64::from(bounds.y() + 4.0),
                        );
                        snap.to_node().unwrap().draw(&cr);
                    }
                    mask.data().unwrap()[0]
                };
                let levels = [alpha(&idle), alpha(&hovered), alpha(&pressed)];
                host.close();
                assert!(levels[0] < levels[1] && levels[1] < levels[2], "{levels:?}");
            };
            check(shelf.last_child().unwrap());
            shelf
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            check(imp.search_section_body.first_child().unwrap());
            win.close();
        });
    }

    #[test]
    fn search_actions_fade_per_hit_and_keep_song_menus_visible() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperSearchHoverTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(am_core::AtomicClockStore::new()));
            win.set_signed_in(true);
            let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let songs = [item(Song, "1"), item(Song, "2")];
            let hits = songs.each_ref().map(|song| {
                let hit = win.search_hit(SearchHit::Item(song), UiAction::OpenSearchResult);
                body.append(&hit);
                hit
            });
            let list = gtk::ListBox::new();
            list.add_css_class("hesper-search-results");
            win.append_catalog_result_rows(&list, &songs, UiAction::OpenSearchResult);
            body.append(&list);
            // Set the initial state before mapping to sample the endpoints of the fade.
            hits[1].set_state_flags(gtk::StateFlags::PRELIGHT, false);
            list.row_at_index(1)
                .unwrap()
                .set_state_flags(gtk::StateFlags::PRELIGHT, false);
            let host = gtk::Window::builder().child(&body).build();
            host.present();
            body.allocate(560, 400, -1, None);
            let painted = |button: &gtk::Widget| {
                assert!(button.width() > 0 && button.is_focusable());
                let snapshot = gtk::Snapshot::new();
                button.parent().unwrap().snapshot_child(button, &snapshot);
                snapshot.to_node().is_some()
            };
            let membership = win.imp().search.membership.borrow();
            for (index, song) in songs.iter().enumerate() {
                let hovered = index == 1;
                let buttons = &membership[&(Song, song.id.clone())].buttons;
                assert_eq!(buttons.len(), 2);
                for button in buttons {
                    let add = button.upgrade().unwrap();
                    let more = add.next_sibling().unwrap();
                    let top = add.parent().unwrap().parent() == Some(hits[index].clone().upcast());
                    assert_eq!(painted(add.upcast_ref()), hovered);
                    assert_eq!(painted(&more), hovered || !top);
                }
            }
            host.close();
            win.close();
        });
    }

    #[test]
    fn search_actions_share_membership_and_keep_station_playback_separate() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            am_core::set_active_language(am_core::AppLanguage::En);
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperSearchActionsTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(am_core::AtomicClockStore::new()));
            let imp = win.imp();
            let rx = win.action_receiver();
            win.set_signed_in(true);
            win.navigate_to(SidebarPage::Search);
            imp.search_entry.set_text("Catalog");
            win.submit_search(true);
            let request = imp.search.pending.get().unwrap();
            let mut page = overview();
            page.media.get_mut(&SearchSection::Stations).unwrap()[0].id =
                am_core::live_track_id("ra.1");
            page.top = vec![
                (SearchSection::Songs, "2".into()),
                (SearchSection::Stations, "ra.1".into()),
                (SearchSection::Artists, "artist".into()),
                (SearchSection::Albums, "album".into()),
                (SearchSection::Playlists, "playlist".into()),
            ];
            page.items[2] = song_with_album("2", "100");
            page.in_library.insert((Album, "album".into()), true);
            page.in_library.insert((Song, "7".into()), true);
            assert!(win.complete_search(request.into_bytes(), Ok(page)));
            win.open_search_section(SearchSection::Songs);
            win.close_search_section();
            assert!(win.search_saved(Song, "7"));
            imp.content_stack.allocate(1120, 760, -1, None);
            let top = imp
                .search_results_cards_box
                .first_child()
                .unwrap()
                .last_child()
                .unwrap();
            let rows: Vec<_> =
                std::iter::successors(top.first_child(), WidgetExt::next_sibling).collect();
            let buttons =
                |index: usize| rows[index].last_child().and_downcast::<gtk::Box>().unwrap();
            let add = |index| {
                buttons(index)
                    .first_child()
                    .and_downcast::<gtk::Button>()
                    .unwrap()
            };
            let song = buttons(0);
            assert_eq!(song.spacing(), 6);
            assert_eq!(song.valign(), gtk::Align::Center);
            assert_eq!(add(0).icon_name().as_deref(), Some("list-add-symbolic"));
            assert!(add(0).get_visible());
            let cover = rows[0].first_child().and_downcast::<gtk::Button>().unwrap();
            let overlay = cover.child().and_downcast::<gtk::Overlay>().unwrap();
            let hint = overlay
                .child()
                .unwrap()
                .next_sibling()
                .and_downcast::<gtk::Image>()
                .unwrap();
            assert_eq!(
                hint.icon_name().as_deref(),
                Some("media-playback-start-symbolic")
            );
            assert!(!hint.can_target());
            let title = cover.next_sibling().and_downcast::<gtk::Button>().unwrap();
            let primary = title.compute_bounds(&top).unwrap();
            let actions = song.compute_bounds(&top).unwrap();
            assert_eq!(actions.x() - primary.x() - primary.width(), 12.0);
            assert!((actions.center().y() - primary.center().y()).abs() <= 1.0);
            assert_eq!(add(2).icon_name().as_deref(), Some("view-more-symbolic"));
            assert!(!add(3).get_visible());
            assert!(add(4).get_visible());
            while rx.try_recv().is_ok() {}
            cover.emit_clicked();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenSearchResult(i)) if i.kind == Song && i.id == "2")
            );
            title.emit_clicked();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenSearchResult(i)) if i.kind == Album && i.id == "100" && i.subtitle == "Artist")
            );
            assert!(rx.try_recv().is_err());
            add(0).emit_clicked();
            assert_eq!(
                rx.try_recv().unwrap(),
                UiAction::AddTrackToLibrary {
                    track_id: "2".into()
                }
            );
            win.sync_search_add(Song, "2", true);
            let both_hidden = || {
                let membership = imp.search.membership.borrow();
                let copies = &membership[&(Song, "2".into())].buttons;
                assert_eq!(copies.len(), 2);
                copies.iter().all(|b| !b.upgrade().unwrap().get_visible())
            };
            assert!(both_hidden());
            win.set_track_row_library_id("2", Some("i.saved"));
            assert!(both_hidden());
            win.set_track_row_library_id("2", None);
            assert!(!both_hidden());
            win.set_album_in_library("album", false);
            assert!(add(3).get_visible());
            add(3).emit_clicked();
            assert_eq!(
                rx.try_recv().unwrap(),
                UiAction::AddAlbumToLibrary {
                    album_id: "album".into()
                }
            );
            add(4).emit_clicked();
            assert_eq!(
                rx.try_recv().unwrap(),
                UiAction::AddPlaylistToLibrary {
                    playlist_id: "playlist".into()
                }
            );
            assert!(rx.try_recv().is_err());

            win.sync_search_add(Playlist, "playlist", true);
            assert!(!add(4).get_visible());
            win.set_sidebar_playlists(&[SidebarPlaylistItem {
                id: "p.1".into(),
                name: "Mix".into(),
                description: None,
                is_favorite_songs: false,
                can_edit: Some(false),
                can_delete: Some(true),
                catalog_id: Some("playlist".into()),
            }]);
            win.remove_playlist_from_library("p.1");
            assert!(add(4).get_visible());
            let station = &rows[1];
            station
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenDiscoveryItem(card)) if card.id == am_core::live_track_id("ra.1"))
            );
            station
                .last_child()
                .and_downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            let popover = win.entity_context_menu_popover().unwrap();
            let actions = context_menu::popover_stack(&popover)
                .visible_child()
                .unwrap();
            let copy = actions.first_child().and_downcast::<gtk::Button>().unwrap();
            assert_eq!(
                context_menu::button_menu_label(&copy).as_deref(),
                Some("Copy Link")
            );
            assert!(copy.next_sibling().is_none());
            copy.emit_clicked();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::CopyStationLink{station_id, ..}) if station_id == am_core::live_track_id("ra.1"))
            );
            win.apply_account_change(false);
            assert!(imp.search.membership.borrow().is_empty());
            assert!(imp.search_results_cards_box.first_child().is_none());
            let guest_request = imp.search.pending.get().unwrap();
            assert!(win.complete_search(guest_request.into_bytes(), Ok(overview())));
            assert!(imp.search.membership.borrow().is_empty());
            let guest_song = imp
                .search_results_cards_box
                .first_child()
                .unwrap()
                .last_child()
                .unwrap()
                .first_child()
                .unwrap()
                .next_sibling()
                .unwrap();
            let guest_actions = guest_song.last_child().unwrap();
            assert_eq!(guest_actions.first_child(), guest_actions.last_child());
            guest_actions
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            let menu = context_menu::popover_stack(&win.track_menu_popover())
                .visible_child()
                .unwrap();
            let labels: Vec<_> = std::iter::successors(menu.first_child(), WidgetExt::next_sibling)
                .filter(|w| w.get_visible())
                .filter_map(|w| w.downcast::<gtk::Button>().ok())
                .filter_map(|b| context_menu::button_menu_label(&b))
                .collect();
            assert_eq!(labels, ["View Credits", "Copy Link"]);
            win.close();
        });
    }

    #[test]
    fn search_navigation_rejects_stale_pages_and_preserves_group_playback() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperSearchNavigationTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(am_core::AtomicClockStore::new()));
            let imp = win.imp();
            let rx = win.action_receiver();
            let request = || loop {
                if let UiAction::SearchSubmitted(r) = rx.try_recv().unwrap() {
                    break r;
                }
            };
            win.navigate_to(SidebarPage::Search);
            imp.search_entry.set_text("Echo");
            win.submit_search(true);
            let catalog = request();
            assert!(!catalog.library);
            imp.search_library.set_active(true);
            assert_eq!(
                imp.search_results_stack.visible_child_name().as_deref(),
                Some("sign-in")
            );
            win.set_signed_in(true);
            let library = request();
            assert!(library.library);
            assert!(
                !win.complete_search(catalog.request_id.into_bytes(), Ok(SearchPage::default()))
            );
            let mut page = overview();
            page.items[0] = song_with_album("0", "l.record");
            assert!(win.complete_search(library.request_id.into_bytes(), Ok(page)));
            let shelves: Vec<_> = std::iter::successors(
                imp.search_results_cards_box.first_child(),
                WidgetExt::next_sibling,
            )
            .collect();
            assert_eq!(shelves.len(), 11);
            let find_first_button = |root: &gtk::Widget| {
                let mut stack = vec![root.clone()];
                while let Some(node) = stack.pop() {
                    if let Ok(btn) = node.clone().downcast::<gtk::Button>() {
                        return Some(btn);
                    }
                    let mut child = node.last_child();
                    while let Some(c) = child {
                        stack.push(c.clone());
                        child = c.prev_sibling();
                    }
                }
                None
            };
            let click_first_card = |shelf: &gtk::Widget| {
                while rx.try_recv().is_ok() {}
                let overlay = shelf.last_child().unwrap();
                let btn = find_first_button(&overlay).unwrap();
                btn.emit_clicked();
                rx.try_recv().unwrap()
            };
            assert!(matches!(
                click_first_card(&shelves[5]),
                UiAction::OpenRadioEpisode { url: None, .. }
            ));
            let mut media = SearchMedia {
                id: "ra.example".into(),
                title: "Episode".into(),
                subtitle: String::new(),
                artwork_url: None,
                url: None,
                playable: true,
                browse_target: None,
            };
            win.search_media_card(&media, SearchSection::RadioEpisodes)
                .emit_clicked();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenDiscoveryItem(card)) if card.kind == DiscoveryCardKind::Station && card.id == "ra.example")
            );
            media.browse_target = Some(BrowseCategoryTargetUi::RadioShow("123".into()));
            media.playable = false;
            win.search_media_card(&media, SearchSection::RadioShows)
                .emit_clicked();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenBrowseCategory {target: BrowseCategoryTargetUi::RadioShow(id), ..}) if id == "123")
            );
            assert!(matches!(
                click_first_card(&shelves[6]),
                UiAction::OpenDiscoveryItem(card) if card.kind == DiscoveryCardKind::Station
            ));
            assert!(matches!(
                click_first_card(&shelves[7]),
                UiAction::OpenBrowseCategory {
                    target: BrowseCategoryTargetUi::Curator(id),
                    ..
                } if id == "c-RadioShows"
            ));
            assert!(matches!(
                click_first_card(&shelves[8]),
                UiAction::OpenBrowseCategory {
                    target: BrowseCategoryTargetUi::Curator(id),
                    ..
                } if id == "c-Curators"
            ));
            assert!(matches!(
                click_first_card(&shelves[9]),
                UiAction::OpenBrowseCategory {
                    target: BrowseCategoryTargetUi::Curator(id),
                    ..
                } if id == "c-Categories"
            ));
            assert!(matches!(
                click_first_card(&shelves[10]),
                UiAction::OpenAppleMusic(url) if url.starts_with("https://music.apple.com/")
            ));
            let top = shelves[0].last_child().and_downcast::<CoverGrid>().unwrap();
            let cards: Vec<_> =
                std::iter::successors(top.first_child(), WidgetExt::next_sibling).collect();
            assert_eq!(cards.len(), 6);
            for (width, count) in [(1120, 3), (720, 2), (500, 1)] {
                imp.content_stack.allocate(width, 760, -1, None);
                let first_row = cards
                    .iter()
                    .filter(|card| card.compute_bounds(&top).unwrap().y() < 1.0)
                    .count();
                assert_eq!(first_row, count, "at {width}px");
            }
            let songs = shelves[3].last_child().unwrap();
            let first = songs.first_child().and_downcast::<gtk::ListBox>().unwrap();
            assert!(first.row_at_index(2).is_some() && first.row_at_index(3).is_none());
            assert!(first.next_sibling().is_some());
            // Verify song rows enforce single-line ellipsis, zero blank star indent,
            // and no redundant standalone trailing play button.
            let song_row = first.row_at_index(0).unwrap();
            let header = song_row.first_child().unwrap();
            let prefix_box = header.first_child().unwrap();
            let first_prefix = prefix_box.first_child().unwrap();
            assert!(
                !first_prefix.has_css_class("hesper-track-star"),
                "search song row must not prepend a blank star indent"
            );
            let mut title_box = prefix_box.next_sibling();
            while let Some(node) = title_box {
                if node.has_css_class("title") {
                    title_box = Some(node);
                    break;
                }
                title_box = node.next_sibling();
            }
            let title_label = title_box
                .and_then(|b| b.first_child())
                .and_downcast::<gtk::Label>()
                .expect("song row title label");
            assert!(title_label.is_single_line_mode());
            assert!(!title_label.wraps());
            assert_eq!(title_label.lines(), 1);
            assert_eq!(title_label.ellipsize(), gtk::pango::EllipsizeMode::End);
            let mut suffix_stack = vec![header.last_child().unwrap()];
            while let Some(node) = suffix_stack.pop() {
                if let Some(label) = node.downcast_ref::<gtk::Label>() {
                    assert_ne!(label.text().as_str(), format_duration_ms(185_000));
                }
                if let Ok(btn) = node.clone().downcast::<gtk::Button>() {
                    assert_ne!(
                        btn.icon_name().as_deref(),
                        Some("media-playback-start-symbolic"),
                        "search song row must not have redundant trailing play button"
                    );
                }
                let mut child = node.first_child();
                while let Some(c) = child {
                    suffix_stack.push(c.clone());
                    child = c.next_sibling();
                }
            }
            // Long titles in search song rows must never wrap to 2 lines and distort row height.
            let long_items = vec![
                SearchResultItem {
                    title: "Very Long Song Title That Must Ellipsize On One Single Line Without Wrapping Across Left And Right Columns".into(),
                    ..item(Song, "long-0")
                },
                SearchResultItem {
                    title: "Short".into(),
                    ..item(Song, "short-1")
                },
            ];
            let test_list = gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .css_classes(["hesper-search-results"])
                .build();
            win.append_catalog_result_rows(&test_list, &long_items, UiAction::OpenLibraryItem);
            test_list.allocate(400, 300, -1, None);
            assert_eq!(
                test_list.row_at_index(0).unwrap().height(),
                test_list.row_at_index(1).unwrap().height(),
                "long and short song rows must share exact height"
            );
            while rx.try_recv().is_ok() {}
            first_prefix
                .downcast_ref::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenLibraryItem(hit)) if hit.kind == Song && hit.id == "0")
            );
            song_row.activate();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenLibraryItem(hit)) if hit.kind == Album && hit.id == "l.record" && hit.subtitle == "Artist")
            );
            assert!(rx.try_recv().is_err());
            shelves[3]
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            assert!(win.in_search_section() && imp.content_back_button.get_visible());
            let list = imp
                .search_section_body
                .first_child()
                .and_downcast::<gtk::ListBox>()
                .unwrap();
            assert!(list.has_css_class("hesper-track-table"));
            assert!(
                list.row_at_index(0)
                    .unwrap()
                    .has_css_class("hesper-track-table-header")
            );
            assert!(list.row_at_index(8).is_some() && list.row_at_index(9).is_none());
            let row = list.row_at_index(1).unwrap();
            let grid = row
                .child()
                .unwrap()
                .last_child()
                .and_downcast::<gtk::Grid>()
                .unwrap();
            for (column, expected) in [(3, "Artist"), (4, "Record")] {
                let label = grid
                    .child_at(column, 0)
                    .unwrap()
                    .first_child()
                    .and_downcast::<gtk::Label>()
                    .unwrap();
                assert_eq!(label.text().as_str(), expected);
            }
            let time = grid.child_at(5, 0).and_downcast::<gtk::Label>().unwrap();
            assert_eq!(time.text().as_str(), format_duration_ms(185_000));
            grid.child_at(1, 0)
                .and_downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenLibraryItem(hit)) if hit.kind == Song && hit.id == "0")
            );
            row.emit_activate();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenLibraryItem(hit)) if hit.kind == Album && hit.id == "l.record")
            );
            list.row_at_index(2).unwrap().emit_activate();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::OpenTrackRelated { track_id, kind: Album, .. }) if track_id == "1")
            );
            assert!(rx.try_recv().is_err());
            imp.search_more.emit_clicked();
            let more = request();
            assert_eq!((more.section, more.offset), (Some(SearchSection::Songs), 8));
            assert!(more.library && !imp.search_more.is_sensitive());
            assert!(win.complete_search(
                more.request_id.into_bytes(),
                Ok(SearchPage {
                    items: vec![item(Song, "7"), item(Song, "8")],
                    next: HashMap::from([(SearchSection::Songs, 10)]),
                    ..Default::default()
                })
            ));
            assert!(list.row_at_index(9).is_some() && list.row_at_index(10).is_none());
            imp.search_more.emit_clicked();
            let pending = request();
            win.navigate_back();
            assert_eq!(
                imp.search_results_stack.visible_child_name().as_deref(),
                Some("list")
            );
            assert_eq!(
                imp.search_results_cards_box.first_child(),
                Some(shelves[0].clone())
            );
            assert!(
                !win.complete_search(pending.request_id.into_bytes(), Ok(SearchPage::default()))
            );
            win.submit_search(true);
            let stale = request();
            imp.search_entry.set_text("");
            assert!(!win.complete_search(stale.request_id.into_bytes(), Ok(overview())));
            assert_eq!(
                imp.search_results_stack.visible_child_name().as_deref(),
                Some("landing")
            );
            win.close();
        });
    }
}
