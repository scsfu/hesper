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

    fn kind(self) -> Option<SearchResultKind> {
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
    pub top: Vec<(SearchResultKind, String)>,
    pub media: HashMap<SearchSection, Vec<SearchMedia>>,
    pub next: HashMap<SearchSection, u32>,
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

    fn top_hits(&self, query: &str) -> Vec<SearchResultItem> {
        let mut seen = HashSet::new();
        let mut hits = Vec::new();
        let mut push = |item: &SearchResultItem| {
            if seen.insert((item.kind, item.id.clone())) {
                hits.push(item.clone());
            }
        };
        for (kind, id) in &self.top {
            if let Some(item) = self.items.iter().find(|i| i.kind == *kind && i.id == *id) {
                push(item);
            }
        }
        // Library and some storefronts return only per-type rankings. Break
        // ties by exact title match, then interleave equal ranks across types.
        if self.top.len() < 6 {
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
                push(item);
            }
        }
        hits
    }

    fn has(&self, section: SearchSection) -> bool {
        if section == SearchSection::Top {
            return !self.items.is_empty();
        }
        self.items.iter().any(|i| Some(i.kind) == section.kind())
            || self.media.get(&section).is_some_and(|v| !v.is_empty())
    }
}

#[derive(Default)]
pub(super) struct SearchState {
    query: RefCell<String>,
    overview: RefCell<SearchPage>,
    section: Cell<Option<SearchSection>>,
    pending: Cell<Option<Uuid>>,
    next: Cell<Option<u32>>,
    shown: RefCell<HashSet<String>>,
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
        self.prune_dead_thumb_slots();
    }

    fn open_search_section(&self, section: SearchSection) {
        let imp = self.imp();
        let page = imp.search.overview.borrow();
        imp.search.section.set(Some(section));
        imp.search.shown.borrow_mut().clear();
        imp.search_section_title.set_label(section.title());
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
            let new_list = || {
                gtk::ListBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .css_classes(["hesper-search-results"])
                    .build()
            };
            if full {
                let list = existing.and_downcast::<gtk::ListBox>().unwrap_or_else(|| {
                    let list = new_list();
                    container.append(&list);
                    list
                });
                self.append_catalog_result_rows(&list, &items, action);
            } else {
                let grid: CoverGrid = glib::Object::builder()
                    .property("min-column-width", 408)
                    .property("max-columns", if items.len() > 3 { 2 } else { 1 })
                    .property("column-spacing", 24)
                    .build();
                for block in items.chunks(3).take(2) {
                    let list = new_list();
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

    fn search_hit(
        &self,
        item: SearchResultItem,
        action: fn(SearchResultItem) -> UiAction,
    ) -> gtk::Button {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let art = self.create_bound_thumb(item.artwork_url.as_deref(), 60, "hesper-cover-card-art");
        if item.kind == SearchResultKind::Artist {
            art.add_css_class("hesper-search-avatar");
        }
        row.append(&art);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        for (value, class) in [
            (&item.title, "hesper-card-title"),
            (&item.subtitle, "hesper-card-subtitle"),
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
        row.append(&text);
        let btn = gtk::Button::builder()
            .child(&row)
            .css_classes(["flat", "hesper-search-hit"])
            .build();
        if let Some(prefetch) = detail_prefetch_for_open(action(item.clone())) {
            self.wire_detail_prefetch(&btn, move || Some(prefetch.clone()));
        }
        let tx = self.imp().action_tx.clone();
        btn.connect_clicked(move |_| {
            let _ = tx.try_send(action(item.clone()));
        });
        btn
    }

    fn search_media_card(&self, item: &SearchMedia, section: SearchSection) -> gtk::Button {
        let apple_music_url = || {
            item.url
                .as_deref()
                .filter(|u| u.starts_with("https://music.apple.com/"))
                .map(str::to_owned)
        };
        let action = if item.playable
            && matches!(
                section,
                SearchSection::Stations | SearchSection::RadioEpisodes
            ) {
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
        };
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
            let target = EntityContextTarget::Station {
                id: item.id.clone(),
                url: apple_music_url(),
            };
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
            items,
            media,
            top: vec![(Artist, "artist".into()), (Song, "2".into())],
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
        let mut page = overview();
        let hits = page.top_hits("title & album");
        assert_eq!(hits.len(), 11);
        assert_eq!(
            (&*hits[0].id, &*hits[1].id, &*hits[2].id),
            ("artist", "2", "album")
        );
        page.top.clear();
        let hits = page.top_hits("title & album");
        assert_eq!(
            (hits[0].kind, hits[1].kind, hits[2].kind, hits[3].kind),
            (Album, Song, Artist, Playlist)
        );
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
            assert!(win.complete_search(library.request_id.into_bytes(), Ok(overview())));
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
            first.row_at_index(0).unwrap().activate();
            assert!(matches!(rx.try_recv(), Ok(UiAction::OpenLibraryItem(hit)) if hit.id == "0"));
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
            assert!(list.row_at_index(7).is_some());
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
            assert!(list.row_at_index(8).is_some() && list.row_at_index(9).is_none());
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
