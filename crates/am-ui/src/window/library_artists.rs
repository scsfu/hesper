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
            child.append(&avatar_box);
            child.append(
                &gtk::Label::builder()
                    .label(&item.title)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build(),
            );
            row.set_child(Some(&child));
            self.imp().library_artists_list.append(&row);
        }
    }

    pub(super) fn select_library_artist(&self, item: Option<SearchResultItem>) {
        let imp = self.imp();
        let request = imp.library_artist_request.get().wrapping_add(1);
        imp.library_artist_request.set(request);
        clear_flow_box(&imp.library_artist_albums);
        imp.library_artist_album_ids.borrow_mut().clear();
        imp.library_artist_catalog_id.borrow_mut().take();
        self.set_library_artist_favorite(None);
        imp.library_artist_status.set_visible(false);
        imp.library_artist_play.set_sensitive(false);
        imp.library_artist_shuffle.set_sensitive(false);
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
            clear_flow_box(&imp.library_artist_albums);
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
                    (!has_albums).then(|| "No saved albums for this artist".to_owned())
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
        imp.library_artist_favorite
            .set_sensitive(favorite.is_some());
        imp.library_artist_favorite
            .set_icon_name(if favorite == Some(true) {
                crate::STAR_FILLED_BADGE_ICON
            } else {
                crate::STAR_OUTLINE_ICON
            });
        imp.library_artist_favorite
            .set_tooltip_text(Some(if favorite == Some(true) {
                "Unfavorite Artist"
            } else {
                "Favorite Artist"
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
                .application_id("io.github.hesper.HesperLibraryArtistsTest")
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

            let panes = imp.library_artists_stack.visible_child().unwrap();
            let master = panes
                .first_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap();
            let detail = panes
                .last_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap();
            let minimum = panes.measure(gtk::Orientation::Horizontal, -1).0;
            assert!(minimum <= 500, "artist panes need {minimum}px");
            panes.allocate(500, 640, -1, None);
            assert_ne!(master.vadjustment(), detail.vadjustment());
            panes.allocate(760, 640, -1, None);
            assert!(
                (250..=270).contains(&master.width()),
                "master allocated {}px, detail allocated {}px",
                master.width(),
                detail.width()
            );
            assert!(master.width() < detail.width());

            imp.library_artist_open.emit_clicked();
            let mut catalog_artist = beta.clone();
            catalog_artist.id = "202".into();
            assert_eq!(
                rx.try_recv(),
                Ok(UiAction::OpenSearchResult(catalog_artist))
            );
            let album_card = imp
                .library_artist_albums
                .child_at_index(0)
                .unwrap()
                .child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            let title_x = imp.library_artist_name.compute_bounds(&detail).unwrap().x();
            let artwork = album_card
                .first_child()
                .unwrap()
                .first_child()
                .unwrap()
                .first_child()
                .unwrap();
            let artwork_x = artwork.compute_bounds(&detail).unwrap().x();
            let actions = imp.library_artist_favorite.compute_bounds(&detail).unwrap();
            assert_eq!(title_x, 28.0);
            assert_eq!(artwork_x, title_x);
            assert_eq!(
                artwork_x - album_card.compute_bounds(&detail).unwrap().x(),
                8.0
            );
            assert_eq!(detail.width() as f32 - actions.x() - actions.width(), 28.0);
            album_card.emit_clicked();
            assert_eq!(rx.try_recv(), Ok(UiAction::OpenLibraryItem(album)));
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

            library.items.swap(0, 1);
            win.set_library(&library);
            assert_eq!(imp.library_artists_list.selected_row().unwrap().index(), 0);
            assert_eq!(imp.library_artist_name.label(), beta.title);
            win.close();
        });
    }
}
