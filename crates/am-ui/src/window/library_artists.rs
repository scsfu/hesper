use super::*;

impl HesperWindow {
    pub fn reset_library_artists(&self) {
        let imp = self.imp();
        self.select_library_artist(None);
        clear_list_box(&imp.library_artists_list);
        imp.library_tab_caches.borrow_mut()[LibraryTab::Artists.index()] =
            LibraryTabCacheSlot::default();
        imp.library_artists_stack.set_visible_child_name("empty");
    }

    pub(super) fn wire_library_artists(&self) {
        let imp = self.imp();
        // The master scrollbar floats in the gutter between the row and the divider.
        let vadj = imp.library_artists_master_scroll.vadjustment();
        imp.library_artists_master_scrollbar
            .set_adjustment(Some(&vadj));
        let sync_scrollbar_visibility = |adj: &gtk::Adjustment, sb: &gtk::Scrollbar| {
            let scrollable = adj.upper() > adj.page_size() + 1.0;
            sb.set_visible(scrollable);
        };
        sync_scrollbar_visibility(&vadj, &imp.library_artists_master_scrollbar);
        let sb_weak = imp.library_artists_master_scrollbar.downgrade();
        vadj.connect_upper_notify(move |adj| {
            if let Some(sb) = sb_weak.upgrade() {
                sync_scrollbar_visibility(adj, &sb);
            }
        });
        let sb_weak = imp.library_artists_master_scrollbar.downgrade();
        vadj.connect_page_size_notify(move |adj| {
            if let Some(sb) = sb_weak.upgrade() {
                sync_scrollbar_visibility(adj, &sb);
            }
        });
        let weak = self.downgrade();
        imp.library_artists_panes_overlay
            .connect_get_child_position(move |overlay, child| {
                let win = weak.upgrade()?;
                let imp = win.imp();
                if child != &*imp.library_artists_master_scrollbar {
                    return None;
                }
                let sb_w = child
                    .measure(gtk::Orientation::Horizontal, -1)
                    .1
                    .clamp(4, 6);
                let (divider_left_x, y, height) = imp
                    .library_artists_divider
                    .compute_bounds(overlay)
                    .map(|b| {
                        (
                            b.x(),
                            b.y().round() as i32,
                            b.height().round().max(1.0) as i32,
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            imp.library_artists_master_scroll.width() as f32,
                            0,
                            (overlay.height() - 12).max(1),
                        )
                    });
                let x = divider_left_x.round() as i32 - 2 - sb_w;
                Some(gdk::Rectangle::new(x, y, sb_w, height))
            });

        let weak = self.downgrade();
        imp.library_artists_list
            .connect_row_selected(move |_, row| {
                if let (Some(win), Some(row)) = (weak.upgrade(), row) {
                    let item = win.imp().library_tab_caches.borrow()[LibraryTab::Artists.index()]
                        .items
                        .get(row.index() as usize)
                        .cloned();
                    win.select_library_artist(item);
                }
            });
        let weak = self.downgrade();
        imp.library_artist_open.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade()
                && let Some(mut item) = win.imp().library_artist_selection.borrow().clone()
                && let Some(catalog_id) = win.imp().library_artist_catalog_id.borrow().clone()
            {
                item.id = catalog_id;
                win.emit_action(UiAction::OpenSearchResult(item));
            }
        });
        for (button, shuffle) in [
            (&imp.library_artist_play, false),
            (&imp.library_artist_shuffle, true),
        ] {
            let weak = self.downgrade();
            button.connect_clicked(move |_| {
                if let Some(win) = weak.upgrade()
                    && let Some(item) = win.imp().library_artist_selection.borrow().as_ref()
                {
                    win.emit_action(UiAction::PlayLibraryArtist {
                        name: item.title.clone(),
                        albums: win.imp().library_artist_album_ids.borrow().clone(),
                        shuffle,
                    });
                }
            });
        }
        let weak = self.downgrade();
        imp.library_artist_favorite.connect_clicked(move |button| {
            if let Some(win) = weak.upgrade()
                && let Some(artist_id) = win.imp().library_artist_catalog_id.borrow().clone()
                && let Some(favorite) = win.imp().library_artist_is_favorite.get()
            {
                button.set_sensitive(false);
                win.emit_action(UiAction::ToggleArtistFavorite {
                    artist_id,
                    favorite: !favorite,
                });
            }
        });
        let weak = self.downgrade();
        imp.library_artist_more.connect_clicked(move |button| {
            if let Some(win) = weak.upgrade()
                && let Some(item) = win.imp().library_artist_selection.borrow().clone()
            {
                let imp = win.imp();
                let catalog_id = imp.library_artist_catalog_id.borrow().clone();
                let target = EntityContextTarget::Artist {
                    id: item.id,
                    show_go_to_artist: false,
                    catalog_id,
                    title: item.title,
                    is_favorite: imp.library_artist_is_favorite.get(),
                    show_play_actions: false,
                    show_suggest_less: false,
                };
                win.open_entity_context_menu_for_widget(button, target);
            }
        });
    }

    pub(super) fn append_library_artist_rows(&self, items: &[SearchResultItem]) {
        for item in items {
            let row = gtk::ListBoxRow::new();
            row.add_css_class("hesper-library-artist-row");
            let child = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let avatar = self.create_bound_thumb(
                item.artwork_url.as_deref(),
                34,
                "hesper-library-artist-avatar",
            );
            let avatar_box = gtk::Overlay::builder().child(&avatar).build();
            if item.artwork_url.is_none() {
                let icon = gtk::Image::from_icon_name("avatar-default-symbolic");
                icon.set_pixel_size(16);
                icon.set_halign(gtk::Align::Center);
                icon.set_valign(gtk::Align::Center);
                avatar_box.add_overlay(&icon);
            }
            if self.is_artist_pinned(&item.id) {
                // Keep the full name column available even for pinned artists.
                let pin = gtk::Image::from_icon_name("view-pin-symbolic");
                pin.set_pixel_size(10);
                pin.set_halign(gtk::Align::End);
                pin.set_valign(gtk::Align::End);
                pin.set_can_target(false);
                pin.add_css_class("hesper-library-artist-pin");
                avatar_box.add_overlay(&pin);
            }
            child.append(&avatar_box);
            let name_lbl = gtk::Label::builder()
                .label(&item.title)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            child.append(&name_lbl);
            row.set_child(Some(&child));
            let artist_item = item.clone();
            self.attach_right_click_menu(&row, move |win, rect| {
                if let Some(target) = win.entity_target_from_item(&artist_item) {
                    win.open_entity_context_menu_at(rect, target);
                }
            });
            self.imp().library_artists_list.append(&row);
        }
    }

    pub(super) fn select_library_artist(&self, item: Option<SearchResultItem>) {
        let imp = self.imp();
        let request = imp.library_artist_request.get().wrapping_add(1);
        imp.library_artist_request.set(request);
        clear_box_children(imp.library_artist_albums.upcast_ref());
        imp.library_artist_album_ids.borrow_mut().clear();
        imp.library_artist_catalog_id.borrow_mut().take();
        self.set_library_artist_favorite(None);
        imp.library_artist_status.set_visible(false);
        imp.library_artist_play.set_sensitive(false);
        imp.library_artist_shuffle.set_sensitive(false);
        imp.library_artist_more.set_sensitive(item.is_some());
        imp.library_artist_open.set_visible(false);
        imp.library_artist_chevron.set_visible(false);
        imp.library_artist_plain_name.set_visible(item.is_some());
        imp.library_artist_loading.set_visible(item.is_some());
        *imp.library_artist_selection.borrow_mut() = item.clone();
        if let Some(item) = item {
            imp.library_artist_name.set_label(&item.title);
            imp.library_artist_plain_name.set_label(&item.title);
            self.emit_action(UiAction::LoadLibraryArtist {
                id: item.id,
                request,
            });
        } else {
            imp.library_artist_name.set_label("");
            imp.library_artist_plain_name.set_label("");
        }
    }

    pub fn set_library_artist(
        &self,
        request: u64,
        identity: Option<(Option<String>, bool)>,
        albums: Option<Result<Vec<SearchResultItem>, String>>,
    ) {
        let imp = self.imp();
        if request != imp.library_artist_request.get() || !imp.signed_in.get() {
            return;
        }
        if let Some((catalog_id, favorite)) = identity {
            let mapped = catalog_id.is_some();
            imp.library_artist_open.set_visible(mapped);
            imp.library_artist_chevron.set_visible(mapped);
            imp.library_artist_plain_name.set_visible(!mapped);
            self.set_library_artist_favorite(catalog_id.as_ref().map(|_| favorite));
            *imp.library_artist_catalog_id.borrow_mut() = catalog_id;
        }
        if let Some(albums) = albums {
            imp.library_artist_loading.set_visible(false);
            clear_box_children(imp.library_artist_albums.upcast_ref());
            let status = match albums {
                Ok(albums) => {
                    let has_albums = !albums.is_empty();
                    *imp.library_artist_album_ids.borrow_mut() =
                        albums.iter().map(|album| album.id.clone()).collect();
                    imp.library_artist_play.set_sensitive(has_albums);
                    imp.library_artist_shuffle.set_sensitive(has_albums);
                    self.prune_dead_thumb_slots();
                    self.append_square_cover_cards(
                        &imp.library_artist_albums,
                        &albums,
                        UiAction::OpenLibraryItem,
                    );
                    (!has_albums).then(|| am_core::tr("No saved albums for this artist").to_owned())
                }
                Err(message) => Some(message),
            };
            imp.library_artist_status.set_visible(status.is_some());
            if let Some(status) = status {
                imp.library_artist_status.set_label(&status);
            }
        }
    }

    pub(super) fn set_library_artist_favorite(&self, favorite: Option<bool>) {
        let imp = self.imp();
        imp.library_artist_is_favorite.set(favorite);
        let selected = favorite == Some(true);
        imp.library_artist_favorite
            .set_sensitive(favorite.is_some());
        imp.library_artist_favorite_icon
            .set_icon_name(Some(if selected {
                "starred-symbolic"
            } else {
                "hesper-artist-star-outline-symbolic"
            }));
        if selected {
            imp.library_artist_favorite.add_css_class("is-favorited");
        } else {
            imp.library_artist_favorite.remove_css_class("is-favorited");
        }
        imp.library_artist_favorite
            .set_tooltip_text(Some(if selected {
                am_core::tr("Unfavorite Artist")
            } else {
                am_core::tr("Favorite Artist")
            }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::AtomicClockStore;

    fn item(id: &str, title: &str, kind: SearchResultKind) -> SearchResultItem {
        SearchResultItem {
            id: id.into(),
            kind,
            title: title.into(),
            subtitle: String::new(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        }
    }

    #[test]
    fn library_artist_panels_follow_selection_and_ignore_stale_results() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperLibraryArtistsTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            win.restore_startup_page(SidebarPage::LibraryArtists);
            let rx = win.action_receiver();
            while rx.try_recv().is_ok() {}
            let alpha = item("r.alpha", "Alpha", SearchResultKind::Artist);
            let beta = item(
                "r.beta",
                &"Beta with a long artist name ".repeat(4),
                SearchResultKind::Artist,
            );
            let mut library = LibraryViewModel {
                tab: LibraryTab::Artists,
                signed_in: true,
                items: vec![alpha.clone(), beta.clone()],
                ..Default::default()
            };
            win.set_library(&library);
            let imp = win.imp();
            assert_eq!(imp.library_artists_list.selected_row().unwrap().index(), 0);
            assert_eq!(imp.library_artist_name.label(), alpha.title);
            let Ok(UiAction::LoadLibraryArtist {
                id,
                request: alpha_request,
            }) = rx.try_recv()
            else {
                panic!("the first artist should load automatically");
            };
            assert_eq!(id, alpha.id);

            imp.library_artists_list
                .select_row(imp.library_artists_list.row_at_index(1).as_ref());
            let Ok(UiAction::LoadLibraryArtist {
                id,
                request: beta_request,
            }) = rx.try_recv()
            else {
                panic!("selecting a different row should load its artist");
            };
            assert_eq!(id, beta.id);
            assert_eq!(imp.library_artist_name.label(), beta.title);
            win.set_library_artist(
                alpha_request,
                Some((Some("101".into()), false)),
                Some(Ok(Vec::new())),
            );
            assert!(imp.library_artist_loading.get_visible());
            assert!(!imp.library_artist_favorite.is_sensitive());
            assert!(imp.library_artist_more.is_sensitive());
            assert!(!imp.library_artist_open.get_visible());
            assert!(imp.library_artist_plain_name.get_visible());
            win.set_library_artist(beta_request, Some((None, false)), None);
            imp.library_artist_open.emit_clicked();
            assert!(rx.try_recv().is_err());

            let album = item("l.album", "Saved album", SearchResultKind::Album);
            win.set_library_artist(
                beta_request,
                Some((Some("202".into()), false)),
                Some(Ok(vec![album.clone()])),
            );
            assert!(!imp.library_artist_loading.get_visible());
            assert!(imp.library_artist_play.is_sensitive());
            assert!(imp.library_artist_shuffle.is_sensitive());
            assert!(imp.library_artist_favorite.is_sensitive());
            assert!(imp.library_artist_more.is_sensitive());
            assert_eq!(imp.library_artist_favorite_icon.pixel_size(), 20);

            let overlay = &*imp.library_artists_panes_overlay;
            let panes = &*imp.library_artists_panes;
            let master = &*imp.library_artists_master_scroll;
            let detail = &*imp.library_artists_detail_scroll;
            let minimum = overlay.measure(gtk::Orientation::Horizontal, -1).0;
            assert!(minimum <= 500, "artist panes need {minimum}px");
            assert_ne!(master.vadjustment(), detail.vadjustment());
            overlay.allocate(760, 640, -1, None);
            assert_eq!(master.width(), SIDEBAR_WIDTH_PX);
            assert!(master.width() < detail.width());

            // Check both sides of the thin scrollbar against actual allocated bounds.
            master
                .vadjustment()
                .configure(0.0, 0.0, 2000.0, 20.0, 200.0, 640.0);
            assert!(imp.library_artists_master_scrollbar.get_visible());
            overlay.allocate(760, 640, -1, None);
            let div_bounds = imp.library_artists_divider.compute_bounds(overlay).unwrap();
            let sb_bounds = imp
                .library_artists_master_scrollbar
                .compute_bounds(overlay)
                .unwrap();
            let sb_right_to_divider = div_bounds.x() - (sb_bounds.x() + sb_bounds.width());
            assert!((3.0..=4.0).contains(&sb_bounds.width()));
            let artist_row = imp.library_artists_list.selected_row().unwrap();
            let artist_row_bounds = artist_row.compute_bounds(overlay).unwrap();
            let avatar = artist_row.child().unwrap().first_child().unwrap();
            let name = avatar
                .next_sibling()
                .unwrap()
                .compute_bounds(overlay)
                .unwrap();
            let frame = avatar
                .first_child()
                .unwrap()
                .compute_bounds(overlay)
                .unwrap();
            let avatar_x = frame.x();
            assert_eq!(avatar_x, TRACK_TABLE_CONTENT_MARGIN as f32);
            assert_eq!(avatar_x - artist_row_bounds.x(), 6.0);
            assert_eq!(frame.y() - artist_row_bounds.y(), 6.0);
            assert_eq!(artist_row_bounds.height() - frame.height(), 12.0);
            assert_eq!(
                artist_row_bounds.x() + artist_row_bounds.width() - name.x() - name.width(),
                6.0
            );
            let row_to_sb = sb_bounds.x() - artist_row_bounds.x() - artist_row_bounds.width();
            assert_eq!(sb_right_to_divider, 2.0);
            assert_eq!(row_to_sb, 24.0);

            imp.library_artist_open.emit_clicked();
            let mut catalog_artist = beta.clone();
            catalog_artist.id = "202".into();
            assert_eq!(
                rx.try_recv(),
                Ok(UiAction::OpenSearchResult(catalog_artist))
            );
            let album_card = imp
                .library_artist_albums
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            let title_x = imp.library_artist_name.compute_bounds(detail).unwrap().x();
            let artwork = album_card.first_child().unwrap().first_child().unwrap();
            let artwork_bounds = artwork.compute_bounds(detail).unwrap();
            let artwork_x = artwork_bounds.x();
            let actions = imp.library_artist_more.compute_bounds(detail).unwrap();
            assert_eq!(title_x, TRACK_TABLE_CONTENT_MARGIN as f32);
            assert_eq!(div_bounds.x() - name.x() - name.width(), artwork_x);
            assert_eq!(
                artwork_x, title_x,
                "the first artist album cover should align with the artist heading"
            );
            assert_eq!(
                artwork_x - album_card.compute_bounds(detail).unwrap().x(),
                8.0
            );
            let actions_box = imp
                .library_artist_more
                .parent()
                .and_downcast::<gtk::Box>()
                .unwrap();
            assert_eq!(
                actions_box.spacing(),
                8,
                "library artist 4 circular action buttons should have 8px spacing"
            );
            assert!(
                (actions.width() - 32.0).abs() <= 0.5 && (actions.height() - 32.0).abs() <= 0.5,
                "library artist action buttons should be 32x32 circles, got {}x{}",
                actions.width(),
                actions.height()
            );
            // Match the visible avatar edge, independent of the selection capsule's padding.
            let more_right_margin = detail.width() as f32 - (actions.x() + actions.width());
            assert_eq!(more_right_margin, avatar_x);

            // Artist name link must be a pure flat text link (zero horizontal padding box),
            // align its header row flush with the left scroll area top, and keep a 16px gap below.
            imp.library_artist_name.set_label("(G)I-DLE");
            panes.allocate(760, 640, -1, None);
            overlay.allocate(760, 640, -1, None);
            let master_in_panes = master.compute_bounds(panes).unwrap();
            let detail_header_in_panes = imp
                .library_artist_play
                .parent()
                .and_then(|p| p.parent())
                .unwrap()
                .compute_bounds(panes)
                .unwrap();
            let albums_in_panes = imp.library_artist_albums.compute_bounds(panes).unwrap();
            assert!(
                (detail_header_in_panes.y() - master_in_panes.y()).abs() <= 0.5,
                "right-pane artist header top ({}) must align flush with left scroll area top ({})",
                detail_header_in_panes.y(),
                master_in_panes.y()
            );
            let header_to_albums_gap = albums_in_panes.y()
                - (detail_header_in_panes.y() + detail_header_in_panes.height());
            assert!(
                (header_to_albums_gap - 16.0).abs() <= 0.5,
                "gap from artist header row to albums grid should be 16px, got {header_to_albums_gap}px"
            );
            let open_bounds = imp.library_artist_open.compute_bounds(detail).unwrap();
            let name_bounds = imp.library_artist_name.compute_bounds(detail).unwrap();
            let chevron_bounds = imp.library_artist_chevron.compute_bounds(detail).unwrap();
            let left_pad = name_bounds.x() - open_bounds.x();
            let right_pad = (open_bounds.x() + open_bounds.width())
                - (chevron_bounds.x() + chevron_bounds.width());
            assert!(
                left_pad.abs() <= 0.5 && right_pad.abs() <= 0.5,
                "flat artist text link must have zero horizontal hover box padding, got left={left_pad}px right={right_pad}px"
            );
            assert!(
                open_bounds.width() < (detail.width() as f32) * 0.45,
                "short artist pill button should wrap tightly, got {}px in {}px detail pane",
                open_bounds.width(),
                detail.width()
            );
            imp.library_artist_name.set_label(&beta.title);
            overlay.allocate(760, 640, -1, None);
            album_card.emit_clicked();
            assert_eq!(rx.try_recv(), Ok(UiAction::OpenLibraryItem(album.clone())));
            for (button, shuffle) in [
                (&imp.library_artist_play, false),
                (&imp.library_artist_shuffle, true),
            ] {
                button.emit_clicked();
                assert_eq!(
                    rx.try_recv(),
                    Ok(UiAction::PlayLibraryArtist {
                        name: beta.title.clone(),
                        albums: vec!["l.album".into()],
                        shuffle,
                    })
                );
            }
            imp.library_artist_favorite.emit_clicked();
            assert_eq!(
                rx.try_recv(),
                Ok(UiAction::ToggleArtistFavorite {
                    artist_id: "202".into(),
                    favorite: true,
                })
            );

            // Clicking `...` opens the artist context menu with Station, Pin, Favorite, Copy Link.
            imp.library_artist_more.emit_clicked();
            assert!(
                win.entity_context_menu_popover().is_some(),
                "artist more button should open entity context menu"
            );

            library.items.swap(0, 1);
            win.set_library(&library);
            assert_eq!(imp.library_artists_list.selected_row().unwrap().index(), 0);
            assert_eq!(imp.library_artist_name.label(), beta.title);
            win.close();
        });
    }

    #[test]
    fn library_artist_panels_share_the_navigation_width_and_album_grid_rhythm() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperLibraryGridTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            // Start each layout with a fresh split view to avoid measuring the
            // transition between a pinned sidebar and the collapsed drawer.
            // Window width, regular column count, regular and artist cover sides.
            let desktop = [
                (1100, 4, 168, 157),
                (1120, 4, 173, 163),
                (1280, 4, 215, 215),
                (1366, 5, 181, 178),
                (1440, 5, 197, 197),
                (1509, 5, 212, 212),
                (1510, 6, 169, 167),
                (1536, 6, 173, 172),
                (1600, 6, 185, 185),
                (1920, 7, 201, 201),
                (2560, 10, 196, 196),
                (3840, 16, 192, 192),
            ];
            let compact = [
                (651, 3, 171, 150),
                (720, 3, 194, 184),
                (760, 3, 207, 204),
                (820, 4, 162, 149),
                (821, 4, 162, 149),
                (864, 4, 173, 163),
                (900, 4, 182, 175),
                (960, 4, 197, 195),
                (1024, 4, 215, 215),
                (1099, 5, 179, 176),
            ];
            let tiled = [
                (500, 2, 197, 171),
                (565, 2, 235, 236),
                (593, 2, 249, 264),
                (594, 2, 250, 265),
                (612, 2, 259, 283),
                (613, 3, 158, 131),
                (650, 3, 170, 149),
            ];
            for widths in [&desktop[..], &compact[..], &tiled[..]] {
                let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
                win.restore_startup_page(SidebarPage::LibraryArtists);
                let imp = win.imp();
                win.set_pinned_artists(&["r.alpha".into()]);
                win.set_library(&LibraryViewModel {
                    tab: LibraryTab::Artists,
                    signed_in: true,
                    items: vec![item(
                        "r.alpha",
                        "Alpha and the Long Artist Name",
                        SearchResultKind::Artist,
                    )],
                    ..Default::default()
                });
                win.present();
                let master = &*imp.library_artists_master_scroll;
                let avatar = imp
                    .library_artists_list
                    .selected_row()
                    .unwrap()
                    .child()
                    .unwrap()
                    .first_child()
                    .unwrap();
                let album = item("l.album", "Saved album", SearchResultKind::Album);
                // Include a complete row and enough overflow to exercise the right scrollbar.
                let albums = vec![album; 24];
                win.set_library(&LibraryViewModel {
                    tab: LibraryTab::Albums,
                    signed_in: true,
                    items: albums.clone(),
                    ..Default::default()
                });
                win.set_library_artist(
                    imp.library_artist_request.get(),
                    Some((Some("101".into()), false)),
                    Some(Ok(albums)),
                );
                let content = &*imp.content_stack;
                let covers_in = |grid: &CoverGrid| {
                    std::iter::successors(grid.first_child(), WidgetExt::next_sibling)
                        .map(|card| card.first_child().unwrap().first_child().unwrap())
                        .map(|cover| cover.compute_bounds(content).unwrap())
                        .collect::<Vec<_>>()
                };
                for &(window_width, album_cols, album_side, artist_side) in widths {
                    let allocate = || {
                        win.allocate(window_width, 740, -1, None);
                        content.allocate(content.width(), content.height(), -1, None);
                    };
                    win.switch_library_tab_immediate(LibraryTab::Albums);
                    allocate();
                    let width = content.width();
                    assert_eq!(
                        imp.split_view.is_collapsed(),
                        window_width < 1100,
                        "{window_width}px"
                    );
                    assert_eq!(
                        width,
                        if window_width < 1100 {
                            window_width
                        } else {
                            window_width - SIDEBAR_WIDTH_PX
                        }
                    );
                    let reference = covers_in(&imp.library_albums_grid);
                    win.switch_library_tab_immediate(LibraryTab::Artists);
                    allocate();
                    let covers = covers_in(&imp.library_artist_albums);
                    let right_margin = |covers: &[gtk::graphene::Rect]| {
                        width as f32 - covers.iter().map(|b| b.x() + b.width()).fold(0.0, f32::max)
                    };
                    let heading = imp.library_heading_label.compute_bounds(content).unwrap();
                    let name = avatar
                        .next_sibling()
                        .unwrap()
                        .compute_bounds(content)
                        .unwrap();
                    let pin = avatar.last_child().unwrap();
                    assert!(pin.has_css_class("hesper-library-artist-pin"));
                    let pin = pin.compute_bounds(content).unwrap();
                    let avatar = avatar.compute_bounds(content).unwrap();
                    assert_eq!(pin.x() + pin.width(), avatar.x() + avatar.width());
                    assert_eq!(pin.y() + pin.height(), avatar.y() + avatar.height());
                    let divider = imp.library_artists_divider.compute_bounds(content).unwrap();
                    let action = imp.library_artist_more.compute_bounds(content).unwrap();
                    let artist = imp.library_artist_name.compute_bounds(content).unwrap();
                    assert_eq!(divider.x() - name.x() - name.width(), avatar.x());
                    assert_eq!(covers[0].x() - divider.x() - divider.width(), avatar.x());
                    assert_eq!(width as f32 - action.x() - action.width(), avatar.x());
                    assert_eq!(artist.x(), covers[0].x());
                    assert_eq!(
                        action.y() >= artist.y() + artist.height(),
                        window_width <= 593
                    );
                    assert!(
                        artist.width() >= 48.0,
                        "artist title at {window_width}px: {artist:?}"
                    );
                    assert_eq!(reference[0].x(), TRACK_TABLE_CONTENT_MARGIN as f32);
                    assert_eq!(heading.x(), reference[0].x(), "heading at {width}px");
                    assert_eq!(avatar.x(), reference[0].x(), "avatar at {width}px");
                    assert_eq!(right_margin(&covers), avatar.x(), "symmetry at {width}px");
                    assert_eq!(
                        right_margin(&covers),
                        right_margin(&reference),
                        "album gutter at {width}px"
                    );
                    assert_eq!(master.width(), SIDEBAR_WIDTH_PX);
                    for (row, count, side) in [
                        (&reference, album_cols, album_side),
                        (&covers, album_cols - 1, artist_side),
                    ] {
                        assert_eq!(row[count - 1].y(), row[0].y());
                        assert!(row[count].y() > row[0].y());
                        for art in row {
                            assert_eq!(art.width(), side as f32, "{window_width}px: {art:?}");
                            assert_eq!(art.height(), art.width());
                        }
                        let mut gaps = row[..count]
                            .windows(2)
                            .map(|pair| pair[1].x() - pair[0].x() - pair[0].width());
                        if let Some(first) = gaps.next() {
                            assert!((22.0..=34.0).contains(&first));
                            assert!(
                                gaps.all(|gap| (22.0..=34.0).contains(&gap)
                                    && (gap - first).abs() <= 1.0)
                            );
                        }
                    }
                }
                win.close();
            }
        });
    }
}
