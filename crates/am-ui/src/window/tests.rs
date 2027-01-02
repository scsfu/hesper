use super::queue_drag::{QueueDragPayload, build_queue_drag_preview};
use super::*;

fn find_search_widget<T: IsA<gtk::Widget>>(widget: &impl IsA<gtk::Widget>) -> Option<T> {
    let widget = widget.as_ref();
    if let Ok(child) = widget.clone().downcast::<T>() {
        return Some(child);
    }
    std::iter::successors(widget.first_child(), WidgetExt::next_sibling)
        .find_map(|child| find_search_widget::<T>(&child))
}
use am_core::AtomicClockStore;

#[test]
fn sidebar_page_persist_key_and_fallback_work() {
    assert_eq!(SidebarPage::Search.persist_key(), Some("search"));
    assert_eq!(SidebarPage::Home.persist_key(), Some("home"));
    assert_eq!(SidebarPage::New.persist_key(), Some("new"));
    assert_eq!(SidebarPage::Radio.persist_key(), Some("radio"));
    assert_eq!(
        SidebarPage::LibraryRecentlyAdded.persist_key(),
        Some("library_recently_added")
    );
    assert_eq!(
        SidebarPage::LibraryArtists.persist_key(),
        Some("library_artists")
    );
    assert_eq!(
        SidebarPage::LibraryAlbums.persist_key(),
        Some("library_albums")
    );
    assert_eq!(
        SidebarPage::LibrarySongs.persist_key(),
        Some("library_songs")
    );
    assert_eq!(
        SidebarPage::LibraryMadeForYou.persist_key(),
        Some("library_made_for_you")
    );
    assert_eq!(
        SidebarPage::PlaylistsAll.persist_key(),
        Some("playlists_all")
    );
    assert_eq!(
        SidebarPage::PlaylistsFavorites.persist_key(),
        Some("playlists_favorites")
    );
    assert_eq!(SidebarPage::Settings.persist_key(), None);
    assert_eq!(SidebarPage::Collection.persist_key(), None);
    assert_eq!(SidebarPage::Artist.persist_key(), None);
    assert_eq!(
        SidebarPage::UserPlaylist("p.123".to_string()).persist_key(),
        None
    );

    assert_eq!(
        SidebarPage::from_persist_key("library"),
        SidebarPage::LibrarySongs
    );
    assert_eq!(
        SidebarPage::from_persist_key("library_songs"),
        SidebarPage::LibrarySongs
    );
    assert_eq!(
        SidebarPage::from_persist_key("library_artists"),
        SidebarPage::LibraryArtists
    );
    assert_eq!(
        SidebarPage::from_persist_key("playlists_favorites"),
        SidebarPage::PlaylistsFavorites
    );
    assert_eq!(
        SidebarPage::from_persist_key("settings"),
        SidebarPage::Settings
    );
    assert_eq!(
        SidebarPage::from_persist_key("unknown_page"),
        SidebarPage::New
    );

    assert_eq!(SidebarPage::for_startup(None, true), SidebarPage::Home);
    assert_eq!(SidebarPage::for_startup(None, false), SidebarPage::New);
    assert_eq!(
        SidebarPage::for_startup(Some("settings"), true),
        SidebarPage::Home
    );
    assert_eq!(
        SidebarPage::for_startup(Some("settings"), false),
        SidebarPage::Home
    );
    assert_eq!(
        SidebarPage::for_startup(Some("library"), false),
        SidebarPage::LibrarySongs
    );
}

#[test]
fn ui_action_debug_redacts_secrets() {
    let cookie_action = UiAction::ImportCookieText("secret-cookie-line".to_string());
    let token_action = UiAction::ImportManualToken("super-secret-mut".to_string());
    let two_fa_action = UiAction::SubmitTwoFactorCode("123456".to_string());
    let login_action = UiAction::WrapperLogin {
        url: "http://127.0.0.1:8080".to_string(),
        apple_id: "user@example.com".to_string(),
        password: "ultra-secret-password".to_string(),
    };

    let cookie_dbg = format!("{cookie_action:?}");
    let token_dbg = format!("{token_action:?}");
    let two_fa_dbg = format!("{two_fa_action:?}");
    let login_dbg = format!("{login_action:?}");

    assert!(!cookie_dbg.contains("secret-cookie-line"));
    assert!(!token_dbg.contains("super-secret-mut"));
    assert!(!two_fa_dbg.contains("123456"));
    assert!(!login_dbg.contains("user@example.com"));
    assert!(!login_dbg.contains("ultra-secret-password"));
    assert!(cookie_dbg.contains("<redacted>"));
    assert!(token_dbg.contains("<redacted>"));
    assert!(two_fa_dbg.contains("<redacted>"));
    assert!(login_dbg.contains("<redacted>"));
}

#[test]
fn window_and_dialogs_preserve_mount_contract_and_bindings_when_display_available() {
    crate::run_gtk_test(check_window_and_dialogs_mount_contract_and_bindings);
}

fn assert_single_line_zh_description(page: &adw::StatusPage) {
    fn find_description(widget: &gtk::Widget, text: &str) -> Option<gtk::Label> {
        if let Some(label) = widget.downcast_ref::<gtk::Label>()
            && label.label() == text
        {
            return Some(label.clone());
        }
        std::iter::successors(widget.first_child(), WidgetExt::next_sibling)
            .find_map(|child| find_description(&child, text))
    }

    let description = page.description().unwrap();
    let zh = am_core::translate_ui_markup(&description, am_core::ResolvedLanguage::ZhCn)
        .expect("Chinese status page description");
    // Measure inactive stack pages with the native StatusPage clamp and padding.
    let probe = adw::StatusPage::new();
    probe.set_description(Some(&zh));
    let width = if page.has_css_class("compact") {
        probe.add_css_class("compact");
        300
    } else {
        500
    };
    let height = probe.measure(gtk::Orientation::Vertical, width).1;
    probe.allocate(width, height, -1, None);
    let label = find_description(probe.upcast_ref(), &zh).expect("status description label");
    assert_eq!(label.layout().line_count(), 1, "{zh}");
    assert!(!label.layout().is_ellipsized(), "{zh}");
}

#[test]
fn status_pages_keep_short_chinese_descriptions_and_relevant_actions() {
    crate::run_gtk_test(|| {
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperStatusPageTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let status = |stack: &gtk::Stack, name: &str| {
            stack
                .child_by_name(name)
                .and_downcast::<adw::StatusPage>()
                .unwrap()
        };
        for (stack, name, button) in [
            (&imp.home_stack, "empty", &imp.home_refresh_btn),
            (&imp.new_stack, "empty", &imp.new_refresh_btn),
            (&imp.radio_stack, "empty", &imp.radio_refresh_btn),
            (&imp.home_stack, "signed_out", &imp.home_sign_in_btn),
            (&imp.library_stack, "signed_out", &imp.library_sign_in_btn),
            (
                &imp.collection_stack,
                "signed_out",
                &imp.collection_sign_in_btn,
            ),
        ] {
            let page = status(stack, name);
            assert_eq!(
                page.child().as_ref(),
                Some(button.upcast_ref::<gtk::Widget>())
            );
            assert_eq!(button.halign(), gtk::Align::Center);
            assert!(button.has_css_class("suggested-action") && button.has_css_class("pill"));
            assert!(!button.gets_focus_on_click());
            assert_single_line_zh_description(&page);
        }
        assert_eq!(
            status(&imp.radio_stack, "empty").icon_name().as_deref(),
            Some("hesper-radio-symbolic")
        );
        for stack in [
            &imp.search_results_stack,
            &imp.library_recently_added_stack,
            &imp.library_artists_stack,
            &imp.library_albums_stack,
            &imp.library_songs_stack,
            &imp.library_made_for_you_stack,
            &imp.library_playlists_stack,
            &imp.collection_stack,
            &imp.artist_stack,
            &imp.browse_drilldown_stack,
            &imp.drawer_up_next_stack,
            &imp.drawer_history_stack,
        ] {
            let page = status(stack, "empty");
            assert!(page.child().is_none(), "{}", page.title());
            assert_single_line_zh_description(&page);
        }
        assert_single_line_zh_description(&status(&imp.search_results_stack, "error"));
        assert_single_line_zh_description(&imp.artist_empty_content_status);
        win.present_empty_favorite_songs();
        assert_single_line_zh_description(&imp.collection_empty_status);
        let rx = win.action_receiver();
        while rx.try_recv().is_ok() {}
        imp.home_refresh_btn.emit_clicked();
        assert!(matches!(
            rx.try_recv(),
            Ok(UiAction::LoadHome { force: true })
        ));
        imp.new_refresh_btn.emit_clicked();
        assert!(matches!(
            rx.try_recv(),
            Ok(UiAction::LoadNew { force: true, .. })
        ));
        imp.radio_refresh_btn.emit_clicked();
        assert!(matches!(
            rx.try_recv(),
            Ok(UiAction::LoadRadio { force: true })
        ));
        win.close();
    });
}

#[test]
fn temporary_offset_resets_on_track_change_and_survives_device_updates() {
    crate::run_gtk_test(|| {
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperSongOffsetTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let view = win.lyrics_view().unwrap();
        let mut state = OffsetState::default();
        state.set_active_ms(-45);
        win.set_offset_state(&state);
        win.set_active_track_id(Some("i.a"));
        assert_eq!(view.offset_ms(), -45);
        let rx = win.action_receiver();
        while rx.try_recv().is_ok() {}
        win.lyrics_page().imp().offset_advance_btn.emit_clicked();
        assert_eq!(view.offset_ms(), 455);
        assert!(rx.is_empty());
        view.emit_seek_requested(3_545);
        assert!(matches!(rx.try_recv(), Ok(UiAction::SeekLyric(3_545))));
        win.set_active_track_id(Some("i.a"));
        assert_eq!(view.offset_ms(), 455);
        state.set_active_ms(20);
        win.set_offset_state(&state);
        assert_eq!(view.offset_ms(), 520);
        win.set_active_track_id(Some("42"));
        assert_eq!(view.offset_ms(), 20);
        win.set_active_track_id(Some("i.a"));
        assert_eq!(view.offset_ms(), 20);
        win.lyrics_page().imp().offset_delay_btn.emit_clicked();
        assert_eq!(view.offset_ms(), -480);
        win.lyrics_page().imp().offset_reset_btn.emit_clicked();
        assert_eq!(view.offset_ms(), 20);
        win.close();
    });
}

#[test]
fn sidebar_icons_and_labels_follow_the_selected_row_despite_host_theme() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperSidebarTintTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let display = WidgetExt::display(&win);
        let host = gtk::CssProvider::new();
        host.load_from_string(".navigation-sidebar row:selected * { color: #ebdfe9; }");
        gtk::style_context_add_provider_for_display(
            &display,
            &host,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        win.navigate_to(SidebarPage::Home);
        let row = win.imp().nav_discovery_list.selected_row().unwrap();
        let line = row.child().unwrap();
        let icon = line.first_child().unwrap();
        let label = line.last_child().unwrap();
        let pair =
            crate::palette_pair_from_seed(material_colors::color::Rgb::new(25, 180, 100), &[]);
        for palette in [&pair.dark, &pair.light] {
            win.set_palette(palette);
            assert_eq!(icon.color(), row.color());
            assert_eq!(label.color(), row.color());
        }
        gtk::style_context_remove_provider_for_display(&display, &host);
        win.close();
    });
}

#[test]
fn global_tint_uses_visible_detail_then_playback_then_theme() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperTintTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let current = || win.imp().global_palette.borrow().clone().unwrap();
        let default = current();
        let make_palette =
            |r, g, b| crate::palette_pair_from_seed(material_colors::color::Rgb::new(r, g, b), &[]);
        let playing = make_palette(180, 50, 50);
        let artist = make_palette(20, 100, 210);
        let album = make_palette(25, 180, 100);
        let mut snapshot = PlaybackSnapshot {
            current_track: Some(am_core::TrackMetadata {
                track_id: "playing".into(),
                title: "Playing Track".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                codec: "ALAC".into(),
                sample_rate_hz: 44100,
                bit_depth: 16,
                channels: 2,
                duration_ms: 1000,
            }),
            state: PlaybackState::Paused,
            ..Default::default()
        };
        win.set_active_track_id(Some("playing"));
        win.set_palette_pair(Some(playing.clone()));
        assert_eq!(current(), default);
        win.bind_playback_snapshot(&snapshot);
        assert_eq!(&current(), playing.for_scheme(default.is_dark));
        win.set_active_track_id(Some("next-track"));
        assert_eq!(
            &current(),
            playing.for_scheme(default.is_dark),
            "keep the previous playback palette while the next cover is loading"
        );
        let next_track = make_palette(30, 150, 90);
        win.set_palette_pair(Some(next_track.clone()));
        assert_eq!(&current(), next_track.for_scheme(default.is_dark));
        win.set_palette_pair(Some(playing.clone()));

        let artist_url = "https://example.com/artist.jpg";
        win.set_detail_artwork_palette(artist_url, artist.clone());
        win.present_artist_detail(&ArtistDetailViewModel {
            id: "123".into(),
            name: "Artist".into(),
            artwork_url: Some(artist_url.into()),
            ..Default::default()
        });
        assert_eq!(&current(), artist.for_scheme(default.is_dark));
        assert_eq!(win.imp().header_title.title(), "Artist");
        assert!(
            win.imp()
                .content_toolbar_view
                .is_extend_content_to_top_edge()
        );
        assert!(win.imp().content_back_button.get_visible());
        let pixels = glib::Bytes::from_owned(vec![255; 16 * 16 * 4]);
        let texture: gdk::Texture =
            gdk::MemoryTexture::new(16, 16, gdk::MemoryFormat::R8g8b8a8, &pixels, 64).upcast();
        for (value, light) in [(255, true), (0, false)] {
            let rgba =
                image::RgbaImage::from_pixel(16, 16, image::Rgba([value, value, value, 255]));
            win.set_artwork_thumbnail_with_luminance(
                artist_url,
                ARTIST_HERO_THUMBNAIL_PX,
                &texture,
                Some(ArtworkLuminance::from_rgba(&rgba)),
            );
            assert_eq!(win.imp().content_header.has_css_class("on-light"), light);
        }

        let album_url = "https://example.com/album.jpg";
        win.present_loaded_collection(
            &CollectionViewModel {
                id: "456".into(),
                title: "Album".into(),
                subtitle: "Artist".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
                artwork_url: Some(album_url.into()),
                album: Some(AlbumDetailViewModel::default()),
                tracks: Vec::new(),
            },
            SidebarPage::Collection,
        );
        win.set_detail_artwork_palette(artist_url, make_palette(140, 110, 220));
        assert_eq!(current(), default);
        win.set_detail_artwork_palette(album_url, album.clone());
        assert_eq!(&current(), album.for_scheme(default.is_dark));
        assert_eq!(win.imp().header_title.title(), "Album");
        assert!(
            win.imp()
                .content_toolbar_view
                .is_extend_content_to_top_edge()
        );
        assert_eq!(win.imp().content_header_backdrop.opacity(), 0.0);
        assert_eq!(win.imp().header_title.opacity(), 0.0);
        win.imp()
            .collection_scroll
            .vadjustment()
            .configure(160.0, 0.0, 800.0, 1.0, 100.0, 400.0);
        assert_eq!(
            win.imp().content_header_backdrop.opacity(),
            0.0,
            "scrolled content must keep topbar transparent with no solid strip"
        );
        assert_eq!(
            win.imp().header_title.opacity(),
            0.0,
            "scrolled content must keep centered topbar title hidden"
        );
        assert_eq!(
            win.imp().lyrics_palette.borrow().as_ref(),
            Some(playing.for_scheme(default.is_dark))
        );

        win.navigate_to(SidebarPage::New);
        assert!(
            win.imp()
                .content_toolbar_view
                .is_extend_content_to_top_edge()
        );
        assert_eq!(
            win.imp().content_header_backdrop.opacity(),
            0.0,
            "switching pages must reset scrolled header backdrop opacity"
        );
        win.imp().content_nav_page.set_title("Hesper");
        assert_eq!(win.imp().header_title.title(), "");
        assert_eq!(&current(), playing.for_scheme(default.is_dark));
        win.player_bar().set_badge(&BitPerfectBadge::NonBitPerfect {
            track_hz: 44_100,
            output_hz: 48_000,
            reason: NonBitPerfectReason::SoftwareVolumeActive,
        });
        win.set_active_track_id(Some("live:ra.next"));
        assert_eq!(current(), default);
        let bar = win.player_bar();
        assert_eq!(bar.compact_badge_text(), am_core::tr("Audio"));
        assert!(
            bar.quality_menu_button()
                .has_css_class("hesper-quality-neutral")
        );
        assert!(
            !bar.quality_menu_button()
                .has_css_class("hesper-quality-warning")
        );
        assert!(bar.imp().live_label.get_visible());
        snapshot.state = PlaybackState::Idle;
        win.bind_playback_snapshot(&snapshot);
        assert_eq!(current(), default);
        win.close();
    });
}

#[test]
fn sidebar_settings_selection_follows_the_open_page() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperSidebarTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        win.restore_startup_page(SidebarPage::LibrarySongs);
        let imp = win.imp();
        assert!(imp.nav_discovery_list.selected_row().is_none());
        assert!(!imp.nav_search_row.is_selectable());
        win.present();
        win.allocate(500, 740, -1, None);
        assert!(imp.split_view.is_collapsed());
        assert!(!imp.split_view.shows_sidebar());
        assert!(imp.content_menu_button.get_visible());
        assert!(!imp.content_back_button.get_visible());
        assert!(win.measure(gtk::Orientation::Horizontal, -1).0 <= 500);
        imp.content_menu_button.emit_clicked();
        win.allocate(500, 740, -1, None);
        assert!(imp.split_view.shows_sidebar());
        let drawer_width = imp.split_view.sidebar().unwrap().width();
        assert_eq!(drawer_width, SIDEBAR_WIDTH_PX);
        let drawer_row_width = imp.nav_search_row.width();
        assert_eq!(imp.content_nav_page.width(), imp.split_view.width());
        assert_eq!(
            imp.library_tabs_stack.visible_child_name().as_deref(),
            Some("songs")
        );
        assert_eq!(
            imp.nav_library_list.selected_row(),
            Some(imp.nav_library_songs_row.get())
        );
        assert!(imp.nav_footer_list.selected_row().is_none());
        assert!(!imp.nav_settings_row.is_selectable());
        assert!(!imp.nav_settings_row.has_focus());

        // Opening the drawer may move keyboard focus to its first row.
        // Focus alone must not select Search alongside the current page.
        assert!(imp.nav_discovery_list.selected_row().is_none());
        imp.nav_search_row.grab_focus();
        imp.nav_discovery_list
            .child_focus(gtk::DirectionType::TabForward);
        assert!(
            imp.nav_discovery_list.selected_row().is_none(),
            "drawer focus selected Search while Library Songs is active"
        );
        assert!(imp.nav_library_songs_row.is_selected());

        imp.nav_settings_row.emit_activate();
        assert!(!imp.split_view.shows_sidebar());
        assert_eq!(
            imp.nav_footer_list.selected_row(),
            Some(imp.nav_settings_row.get())
        );
        assert!(imp.nav_library_list.selected_row().is_none());

        imp.content_menu_button.emit_clicked();
        imp.nav_new_row.emit_activate();
        assert!(!imp.split_view.shows_sidebar());
        imp.content_menu_button.emit_clicked();
        imp.nav_search_row.grab_focus();
        assert_eq!(
            imp.nav_discovery_list.selected_row(),
            Some(imp.nav_new_row.get())
        );
        imp.nav_search_row.emit_activate();
        assert!(imp.nav_search_row.is_selected());
        assert!(!imp.nav_new_row.is_selected());
        assert!(!imp.split_view.shows_sidebar());
        assert!(imp.nav_footer_list.selected_row().is_none());
        assert!(!imp.nav_settings_row.has_focus());
        win.allocate(1024, 740, -1, None);
        assert!(imp.split_view.is_collapsed());
        win.allocate(1120, 740, -1, None);
        assert!(!imp.split_view.is_collapsed());
        assert!(imp.split_view.shows_sidebar());
        assert!(!imp.content_menu_button.get_visible());
        assert_eq!(imp.split_view.sidebar().unwrap().width(), drawer_width);
        assert_eq!(imp.nav_search_row.width(), drawer_row_width);
        win.close();
    });
}

fn track_row_grid(row: &gtk::ListBoxRow) -> gtk::Grid {
    let child = row.child().expect("track row child");
    if let Ok(grid) = child.clone().downcast::<gtk::Grid>() {
        return grid;
    }
    child
        .last_child()
        .and_downcast::<gtk::Grid>()
        .expect("track row outer box must contain grid")
}

fn track_row_star(row: &gtk::ListBoxRow) -> gtk::Image {
    row.child()
        .expect("track row child")
        .first_child()
        .expect("track row star gutter")
        .first_child()
        .and_downcast::<gtk::Image>()
        .expect("track row star image")
}

#[test]
fn track_table_menu_picks_up_favorite_and_library_changes() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperTrackMenuTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let item = SearchResultItem {
            id: "456".into(),
            kind: SearchResultKind::Song,
            title: "Song".into(),
            subtitle: "Artist A & Artist B".into(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: Some(1000),
            preview_only: false,
            track_row: Some(LibraryTrackRowMetadata {
                album: "Album".into(),
                row_metadata: TrackRowMetadata {
                    artists: vec![
                        ArtistLink {
                            id: "420".into(),
                            name: Some("Artist A".into()),
                            is_library: false,
                        },
                        ArtistLink {
                            id: "r.saved".into(),
                            name: Some("Artist B".into()),
                            is_library: true,
                        },
                    ],
                    ..Default::default()
                },
            }),
        };
        win.set_sidebar_playlists(&[SidebarPlaylistItem {
            id: "p.cached".into(),
            name: "Cached Playlist".into(),
            description: None,
            can_edit: Some(true),
            can_delete: Some(true),
            catalog_id: None,
            is_favorite_songs: false,
        }]);
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Songs,
            signed_in: true,
            items: vec![
                item.clone(),
                SearchResultItem {
                    id: "789".into(),
                    ..item
                },
            ],
            total: Some(2),
            has_more: false,
            page_failed: false,
            status_message: String::new(),
        });
        win.navigate_to(SidebarPage::LibrarySongs);
        let row = win.imp().library_songs_list.row_at_index(1).unwrap();
        let grid = track_row_grid(&row);
        let album = grid.child_at(4, 0).unwrap();
        let menu = grid.child_at(6, 0).and_downcast::<gtk::Button>().unwrap();
        let popover = win.track_menu_popover();
        assert_eq!(menu.icon_name().as_deref(), Some("view-more-symbolic"));
        assert!(
            menu.first_child()
                .is_some_and(|child| child.is::<gtk::Image>())
        );
        assert_eq!(popover.parent().unwrap(), *win.imp().track_menu_overlay);
        win.allocate(650, 620, -1, None);
        assert_eq!(
            win.current_breakpoint().as_ref(),
            Some(&*win.imp().track_columns_breakpoint)
        );
        assert!(!album.get_visible());
        win.allocate(651, 620, -1, None);
        assert_eq!(
            win.current_breakpoint().as_ref(),
            Some(&*win.imp().narrow_breakpoint)
        );
        assert!(album.get_visible());
        let context = glib::MainContext::default();
        let drain = || {
            while context.pending() {
                context.iteration(false);
            }
        };
        win.present();
        drain();
        while win.action_receiver().try_recv().is_ok() {}
        row.emit_activate();
        assert!(
            matches!(win.action_receiver().try_recv(), Ok(UiAction::OpenLibraryItem(item)) if item.id == "456")
        );

        let expect_menu = |favorite_label: &str, library_label: &str, expect_suggest_less: bool| {
            menu.emit_clicked();
            drain();
            assert_eq!(win.track_menu_popover(), popover);
            assert!(!popover.has_arrow());
            assert!(popover.is_mapped());
            let stack = context_menu::popover_stack(&popover);
            let mut entry = stack.visible_child().unwrap().first_child();
            let is_library = library_label == "Remove from Library";
            let mut expected = Vec::new();
            if is_library {
                expected.push("Pin Song");
            }
            expected.extend([
                library_label,
                "Add to Playlist",
                "Play Next",
                "Play Last",
                "Create Station",
                favorite_label,
            ]);
            if !is_library && expect_suggest_less {
                expected.push("Suggest Less");
            }
            expected.push("View Credits");
            if !is_library {
                expected.push("Copy Link");
            }
            for text in expected {
                while let Some(w) = entry.as_ref() {
                    assert!(
                        !w.is::<gtk::Separator>(),
                        "track menu must have zero separators"
                    );
                    if w.is::<gtk::Button>() && w.get_visible() {
                        break;
                    }
                    entry = w.next_sibling();
                }
                let button = entry.take().and_downcast::<gtk::Button>().unwrap();
                assert_eq!(
                    context_menu::button_menu_label(&button).as_deref(),
                    Some(text)
                );
                if text == "View Credits" {
                    assert_eq!(
                        context_menu::button_menu_icon_name(&button).as_deref(),
                        Some("hesper-credits-symbolic")
                    );
                }
                assert!(
                    context_menu::button_menu_icon_name(&button).is_some(),
                    "track menu entry `{text}` should carry a right-aligned symbolic icon"
                );
                if text == library_label {
                    button.emit_clicked();
                }
                entry = button.next_sibling();
            }
            while let Some(w) = entry.as_ref() {
                assert!(
                    !(w.is::<gtk::Button>() && w.get_visible()),
                    "unexpected extra visible track menu button"
                );
                entry = w.next_sibling();
            }
            drain();
        };
        expect_menu("Favorite", "Add to Library", true);
        assert!(
            matches!(win.action_receiver().try_recv(), Ok(UiAction::AddTrackToLibrary { track_id }) if track_id == "456")
        );
        win.set_track_row_favorite("456", true);
        win.set_track_row_library_id("456", Some("i.saved"));
        expect_menu("Undo Favorite", "Remove from Library", false);
        assert!(
            matches!(win.action_receiver().try_recv(), Ok(UiAction::RemoveTrackFromLibrary { track_id, library_id }) if track_id == "456" && library_id == "i.saved")
        );
        win.set_pinned_songs(&["i.saved".into()]);
        drain();
        let row = win.imp().library_songs_list.row_at_index(1).unwrap();
        let grid = track_row_grid(&row);
        grid.child_at(6, 0)
            .and_downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        drain();
        let stack = context_menu::popover_stack(&popover);
        let mut child = stack.visible_child().unwrap().first_child();
        let mut first_visible = None;
        while let Some(widget) = child {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && button.get_visible()
            {
                first_visible = context_menu::button_menu_label(button);
                break;
            }
            child = widget.next_sibling();
        }
        assert_eq!(first_visible.as_deref(), Some("Unpin Song"));
        popover.popdown();
        let other_row = win.imp().library_songs_list.row_at_index(2).unwrap();
        let other_grid = track_row_grid(&other_row);
        let other_menu = other_grid
            .child_at(6, 0)
            .and_downcast::<gtk::Button>()
            .unwrap();
        other_menu.emit_clicked();
        assert_eq!(win.track_menu_popover(), popover);
        let playlist_box = win.track_menu_cascade_playlists();
        let mut playlist_child = playlist_box.first_child();
        let playlist = loop {
            let Some(widget) = playlist_child else {
                panic!("Cached Playlist target missing from cascade");
            };
            playlist_child = widget.next_sibling();
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && context_menu::button_menu_label(button).as_deref() == Some("Cached Playlist")
            {
                break button.clone();
            }
        };
        playlist.emit_clicked();
        assert!(matches!(win.action_receiver().try_recv(),
            Ok(UiAction::AddTrackToPlaylistTarget { track_id, playlist_id, playlist_name })
            if track_id == "789" && playlist_id == "p.cached" && playlist_name == "Cached Playlist"
        ));
        drain();
        let open_artist_picker = |grid: &gtk::Grid| {
            grid.child_at(3, 0)
                .unwrap()
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            drain();
            win.track_artist_picker().unwrap().clone()
        };
        let picker = open_artist_picker(&grid);
        assert!(picker.is_mapped());
        assert_eq!(picker.parent().unwrap(), *win.imp().track_menu_overlay);
        let choices = picker
            .child()
            .and_downcast::<gtk::ScrolledWindow>()
            .unwrap()
            .child()
            .and_downcast::<gtk::Viewport>()
            .unwrap()
            .child()
            .unwrap();
        let option = choices.last_child().and_downcast::<gtk::Button>().unwrap();
        assert_eq!(
            option.child().and_downcast::<gtk::Label>().unwrap().label(),
            "Artist B"
        );
        option.emit_clicked();
        assert!(matches!(win.action_receiver().try_recv(),
            Ok(UiAction::OpenLibraryItem(item))
            if item.kind == SearchResultKind::Artist && item.id == "r.saved"
        ));
        assert_eq!(open_artist_picker(&other_grid), picker);
        win.close();
    });
}

fn assert_collection_ink_spacing(win: &HesperWindow) {
    fn collect_ink(widget: &gtk::Widget, cover: &gtk::Widget, ink: &mut Vec<(i32, i32)>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            let origin =
                label.compute_bounds(cover).unwrap().y().round() as i32 + label.layout_offsets().1;
            let layout = label.layout();
            let mut iter = layout.iter();
            let mut first = iter.line_extents().0;
            gtk::pango::extents_to_pixels(Some(&mut first), None);
            let top = origin + first.y();
            ink.push((top, top + first.height()));
            if iter.next_line() {
                let row = label.parent().unwrap();
                let mut last = iter.line_extents().0;
                gtk::pango::extents_to_pixels(Some(&mut last), None);
                let gap = last.y() - first.y() - first.height();
                assert!(gap >= 1, "overlapping lines: {gap}px");
                assert_eq!(row.height(), first.height() + gap + last.height());
                ink.last_mut().unwrap().1 = top + row.height();
                let snap = gtk::Snapshot::new();
                let parent = row.parent().unwrap();
                parent.snapshot_child(&row, &snap);
                let mut surface = gtk::cairo::ImageSurface::create(
                    gtk::cairo::Format::A8,
                    row.width(),
                    row.height(),
                )
                .unwrap();
                let cr = gtk::cairo::Context::new(&surface).unwrap();
                let point = row
                    .compute_point(&parent, &gtk::graphene::Point::zero())
                    .unwrap();
                cr.translate(-f64::from(point.x()), -f64::from(point.y()));
                snap.to_node().unwrap().draw(&cr);
                drop(cr);
                let stride = surface.stride() as usize;
                let pixels = surface.data().unwrap();
                let painted = |y: i32| {
                    pixels[(y as usize) * stride..][..stride]
                        .iter()
                        .any(|a| *a > 8)
                };
                let start = first.height();
                let second_top = row.height() - last.height();
                assert!((start + 1..second_top - 1).all(|y| !painted(y)));
                assert!((0..=1).any(painted));
                assert!((row.height() - 2..row.height()).any(painted));
            }
        }
        for child in std::iter::successors(widget.first_child(), WidgetExt::next_sibling)
            .filter(WidgetExt::should_layout)
        {
            collect_ink(&child, cover, ink);
        }
    }

    let imp = win.imp();
    let cover = imp.collection_artwork.upcast_ref::<gtk::Widget>();
    assert_eq!(imp.collection_artist_links.row_spacing(), 4);
    assert_eq!(imp.collection_metadata_flow.row_spacing(), 4);
    assert_eq!(imp.collection_meta_column.spacing(), 14);
    let rows: [&gtk::Widget; 4] = [
        imp.collection_title_slot.upcast_ref(),
        imp.collection_artist_links.upcast_ref(),
        imp.collection_metadata_flow.upcast_ref(),
        imp.collection_description_row.upcast_ref(),
    ];
    let mut expected_top = 0;
    for row in rows.into_iter().filter(|row| row.get_visible()) {
        // A FlowBox can wrap. Merge the ink of its adjacent cells on each
        // visual row, including separators, translated badges and "More".
        let mut ink = Vec::new();
        collect_ink(row, cover, &mut ink);
        assert!(!ink.is_empty());
        ink.sort_unstable();
        let mut row_bottom = i32::MIN;
        for (top, bottom) in ink {
            if top >= row_bottom {
                assert_eq!(
                    top,
                    expected_top,
                    "header of {:?}",
                    imp.collection_title_label.label()
                );
            }
            row_bottom = row_bottom.max(bottom);
            expected_top = row_bottom + 4;
        }
        expected_top = row_bottom + 14;
    }
    let button = imp.collection_play_all_btn.compute_bounds(cover).unwrap();
    assert_eq!(button.bottom_right().y(), cover.height() as f32);
}

#[test]
fn album_header_aligns_ink_including_description_and_wrapped_title() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperAlbumInkTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        win.present();
        let imp = win.imp();
        for (title, artist, genre) in [
            ("Álbum", "Ariana Grande", "K-Pop"),
            ("我喜欢的音乐", "伯贤", "流行"),
            (
                "An album with a long title that wraps onto a second line",
                "Herbert von Karajan",
                "Classical",
            ),
        ] {
            let album = CollectionViewModel {
                title: title.into(),
                description: Some("An introduction 专辑简介".repeat(6)),
                album: Some(AlbumDetailViewModel {
                    artists: vec![ArtistLink {
                        id: "12345".into(),
                        name: Some(artist.into()),
                        is_library: false,
                    }],
                    genre: Some(genre.into()),
                    year: Some("2025".into()),
                    audio_traits: vec!["atmos".into(), "lossless".into()],
                    ..Default::default()
                }),
                ..sample_playlist()
            };
            win.present_loaded_collection(&album, SidebarPage::Collection);
            for width in [900, 500, 650, 651, 1280] {
                win.set_track_columns_compact(width <= 650);
                imp.collection_scroll.allocate(width, 760, -1, None);
                imp.collection_scroll.allocate(width, 760, -1, None);
                assert_collection_ink_spacing(&win);
            }
        }
        win.close();
    });
}

#[test]
fn album_metadata_keeps_mixed_scripts_on_the_same_baseline() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperAlbumMetaTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let footer = &imp.collection_footer_meta;
        footer.set_visible(true);
        let scale = gtk::pango::SCALE as f32;
        for text in [
            "2025-01-02\n12 首歌曲 · 43:13\n℗ 2025 Example Records",
            "2025-01-02\n12 songs · 43:13\n℗ 2025 Example Records",
            "2025年1月2日\n12 首歌曲 · 43:13\n℗ 2025 中文 Records",
        ] {
            footer.set_label(text);
            footer.allocate(460, 100, -1, None);
            let layout = footer.layout();
            assert_eq!(layout.line_count(), 3);
            let mut iter = layout.iter();
            let first = iter.baseline();
            assert!(iter.next_line());
            let middle = iter.baseline();
            assert!(iter.next_line());
            let last = iter.baseline();
            let delta = ((middle - first) - (last - middle)).abs() as f32 / scale;
            assert!(delta <= 0.5, "uneven leading for {text:?}: {delta}px");
        }
        win.render_collection_metadata_flow(
            &["流派".into(), "2024".into()],
            &["atmos".into(), "lossless".into()],
        );
        let flow = &imp.collection_metadata_flow;
        let cell = |index| flow.child_at_index(index).unwrap().child().unwrap();
        let genre = find_search_widget::<gtk::Label>(&cell(0)).unwrap();
        let year = find_search_widget::<gtk::Label>(&cell(1)).unwrap();
        let atmos = cell(2).first_child().unwrap().first_child().unwrap();
        let icon = cell(3).first_child().unwrap().first_child().unwrap();
        let badge = find_search_widget::<gtk::Label>(&icon.next_sibling().unwrap()).unwrap();
        let dot = find_search_widget::<gtk::Label>(&cell(2).last_child().unwrap()).unwrap();
        badge.set_label(
            CollectionAudioBadgeKind::Lossless.label_for(am_core::ResolvedLanguage::ZhCn),
        );
        flow.allocate(
            460,
            flow.measure(gtk::Orientation::Vertical, 460).1,
            -1,
            None,
        );
        let icon_bounds = icon.compute_bounds(&**flow).unwrap();
        let icon_y = icon_bounds.center().y();
        assert_eq!(atmos.compute_bounds(&**flow).unwrap().center().y(), icon_y);
        assert_eq!((atmos.width(), atmos.height()), (14, 10));
        assert_eq!((icon.width(), icon.height()), (16, 10));
        assert_eq!(
            dot.parent()
                .unwrap()
                .compute_bounds(&**flow)
                .unwrap()
                .center()
                .y(),
            icon_y
        );
        assert_eq!(
            badge.compute_bounds(&**flow).unwrap().x() - icon_bounds.bottom_right().x(),
            4.0
        );
        let baseline = |label: &gtk::Label| {
            label.compute_bounds(&**flow).unwrap().y()
                + label.layout_offsets().1 as f32
                + label.layout().baseline() as f32 / scale
        };
        for label in [&genre, &year, &dot, &badge] {
            let layout = label.layout();
            let ink = layout.extents().0;
            let ink_y =
                baseline(label) + (ink.y() + ink.height() / 2 - layout.baseline()) as f32 / scale;
            assert!((baseline(label) - baseline(&year)).abs() <= 0.5);
            assert!(
                (ink_y - icon_y).abs() <= 0.75,
                "{:?}: {ink_y} vs icon {icon_y}",
                label.label()
            );
        }
        win.close();
    });
}

#[test]
fn album_and_artist_descriptions_keep_the_header_clear_while_scrolling() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperDescriptionScroll")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let title = "A Long Chinese Album 中文测试示例 ".repeat(32);
        let text = "简介开头 A long description 多行长正文，滚动到底部。\n".repeat(40);
        imp.collection_title_label.set_label(&title);
        imp.collection_subtitle_label.set_label("流行 · 2025");
        imp.current_collection_description
            .replace(Some(text.clone()));
        win.present();
        for (width, album) in [(500, true), (500, false), (1280, true)] {
            win.allocate(width, 520, -1, None);
            let dialog = if album {
                win.build_collection_description_dialog().unwrap()
            } else {
                win.build_long_text_dialog(&title, None, text.trim())
            };
            dialog.present(Some(&win));
            win.allocate(width, 520, -1, None);
            let root = dialog.child().unwrap();
            let header = root.first_child().unwrap();
            let body = root
                .last_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap();
            let viewport = body.child().and_downcast::<gtk::Viewport>().unwrap();
            let label = viewport.child().and_downcast::<gtk::Label>().unwrap();
            let bounds = root.compute_bounds(&root).unwrap();
            let head = header.compute_bounds(&root).unwrap();
            let scroll = viewport.compute_bounds(&root).unwrap();
            assert!(bounds.width() <= 540.0 && bounds.height() <= 520.0);
            assert_eq!(head.y() - bounds.y(), 24.0);
            assert_eq!(scroll.x() - bounds.x(), 24.0);
            assert_eq!(bounds.top_right().x() - scroll.top_right().x(), 24.0);
            assert_eq!(bounds.bottom_left().y() - scroll.bottom_left().y(), 24.0);
            assert_eq!(scroll.y() - head.bottom_left().y(), 12.0);
            assert_eq!(viewport.width() - label.width(), 12);
            let adj = body.vadjustment();
            assert_eq!(adj.value(), 0.0);
            assert!(adj.page_size() >= 120.0 && adj.upper() > adj.page_size());
            let text = label.compute_bounds(&viewport).unwrap();
            assert!(text.y() >= 2.0);
            adj.set_value(adj.upper() - adj.page_size());
            assert!(adj.value() > 0.0);
            assert!(text.bottom_left().y() - adj.value() as f32 <= scroll.height() - 2.0);
            assert_eq!(header.compute_bounds(&root).unwrap(), head);
            dialog.force_close();
        }
        win.close();
    });
}

fn sample_playlist() -> CollectionViewModel {
    CollectionViewModel {
        id: "playlist".into(),
        title: "Favorite Songs".into(),
        subtitle: "Apple Music".into(),
        description: None,
        can_edit: None,
        can_delete: None,
        catalog_id: None,
        is_favorite_songs: false,
        artwork_url: None,
        album: None,
        tracks: vec![TrackListItem {
            track_id: "123".into(),
            title: "Long title ".repeat(12),
            artist: "Long name ".repeat(12),
            album: "Long album ".repeat(12),
            duration_ms: 36_000_000,
            codec: String::new(),
            sample_rate_hz: 0,
            bit_depth: 0,
            is_playing: false,
            is_current: false,
            artwork_url: None,
            queue_index: 0,
            is_autoplay: false,
            row_metadata: TrackRowMetadata {
                explicit: true,
                ..Default::default()
            },
        }],
    }
}

#[test]
fn playlist_header_aligns_ink_with_short_and_wrapped_text() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperPlaylistLayoutTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        win.present();
        let imp = win.imp();
        for (name, subtitle, desc) in [
            ("我的歌单", "Apple Music 流行乐", "今天也要好好听歌。"),
            ("My playlist", "Apple Music", "A short introduction"),
            (
                "我最爱听的歌单 Mixed artists and recordings",
                "Apple Music",
                "一首歌，一段回忆。The tracks we kept coming back to this year.",
            ),
        ] {
            let playlist = CollectionViewModel {
                title: name.into(),
                subtitle: subtitle.into(),
                description: Some(desc.into()),
                ..sample_playlist()
            };
            win.present_loaded_collection(&playlist, SidebarPage::Collection);
            let info = &imp.collection_info_scroll;
            assert_eq!(info.vscrollbar_policy(), gtk::PolicyType::External);
            assert_eq!(info.measure(gtk::Orientation::Vertical, 588).0, 0);
            for width in [900, 500, 650, 651, 1280] {
                win.set_track_columns_compact(width <= 650);
                imp.collection_scroll.allocate(width, 760, -1, None);
                imp.collection_scroll.allocate(width, 760, -1, None);
                let column = &*imp.collection_meta_column;
                assert_eq!(column.height(), imp.collection_artwork.height());
                assert!(!imp.collection_artist_links.get_visible());
                assert_eq!(
                    info.height() - info.min_content_height(),
                    imp.collection_metadata_flow
                        .measure(gtk::Orientation::Vertical, column.width())
                        .1
                );
                let bounds = |w: &gtk::Widget| w.compute_bounds(column).unwrap();
                let title = bounds(imp.collection_title_slot.upcast_ref());
                let meta = bounds(imp.collection_metadata_flow.upcast_ref());
                let desc = bounds(imp.collection_description_label.upcast_ref());
                assert_collection_ink_spacing(&win);
                assert_eq!(title.x(), meta.x());
                assert_eq!(meta.x(), desc.x());
            }
        }
        win.close();
    });
}

#[test]
fn empty_playlist_keeps_header_and_clears_hint_when_tracks_arrive() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperEmptyPlaylistTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let mut playlist = sample_playlist();
        playlist.title = "Road trip".into();
        playlist.description = Some("Songs for the road".into());
        let tracks = std::mem::take(&mut playlist.tracks);
        win.present_loaded_collection(&playlist, SidebarPage::UserPlaylist(playlist.id.clone()));
        let hint = &imp.collection_empty_playlist;
        assert_eq!(
            imp.collection_stack.visible_child_name().as_deref(),
            Some("loaded")
        );
        assert!(hint.get_visible() && imp.collection_tracks_list.first_child().is_none());
        assert_eq!(imp.collection_title_label.text(), "Road trip");
        assert_eq!(
            imp.collection_description_label.text(),
            "Songs for the road"
        );
        assert!(!imp.collection_play_all_btn.is_sensitive());
        assert!(!imp.collection_shuffle_btn.is_sensitive());
        assert!(!imp.collection_queue_all_btn.is_sensitive());
        win.set_language(am_core::AppLanguage::ZhCn);
        assert!(hint.has_css_class("compact") && hint.vexpands());
        assert!(hint.icon_name().is_none() && hint.paintable().is_none());
        assert_eq!(hint.title(), "空播放列表");
        assert_eq!(
            hint.description().as_deref(),
            Some("右键点按任意歌曲或专辑，然后选择“添加到播放列表”。")
        );
        win.set_language(am_core::AppLanguage::En);
        assert_eq!(hint.title(), "Empty Playlist");
        assert!(hint.description().unwrap().contains("Add to Playlist"));
        for width in [500, 1040] {
            win.set_track_columns_compact(width <= 650);
            imp.collection_scroll.allocate(width, 760, -1, None);
            imp.collection_scroll.allocate(width, 760, -1, None);
            let bounds = hint.compute_bounds(&*imp.collection_scroll).unwrap();
            let header = imp
                .collection_header_content
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            assert!((bounds.center().x() - header.center().x()).abs() <= 1.0);
            assert_eq!(header.height(), imp.collection_artwork.height() as f32);
            assert!(bounds.y() > header.bottom_right().y());
            let title = find_search_widget::<gtk::Label>(&**hint).unwrap();
            let description = title.next_sibling().and_downcast::<gtk::Label>().unwrap();
            let start = title.compute_bounds(&**hint).unwrap().y();
            let end = description
                .compute_bounds(&**hint)
                .unwrap()
                .bottom_left()
                .y();
            assert!(description.width() <= 465);
            assert!((start + end - bounds.height()).abs() <= 2.0);
            assert_eq!(description.justify(), gtk::Justification::Center);
        }
        win.append_collection_tracks("old", 0, &tracks);
        win.append_collection_tracks(&playlist.id, 0, &[]);
        assert!(hint.get_visible());
        win.append_collection_tracks(&playlist.id, 0, &tracks);
        assert!(!hint.get_visible());
        assert!(
            imp.collection_tracks_list
                .row_at_index(0)
                .unwrap()
                .has_css_class("hesper-track-table-header")
        );
        playlist.can_edit = Some(false);
        win.set_collection(Some(&playlist));
        assert!(hint.get_visible() && hint.description().is_none_or(|s| s.is_empty()));
        win.present_loaded_collection(&playlist, SidebarPage::PlaylistsFavorites);
        assert!(!hint.get_visible());
        playlist.is_favorite_songs = true;
        win.set_collection(Some(&playlist));
        assert!(!hint.get_visible());
        playlist.is_favorite_songs = false;
        playlist.album = Some(AlbumDetailViewModel::default());
        win.set_collection(Some(&playlist));
        assert!(!hint.get_visible());
        win.set_collection(Some(&sample_playlist()));
        assert!(!hint.get_visible() && imp.collection_play_all_btn.is_sensitive());
        win.set_collection(None);
        assert!(!hint.get_visible());
        win.close();
    });
}

#[test]
fn collection_header_and_song_columns_align_at_tile_widths() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperCollectionTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let mut collection = sample_playlist();
        win.present_loaded_collection(&collection, SidebarPage::Collection);
        let imp = win.imp();
        assert_eq!(imp.collection_footer_meta.label(), "1 song · 10:00:00");
        let list = &*imp.collection_tracks_list;
        let table_container = list
            .parent()
            .and_downcast::<gtk::Box>()
            .expect("collection table margin container");
        assert_eq!(
            imp.collection_header_content.margin_start(),
            TRACK_TABLE_CONTENT_MARGIN
        );
        assert_eq!(
            imp.collection_header_content.margin_end(),
            TRACK_TABLE_CONTENT_MARGIN
        );
        assert_eq!(
            table_container.margin_start(),
            TRACK_TABLE_LIST_MARGIN_START
        );
        assert_eq!(table_container.margin_end(), TRACK_TABLE_LIST_MARGIN_END);
        let header = track_row_grid(&list.row_at_index(0).unwrap());
        let row = track_row_grid(&list.row_at_index(1).unwrap());
        let visible_title_inset = || {
            let label = &imp.collection_title_label;
            let (ink, _) = label.layout().iter().line_extents();
            label.layout_offsets().1 as f32 + ink.y() as f32 / gtk::pango::SCALE as f32
        };
        for width in [500, 650, 651, 900] {
            win.set_track_columns_compact(width <= 650);
            // Flush unmapped CSS style invalidation before final layout allocation.
            let _ = imp
                .collection_play_all_btn
                .measure(gtk::Orientation::Horizontal, -1);
            imp.collection_scroll.allocate(width, 760, -1, None);
            imp.collection_scroll.allocate(width, 760, -1, None);
            let cover = imp
                .collection_artwork
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let title_bounds = imp
                .collection_title_label
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            assert_eq!(title_bounds.x() - cover.bottom_right().x(), 24.0);
            let cap_inset = visible_title_inset();
            assert!(
                (title_bounds.y() + cap_inset - cover.y()).abs() <= 1.0,
                "playlist title cap top ({} + {cap_inset}) must align with cover top ({}) at {width}px",
                title_bounds.y(),
                cover.y()
            );
            let table = list.compute_bounds(&*imp.collection_scroll).unwrap();
            assert_eq!(cover.width(), cover.height());
            let gap = table.y() - cover.y() - cover.height();
            assert!(
                (24.0..=32.0).contains(&gap),
                "header and table are {gap}px apart at {width}px"
            );
            let play = imp
                .collection_play_all_btn
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            let shuffle = imp
                .collection_shuffle_btn
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            assert!(!imp.collection_queue_all_btn.get_visible());
            assert!(!imp.collection_more_btn.get_visible());
            assert!(!imp.collection_library_btn.get_visible());
            assert_eq!(shuffle.height(), 40.0);
            assert_eq!(shuffle.width(), 40.0);
            let play_content = imp.collection_play_all_btn.child().unwrap();
            assert!(
                play_content.width() >= play_content.measure(gtk::Orientation::Horizontal, -1).0
            );
            assert_eq!(play.height(), 40.0);
            assert_eq!(shuffle.y(), play.y());
            assert!(play.x() > shuffle.x() + shuffle.width());
            let gap_left = play.x() - (shuffle.x() + shuffle.width());
            assert!(
                (gap_left - 12.0).abs() <= 0.5,
                "left action gap={gap_left} at width={width}: shuffle={shuffle:?} play={play:?} box_spacing={}",
                imp.collection_actions_box.spacing()
            );
            let title_b = imp
                .collection_title_label
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            assert!(
                (shuffle.x() - title_b.x()).abs() <= 0.5,
                "Action bar left edge ({}) must align with title x ({})",
                shuffle.x(),
                title_b.x()
            );
            assert_eq!(play.y() + play.height(), cover.y() + cover.height());
            assert!(
                play.x() + play.width() <= width as f32 - TRACK_TABLE_CONTENT_MARGIN as f32 + 0.5,
                "play button must not clip at {width}px: play={play:?}"
            );
            let song_heading = header.child_at(2, 0).unwrap().first_child().unwrap();
            let row_cover = row.child_at(1, 0).unwrap();
            let row_title = row
                .child_at(2, 0)
                .unwrap()
                .first_child()
                .unwrap()
                .first_child()
                .unwrap();
            assert!(
                (song_heading.compute_bounds(list).unwrap().x()
                    - row_title.compute_bounds(list).unwrap().x())
                .abs()
                    <= 0.5,
                "Song column header must strictly align with track title start X"
            );
            assert_eq!(
                cover.x(),
                row_cover
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap()
                    .x()
            );
            let footer = imp
                .collection_footer_meta
                .compute_bounds(&*imp.collection_scroll)
                .unwrap();
            assert_eq!(footer.x(), cover.x());
            assert_eq!(width as f32 - footer.x() - footer.width(), cover.x());
            let title_cell = row.child_at(2, 0).unwrap().last_child().unwrap();
            let title = title_cell
                .first_child()
                .unwrap()
                .compute_bounds(list)
                .unwrap();
            let badge = title_cell
                .last_child()
                .unwrap()
                .compute_bounds(list)
                .unwrap();
            assert_eq!(badge.width(), 12.0);
            assert_eq!(badge.height(), 12.0);
            assert_eq!(badge.x() - title.x() - title.width(), 5.0);
            for column in 2..=5 {
                let header_cell = header.child_at(column, 0).unwrap();
                let row_cell = row.child_at(column, 0).unwrap();
                if column == 4 && width <= 650 {
                    assert!(!header_cell.get_visible() && !row_cell.get_visible());
                    continue;
                }
                let header_bounds = header_cell.compute_bounds(list).unwrap();
                let row_bounds = row_cell.compute_bounds(list).unwrap();
                assert_eq!(
                    (header_bounds.x(), header_bounds.width()),
                    (row_bounds.x(), row_bounds.width()),
                    "column {column} at {width}px, grid widths {} and {}, grid bounds {:?} and {:?}",
                    header.width(),
                    row.width(),
                    header.compute_bounds(list),
                    row.compute_bounds(list),
                );
            }
        }
        collection.id = "album".into();
        collection.title = "Álbum 专辑".into();
        collection.album = Some(AlbumDetailViewModel {
            release_date: Some("2024-05-31".into()),
            copyright: Some("℗ Example Records".into()),
            complete_album_id: Some("402".into()),
            ..Default::default()
        });
        collection.tracks[0].row_metadata.track_number = Some(7);
        let mut second_track = collection.tracks[0].clone();
        second_track.row_metadata.track_number = Some(112);
        collection.tracks.push(second_track);
        win.present_loaded_collection(&collection, SidebarPage::Collection);
        // The preceding playlist pass ended at 900px. This unmapped test bypasses
        // the breakpoint that normally applies compact play-button padding.
        win.set_track_columns_compact(true);
        imp.collection_scroll.allocate(500, 760, -1, None);
        let cover = imp
            .collection_artwork
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        let album_title_bounds = imp
            .collection_title_label
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        let album_cap_inset = visible_title_inset();
        assert!(
            (album_title_bounds.y() + album_cap_inset - cover.y()).abs() <= 1.0,
            "album title cap top ({} + {album_cap_inset}) must align with cover top ({})",
            album_title_bounds.y(),
            cover.y()
        );
        // Album action bar: symmetric [Shuffle 40×40] — [Play 40px pill] — [Library 40×40], zero clipping at 500px
        let alb_shuffle = imp
            .collection_shuffle_btn
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        let alb_play = imp
            .collection_play_all_btn
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        let alb_lib = imp
            .collection_library_btn
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        assert!(!imp.collection_more_btn.get_visible());
        assert_eq!((alb_shuffle.width(), alb_shuffle.height()), (40.0, 40.0));
        assert_eq!(alb_play.height(), 40.0);
        assert_eq!((alb_lib.width(), alb_lib.height()), (40.0, 40.0));
        assert_eq!(alb_shuffle.y(), alb_play.y());
        assert_eq!(alb_play.y(), alb_lib.y());
        assert_eq!(alb_play.y() + alb_play.height(), cover.y() + cover.height());
        assert!(
            ((alb_play.x() - (alb_shuffle.x() + alb_shuffle.width())) - 12.0).abs() <= 0.5
                && ((alb_lib.x() - (alb_play.x() + alb_play.width())) - 12.0).abs() <= 0.5,
            "album action bar must keep symmetric 12px spacing: shuffle={alb_shuffle:?} play={alb_play:?} lib={alb_lib:?}"
        );
        assert!(
            alb_lib.x() + alb_lib.width() <= 500.0 - TRACK_TABLE_CONTENT_MARGIN as f32 + 0.5,
            "album library button clipped at 500px: {alb_lib:?}"
        );
        let meta_col_b = imp
            .collection_meta_column
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        assert!(
            meta_col_b.height() <= cover.height() + 0.5,
            "album header right column height ({}) must not exceed cover height ({})",
            meta_col_b.height(),
            cover.height()
        );
        for metadata in [
            imp.collection_footer_meta.upcast_ref::<gtk::Widget>(),
            imp.collection_complete_btn.upcast_ref(),
        ] {
            assert_eq!(
                cover.x(),
                metadata
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap()
                    .x()
            );
        }
        let album_header_row = list.row_at_index(0).unwrap();
        assert!(album_header_row.has_css_class("hesper-track-table-header"));
        let album_header_grid = track_row_grid(&album_header_row);
        let album_header_song_x = album_header_grid
            .child_at(2, 0)
            .unwrap()
            .compute_bounds(&*imp.collection_scroll)
            .unwrap()
            .x();
        let mut title_x = None;
        for idx in 1..=2 {
            let row = list.row_at_index(idx).unwrap();
            let grid = track_row_grid(&row);
            let star = track_row_star(&row).upcast::<gtk::Widget>();
            let number = grid
                .child_at(1, 0)
                .and_downcast::<gtk::Overlay>()
                .unwrap()
                .child()
                .unwrap();
            let title = grid.child_at(2, 0).unwrap().first_child().unwrap();
            let duration = grid.child_at(5, 0).unwrap();
            let menu = grid.child_at(6, 0).unwrap();
            let bounds =
                |widget: &gtk::Widget| widget.compute_bounds(&*imp.collection_scroll).unwrap();
            let number_bounds = bounds(&number);
            let star_bounds = bounds(&star);
            let title_bounds = bounds(&title);
            assert!(
                (album_header_song_x - title_bounds.x()).abs() <= 0.5,
                "Album Song header X ({album_header_song_x}) must match track title X ({})",
                title_bounds.x()
            );
            assert_eq!(cover.x(), number_bounds.x());
            assert_eq!(
                number_bounds.x() - (star_bounds.x() + star_bounds.width()),
                10.0
            );
            assert_eq!(
                title_bounds.x() - (number_bounds.x() + number_bounds.width()),
                10.0
            );
            assert_eq!(*title_x.get_or_insert(title_bounds.x()), title_bounds.x());
            let row_bounds = bounds(row.upcast_ref());
            let row_center = row_bounds.y() + row_bounds.height() / 2.0;
            for child in [star, number, title, duration, menu] {
                let child_bounds = bounds(&child);
                let child_center = child_bounds.y() + child_bounds.height() / 2.0;
                assert!(
                    (row_center - child_center).abs() <= 1.0,
                    "{child:?} at {child_center}px, row center at {row_center}px"
                );
            }
        }
        win.present();
        // Exercise automatic viewport changes and real rasterization. 0 artists
        // denotes a playlist. The final album has no description.
        for (count, prefix) in [
            (0, "Favorite Songs"),
            (1, "专辑测试"),
            (3, "Álbum"),
            (4, "Orchestra"),
        ] {
            if count == 0 {
                collection.album = None;
            } else {
                collection.album = Some(AlbumDetailViewModel {
                    artists: (0..count)
                        .map(|i| ArtistLink {
                            id: i.to_string(),
                            name: Some(format!("Long Example Artist {i}")),
                            is_library: false,
                        })
                        .collect(),
                    genre: Some("Alternative Rock".into()),
                    year: Some("2024".into()),
                    release_date: Some("2024-05-31".into()),
                    copyright: Some("℗ Example Records".into()),
                    complete_album_id: Some("402".into()),
                    audio_traits: vec!["atmos".into(), "hi-res-lossless".into()],
                    ..Default::default()
                });
            }
            collection.title = format!(
                "{prefix} {}",
                "A long title across multiple lines 很长的标题 ".repeat(3)
            );
            collection.description =
                (count != 4).then(|| "专辑简介歌曲描述 Multiple lines of text here. ".repeat(20));
            win.present_loaded_collection(&collection, SidebarPage::Collection);
            for width in [500, 650, 651, 900, 1280] {
                win.set_track_columns_compact(width <= 650);
                imp.collection_scroll.allocate(width, 760, -1, None);
                imp.collection_scroll.allocate(width, 760, -1, None);
                let cover = imp
                    .collection_artwork
                    .compute_bounds(&*imp.collection_scroll)
                    .unwrap();
                let title = imp
                    .collection_title_label
                    .compute_bounds(&*imp.collection_artwork)
                    .unwrap();
                let btn = imp
                    .collection_play_all_btn
                    .compute_bounds(&*imp.collection_artwork)
                    .unwrap();
                let first_ink = title.y() + visible_title_inset();
                assert!(
                    (0.0..=1.0).contains(&first_ink),
                    "{count}/{width} title at {first_ink}"
                );
                assert_eq!(btn.y() + btn.height(), cover.height(), "{count}/{width}");
                assert_eq!(imp.collection_meta_column.height() as f32, cover.height());
                assert_eq!(imp.collection_description_expandable.get(), count != 4);
                assert_eq!(
                    imp.collection_description_more_label.get_visible(),
                    count != 4
                );
                if count != 4 {
                    let text = imp
                        .collection_description_label
                        .compute_bounds(&*imp.collection_meta_column)
                        .unwrap();
                    let more = imp
                        .collection_description_more_label
                        .compute_bounds(&*imp.collection_meta_column)
                        .unwrap();
                    assert_eq!(more.x() - text.bottom_right().x(), 6.0);
                    for label in [
                        &*imp.collection_description_label,
                        &*imp.collection_description_more_label,
                    ] {
                        let attrs = label.layout().attributes().unwrap();
                        let height = attrs
                            .iterator()
                            .get(gtk::pango::AttrType::LineHeight)
                            .unwrap();
                        let factor = height
                            .downcast_ref::<gtk::pango::AttrFloat>()
                            .unwrap()
                            .value();
                        assert!((factor - 1.25).abs() < 0.001);
                    }
                }
                let snap = gtk::Snapshot::new();
                imp.collection_title_slot
                    .snapshot_child(&*imp.collection_title_label, &snap);
                let mut surface =
                    gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 800, 128).unwrap();
                let cr = gtk::cairo::Context::new(&surface).unwrap();
                cr.translate(0.0, 16.0);
                snap.to_node().unwrap().draw(&cr);
                drop(cr);
                let stride = surface.stride() as usize;
                let pixels = surface.data().unwrap();
                let first_row = pixels
                    .chunks_exact(stride)
                    .position(|row| {
                        row.as_chunks::<4>()
                            .0
                            .iter()
                            .any(|pixel| u32::from_ne_bytes(*pixel) >> 24 > 32)
                    })
                    .unwrap() as i32
                    - 16;
                assert!(
                    (0..=1).contains(&first_row),
                    "{count}/{width} first ink at y={first_row}"
                );
                if count > 0 {
                    let layout = imp.collection_footer_meta.layout();
                    assert_eq!(layout.line_count(), 3);
                    let mut iter = layout.iter();
                    let first = iter.baseline();
                    while iter.next_line() {}
                    let line_height =
                        (iter.baseline() - first) as f32 / (2 * gtk::pango::SCALE) as f32;
                    let font = layout.context().metrics(None, None);
                    let em = (font.ascent() + font.descent()) as f32 / gtk::pango::SCALE as f32;
                    assert!(
                        line_height < em * 1.25,
                        "line height {line_height}, font {em}"
                    );
                    let label = imp
                        .collection_footer_meta
                        .compute_bounds(&*imp.collection_tracks_list)
                        .unwrap();
                    let complete = imp
                        .collection_complete_btn
                        .compute_bounds(&*imp.collection_tracks_list)
                        .unwrap();
                    assert_eq!(label.y() - imp.collection_tracks_list.height() as f32, 16.);
                    assert_eq!(complete.y() - label.y() - label.height(), 12.);
                }
            }
        }
        win.close();
    });
}

#[test]
fn only_headers_allow_window_dragging() {
    fn can_drag_window(widget: &gtk::Widget) -> bool {
        std::iter::successors(widget.parent(), gtk::Widget::parent)
            .filter(|parent| parent.is::<gtk::WindowHandle>())
            .any(|handle| {
                handle
                    .observe_controllers()
                    .iter::<glib::Object>()
                    .flatten()
                    .filter_map(|obj| obj.downcast::<gtk::GestureDrag>().ok())
                    .any(|drag| drag.propagation_phase() != gtk::PropagationPhase::None)
            })
    }

    crate::run_gtk_test(|| {
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperDragTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        assert!(can_drag_window(imp.sidebar_title_label.upcast_ref()));
        assert!(can_drag_window(imp.header_title.upcast_ref()));
        assert!(!can_drag_window(imp.content_stack.upcast_ref()));
        assert!(!can_drag_window(imp.sidebar_scroll.upcast_ref()));
        assert!(!can_drag_window(imp.player_bar_bin.upcast_ref()));
        let bar = win.player_bar();
        assert!(!can_drag_window(bar.track_title_label().upcast_ref()));
        assert!(!can_drag_window(bar.track_subtitle_label().upcast_ref()));
        win.close();
    });
}

#[test]
fn player_bar_centers_transport_at_responsive_breakpoints() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperPlayerBarTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();

        for width in [500, 639, 640, 799, 800, 899, 900, 1200] {
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let player_bar = win.player_bar();
            let track_info = &*player_bar.imp().track_info_box;
            player_bar.set_position_ms(3_681_000, 7_323_000);
            player_bar
                .quality()
                .update("Lossless", Some(crate::quality_badge_layout::LOSSLESS));
            player_bar.track_title_label().set_label("Track");
            player_bar.track_subtitle_label().set_label("Artist");
            let height = win
                .imp()
                .player_bar_bin
                .measure(gtk::Orientation::Vertical, width)
                .1;
            assert_eq!(height, 86);
            win.imp().player_bar_bin.allocate(width, height, -1, None);
            // The breakpoint bin defers allocating its updated child until the next frame.
            player_bar.allocate(width, height, -1, None);

            assert_eq!(player_bar.imp().track_subtitle_alt.margin_top(), 4);
            let short_width = track_info.width();
            let short_bounds = track_info.compute_bounds(player_bar).unwrap();
            let (_, short_natural, _, _) = track_info.measure(gtk::Orientation::Horizontal, -1);
            assert_eq!(short_bounds.width(), short_natural as f32);
            assert!(short_width < track_info.parent().unwrap().width());

            player_bar
                .track_title_label()
                .set_label(&"Long Track Name ".repeat(12));

            player_bar.allocate(width, height, -1, None);

            let (_, long_natural, _, _) = track_info.measure(gtk::Orientation::Horizontal, -1);
            let long_bounds = track_info.compute_bounds(player_bar).unwrap();
            assert!(track_info.width() > short_width);
            assert!(long_bounds.width() < long_natural as f32);
            assert_eq!(
                player_bar.imp().time_display_box.get_visible(),
                width >= 900
            );
            assert_eq!(player_bar.quality_menu_button().get_visible(), width >= 800);
            assert_eq!(player_bar.shuffle_button().get_visible(), width >= 640);
            assert_eq!(player_bar.repeat_button().get_visible(), width >= 640);
            let bounds = player_bar
                .play_pause_button()
                .compute_bounds(player_bar)
                .unwrap();
            let center = bounds.x() + bounds.width() / 2.0;
            assert!(
                (center - width as f32 / 2.0).abs() <= 0.5,
                "play button is centered at {center}px on a {width}px bar"
            );
            let artwork_bounds = player_bar
                .artwork_frame()
                .compute_bounds(player_bar)
                .unwrap();
            let meta_bounds = player_bar
                .track_meta_box()
                .compute_bounds(player_bar)
                .unwrap();
            let cover_button = player_bar.open_lyrics_button();
            assert_eq!(
                cover_button.compute_bounds(player_bar).unwrap(),
                artwork_bounds
            );
            assert_eq!(meta_bounds.x() - artwork_bounds.bottom_right().x(), 12.0);
            assert_eq!(player_bar.track_subtitle_label().margin_top(), 4);
            let card_center_y = short_bounds.y() + short_bounds.height() / 2.0;
            let artwork_center_y = artwork_bounds.y() + artwork_bounds.height() / 2.0;
            let meta_center_y = meta_bounds.y() + meta_bounds.height() / 2.0;
            let play_center_y = bounds.y() + bounds.height() / 2.0;
            // The divider is the first opaque pixel of the 80px body.
            let bar_visible_top_y = 6.0;
            assert_eq!(player_bar.height() as f32 - bar_visible_top_y, 80.0);
            assert_eq!(
                (artwork_bounds.width(), artwork_bounds.height()),
                (56.0, 56.0)
            );
            assert_eq!(artwork_bounds.x(), 12.0);
            assert_eq!(artwork_bounds.y() - bar_visible_top_y, 12.0);
            assert_eq!(height as f32 - artwork_bounds.bottom_right().y(), 12.0);
            let controls_center_y = (bar_visible_top_y + player_bar.height() as f32) / 2.0;
            let top_margin = short_bounds.y() - bar_visible_top_y;
            let bottom_margin =
                player_bar.height() as f32 - (short_bounds.y() + short_bounds.height());
            assert!(
                (top_margin - bottom_margin).abs() <= 0.5,
                "player bar top margin ({top_margin}px) != bottom margin ({bottom_margin}px) at {width}px"
            );
            assert!(
                (card_center_y - controls_center_y).abs() <= 0.5
                    && (artwork_center_y - controls_center_y).abs() <= 0.5
                    && (meta_center_y - controls_center_y).abs() <= 0.5,
                "left section vertical centers (card={card_center_y}, art={artwork_center_y}, meta={meta_center_y}) deviate from {controls_center_y}px at {width}px"
            );
            assert!(
                (card_center_y - play_center_y).abs() <= 0.5,
                "now playing card ({card_center_y}px) and play button ({play_center_y}px) misaligned at {width}px"
            );
            let queue_bounds = player_bar
                .queue_drawer_button()
                .compute_bounds(player_bar)
                .unwrap();
            let icon = player_bar.queue_drawer_button().child().unwrap();
            let icon_size = icon.measure(gtk::Orientation::Horizontal, -1).0;
            assert_eq!(icon_size, 16);
            let icon_right =
                icon.compute_bounds(player_bar).unwrap().center().x() + icon_size as f32 * 0.5;
            assert_eq!(width as f32 - icon_right, 22.0);
            let right_center_y = queue_bounds.y() + queue_bounds.height() / 2.0;
            assert!(
                (right_center_y - controls_center_y).abs() <= 0.5,
                "right control group vertical center {right_center_y}px deviates from {controls_center_y}px at {width}px"
            );
            if width >= 900 {
                let time_bounds = player_bar
                    .imp()
                    .time_display_box
                    .compute_bounds(player_bar)
                    .unwrap();
                let quality_bounds = player_bar
                    .quality_menu_button()
                    .compute_bounds(player_bar)
                    .unwrap();
                assert!(
                    (time_bounds.center().y() - controls_center_y).abs() <= 0.5
                        && (quality_bounds.center().y() - controls_center_y).abs() <= 0.5,
                    "right time ({}) / quality ({}) centers deviate from {controls_center_y}px",
                    time_bounds.center().y(),
                    quality_bounds.center().y()
                );
            }
            let left_margin = short_bounds.x();
            let right_margin = width as f32 - queue_bounds.bottom_right().x();
            assert!(
                (left_margin - 12.0).abs() <= 0.5 && (right_margin - 12.0).abs() <= 0.5,
                "expected 12px track and queue button margins at {width}px, got {left_margin}/{right_margin}"
            );
        }
    });
}

#[test]
fn offscreen_cards_do_not_request_or_pin_hundreds_of_textures() {
    crate::run_gtk_test(|| {
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperCoverBudgetTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let rx = win.action_receiver();
        let cards: Vec<_> = (0..607)
            .map(|i| {
                win.create_bound_thumb(Some(&format!("cover-{i}")), 192, "hesper-cover-card-art")
            })
            .collect();
        let requests = std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|a| matches!(a, UiAction::RequestArtworkThumbnail { .. }))
            .count();
        // Simulate late completions after a page change. Share the backing
        // fixture to count actual GTK lifetimes without allocating 579 MiB.
        let pixels = glib::Bytes::from_owned(vec![255u8; 500 * 500 * 4]);
        let mut textures = Vec::new();
        for i in 0..cards.len() {
            let texture =
                gdk::MemoryTexture::new(500, 500, gdk::MemoryFormat::R8g8b8a8, &pixels, 2000);
            textures.push(texture.downgrade());
            win.set_artwork_thumbnail(&format!("cover-{i}"), 384, texture.upcast_ref());
        }
        let alive = || {
            textures
                .iter()
                .filter(|weak| weak.upgrade().is_some())
                .count()
        };
        let cached = alive();
        win.clear_thumbnail_cache();
        let pinned = alive();
        assert_eq!(
            (requests, cached, pinned),
            (0, thumbnails::THUMBNAIL_CACHE_BYTES / pixels.len(), 0)
        );
        drop(cards);
        win.close();
    });
}

#[test]
fn failed_thumbnail_releases_pending_and_detail_backfills_library_grid_card() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperArtworkBackfillTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let rx = win.action_receiver();
        while rx.try_recv().is_ok() {}

        // Only mapped slots request artwork. Failed requests release the
        // pending key so another visible card can retry.
        let flaky_url = "https://cdn.example.com/flaky-600x600bb.jpg";
        let host = gtk::Window::new();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        host.set_child(Some(&row));
        host.present();
        let add_card = || {
            let frame = win.create_bound_thumb(Some(flaky_url), 168, "hesper-cover-card-art");
            row.append(&frame);
            row.allocate(600, 200, -1, None);
            win.refresh_thumbnails();
        };
        let request = UiAction::RequestArtworkThumbnail {
            url: flaky_url.into(),
            target_px: 384,
        };
        add_card();
        assert_eq!(rx.try_recv(), Ok(request.clone()));
        add_card();
        assert!(rx.try_recv().is_err());
        win.mark_artwork_thumbnail_failed(flaky_url, 384);
        add_card();
        assert_eq!(rx.try_recv(), Ok(request));
        host.close();

        // 2. A library album initially missing artwork_url gets backfilled when detail loads its cover.
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Albums,
            signed_in: true,
            items: vec![SearchResultItem {
                id: "l.jp_single".into(),
                kind: SearchResultKind::Album,
                title: "常夏☆サンシャイン / Wish Song 【第8話盤】 - Single".into(),
                subtitle: "Liella!".into(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            }],
            total: Some(1),
            has_more: false,
            page_failed: false,
            status_message: String::new(),
        });
        win.navigate_to(SidebarPage::LibraryAlbums);
        win.present();
        win.allocate(1200, 800, -1, None);
        let resolved_url = "https://cdn.example.com/resolved-jp-600x600bb.jpg";
        let bytes = glib::Bytes::from_owned(vec![200u8; 4 * 4 * 4]);
        let tex: gdk::Texture =
            gdk::MemoryTexture::new(4, 4, gdk::MemoryFormat::R8g8b8a8, &bytes, 16).upcast();
        win.set_artwork_thumbnail(resolved_url, 600, &tex);
        win.backfill_collection_artwork("l.jp_single", resolved_url);

        // Memory cache updated.
        assert_eq!(
            win.imp().library_tab_caches.borrow()[LibraryTab::Albums.index()].items[0]
                .artwork_url
                .as_deref(),
            Some(resolved_url)
        );
        // Live grid card HesperArtworkFrame immediately painted with the resolved texture!
        let card_slots = win.imp().collection_thumb_slots.borrow();
        let card_frame = card_slots
            .get("l.jp_single")
            .and_then(|v| v.first())
            .and_then(glib::WeakRef::upgrade)
            .expect("live grid card frame");
        assert!(
            card_frame.picture().and_then(|p| p.paintable()).is_some(),
            "library album grid card should immediately display detail-resolved artwork"
        );
        win.close();
    });
}

fn check_window_and_dialogs_mount_contract_and_bindings() {
    crate::init_resources();
    let app = adw::Application::builder()
        .application_id("io.github.scsfu.HesperTest")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let ran = std::rc::Rc::new(Cell::new(false));
    let ran_clone = std::rc::Rc::clone(&ran);

    app.connect_activate(move |app| {
        crate::load_base_stylesheet();
        let clock = Arc::new(AtomicClockStore::new());
        let win = HesperWindow::new(app, clock);

        // 1. 冻结 LyricsView 挂载契约
        let lv = win.lyrics_view().expect("lyrics view mounted");
        assert!(lv.hexpands());
        assert!(lv.vexpands());
        assert_eq!(lv.overflow(), gtk::Overflow::Hidden);

        // 2. Strict Bit-Perfect 锁音量 100%、收拢开关状态并设置绿标，尚无解码元数据时不猜测档位
        let snap = PlaybackSnapshot {
            strict_bit_perfect: true,
            volume: 0.42,
            badge: BitPerfectBadge::BitPerfect {
                rate_hz: 96_000,
                bit_depth: 24,
            },
            ..PlaybackSnapshot::default()
        };
        win.bind_playback_snapshot(&snap);
        assert!(win.player_bar().is_volume_locked());
        assert!((win.player_bar().volume_value() - 1.0).abs() < f64::EPSILON);
        assert!(win.player_bar().strict_switch().is_active());
        assert_eq!(win.player_bar().compact_badge_text(), am_core::tr("Audio"));
        assert!(win.player_bar().seek_scale().hexpands());
        assert!((64..=120).contains(&win.player_bar().seek_scale().width_request()));
        assert!(
            win.player_bar()
                .play_pause_button()
                .has_css_class("hesper-play-paused")
        );
        assert!(!win.is_lyrics_open());
        assert!(!win.is_queue_drawer_open());

        // 验证 600x600 高清纹理注入后，底栏封面框严格锁定在 56x56，绝不撑高底栏
        let big_pixels = vec![120u8; 600 * 600 * 4];
        let big_tex: gdk::Texture = gdk::MemoryTexture::new(
            600,
            600,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from(&big_pixels),
            600 * 4,
        )
        .upcast();
        win.set_artwork_texture(Some(&big_tex));
        let (art_min_w, art_nat_w, _, _) = win
            .player_bar()
            .artwork_frame()
            .measure(gtk::Orientation::Horizontal, -1);
        let (art_min_h, art_nat_h, _, _) = win
            .player_bar()
            .artwork_frame()
            .measure(gtk::Orientation::Vertical, -1);
        assert_eq!((art_min_w, art_nat_w), (56, 56));
        assert_eq!((art_min_h, art_nat_h), (56, 56));
        let (_, bar_nat_h, _, _) = win.player_bar().measure(gtk::Orientation::Vertical, 1100);
        assert!(
            bar_nat_h == 86,
            "player_bar height {bar_nat_h}px blown up by 600x600 artwork"
        );
        let (lyrics_cov_min, lyrics_cov_nat, _, _) = win
            .lyrics_page()
            .cover_frame()
            .measure(gtk::Orientation::Horizontal, -1);
        assert!(lyrics_cov_nat >= 240 && lyrics_cov_min >= 84);

        let playing_snap = PlaybackSnapshot {
            state: am_core::PlaybackState::Playing,
            current_track: Some(am_core::TrackMetadata {
                track_id: "track-sym-9".to_string(),
                title: "Symphony No. 9 in D Minor, Op. 125: IV. Presto - Allegro assai (Live)"
                    .to_string(),
                artist: "Berliner Philharmoniker & Herbert von Karajan".to_string(),
                album: "Beethoven: Complete Symphonies".to_string(),
                codec: "ALAC".to_string(),
                sample_rate_hz: 96_000,
                bit_depth: 24,
                channels: 2,
                duration_ms: 240_000,
            }),
            ..snap
        };
        win.bind_playback_snapshot(&playing_snap);
        win.set_has_lyrics(true);
        assert_eq!(
            win.player_bar().track_subtitle_label().label(),
            "Berliner Philharmoniker & Herbert von Karajan · Beethoven: Complete Symphonies"
        );
        assert!(
            !win.player_bar()
                .play_pause_button()
                .has_css_class("hesper-play-paused")
        );

        // 验证底栏左下角曲目信息长度自适应：无固定 max-width-chars 截断，宽屏自由展开，窄屏仍 <= 500px
        assert!(win.player_bar().track_meta_box().hexpands());
        assert!(win.player_bar().track_title_label().hexpands());
        assert!(win.player_bar().track_subtitle_label().hexpands());
        assert!((win.player_bar().track_title_label().xalign() - 0.0).abs() < f32::EPSILON);
        assert!((win.player_bar().track_subtitle_label().xalign() - 0.0).abs() < f32::EPSILON);
        assert_eq!(
            win.player_bar().track_title_label().ellipsize(),
            gtk::pango::EllipsizeMode::End
        );
        assert_eq!(
            win.player_bar().track_subtitle_label().ellipsize(),
            gtk::pango::EllipsizeMode::End
        );
        assert_eq!(win.player_bar().track_title_label().width_chars(), 6);
        assert_eq!(win.player_bar().track_subtitle_label().width_chars(), 6);
        assert_eq!(win.player_bar().track_title_label().max_width_chars(), -1);
        assert_eq!(
            win.player_bar().track_subtitle_label().max_width_chars(),
            -1
        );
        let (title_min_w, title_nat_w, _, _) = win
            .player_bar()
            .track_title_label()
            .measure(gtk::Orientation::Horizontal, -1);
        assert!(
            title_nat_w > 250 && title_min_w <= 100,
            "expected adaptive title measurement, got min={title_min_w}, nat={title_nat_w}"
        );

        // 验证底栏与全屏歌词页进度条拖拽防抖：拖动中不发 SeekMs 且屏蔽后台旧时钟回拉，松手发一次 SeekMs
        while win.action_receiver().try_recv().is_ok() {}
        win.set_playback_position_ms(10_000, 240_000);
        assert_eq!(win.player_bar().position_label().label(), "0:10");
        assert_eq!(win.lyrics_page().position_label().label(), "0:10");
        {
            let bar_seek = win.player_bar().imp().seek_controller.state_rc();
            bar_seek.borrow_mut().on_pointer_press();
            assert_eq!(
                bar_seek.borrow_mut().on_change_value(95_000.0),
                crate::seek::SeekDecision::PreviewOnly { preview_ms: 95_000 }
            );
            win.player_bar().position_label().set_label("1:35");
            // 拖动中后台旧时钟刷新不得覆盖预览
            win.player_bar().set_position_ms(11_000, 240_000);
            assert_eq!(win.player_bar().position_label().label(), "1:35");
            assert!(
                win.action_receiver().try_recv().is_err(),
                "dragging must not emit SeekMs"
            );
            let commit = bar_seek
                .borrow_mut()
                .on_pointer_release(std::time::Instant::now());
            assert_eq!(
                commit,
                crate::seek::SeekDecision::CommitSeek { target_ms: 95_000 }
            );
            // 刚松手后台旧时钟刷新仍被保护窗口拦截
            win.player_bar().set_position_ms(11_500, 240_000);
            assert_eq!(win.player_bar().position_label().label(), "1:35");
            // 真实时钟追上后平滑恢复跟踪
            win.player_bar().set_position_ms(95_500, 240_000);
            assert_eq!(win.player_bar().position_label().label(), "1:35");
            win.player_bar().set_position_ms(97_000, 240_000);
            assert_eq!(win.player_bar().position_label().label(), "1:37");
        }
        {
            let lp_seek = win.lyrics_page().imp().seek_controller.state_rc();
            lp_seek.borrow_mut().on_pointer_press();
            assert_eq!(
                lp_seek.borrow_mut().on_change_value(125_000.0),
                crate::seek::SeekDecision::PreviewOnly {
                    preview_ms: 125_000
                }
            );
            win.lyrics_page().position_label().set_label("2:05");
            win.lyrics_page().set_position_ms(12_000, 240_000);
            assert_eq!(win.lyrics_page().position_label().label(), "2:05");
            assert_eq!(
                lp_seek
                    .borrow_mut()
                    .on_pointer_release(std::time::Instant::now()),
                crate::seek::SeekDecision::CommitSeek { target_ms: 125_000 }
            );
            win.lyrics_page().set_position_ms(126_000, 240_000);
            assert_eq!(win.lyrics_page().position_label().label(), "2:06");
        }

        // 验证全屏歌词页左栏 5 行绑定、等宽对齐与 `⋮` 菜单未接通项隐藏逻辑
        win.lyrics_page().prepare_for_window_size(1280, 800);
        let expected_side = crate::compute_lyrics_cover_side(1280, 800);
        assert_eq!(
            win.lyrics_page().imp().left_inner_box.width_request(),
            expected_side
        );
        assert!(win.lyrics_page().title_label().hexpands());
        assert_eq!(
            win.lyrics_page().title_label().ellipsize(),
            gtk::pango::EllipsizeMode::None
        );
        assert!(!win.lyrics_page().quality_badge_button().hexpands());
        assert_eq!(win.lyrics_page().quality_badge_text(), "Hi-Res");
        assert!(win.lyrics_page().quality_badge_button().has_css_class("hesper-strict-active"));
        assert!(win.player_bar().quality_menu_button().has_css_class("hesper-strict-active"));
        assert_eq!(win.player_bar().compact_badge_text(), "Hi-Res");
        assert!(
            win.player_bar()
                .quality_menu_button()
                .has_css_class("hesper-quality-ok")
        );
        assert_eq!(
            win.lyrics_page().subtitle_label().label(),
            "Berliner Philharmoniker & Herbert von Karajan"
        );
        assert_eq!(
            win.lyrics_page().album_label().label(),
            "Beethoven: Complete Symphonies"
        );
        assert!(
            win.lyrics_page()
                .controls_reveal_box()
                .property::<bool>("visible")
        );
        assert!(win.lyrics_page().is_controls_revealed());
        assert_eq!(
            win.lyrics_page().controls_reveal_box().halign(),
            gtk::Align::Fill
        );
        assert_eq!(
            win.lyrics_page().controls_reveal_box().valign(),
            gtk::Align::End
        );
        assert_eq!(
            win.lyrics_page().controls_reveal_box().parent().as_ref(),
            Some(
                win.lyrics_page()
                    .imp()
                    .root_overlay
                    .upcast_ref::<gtk::Widget>()
            )
        );
        let metrics = crate::compute_fullscreen_layout_metrics(1280, 800);
        assert_eq!(win.lyrics_page().seek_scale().width_request(), metrics.seek_bar_width);
        assert!(
            win.lyrics_page()
                .top_bar()
                .has_css_class("hesper-lyrics-controls-wrap")
        );
        assert_eq!(win.lyrics_page().imp().left_width_guide.content_width(), metrics.left_column_width);
        assert_eq!(win.lyrics_page().imp().body_box.spacing(), metrics.column_gap);

        // 底栏曲目卡片与纯点击触发按钮禁用 click 焦点残留
        assert!(
            !win.player_bar()
                .open_lyrics_button()
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.player_bar()
                .shuffle_button()
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.player_bar()
                .imp()
                .prev_button
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.player_bar()
                .play_pause_button()
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.player_bar()
                .imp()
                .next_button
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.player_bar()
                .repeat_button()
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.lyrics_page()
                .shuffle_button()
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.lyrics_page()
                .prev_button()
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.lyrics_page()
                .play_pause_button()
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.lyrics_page()
                .next_button()
                .property::<bool>("focus-on-click")
        );
        assert!(
            !win.lyrics_page()
                .repeat_button()
                .property::<bool>("focus-on-click")
        );

        // 歌名行右端轻量 24px ⭐ 喜爱/取消喜爱按钮切换与动作派发（24x24 居中 GtkImage + 双态 Apple Music SVG）
        while win.action_receiver().try_recv().is_ok() {}
        let fav_btn = win.lyrics_page().favorite_button();
        let fav_icon = win.lyrics_page().favorite_icon();
        assert!(fav_btn.is_sensitive());
        assert!(!fav_btn.property::<bool>("focus-on-click"));
        assert_eq!(fav_btn.halign(), gtk::Align::Center);
        assert_eq!(fav_btn.valign(), gtk::Align::Center);
        assert_eq!(fav_btn.width_request(), 24);
        assert_eq!(fav_btn.height_request(), 24);
        assert!(fav_btn.has_css_class("favorite-btn"));
        assert_eq!(fav_icon.pixel_size(), 24);
        assert!(!win.lyrics_page().is_track_favorite());
        assert_eq!(
            fav_icon.icon_name().as_deref(),
            Some(crate::STAR_OUTLINE_ICON)
        );
        if let Some(display) = gtk::gdk::Display::default() {
            let theme = gtk::IconTheme::for_display(&display);
            for name in [crate::STAR_OUTLINE_ICON, crate::STAR_FILLED_BADGE_ICON] {
                assert!(theme.has_icon(name));
                let paintable = theme.lookup_icon(
                    name,
                    &[],
                    24,
                    1,
                    gtk::TextDirection::Ltr,
                    gtk::IconLookupFlags::empty(),
                );
                let uri = paintable
                    .file()
                    .map(|f| f.uri().to_string())
                    .unwrap_or_default();
                assert!(
                    uri.starts_with("resource:///io/github/scsfu/Hesper/icons/"),
                    "star icon `{name}` must resolve from embedded GResource, got `{uri}`"
                );
            }
        }
        fav_btn.emit_clicked();
        assert!(win.lyrics_page().is_track_favorite());
        assert_eq!(
            fav_icon.icon_name().as_deref(),
            Some(crate::STAR_FILLED_BADGE_ICON)
        );
        assert!(fav_btn.has_css_class("is-favorited"));
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::SetTrackFavorite {
                track_id: "track-sym-9".to_string(),
                favorite: true,
            })
        );
        fav_btn.emit_clicked();
        assert!(!win.lyrics_page().is_track_favorite());
        assert!(!fav_btn.has_css_class("is-favorited"));
        assert_eq!(
            fav_icon.icon_name().as_deref(),
            Some(crate::STAR_OUTLINE_ICON)
        );
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::SetTrackFavorite {
                track_id: "track-sym-9".to_string(),
                favorite: false,
            })
        );

        // 验证 TrackSelected 先到达后，异步设置喜爱不会被同曲目的后续 PlaybackSnapshot 擦除，切新曲才重置
        win.set_active_track_id(Some("track-preloaded-fav"));
        assert!(!win.lyrics_page().is_track_favorite());
        win.set_track_favorite(true);
        let preloaded_snap = PlaybackSnapshot {
            current_track: Some(am_core::TrackMetadata {
                track_id: "track-preloaded-fav".to_string(),
                title: "Preloaded".to_string(),
                artist: "Artist".to_string(),
                album: "Album".to_string(),
                codec: "ALAC".to_string(),
                sample_rate_hz: 44_100,
                bit_depth: 16,
                channels: 2,
                duration_ms: 180_000,
            }),
            ..playing_snap.clone()
        };
        win.bind_playback_snapshot(&preloaded_snap);
        assert!(win.lyrics_page().is_track_favorite());
        assert!(fav_btn.has_css_class("is-favorited"));
        win.bind_playback_snapshot(&playing_snap);
        win.set_has_lyrics(true);
        assert!(!win.lyrics_page().is_track_favorite());
        assert_eq!(
            fav_icon.icon_name().as_deref(),
            Some(crate::STAR_OUTLINE_ICON)
        );

        // 第 5 行 `⋮` 更多菜单：默认全未接通 -> 整颗 `⋮` 按钮与全部 8 项均隐藏（零空壳）
        assert!(
            !win.lyrics_page()
                .track_more_button()
                .property::<bool>("visible")
        );
        for action in crate::TrackMenuAction::ALL {
            assert!(!win.lyrics_page().is_track_menu_action_visible(action));
        }

        // 仅接通部分能力 -> 仅显示已接通项，其余自动隐藏，点击发出精确 UiAction
        let partial_caps = TrackMenuCapabilities {
            add_to_library: true,
            create_station: true,
            favorite: true,
            ..TrackMenuCapabilities::none()
        };
        win.set_track_menu_capabilities(partial_caps);
        assert_eq!(win.track_menu_capabilities(), partial_caps);
        assert!(
            win.lyrics_page()
                .track_more_button()
                .property::<bool>("visible")
        );
        assert!(
            win.lyrics_page()
                .is_track_menu_action_visible(crate::TrackMenuAction::AddToLibrary)
        );
        assert!(
            win.lyrics_page()
                .is_track_menu_action_visible(crate::TrackMenuAction::CreateStation)
        );
        assert!(
            win.lyrics_page()
                .is_track_menu_action_visible(crate::TrackMenuAction::Favorite)
        );
        assert!(
            !win.lyrics_page()
                .is_track_menu_action_visible(crate::TrackMenuAction::AddToPlaylist)
        );
        assert!(
            !win.lyrics_page()
                .is_track_menu_action_visible(crate::TrackMenuAction::CopyLink)
        );
        assert!(
            !win.lyrics_page()
                .is_track_menu_action_visible(crate::TrackMenuAction::TrackInfo)
        );
        assert!(
            !win.lyrics_page()
                .is_track_menu_action_visible(crate::TrackMenuAction::SleepTimer)
        );
        assert!(
            !win.lyrics_page()
                .is_track_menu_action_visible(crate::TrackMenuAction::SuggestLess)
        );

        while win.action_receiver().try_recv().is_ok() {}
        win.lyrics_page()
            .track_menu_item_button(crate::TrackMenuAction::AddToLibrary)
            .emit_clicked();
        win.lyrics_page()
            .track_menu_item_button(crate::TrackMenuAction::CreateStation)
            .emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::AddTrackToLibrary {
                track_id: "track-sym-9".to_string(),
            })
        );
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::CreateTrackStation {
                track_id: "track-sym-9".to_string(),
            })
        );

        // 全接通校验与互斥口味动作
        win.set_track_menu_capabilities(TrackMenuCapabilities::all());
        for action in crate::TrackMenuAction::ALL {
            assert!(win.lyrics_page().is_track_menu_action_visible(action));
        }
        win.lyrics_page()
            .track_menu_item_button(crate::TrackMenuAction::SuggestLess)
            .emit_clicked();
        win.lyrics_page()
            .track_menu_item_button(crate::TrackMenuAction::SleepTimer)
            .emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::SetTrackDisliked {
                track_id: "track-sym-9".to_string(),
                disliked: true,
            })
        );
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::OpenSleepTimer)
        );
        win.set_track_menu_capabilities(TrackMenuCapabilities::none());
        assert!(
            !win.lyrics_page()
                .track_more_button()
                .property::<bool>("visible")
        );

        win.player_bar().set_compact(true);
        assert!(!win.player_bar().quality_menu_button().get_visible());
        assert!(win.player_bar().queue_drawer_button().get_visible());
        win.player_bar().set_compact(false);
        assert!(win.player_bar().quality_menu_button().get_visible());
        assert!(win.player_bar().volume_scale().width_request() >= 100);

        let (min_width, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            min_width <= 500,
            "window min width {min_width}px exceeds 500px narrow tiling budget"
        );

        // 3. 顶层栈全屏歌词页 + 窄屏自适应 + 右侧抽屉
        let bar_badge = win.player_bar().quality_menu_button();
        let page_badge = win.lyrics_page().quality_badge_button();
        let quality = bar_badge.popover().unwrap();
        win.set_lyrics_open(true);
        assert!(win.is_lyrics_open());
        assert_eq!(page_badge.popover().as_ref(), Some(&quality));
        assert!(bar_badge.popover().is_none());
        // 映射前 GTK 直接反映初始全屏请求，测试不依赖窗口管理器的异步响应。
        let fullscreen = win.lyrics_page().fullscreen_button();
        assert_eq!(
            fullscreen.icon_name().as_deref(),
            Some("view-fullscreen-symbolic")
        );
        fullscreen.emit_clicked();
        assert!(win.is_fullscreen());
        assert_eq!(
            fullscreen.icon_name().as_deref(),
            Some("view-restore-symbolic")
        );
        assert_eq!(
            fullscreen.tooltip_text().as_deref(),
            Some(am_core::tr("Exit Fullscreen (Esc)"))
        );
        win.dismiss_lyrics_layer();
        assert!(win.is_lyrics_open());
        assert!(!win.is_fullscreen());
        assert_eq!(
            fullscreen.icon_name().as_deref(),
            Some("view-fullscreen-symbolic")
        );
        win.fullscreen();
        assert_eq!(
            fullscreen.icon_name().as_deref(),
            Some("view-restore-symbolic")
        );
        fullscreen.emit_clicked();
        assert!(!win.is_fullscreen());
        win.lyrics_page().set_narrow(true);
        assert!(win.lyrics_page().is_narrow());
        let (narrow_cov_min, narrow_cov_nat, _, _) = win
            .lyrics_page()
            .cover_frame()
            .measure(gtk::Orientation::Horizontal, -1);
        assert_eq!((narrow_cov_min, narrow_cov_nat), (92, 92));
        let (narrow_lyrics_min, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            narrow_lyrics_min <= 500,
            "narrow lyrics min_width {narrow_lyrics_min} > 500"
        );
        win.lyrics_page().set_narrow(false);
        assert!(!win.lyrics_page().is_narrow());
        fullscreen.emit_clicked();
        win.set_lyrics_open(false);
        assert!(!win.is_lyrics_open());
        assert_eq!(bar_badge.popover().as_ref(), Some(&quality));
        assert!(page_badge.popover().is_none());
        assert!(!win.is_fullscreen());
        win.fullscreen();
        win.set_lyrics_open(true);
        win.set_lyrics_open(false);
        assert!(win.is_fullscreen());
        win.unfullscreen();

        win.set_queue_drawer_open(true);
        assert!(win.is_queue_drawer_open());
        win.set_queue_drawer_open(false);
        assert!(!win.is_queue_drawer_open());

        // 官方 5 键独立随机/循环双向同步校验（底栏 / 全屏歌词页 / 抽屉三端同时亮起，互不覆盖且不出现 Standard 文案）
        let active_ctrl = PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::One,
            autoplay: true,
        };
        win.set_playback_controls(active_ctrl);
        assert!(win.player_bar().shuffle_button().is_active());
        assert!(
            win.player_bar()
                .shuffle_button()
                .has_css_class("hesper-mode-active")
        );
        assert!(
            win.player_bar()
                .repeat_button()
                .has_css_class("hesper-mode-active")
        );
        assert_eq!(
            win.player_bar().repeat_button().icon_name().as_deref(),
            Some("media-playlist-repeat-song-symbolic")
        );
        assert!(win.lyrics_page().shuffle_button().is_active());
        assert!(
            win.lyrics_page()
                .shuffle_button()
                .has_css_class("hesper-mode-active")
        );
        assert!(
            win.lyrics_page()
                .repeat_button()
                .has_css_class("hesper-mode-active")
        );
        assert_eq!(
            win.lyrics_page().repeat_button().icon_name().as_deref(),
            Some("media-playlist-repeat-song-symbolic")
        );
        assert!(
            win.imp()
                .drawer_shuffle_btn
                .has_css_class("hesper-mode-active")
        );
        assert!(
            win.imp()
                .drawer_repeat_btn
                .has_css_class("hesper-mode-active")
        );
        assert!(
            win.imp()
                .drawer_autoplay_btn
                .has_css_class("hesper-mode-active")
        );
        assert!(!win.imp().drawer_subtitle_label.label().contains("Standard"));

        // Shuffle + RepeatAll 共存验证
        win.set_playback_controls(PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::All,
            autoplay: false,
        });
        assert!(win.player_bar().shuffle_button().is_active());
        assert!(
            win.player_bar()
                .repeat_button()
                .has_css_class("hesper-mode-active")
        );
        assert_eq!(
            win.player_bar().repeat_button().icon_name().as_deref(),
            Some("media-playlist-repeat-symbolic")
        );
        assert!(win.lyrics_page().shuffle_button().is_active());
        assert_eq!(
            win.lyrics_page().repeat_button().icon_name().as_deref(),
            Some("media-playlist-repeat-symbolic")
        );

        // 点击底栏与全屏页 5 键独立动作派发验证
        while win.action_receiver().try_recv().is_ok() {}
        win.player_bar().shuffle_button().emit_clicked();
        win.player_bar().repeat_button().emit_clicked();
        win.lyrics_page().shuffle_button().emit_clicked();
        win.lyrics_page().repeat_button().emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::SetShuffle(false))
        );
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::CycleRepeatMode)
        );
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::SetShuffle(false))
        );
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::CycleRepeatMode)
        );

        win.set_playback_controls(PlaybackControlState::default());
        assert!(!win.player_bar().shuffle_button().is_active());
        assert!(
            !win.player_bar()
                .shuffle_button()
                .has_css_class("hesper-mode-active")
        );
        assert!(
            !win.player_bar()
                .repeat_button()
                .has_css_class("hesper-mode-active")
        );
        assert!(!win.lyrics_page().shuffle_button().is_active());
        assert!(
            !win.lyrics_page()
                .repeat_button()
                .has_css_class("hesper-mode-active")
        );
        assert!(
            !win.imp()
                .drawer_autoplay_btn
                .has_css_class("hesper-mode-active")
        );
        assert!(!win.imp().drawer_subtitle_label.label().contains("Standard"));

        // 应用设置中的背景融合与全屏页翻译开关
        win.set_lyrics_blend_plus_lighter(false);
        assert!(!win.imp().settings_page.imp().blend_mode_row.is_active());
        assert!(!lv.blend_plus_lighter());
        win.set_lyrics_blend_plus_lighter(true);
        assert!(win.imp().settings_page.imp().blend_mode_row.is_active());
        assert!(lv.blend_plus_lighter());
        win.set_lyrics_show_translations(false);
        assert!(!lv.show_translations());
        win.set_lyrics_show_translations(true);
        assert!(lv.show_translations());

        // 验证全屏歌词页体验：SlideUpDown 转场、顶栏无冗余中央小横条、歌词显隐开关/纯音乐居中海报、暂停缩放与静止隐藏光标
        assert_eq!(
            win.imp().root_view_stack.transition_type(),
            gtk::StackTransitionType::SlideUpDown
        );
        assert_eq!(win.imp().root_view_stack.transition_duration(), 360);
        assert!(
            win.lyrics_page().top_bar().center_widget().is_none(),
            "fullscreen top bar must not contain a center collapse pill"
        );

        // 右下角依次为歌词、音量、待播清单。
        assert_eq!(
            win.lyrics_page().lyrics_visibility_toggle().next_sibling().as_ref(),
            Some(win.lyrics_page().volume_menu_button().upcast_ref::<gtk::Widget>())
        );
        assert!(
            win.lyrics_page()
                .volume_menu_button()
                .property::<bool>("visible")
        );
        assert!(win.lyrics_page().lyrics_visibility_toggle().is_active());
        assert!(win.lyrics_page().lyrics_visibility_toggle().is_sensitive());
        assert!(!win.lyrics_page().is_poster_mode());
        assert!(
            win.lyrics_page()
                .lyrics_slot()
                .property::<bool>("visible")
        );

        win.lyrics_page().prepare_for_window_size(960, 1040);
        win.lyrics_page().lyrics_visibility_toggle().set_active(false);
        assert!(win.lyrics_page().is_poster_mode());
        assert!(
            !win.lyrics_page()
                .lyrics_slot()
                .property::<bool>("visible")
        );
        assert_eq!(
            win.lyrics_page().imp().left_column.halign(),
            gtk::Align::Center
        );
        assert_eq!(win.lyrics_page().imp().left_width_guide.content_width(), 0);
        assert_eq!(
            win.lyrics_page().imp().left_inner_box.width_request(),
            crate::compute_poster_cover_side(960, 1040)
        );
        assert!(
            crate::compute_poster_cover_side(960, 1040)
                > crate::compute_lyrics_cover_side(960, 1040)
        );
        assert!((win.lyrics_page().title_label().xalign() - 0.5).abs() < 1e-4);
        assert_eq!(
            win.lyrics_page().imp().badge_row.halign(),
            gtk::Align::Center
        );
        assert_eq!(
            win.lyrics_page().artist_row().halign(),
            gtk::Align::Center
        );
        assert!((win.lyrics_page().subtitle_label().xalign() - 0.5).abs() < 1e-4);
        assert_eq!(
            win.lyrics_page().album_row().halign(),
            gtk::Align::Center
        );
        assert!((win.lyrics_page().album_label().xalign() - 0.5).abs() < 1e-4);

        // 窗口尺寸实时重算：切至 640×800 窄屏保持 Popover 音量可用与 <= 500px，回到 1280×800 恢复宽屏
        win.lyrics_page().sync_layout_for_size(640, 800);
        assert!(win.lyrics_page().is_narrow());
        assert!(
            win.lyrics_page()
                .volume_menu_button()
                .property::<bool>("visible")
        );
        let (narrow_poster_min, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            narrow_poster_min <= 500,
            "narrow poster min_width {narrow_poster_min} > 500"
        );
        win.lyrics_page().sync_layout_for_size(1280, 800);
        assert!(!win.lyrics_page().is_narrow());

        win.lyrics_page().lyrics_visibility_toggle().set_active(true);
        assert!(!win.lyrics_page().is_poster_mode());
        assert!(
            win.lyrics_page()
                .lyrics_slot()
                .property::<bool>("visible")
        );
        assert!((win.lyrics_page().title_label().xalign() - 0.0).abs() < 1e-4);
        assert_eq!(
            win.lyrics_page().imp().badge_row.halign(),
            gtk::Align::Start
        );
        assert_eq!(win.lyrics_page().artist_row().halign(), gtk::Align::Fill);
        assert!((win.lyrics_page().subtitle_label().xalign() - 0.0).abs() < 1e-4);
        assert_eq!(win.lyrics_page().album_row().halign(), gtk::Align::Fill);
        assert!((win.lyrics_page().album_label().xalign() - 0.0).abs() < 1e-4);

        win.set_has_lyrics(false);
        assert!(win.lyrics_page().is_poster_mode());
        assert!(
            !win.lyrics_page()
                .lyrics_slot()
                .property::<bool>("visible")
        );
        assert!(!win.lyrics_page().lyrics_visibility_toggle().is_sensitive());
        assert!((win.lyrics_page().title_label().xalign() - 0.5).abs() < 1e-4);
        win.set_has_lyrics(true);
        assert!(!win.lyrics_page().is_poster_mode());
        assert!(
            win.lyrics_page()
                .lyrics_slot()
                .property::<bool>("visible")
        );
        assert!(win.lyrics_page().lyrics_visibility_toggle().is_sensitive());
        assert!((win.lyrics_page().title_label().xalign() - 0.0).abs() < 1e-4);

        // 暂停态封面 .is-paused 类与沉浸静止隐藏光标校验
        let mut pause_snap = playing_snap.clone();
        pause_snap.state = PlaybackState::Paused;
        win.bind_playback_snapshot(&pause_snap);
        assert!(win.lyrics_page().cover_frame().has_css_class("is-paused"));
        assert!(!win.lyrics_page().is_cursor_hidden());

        win.bind_playback_snapshot(&playing_snap);
        assert!(!win.lyrics_page().cover_frame().has_css_class("is-paused"));
        assert!(
            win.lyrics_page()
                .imp()
                .reveal_state
                .borrow_mut()
                .on_idle_timeout()
        );
        win.lyrics_page().apply_controls_reveal_visuals();
        assert!(!win.lyrics_page().is_controls_revealed());
        assert!(win.lyrics_page().is_cursor_hidden());

        win.bind_playback_snapshot(&pause_snap);
        assert!(win.lyrics_page().is_controls_revealed());
        assert!(!win.lyrics_page().is_cursor_hidden());
        win.bind_playback_snapshot(&playing_snap);

        // 4. 列表（含 `&` 字符防腐）与独立三子页 Library 缓存保留校验
        let preview_art_url = "https://example.com/preview-art.jpg";
        win.set_search_results(&[
            SearchResultItem {
                id: "123".to_string(),
                kind: SearchResultKind::Song,
                title: "Test Track & Echo".to_string(),
                subtitle: "HOYO-MiX & 黄霄雲 — Original".to_string(),
                artwork_url: Some(preview_art_url.to_owned()),
                audio_traits: vec!["lossless".to_string()],
                duration_ms: Some(180_000),
                preview_only: true,
                track_row: None,
            },
            SearchResultItem {
                id: "124".to_string(),
                kind: SearchResultKind::Album,
                title: "JANE DOE & Friends".to_string(),
                subtitle: "米津玄师 & Utada".to_string(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            },
        ]);
        let search_row = find_search_widget::<gtk::ListBox>(&*win.imp().search_results_cards_box)
            .unwrap().row_at_index(0)
            .expect("first search row")
            .downcast::<adw::ActionRow>()
            .expect("ActionRow");
        assert!(!search_row.uses_markup());
        assert_eq!(search_row.title(), "Test Track & Echo");
        assert_eq!(
            search_row.subtitle().as_deref(),
            Some("HOYO-MiX & 黄霄雲 — Original")
        );
        let mut found_preview_badge = false;
        fn find_preview_label(w: &gtk::Widget) -> Option<gtk::Label> {
            if let Some(lbl) = w.downcast_ref::<gtk::Label>()
                && lbl.label() == "Preview"
            {
                return Some(lbl.clone());
            }
            let mut child = w.first_child();
            while let Some(c) = child {
                if let Some(found) = find_preview_label(&c) {
                    return Some(found);
                }
                child = c.next_sibling();
            }
            None
        }
        if let Some(badge) = find_preview_label(search_row.upcast_ref()) {
            found_preview_badge = true;
            assert_eq!(badge.valign(), gtk::Align::Center);
            assert!(!badge.vexpands());
            assert!(!badge.hexpands());
            assert!(badge.has_css_class("hesper-preview-badge"));
            assert!(!badge.has_css_class("hesper-badge-pill"));
        }
        assert!(
            found_preview_badge,
            "preview_only row must render Preview badge"
        );

        let indicator = find_search_widget::<crate::HesperEqIndicator>(&search_row)
            .expect("preview song playback indicator");
        let cover_overlay = indicator
            .parent()
            .and_downcast::<gtk::Overlay>()
            .expect("playback indicator overlays the album cover");
        let cover = cover_overlay
            .child()
            .and_downcast::<HesperArtworkFrame>()
            .expect("album cover remains underneath");
        let indicator_visible = || indicator.property::<bool>("visible");
        assert!(!indicator_visible());

        let mut preview = playing_snap.clone();
        let track = preview.current_track.as_mut().unwrap();
        track.track_id = "123".to_owned();
        track.title = "Test Track & Echo [Preview]".to_owned();
        win.bind_playback_snapshot(&preview);
        assert!(indicator_visible());
        assert_eq!(indicator.icon_name().as_deref(), Some(crate::TRACK_PLAYING_EQ_ICON));
        assert!(indicator.is_playing());
        assert!(!indicator.is_animating(), "hidden search rows must not tick");
        // 验证双态未登录默认启动页为 New，且窄屏平铺预算 <= 500px，冷启动未触碰用户导航标记
        assert!(!win.has_user_navigated());
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("new")
        );
        win.navigate_to(SidebarPage::Search);
        win.present();
        win.allocate(1200, 800, -1, None);
        assert!(indicator.is_animating());
        win.refresh_thumbnails();
        win.set_artwork_thumbnail(preview_art_url, thumbnail_bucket_px(40, 40), &big_tex);

        let measure = |orientation| {
            let (min, natural, _, _) = cover_overlay.measure(orientation, -1);
            (min, natural)
        };
        assert_eq!(measure(gtk::Orientation::Horizontal), (40, 40));
        assert_eq!(measure(gtk::Orientation::Vertical), (40, 40));
        let artwork_paintable = big_tex.clone().upcast::<gdk::Paintable>();
        assert_eq!(cover.picture().unwrap().paintable(), Some(artwork_paintable.clone()));

        preview.state = PlaybackState::Paused;
        win.bind_playback_snapshot(&preview);
        assert!(indicator_visible());
        assert_eq!(indicator.icon_name().as_deref(), Some(crate::TRACK_PLAYING_EQ_ICON));
        assert!(!indicator.is_playing() && !indicator.is_animating());
        preview.state = PlaybackState::Playing;
        win.bind_playback_snapshot(&preview);
        assert!(indicator.is_playing() && indicator.is_animating());
        preview.state = PlaybackState::Idle;
        win.bind_playback_snapshot(&preview);
        assert!(!indicator_visible() && !indicator.is_animating());
        preview.state = PlaybackState::Playing;
        win.bind_playback_snapshot(&preview);
        assert!(indicator_visible());
        win.set_active_track_id(playing_snap.current_track.as_ref().map(|t| t.track_id.as_str()));
        assert!(!indicator_visible() && !indicator.is_animating());
        win.bind_playback_snapshot(&playing_snap);
        assert_eq!(
            cover_overlay.child().as_ref(),
            Some(cover.upcast_ref::<gtk::Widget>())
        );
        assert_eq!(cover.picture().unwrap().paintable(), Some(artwork_paintable));

        win.set_visible(false);
        win.navigate_to(SidebarPage::New);

        // 校验含 & / < / > 的 Toast 禁用 markup 且完整保留原文，不触发空白药丸
        let raw_toast = "Wrapper v2 not signed in — playing 30s Preview (<Account & Wrapper>)";
        let plain_toast = crate::build_plain_toast(raw_toast);
        assert!(!plain_toast.uses_markup());
        assert_eq!(plain_toast.title().as_deref(), Some(raw_toast));
        win.show_toast(raw_toast);

        win.set_signed_in(false);
        win.navigate_to(SidebarPage::Home);
        assert_eq!(
            win.imp().home_stack.visible_child_name().as_deref(),
            Some("signed_out")
        );
        assert_eq!(
            win.imp().library_stack.visible_child_name().as_deref(),
            Some("signed_out")
        );
        win.navigate_to(SidebarPage::PlaylistsFavorites);
        assert_eq!(
            win.imp().collection_stack.visible_child_name().as_deref(),
            Some("signed_out")
        );
        win.imp().collection_sign_in_btn.emit_clicked();
        assert!(win.has_user_navigated());
        assert!(win.showing_account_subpage());
        win.imp().content_back_button.emit_clicked();
        win.navigate_to(SidebarPage::Search);

        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Songs,
            signed_in: true,
            items: vec![SearchResultItem {
                id: "456".to_string(),
                kind: SearchResultKind::Song,
                title: "Library & Track".to_string(),
                subtitle: "Artist A & Artist B".to_string(),
                artwork_url: None,
                audio_traits: vec!["lossless".to_string()],
                duration_ms: Some(200_000),
                preview_only: false,
                track_row: Some(LibraryTrackRowMetadata {
                    album: "Album A".to_string(),
                    row_metadata: TrackRowMetadata {
                        artists: vec![ArtistLink {
                            id: "420".to_string(),
                            name: None,
                            is_library: false,
                        }],
                        album_id: Some("421".to_string()),
                        library_id: Some("i.song".to_string()),
                        explicit: true,
                        ..Default::default()
                    },
                }),
            }],
            total: Some(10),
            has_more: true,
            page_failed: false,
            status_message: "Loaded 1 of 10".to_string(),
        });
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Albums,
            signed_in: true,
            items: vec![SearchResultItem {
                id: "alb-1".to_string(),
                kind: SearchResultKind::Album,
                title: "Album & One".to_string(),
                subtitle: "Curator & Co".to_string(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            }],
            total: Some(1),
            has_more: false,
            page_failed: false,
            status_message: "Loaded 1 of 1".to_string(),
        });
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::RecentlyAdded,
            signed_in: true,
            items: vec![SearchResultItem {
                id: "rec-1".to_string(),
                kind: SearchResultKind::Album,
                title: "Recent & Drop".to_string(),
                subtitle: "Recent Artist".to_string(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            }],
            total: Some(1),
            has_more: false,
            page_failed: false,
            status_message: "Loaded 1".to_string(),
        });
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::MadeForYou,
            signed_in: true,
            items: vec![SearchResultItem {
                id: "pl.pm-mix".to_string(),
                kind: SearchResultKind::Playlist,
                title: "Get Up! Mix".to_string(),
                subtitle: "Made For You".to_string(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            }],
            total: Some(1),
            has_more: false,
            page_failed: false,
            status_message: "1 personal mixes".to_string(),
        });
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Playlists,
            signed_in: true,
            items: vec![SearchResultItem {
                id: "pl.fav".to_string(),
                kind: SearchResultKind::Playlist,
                title: "Favorite Songs".to_string(),
                subtitle: "Playlists".to_string(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            }],
            total: Some(1),
            has_more: false,
            page_failed: false,
            status_message: "1 playlist".to_string(),
        });
        let header = win.imp().library_songs_list.row_at_index(0).unwrap();
        assert!(header.has_css_class("hesper-track-table-header"));
        assert!(!header.is_activatable());
        let lib_row = win
            .imp()
            .library_songs_list
            .row_at_index(1)
            .expect("first library song row preserved");
        assert!(lib_row.has_css_class("hesper-track-table-row"));
        let song_grid = track_row_grid(&lib_row);
        let artist = song_grid
            .child_at(3, 0)
            .and_downcast::<gtk::Box>()
            .unwrap()
            .first_child()
            .and_downcast::<gtk::Button>()
            .unwrap();
        let artist_label = artist
            .child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(artist_label.label(), "Artist A & Artist B");
        while win.action_receiver().try_recv().is_ok() {}
        artist.emit_clicked();
        assert!(matches!(win.action_receiver().try_recv(), Ok(UiAction::OpenSearchResult(item)) if item.id == "420" && item.kind == SearchResultKind::Artist));
        let star = track_row_star(&lib_row);
        assert_eq!(star.opacity(), 0.0);
        win.set_track_row_favorites(&[("456".into(), true)]);
        assert_eq!(star.opacity(), 1.0);
        win.set_track_row_favorite("456", false);
        assert_eq!(star.opacity(), 0.0);
        let explicit = song_grid
            .child_at(2, 0)
            .unwrap()
            .last_child()
            .unwrap()
            .last_child()
            .and_downcast::<gtk::Image>()
            .unwrap();
        assert_eq!(
            explicit.icon_name().as_deref(),
            Some("hesper-explicit-symbolic")
        );
        assert_eq!(explicit.pixel_size(), 12);
        assert!(lib_row.activate_action("track.play", None).is_ok());
        assert!(matches!(win.action_receiver().try_recv(), Ok(UiAction::OpenLibraryItem(item)) if item.id == "456"));
        let album = song_grid.child_at(4, 0).unwrap();
        let header_album = track_row_grid(&header).child_at(4, 0).unwrap();
        assert!(album.get_visible() && header_album.get_visible());
        win.set_track_columns_compact(true);
        assert!(!album.get_visible() && !header_album.get_visible());
        win.set_track_columns_compact(false);
        assert!(album.get_visible() && header_album.get_visible());
        assert!(win.imp().library_albums_grid.first_child().is_some());
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Albums,
            signed_in: true,
            items: vec![
                SearchResultItem {
                    id: "alb-1".to_string(),
                    kind: SearchResultKind::Album,
                    title: "Album & One".to_string(),
                    subtitle: "Curator & Co".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                },
                SearchResultItem {
                    id: "alb-2".to_string(),
                    kind: SearchResultKind::Album,
                    title: "Album & Two".to_string(),
                    subtitle: "Curator & Co".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                },
            ],
            total: Some(2),
            has_more: false,
            page_failed: false,
            status_message: "Loaded 2 of 2".to_string(),
        });
        assert_eq!(
            {
                let mut n = 0usize;
                let mut cur = win.imp().library_albums_grid.first_child();
                while let Some(c) = cur {
                    n += 1;
                    cur = c.next_sibling();
                }
                n
            },
            2
        );
        assert!(
            win.imp()
                .library_recently_added_grid
                .first_child()
                .is_some()
        );
        assert!(win.imp().library_made_for_you_grid.first_child().is_some());
        assert!(win.imp().library_playlists_grid.first_child().is_some());
        win.switch_library_tab_immediate(LibraryTab::Songs);
        assert_eq!(
            win.imp().library_tabs_stack.visible_child_name().as_deref(),
            Some("songs")
        );

        // 验证侧边栏官方三大分组行数、喜爱歌曲去重与动态歌单点击路由
        fn count_rows(lb: &gtk::ListBox) -> usize {
            let mut count = 0usize;
            while lb.row_at_index(count as i32).is_some() {
                count += 1;
            }
            count
        }
        assert_eq!(count_rows(&win.imp().nav_discovery_list), 4);
        assert_eq!(count_rows(&win.imp().nav_library_list), 5);
        assert_eq!(count_rows(&win.imp().nav_playlists_static_list), 2);
        assert_eq!(count_rows(&win.imp().nav_footer_list), 1);

        win.set_sidebar_playlists(&[
            SidebarPlaylistItem {
                id: "p.fav".to_string(),
                name: "Favorite Songs".to_string(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: true,
            },
            SidebarPlaylistItem {
                id: "p.u1".to_string(),
                name: "Late Night & Chill".to_string(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
            },
            SidebarPlaylistItem {
                id: "p.u1".to_string(),
                name: "Late Night & Chill".to_string(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
            },
            SidebarPlaylistItem {
                id: "p.u2".to_string(),
                name: "Focus Mix".to_string(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
            },
        ]);
        assert_eq!(count_rows(&win.imp().nav_playlists_user_list), 2);
        assert_eq!(
            win.imp().favorite_playlist_id.borrow().as_deref(),
            Some("p.fav")
        );
        while win.action_receiver().try_recv().is_ok() {}
        win.imp()
            .nav_playlists_user_list
            .row_at_index(0)
            .expect("first dynamic playlist row")
            .emit_activate();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::OpenLibraryPlaylist {
                playlist_id: "p.u1".to_string(),
                title: "Late Night & Chill".to_string(),
            })
        );
        assert!(win.imp().nav_discovery_list.selected_rows().is_empty());
        assert_eq!(win.imp().nav_playlists_user_list.selected_rows().len(), 1);
        assert_eq!(win.last_page_key(), Some("playlist_detail"));

        win.set_signed_in(true);
        while win.action_receiver().try_recv().is_ok() {}
        win.imp().nav_playlists_favorites_row.emit_activate();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::OpenFavoriteSongs)
        );
        assert_eq!(win.last_page_key(), Some("playlist_detail"));

        // Exercise artist controls and the multi-step detail back stack.
        while win.action_receiver().try_recv().is_ok() {}
        win.navigate_to(SidebarPage::LibraryArtists);
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("library")
        );
        assert_eq!(
            win.imp().library_tabs_stack.visible_child_name().as_deref(),
            Some("artists")
        );

        let top_song = TrackListItem {
            track_id: "ts-1".to_string(),
            title: "Top & Song".to_string(),
            artist: "Artist A".to_string(),
            album: "Album A".to_string(),
            duration_ms: 190_000,
            codec: "ALAC".to_string(),
            sample_rate_hz: 96_000,
            bit_depth: 24,
            is_playing: false,
            is_current: false,
            artwork_url: None,
            queue_index: 0,
            is_autoplay: false,
            row_metadata: TrackRowMetadata {
                album_id: Some("album.latest".to_string()),
                explicit: false,
                release_year: Some("2026".to_string()),
                track_number: Some(7),
                ..Default::default()
            },
        };
        let latest_album = SearchResultItem {
            id: "album.latest".to_string(),
            kind: SearchResultKind::Album,
            title: "Latest Album".to_string(),
            subtitle: "Artist & Co".to_string(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        };
        let artist_detail = ArtistDetailViewModel {
            id: "r.artist1".to_string(),
            catalog_id: Some("1001".to_string()),
            name: "Artist & Co".to_string(),
            genre: "Electronic".to_string(),
            artwork_url: None,
            motion_artwork_url: None,
            logo_url: None,
            avatar_only: false,
            artwork_focal_y_permille: None,
            motion_focal_y_permille: None,
            biography: Some("Artist biography".into()),
            latest_release: Some(ArtistLatestReleaseViewModel {
                album: latest_album.clone(),
                release_date: Some("2026-08-01".to_string()),
                track_count: Some(9),
                in_library: false,
                is_explicit: true,
            }),
            top_songs: (0..12)
                .map(|index| TrackListItem {
                    track_id: format!("ts-{index}"),
                    ..top_song.clone()
                })
                .collect(),
            catalog_albums: Vec::new(),
            singles: Vec::new(),
            appears_on: vec![latest_album],
        };
        // No top songs: drop the split-column request and use the full row,
        // even after a wide layout was previously active.
        let mut portrait = artist_detail.clone();
        portrait.avatar_only = true;
        portrait.top_songs.clear();
        portrait.logo_url = Some("https://example.com/artist.png".into());
        portrait.artwork_url = Some("https://example.com/portrait.jpg".into());
        win.present_artist_detail(&artist_detail);
        win.sync_artist_highlights_layout(1100);
        win.present_artist_detail(&portrait);
        win.sync_artist_highlights_layout(1100);
        let imp = win.imp();
        let highlights = &*imp.artist_highlights;
        let (_, height, _, _) = highlights.measure(gtk::Orientation::Vertical, 1100);
        highlights.allocate(1100, height, -1, None);
        assert_eq!(imp.artist_latest_release_section.width(), 1100);
        assert!(!imp.artist_top_songs_section.get_visible());
        assert!(imp.artist_avatar.get_visible());
        assert!(imp.artist_hero.has_css_class("is-avatar"));
        assert_eq!(imp.artist_avatar.width_request(), imp.artist_avatar.height_request());
        assert_eq!(imp.artist_title_label.opacity(), 1.0);
        let logo = gdk::MemoryTexture::new(
            4, 2, gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned([255; 32]), 16,
        );
        imp.artist_logo.set_texture(Some(logo.upcast_ref()));
        assert_eq!(imp.artist_title_label.opacity(), 0.0);
        assert_eq!(imp.artist_logo.picture().unwrap().content_fit(), gtk::ContentFit::Contain);
        win.present_artist_detail(&artist_detail);
        assert!(!imp.artist_avatar.get_visible());
        assert!(!imp.artist_logo.get_visible());
        assert_eq!(imp.artist_title_label.opacity(), 1.0);
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("artist")
        );
        let (artist_min_w, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            artist_min_w <= 500,
            "artist detail page min width {artist_min_w}px exceeds 500px"
        );
        assert!(win.imp().artist_bio_btn.get_visible());
        let bio_icon = win
            .imp()
            .artist_bio_btn
            .child()
            .and_downcast::<gtk::Image>()
            .unwrap();
        assert_eq!(bio_icon.icon_name().as_deref(), Some("help-about-symbolic"));
        win.set_artist_favorite("1001", Some(false));
        let favorite_icon = win
            .imp()
            .artist_favorite_btn
            .child()
            .and_downcast::<gtk::Image>()
            .unwrap();
        assert_eq!(favorite_icon.pixel_size(), 24);
        assert!(
            favorite_icon.pixel_size() > bio_icon.pixel_size(),
            "star icon ({}) should have larger pixel-size than circular bio icon ({}) for equal visual weight",
            favorite_icon.pixel_size(),
            bio_icon.pixel_size()
        );
        // First-frame artist hero height must already be locked before scroll/re-entry and
        // stay strictly non-expanding even after a 1200x1200 texture arrives.
        assert!(
            !win.imp().artist_hero.vexpands(),
            "artist hero must not vexpand and stretch over highlights"
        );
        let scroll = win.imp().artist_scroll.vadjustment();
        let height = f64::from(imp.artist_hero.height_request());
        assert!((470.0..=705.0).contains(&height));
        for viewport_height in [500.0, 760.0, 1200.0] {
            scroll.configure(0.0, 0.0, 2000.0, 1.0, 100.0, viewport_height);
            assert_eq!(f64::from(imp.artist_hero.height_request()), height);
            let blur = || imp.artist_blurred_artwork.hero_alpha_at_center(height as f32 - 20., 0.);
            assert_eq!(blur(), 0.0);
            scroll.set_value(height / 3.0);
            let light_blur = blur();
            let light_shade = win.imp().artist_scroll_shade.opacity();
            assert!(light_blur > 0.0 && light_shade > 0.0);
            scroll.set_value(height * 0.67);
            assert!(blur() > light_blur);
            assert!(win.imp().artist_scroll_shade.opacity() > light_shade);
            scroll.set_value(height);
            assert_eq!(win.imp().artist_scroll_shade.opacity(), 1.0);
        }
        scroll.set_value(0.0);
        assert!(win.imp().artist_latest_release_section.get_visible());
        assert!(win.imp().artist_appears_on_section.get_visible());
        let grid = &*win.imp().artist_highlights;
        let songs = &*win.imp().artist_top_songs_list;
        assert_eq!(songs.observe_children().n_items(), 9);
        for (width, expected_columns, side_by_side) in
            [(440, 2, false), (760, 2, false), (960, 3, true)]
        {
            win.sync_artist_highlights_layout(width);
            let (_, height, _, _) = grid.measure(gtk::Orientation::Vertical, width);
            grid.allocate(width, height, -1, None);
            let latest = win.imp().artist_latest_release_section.compute_bounds(grid).unwrap();
            let top = win.imp().artist_top_songs_section.compute_bounds(grid).unwrap();
            if side_by_side {
                let proportion = latest.width() / width as f32;
                assert!((0.33..=0.35).contains(&proportion), "{latest:?} at {width}px (proportion={proportion:.3})");
                assert_eq!(latest.y(), top.y());
                let artwork = win.imp().artist_latest_artwork.compute_bounds(grid).unwrap();
                assert!((156.0..=164.0).contains(&artwork.width()));
                assert_eq!(artwork.width(), artwork.height());
                let first = songs.child_at_index(0).unwrap();
                let third_row = songs.child_at_index(6).unwrap();
                let cover_bounds = |child: &gtk::FlowBoxChild| {
                    let row = child.child().and_downcast::<gtk::ListBox>().unwrap();
                    let row = row.row_at_index(0).unwrap();
                    let content = row.child().and_downcast::<gtk::Grid>().unwrap();
                    content.child_at(1, 0).unwrap().compute_bounds(grid).unwrap()
                };
                let first_cover = cover_bounds(&first);
                let last_cover = cover_bounds(&third_row);
                assert!(
                    (artwork.y() - first_cover.y()).abs() <= 1.0,
                    "latest cover top {artwork:?} must align with first top-song cover {first_cover:?}"
                );
                assert!(
                    ((artwork.y() + artwork.height())
                        - (last_cover.y() + last_cover.height()))
                    .abs()
                        <= 1.0,
                    "latest cover bottom {artwork:?} must align with third-row cover {last_cover:?}"
                );
                let net_gap = first_cover.x() - (latest.x() + latest.width());
                assert!(
                    (net_gap - 32.0).abs() <= 1.0,
                    "net gap between Latest Release right edge and Top Songs col-1 cover must be 32px, got {net_gap}px"
                );
                let menu = win.imp().artist_latest_library_btn.compute_bounds(grid).unwrap();
                let meta_row = win.imp().artist_latest_meta_row.compute_bounds(grid).unwrap();
                assert_eq!(menu.x(), meta_row.x());
                assert!(menu.y() >= meta_row.y() + meta_row.height());
            } else {
                assert_eq!(top.y() - latest.y() - latest.height(), 24.0);
            }
            let visible_count = if expected_columns == 2 && ARTIST_TOP_SONGS_PREVIEW % 2 == 1 {
                ARTIST_TOP_SONGS_PREVIEW as i32 - 1
            } else {
                ARTIST_TOP_SONGS_PREVIEW as i32
            };
            let first = songs.child_at_index(0).unwrap();
            let last = songs.child_at_index(expected_columns - 1).unwrap();
            let next = songs.child_at_index(expected_columns).unwrap();
            let last_row_start =
                ((visible_count - 1) / expected_columns) * expected_columns;
            for index in 0..ARTIST_TOP_SONGS_PREVIEW as i32 {
                let child = songs.child_at_index(index).unwrap();
                assert_eq!(child.get_visible(), index < visible_count);
                assert_eq!(
                    child.has_css_class("hesper-artist-top-songs-last-row"),
                    index < visible_count && index >= last_row_start
                );
            }
            let row_y = first.compute_bounds(songs).unwrap().y();
            assert_eq!(last.compute_bounds(songs).unwrap().y(), row_y);
            assert!(next.compute_bounds(songs).unwrap().y() > row_y);
            let first_list = first.child().and_downcast::<gtk::ListBox>().unwrap();
            let first_row = first_list.row_at_index(0).unwrap();
            let first_grid = first_row.child().and_downcast::<gtk::Grid>().unwrap();
            let cover = first_grid.child_at(1, 0).unwrap().compute_bounds(grid).unwrap();
            let heading = win.imp().artist_top_songs_more_btn.compute_bounds(grid).unwrap();
            let hover_frame = first_grid.compute_bounds(grid).unwrap();
            assert_eq!(cover.x(), heading.x());
            assert_eq!(cover.x() - hover_frame.x(), 6.0);
            assert_eq!(cover.y() - hover_frame.y(), 6.0);
            assert_eq!(
                (hover_frame.y() + hover_frame.height()) - (cover.y() + cover.height()),
                6.0
            );
            let first_bounds = first.compute_bounds(songs).unwrap();
            let next_bounds = next.compute_bounds(songs).unwrap();
            assert_eq!(
                next_bounds.y(),
                first_bounds.y() + first_bounds.height(),
                "3x3 top songs rows must have zero row-spacing so divider sits at exact vertical midpoint"
            );
            // Opening menu on a second-row cell must hide the divider directly above it.
            let next_list = next.child().and_downcast::<gtk::ListBox>().unwrap();
            let next_row = next_list.row_at_index(0).unwrap();
            let next_grid = next_row.child().and_downcast::<gtk::Grid>().unwrap();
            let next_menu_btn = next_grid
                .child_at(6, 0)
                .and_downcast::<gtk::Button>()
                .unwrap();
            next_menu_btn.emit_clicked();
            assert!(
                first.has_css_class("hesper-hide-bottom-divider"),
                "hover/menu on row 2 cell must hide bottom divider of cell directly above"
            );
            win.track_menu_popover().popdown();
            assert!(
                !first.has_css_class("hesper-hide-bottom-divider"),
                "closing menu must restore bottom divider of cell above"
            );
        }
        assert_eq!(win.imp().artist_latest_title.label(), "Latest Album");
        assert!(
            win.imp().artist_latest_explicit.get_visible(),
            "latest-release E marker must use its album rating without inferring from top songs"
        );
        assert_eq!(win.imp().artist_latest_title.lines(), 2);
        assert_eq!(win.imp().artist_latest_track_count.label(), "9 songs");
        assert_eq!(
            win.imp().artist_latest_library_btn.icon_name().as_deref(),
            Some("list-add-symbolic")
        );
        win.set_album_in_library("album.latest", true);
        assert_eq!(
            win.imp().artist_latest_library_btn.icon_name().as_deref(),
            Some("object-select-symbolic")
        );

        while win.action_receiver().try_recv().is_ok() {}
        win.imp().artist_play_btn.emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::PlayArtistTopSongs {
                artist_id: "r.artist1".to_string(),
                shuffle: false,
            })
        );
        win.set_artist_favorite("1001", Some(false));
        win.imp().artist_favorite_btn.emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::ToggleArtistFavorite {
                artist_id: "1001".to_string(),
                favorite: true,
            })
        );

        win.present_loaded_collection(
            &CollectionViewModel {
                id: "l.alb1".to_string(),
                title: "Saved Album".to_string(),
                subtitle: "Artist & Co".to_string(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
                artwork_url: None,
                album: Some(AlbumDetailViewModel {
                    artists: vec![
                        ArtistLink {
                            id: "1001".into(),
                            name: Some("Artist".into()),
                            is_library: false,
                        },
                        ArtistLink {
                            id: "r.collaborator".into(),
                            name: Some("Co".into()),
                            is_library: true,
                        },
                    ],
                    complete_album_id: Some("402".into()),
                    genre: Some("Electronic".into()),
                    year: Some("2024".into()),
                    motion_artwork_url: None,
                    artwork_color: Some("af5322".into()),
                    in_library: true,
                    release_date: Some("2024-05-31".into()),
                    track_count: Some(9),
                    copyright: Some("℗ 2024 Example Records".into()),
                    audio_traits: vec![
                        "atmos".into(),
                        "lossless".into(),
                        "hi-res-lossless".into(),
                    ],
                }),
                tracks: vec![top_song.clone()],
            },
            SidebarPage::Collection,
        );
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("collection")
        );
        let (col_min_w, _, _, _) = win.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            col_min_w <= 500,
            "collection page min width {col_min_w}px exceeds 500px"
        );
        assert_eq!(
            win.imp().collection_subtitle_label.label(),
            "Electronic · 2024"
        );
        assert!(!win.imp().collection_subtitle_label.get_visible());
        assert!(win.imp().collection_metadata_flow.get_visible());
        let mut rendered_items = Vec::new();
        let mut rendered_badges = Vec::new();
        let mut flow_child = win.imp().collection_metadata_flow.first_child();
        while let Some(child) = flow_child {
            flow_child = child.next_sibling();
            if let Some(fb_child) = child.downcast_ref::<gtk::FlowBoxChild>()
                && let Some(cell) = fb_child.child().and_downcast::<gtk::Box>()
                && let Some(first) = cell.first_child()
            {
                let lbl = find_search_widget::<gtk::Label>(&first).unwrap();
                if let Some(icon) = first.first_child().and_downcast::<SymbolicAspectIcon>() {
                    let (iw, _, _, _) = icon.measure(gtk::Orientation::Horizontal, -1);
                    let (ih, _, _, _) = icon.measure(gtk::Orientation::Vertical, -1);
                    assert!(
                        iw > ih,
                        "audio badge icon {} must preserve wide aspect ratio, got {iw}x{ih}",
                        icon.icon_name()
                    );
                    rendered_badges.push((icon.icon_name(), lbl.label().to_string(), iw, ih));
                } else {
                    rendered_items.push(lbl.label().to_string());
                }
            }
        }
        assert_eq!(
            rendered_items,
            vec!["Electronic".to_string(), "2024".to_string()],
            "album inline metadata flow must contain genre and year dynamically"
        );
        assert_eq!(
            rendered_badges,
            vec![
                (
                    "hesper-dolby-atmos-symbolic".to_string(),
                    "Dolby Atmos".to_string(),
                    14,
                    10,
                ),
                (
                    "hesper-lossless-symbolic".to_string(),
                    "Hi-Res Lossless".to_string(),
                    16,
                    10,
                ),
            ],
            "Hi-Res Lossless must suppress plain Lossless and keep true aspect-ratio Atmos + Hi-Res badges inline"
        );
        assert!(!win.imp().collection_more_btn.get_visible());
        assert!(win.imp().artist_more_btn.get_visible());
        assert!(win.imp().collection_complete_btn.get_visible());
        assert!(win.imp().collection_library_btn.get_sensitive());
        assert_eq!(
            win.imp().collection_library_btn.icon_name().as_deref(),
            Some("object-select-symbolic")
        );
        win.set_album_in_library("l.alb1", false);
        assert_eq!(
            win.imp().collection_library_btn.icon_name().as_deref(),
            Some("list-add-symbolic")
        );
        win.set_album_in_library("l.alb1", true);
        assert_eq!(
            win.imp().collection_footer_meta.label(),
            "2024-05-31\n9 songs\n℗ 2024 Example Records"
        );
        while win.action_receiver().try_recv().is_ok() {}
        win.imp().collection_library_btn.emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::RemoveAlbumFromLibrary { album_id: "l.alb1".into() })
        );
        win.imp().collection_complete_btn.emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::OpenCollection { collection_id: "402".into() })
        );
        let links = &win.imp().collection_artist_links;
        let artist_button = |index| {
            links.child_at_index(index).unwrap().child().unwrap().first_child()
                .and_downcast::<gtk::Button>().unwrap()
        };
        artist_button(0).emit_clicked();
        assert!(matches!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::OpenSearchResult(item))
                if item.kind == SearchResultKind::Artist && item.id == "1001" && item.title == "Artist"
        ));
        artist_button(1).emit_clicked();
        assert!(matches!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::OpenLibraryItem(item))
                if item.kind == SearchResultKind::Artist && item.id == "r.collaborator" && item.title == "Co"
        ));
        let album_header = win.imp().collection_tracks_list.row_at_index(0).unwrap();
        assert!(album_header.has_css_class("hesper-track-table-header"));
        let album_row = win.imp().collection_tracks_list.row_at_index(1).unwrap();
        assert!(album_row.has_css_class("hesper-track-table-row"));
        let album_grid = track_row_grid(&album_row);
        assert!(album_grid.child_at(3, 0).is_none());
        assert!(album_grid.child_at(4, 0).is_none());
        let number = album_grid.child_at(1, 0).and_downcast::<gtk::Overlay>()
            .unwrap().child().and_downcast::<gtk::Label>().unwrap();
        assert_eq!(number.label(), "7");
        win.set_track_row_indicator(Some(("ts-1", "media-playback-pause-symbolic")));
        let indicator = win.imp().track_row_indicators.borrow()["ts-1"]
            .iter().filter_map(glib::WeakRef::upgrade)
            .find(|indicator| indicator.has_css_class("hesper-track-table-indicator")).unwrap();
        assert_eq!(indicator.icon_name().as_deref(), Some("hesper-track-playing-symbolic"));
        assert_eq!(number.opacity(), 0.0);
        win.set_track_row_indicator(None);
        assert_eq!(number.opacity(), 1.0);

        while win.action_receiver().try_recv().is_ok() {}
        win.imp().collection_shuffle_btn.emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::ShuffleCollection {
                collection_id: "l.alb1".to_string(),
            })
        );

        win.imp().content_back_button.emit_clicked();
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("artist")
        );
        win.imp().content_back_button.emit_clicked();
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("library")
        );
        assert_eq!(
            win.imp().library_tabs_stack.visible_child_name().as_deref(),
            Some("artists")
        );

        let album_item = &artist_detail.latest_release.as_ref().unwrap().album;
        let artist_item = SearchResultItem {
            id: artist_detail.id.clone(),
            kind: SearchResultKind::Artist,
            title: artist_detail.name.clone(),
            ..album_item.clone()
        };
        let artist_request = win.begin_detail_navigation(&SidebarPage::Artist);
        win.present_detail_loading(&artist_item, SidebarPage::Artist);
        win.remember_detail_navigation(artist_request);
        win.finish_detail_loading();
        win.present_artist_detail(&artist_detail);
        win.imp().artist_top_songs_more_btn.emit_clicked();
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("artist_top_songs")
        );
        assert_eq!(win.imp().header_title.title(), "Top Songs");
        assert_eq!(win.imp().header_title.subtitle(), artist_detail.name);
        assert!(win.imp().content_back_button.get_visible());
        let table = win.imp().artist_top_songs_table.borrow().clone().unwrap();
        let table_content = table
            .parent()
            .and_downcast::<gtk::Box>()
            .expect("top songs content box");
        assert_eq!(table_content.margin_start(), TRACK_TABLE_LIST_MARGIN_START);
        assert_eq!(table_content.margin_end(), TRACK_TABLE_LIST_MARGIN_END);
        assert_eq!(TRACK_TABLE_CONTENT_MARGIN, 36);
        assert_eq!(track_table::TRACK_TABLE_HOVER_MARGIN, 30);
        assert_eq!(track_table::ROW_INSET, 6);
        assert_eq!(track_table::MENU_ICON_RIGHT_INSET, 12);
        assert_eq!(TRACK_TABLE_LIST_MARGIN_START, 12);
        assert_eq!(TRACK_TABLE_LIST_MARGIN_END, 24);
        let actions = win.imp().artist_top_songs_actions.borrow().clone().unwrap();
        assert_eq!(count_rows(&table), 0);
        assert!(!actions.is_sensitive());
        let mut loaded_tracks = artist_detail.top_songs.clone();
        loaded_tracks.push(TrackListItem {
            track_id: "ts-next-page".into(),
            ..loaded_tracks[0].clone()
        });
        let request = win.imp().artist_top_songs_request.get();
        assert!(matches!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::LoadArtistTopSongs { artist_id, catalog_id, request: action_request, .. })
                if artist_id == artist_detail.id && catalog_id == "1001" && action_request == request
        ));
        assert!(win.set_artist_top_songs_page(&artist_detail.id, request, 0, true, Some(&loaded_tracks[..1])));
        let more = win.imp().artist_load_more.get().unwrap();
        assert!(more.get_visible());
        more.emit_clicked();
        assert!(!more.is_sensitive());
        assert!(matches!(win.action_receiver().try_recv().ok(),
            Some(UiAction::LoadArtistTopSongs { request: id, .. }) if id == request));
        assert!(win.set_artist_top_songs_page(&artist_detail.id, request, 1, true, None));
        assert!(more.is_sensitive());
        assert_eq!(count_rows(&table), 2);
        win.present_artist_detail(&artist_detail);
        assert_eq!(win.imp().artist_top_songs_request.get(), request);
        assert!(win.set_artist_top_songs_page(&artist_detail.id, request, 1, false, Some(&loaded_tracks[1..])));
        assert!(!more.get_visible());
        assert_eq!(count_rows(&table), 1 + loaded_tracks.len());
        let play = actions.first_child().and_downcast::<gtk::Button>().unwrap();
        let shuffle = actions.last_child().and_downcast::<gtk::Button>().unwrap();
        assert!(actions.is_sensitive());
        play.emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::PlayArtistTopSongsPage {
                artist_id: artist_detail.id.clone(), request, shuffle: false, track_index: None,
            })
        );
        let button_label = |button: &gtk::Button| {
            button.child().unwrap().last_child().and_downcast::<gtk::Label>().unwrap().label()
        };
        win.set_language(am_core::AppLanguage::ZhCn);
        assert_eq!(win.imp().header_title.title(), "歌曲排行");
        assert_eq!(button_label(&play), "播放");
        assert_eq!(button_label(&shuffle), "随机播放");
        win.set_language(am_core::AppLanguage::En);
        assert_eq!(win.imp().header_title.title(), "Top Songs");
        assert_eq!(button_label(&play), "Play");
        assert_eq!(button_label(&shuffle), "Shuffle");

        let album_request = win.begin_detail_navigation(&SidebarPage::Collection);
        win.present_detail_loading(album_item, SidebarPage::Collection);
        win.remember_detail_navigation(album_request);
        while win.action_receiver().try_recv().is_ok() {}
        win.navigate_back();
        assert!(win.is_browsing_page(&SidebarPage::ArtistTopSongs));
        assert!(win.action_receiver().try_recv().is_err());

        let other_artist = ArtistDetailViewModel {
            id: "2002".into(),
            name: "Other Artist".into(),
            ..Default::default()
        };
        let other_item = SearchResultItem {
            id: other_artist.id.clone(),
            title: other_artist.name.clone(),
            ..artist_item.clone()
        };
        let other_request = win.begin_detail_navigation(&SidebarPage::Artist);
        win.present_detail_loading(&other_item, SidebarPage::Artist);
        win.remember_detail_navigation(other_request);
        win.finish_detail_loading();
        win.present_artist_detail(&other_artist);
        win.navigate_back();
        assert!(matches!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::RestoreDetail { history_id, request })
                if history_id == artist_request && win.is_detail_request_current(request)
        ));
        assert!(win.is_browsing_page(&SidebarPage::ArtistTopSongs));
        win.present_detail_loading(&artist_item, SidebarPage::Artist);
        assert!(win.is_browsing_page(&SidebarPage::ArtistTopSongs));
        win.finish_detail_loading();
        win.present_artist_detail(&artist_detail);
        assert_eq!(win.imp().header_title.subtitle(), artist_detail.name);
        let newer_request = win.imp().artist_top_songs_request.get();
        assert_ne!(request, newer_request);
        assert!(!win.set_artist_top_songs(&artist_detail.id, request, Some(&loaded_tracks)));
        assert_eq!(count_rows(&table), 0);
        assert!(matches!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::LoadArtistTopSongs { request, .. }) if request == newer_request
        ));
        assert!(win.set_artist_top_songs(&artist_detail.id, newer_request, Some(&loaded_tracks)));
        assert_eq!(count_rows(&table), 1 + loaded_tracks.len());
        win.navigate_back();
        assert!(win.is_browsing_page(&SidebarPage::Artist));
        assert!(win.action_receiver().try_recv().is_err());
        win.navigate_back();
        assert!(win.is_browsing_page(&SidebarPage::LibraryArtists));

        let first = win.begin_detail_navigation(&SidebarPage::Collection);
        let mut album = SearchResultItem {
            id: "first".into(),
            kind: SearchResultKind::Album,
            title: "First album".into(),
            subtitle: String::new(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        };
        win.present_detail_loading(&album, SidebarPage::Collection);
        win.remember_detail_navigation(first);
        let second = win.begin_detail_navigation(&SidebarPage::Collection);
        album.id = "second".into();
        album.title = "Second album".into();
        win.present_detail_loading(&album, SidebarPage::Collection);
        win.remember_detail_navigation(second);
        while win.action_receiver().try_recv().is_ok() {}
        win.navigate_back();
        assert!(matches!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::RestoreDetail { history_id, request })
                if history_id == first && win.is_detail_request_current(request)
        ));
        assert!(!win.is_detail_request_current(second));
        win.navigate_back();
        assert!(win.is_browsing_page(&SidebarPage::LibraryArtists));

        let manual_track = TrackListItem {
            track_id: "123".to_string(),
            title: "Test & Track".to_string(),
            artist: "HOYO-MiX & 黄霄雲".to_string(),
            album: "Test & Album".to_string(),
            duration_ms: 180_000,
            codec: "ALAC".to_string(),
            sample_rate_hz: 96_000,
            bit_depth: 24,
            is_playing: true,
            is_current: true,
            artwork_url: Some("https://example.com/art1.jpg".to_string()),
            queue_index: 0,
            is_autoplay: false,
            row_metadata: TrackRowMetadata::default(),
        };
        let upcoming_track = TrackListItem {
            track_id: "upcoming".to_string(),
            title: "Upcoming Track".to_string(),
            queue_index: 1,
            is_current: false,
            is_playing: false,
            ..manual_track.clone()
        };
        let autoplay_track = TrackListItem {
            track_id: "124".to_string(),
            title: "Related & Echo".to_string(),
            artist: "Related Artist".to_string(),
            album: "Related Album".to_string(),
            duration_ms: 210_000,
            codec: "ALAC".to_string(),
            sample_rate_hz: 44_100,
            bit_depth: 16,
            is_playing: false,
            is_current: false,
            artwork_url: None,
            queue_index: 2,
            is_autoplay: true,
            row_metadata: TrackRowMetadata::default(),
        };
        win.set_queue(
            &[manual_track.clone(), upcoming_track, autoplay_track],
            Some("来自 喜爱歌曲"),
        );
        win.set_history(std::slice::from_ref(&manual_track));
        assert!(win.imp().drawer_source_label.property::<bool>("visible"));
        assert_eq!(win.imp().drawer_source_label.label(), "来自 喜爱歌曲");
        assert_eq!(win.imp().drawer_subtitle_label.label(), " · 3 tracks");
        let drawer_meta = win
            .imp()
            .drawer_source_label
            .parent()
            .and_downcast::<gtk::Box>()
            .unwrap();
        assert_eq!(drawer_meta.orientation(), gtk::Orientation::Horizontal);
        assert!(!win.imp().drawer_source_label.hexpands());
        assert_eq!(win.imp().drawer_subtitle_label.xalign(), 0.0);
        assert_eq!(
            win.imp().drawer_source_label.ellipsize(),
            gtk::pango::EllipsizeMode::End
        );
        assert_eq!(
            win.imp().drawer_subtitle_label.ellipsize(),
            gtk::pango::EllipsizeMode::None
        );
        // row 0 = current, row 1 = reorderable manual, row 2 = autoplay divider, row 3 = autoplay.
        assert!(
            win.imp()
                .drawer_up_next_list
                .row_at_index(0)
                .expect("manual drawer row")
                .has_css_class("hesper-drawer-row-current")
        );
        let reorderable_row = win
            .imp()
            .drawer_up_next_list
            .row_at_index(1)
            .expect("upcoming manual row");
        let row_content = reorderable_row
            .child()
            .and_downcast::<gtk::Box>()
            .expect("queue row content");
        let trail_stack = row_content
            .last_child()
            .and_downcast::<gtk::Stack>()
            .expect("queue trailing stack");
        let remove_btn = trail_stack
            .child_by_name("actions")
            .and_downcast::<gtk::Button>()
            .expect("queue trailing remove button without 6-dot grip");
        assert_eq!(
            remove_btn.icon_name().as_deref(),
            Some("list-remove-symbolic")
        );
        assert_eq!(row_content.observe_controllers().n_items(), 1);
        assert!(
            win.imp()
                .drawer_up_next_list
                .row_at_index(2)
                .expect("autoplay divider row")
                .has_css_class("hesper-drawer-divider")
        );
        assert!(win.imp().drawer_up_next_list.row_at_index(3).is_some());
        assert!(
            win.imp()
                .drawer_history_list
                .row_at_index(0)
                .expect("first history row")
                .has_css_class("hesper-drawer-row")
        );
        win.set_queue_drawer_open(true);
        win.imp().drawer_tab_history.set_active(true);
        assert!(!win.imp().drawer_tab_up_next.is_active());
        assert_eq!(
            win.imp().drawer_stack.visible_child_name().as_deref(),
            Some("history")
        );
        assert!(!win.imp().drawer_source_label.is_visible());
        assert!(win.imp().drawer_history_meta_box.get_visible());
        win.imp().drawer_tab_up_next.set_active(true);
        assert!(!win.imp().drawer_tab_history.is_active());
        win.set_queue_drawer_open(false);
        let small_bytes = glib::Bytes::from_owned(vec![128u8; 40 * 40 * 4]);
        let small_tex: gdk::Texture = gdk::MemoryTexture::new(
            40,
            40,
            gdk::MemoryFormat::R8g8b8a8,
            &small_bytes,
            40 * 4,
        )
        .upcast();
        win.set_artwork_thumbnail("https://example.com/art1.jpg", 160, &small_tex);
        win.set_artwork_thumbnail("https://example.com/art1.jpg", 600, &big_tex);
        assert_eq!(
            win.imp()
                .thumbnails.cache
                .borrow_mut()
                .get(&ThumbKey::new("https://example.com/art1.jpg", 160))
                .map(|t| t.texture.width()),
            Some(40)
        );
        assert_eq!(
            win.imp()
                .thumbnails.cache
                .borrow_mut()
                .get(&ThumbKey::new("https://example.com/art1.jpg", 600))
                .map(|t| t.texture.width()),
            Some(600)
        );

        // 验证双态启动大页恢复（已登录 Home / 历史 LibrarySongs）不额外触发 PersistLastPage 循环
        while win.action_receiver().try_recv().is_ok() {}
        win.restore_startup_page(SidebarPage::for_startup(None, true));
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("home")
        );
        win.restore_startup_page(SidebarPage::for_startup(Some("library"), true));
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("library")
        );
        assert_eq!(
            win.imp().library_tabs_stack.visible_child_name().as_deref(),
            Some("songs")
        );
        let mut saw_persist = false;
        while let Ok(act) = win.action_receiver().try_recv() {
            if matches!(act, UiAction::PersistLastPage(_)) {
                saw_persist = true;
            }
        }
        assert!(!saw_persist, "restore_startup_page must not re-persist");

        // Account 子页复用主顶栏，窄屏菜单和返回设置各自独立。
        assert!(!win.imp().settings_page.is_account_subpage_visible());
        win.set_auth_status(&AuthStatus::default());
        win.set_wrapper_health(&WrapperHealth::default());
        let account_page = win
            .imp()
            .settings_page
            .account_page()
            .expect("embedded account subpage");
        assert!(account_page.validate_current_wrapper_url().is_ok());
        assert!(account_page.child().and_downcast::<gtk::ScrolledWindow>().is_some());

        let imp = win.imp();
        let split_was_collapsed = imp.split_view.is_collapsed();
        imp.split_view.set_collapsed(true);
        let header = imp
            .header_title
            .ancestor(adw::HeaderBar::static_type())
            .and_downcast::<adw::HeaderBar>()
            .expect("main content header");
        assert!(!header.shows_back_button());
        let back = &imp.content_back_button;
        let menu = &imp.content_menu_button;
        assert!(menu.get_visible());
        let back_visible = || back.property::<bool>("visible");
        assert_eq!(
            back.ancestor(adw::HeaderBar::static_type()).as_ref(),
            Some(header.upcast_ref())
        );

        win.navigate_to_account_settings();
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("settings")
        );
        assert!(win.imp().settings_page.is_account_subpage_visible());
        assert_eq!(imp.header_title.title(), "Account & Wrapper v2");
        assert!(back_visible());
        assert_eq!(back.tooltip_text().as_deref(), Some("Back to Settings"));

        let mut saw_open_account = false;
        while let Ok(act) = win.action_receiver().try_recv() {
            if matches!(act, UiAction::OpenAccountPage) {
                saw_open_account = true;
            }
        }
        assert!(saw_open_account);

        back.emit_clicked();
        assert!(!imp.settings_page.is_account_subpage_visible());
        assert!(!imp.split_view.shows_sidebar());
        assert_eq!(imp.header_title.title(), "Settings");
        assert_eq!(imp.header_title.subtitle(), "Preferences");
        assert!(!back_visible());
        assert_eq!(menu.tooltip_text().as_deref(), Some("Show Sidebar"));
        menu.emit_clicked();
        assert!(imp.split_view.shows_sidebar());
        menu.emit_clicked();
        assert!(!imp.split_view.shows_sidebar());
        imp.split_view.set_collapsed(false);
        assert!(!back_visible());
        assert!(!menu.get_visible());
        assert!(imp.split_view.shows_sidebar());
        imp.settings_page.open_account_subpage();
        assert!(back_visible());
        assert_eq!(imp.header_title.title(), "Account & Wrapper v2");
        imp.split_view.set_collapsed(split_was_collapsed);

        let settings_page = HesperSettingsPage::new(win.action_sender());
        settings_page.set_strict_bit_perfect(true);
        settings_page.set_idle_inhibit_enabled(true);
        settings_page.set_cache_summary("1.20 MiB (12 files)", true);
        settings_page.set_device_id("0123456789abcdef");
        settings_page.set_account_summary("Ready · Wrapper v2: Online");
        settings_page.apply_offset_state(&OffsetState::default());

        // 切回 Settings 根页时自动退回 root 子页面并异步触发缓存刷新
        win.navigate_to(SidebarPage::Settings);
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("settings")
        );
        assert!(!win.imp().settings_page.is_account_subpage_visible());
        let mut saw_refresh_cache = false;
        while let Ok(act) = win.action_receiver().try_recv() {
            if matches!(act, UiAction::RefreshCacheStats) {
                saw_refresh_cache = true;
            }
        }
        assert!(saw_refresh_cache);

        // C3 验证：Home(竖版 Hero + 方卡 / 未登录引导) / New / Radio / Search 空态↔结果切换 / BrowseDrilldown 与紧凑卡片宽度锁死
        win.set_signed_in(false);
        win.set_home_data(&HomePageViewModel {
            signed_in: false,
            shelves: vec![],
            status_message: "Sign in".to_string(),
        });
        assert_eq!(
            win.imp().home_stack.visible_child_name().as_deref(),
            Some("signed_out")
        );

        win.set_signed_in(true);
        win.set_home_data(&HomePageViewModel {
            signed_in: true,
            shelves: vec![
                DiscoveryShelfViewModel {
                    id: "hero".to_string(),
                    title: "Top Picks for You".to_string(),
                    is_hero: true,
                    is_wide_hero: false,
                    items: vec![
                        DiscoveryCardItem {
                            badge: None,
                            station_url: None,
                            id: "pl.hero1".to_string(),
                            kind: DiscoveryCardKind::Playlist,
                            title: "Weekly Hero Selection".to_string(),
                            subtitle: "Apple Music & Editors".to_string(),
                            artwork_url: None,
                            is_library: false,
                            has_portrait_artwork: true,
                            has_wide_artwork: false,
                        },
                        DiscoveryCardItem {
                            badge: None,
                            station_url: None,
                            id: "pl.hero2".to_string(),
                            kind: DiscoveryCardKind::Playlist,
                            title: "Square Hero Composite".to_string(),
                            subtitle: "Apple Music".to_string(),
                            artwork_url: None,
                            is_library: false,
                            has_portrait_artwork: false,
                            has_wide_artwork: false,
                        },
                    ],
                },
                DiscoveryShelfViewModel {
                    id: "recent".to_string(),
                    title: "Recently Played".to_string(),
                    is_hero: false,
                    is_wide_hero: false,
                    items: vec![DiscoveryCardItem {
                        badge: None,
                        station_url: None,
                        id: "ra.u-1".to_string(),
                        kind: DiscoveryCardKind::Station,
                        title: "My Personal Station".to_string(),
                        subtitle: "Personal Radio".to_string(),
                        artwork_url: None,
                        is_library: false,
                        has_portrait_artwork: false,
                        has_wide_artwork: false,
                    }],
                },
            ],
            status_message: "2 shelves".to_string(),
        });
        assert_eq!(
            win.imp().home_stack.visible_child_name().as_deref(),
            Some("content")
        );
        let hero_section = win
            .imp()
            .home_shelves_box
            .first_child()
            .and_downcast::<gtk::Box>()
            .expect("hero shelf box");
        assert!(
            hero_section.first_child().and_downcast::<gtk::Label>().is_some(),
            "shelf header must be plain title Label without header pager buttons"
        );
        let hero_overlay = hero_section
            .last_child()
            .and_downcast::<gtk::Overlay>()
            .expect("hero GtkOverlay wrapper");
        let hero_scroll = hero_overlay
            .child()
            .and_downcast::<gtk::ScrolledWindow>()
            .expect("hero ScrolledWindow inside GtkOverlay");
        hero_section.allocate(640, 400, -1, None);
        let title = hero_section.first_child().unwrap();
        let first_card = hero_scroll.child().unwrap().first_child().unwrap().first_child().unwrap();
        let art = first_card.first_child().unwrap().first_child().unwrap().first_child().unwrap();
        let bounds = |widget: &gtk::Widget| widget.compute_bounds(&hero_section).unwrap();
        assert_eq!(bounds(&art).x(), bounds(&title).x());
        assert_eq!(bounds(&art).x() - bounds(&first_card).x(), 8.0);
        assert_eq!(bounds(&art).y() - bounds(&first_card).y(), 8.0);
        assert_eq!(hero_scroll.hscrollbar_policy(), gtk::PolicyType::External);
        let mut left_btn_opt = None;
        let mut right_btn_opt = None;
        let mut sibling = hero_overlay.first_child();
        while let Some(child) = sibling {
            sibling = child.next_sibling();
            if child != hero_scroll {
                let btn = child.downcast::<gtk::Button>().expect("floating pager button");
                if btn.has_css_class("hesper-shelf-pager-start") {
                    left_btn_opt = Some(btn);
                } else if btn.has_css_class("hesper-shelf-pager-end") {
                    right_btn_opt = Some(btn);
                }
            }
        }
        let left_pager_btn = left_btn_opt.expect("left floating pager button");
        let right_pager_btn = right_btn_opt.expect("right floating pager button");
        assert_eq!(left_pager_btn.opacity(), 0.0);
        assert_eq!(right_pager_btn.opacity(), 0.0);
        assert!(!left_pager_btn.can_target());
        assert!(!right_pager_btn.can_target());
        assert_eq!(left_pager_btn.margin_start(), 12);
        assert_eq!(left_pager_btn.margin_bottom(), 36);
        assert_eq!(right_pager_btn.margin_end(), 12);
        assert_eq!(right_pager_btn.margin_bottom(), 36);
        let ctrls = right_pager_btn.observe_controllers();
        let has_capture_click = (0..ctrls.n_items()).any(|idx| {
            ctrls
                .item(idx)
                .and_downcast::<gtk::GestureClick>()
                .is_some_and(|g| g.propagation_phase() == gtk::PropagationPhase::Capture)
        });
        assert!(
            has_capture_click,
            "edge pager button must register GestureClick in Capture phase for hold-to-scroll"
        );
        assert_eq!(
            radial_pager_alpha(None, Some((970.0, 120.0)), true),
            0.0
        );
        assert_eq!(
            radial_pager_alpha(Some((970.0, 120.0)), Some((970.0, 120.0)), false),
            0.0
        );
        assert_eq!(
            radial_pager_alpha(Some((990.0, 120.0)), Some((970.0, 120.0)), true),
            1.0
        );
        let alpha_h_mid =
            radial_pager_alpha(Some((882.0, 120.0)), Some((970.0, 120.0)), true);
        assert!((alpha_h_mid - 0.5).abs() < 1e-6);
        let alpha_v_mid =
            radial_pager_alpha(Some((970.0, 32.0)), Some((970.0, 120.0)), true);
        assert!((alpha_v_mid - 0.5).abs() < 1e-6);
        assert_eq!(
            radial_pager_alpha(Some((830.0, 120.0)), Some((970.0, 120.0)), true),
            0.0
        );
        assert_eq!(
            radial_pager_alpha(Some((970.0, 260.0)), Some((970.0, 120.0)), true),
            0.0
        );
        assert_eq!(hold_scroll_step(100.0, 0.0, 800.0, 1.0, 0.0), None);
        let tiny_dt =
            hold_scroll_step(100.0, 0.0, 800.0, 1.0, 0.00001).expect("positive dt step");
        assert!(!tiny_dt.1);
        assert!(tiny_dt.0 > 100.0 && tiny_dt.0 < 100.05);
        let mid_step =
            hold_scroll_step(100.0, 0.0, 800.0, 1.0, 0.004).expect("normal mid step");
        assert!(!mid_step.1);
        assert!((mid_step.0 - 102.88).abs() < 1e-6);
        let right_edge =
            hold_scroll_step(799.8, 0.0, 800.0, 1.0, 0.016).expect("right edge step");
        assert!(right_edge.1);
        assert_eq!(right_edge.0, 800.0);
        let left_edge =
            hold_scroll_step(0.2, 0.0, 800.0, -1.0, 0.016).expect("left edge step");
        assert!(left_edge.1);
        assert_eq!(left_edge.0, 0.0);
        for refresh in [
            &*win.imp().home_content_refresh_btn,
            &*win.imp().new_content_refresh_btn,
            &*win.imp().radio_content_refresh_btn,
            &*win.imp().library_refresh_btn,
        ] {
            assert!(
                !refresh.get_visible(),
                "inline refresh button should stay hidden now that content_refresh_btn lives in top-right header"
            );
        }
        assert!(
            win.imp()
                .content_refresh_btn
                .is_ancestor(&*win.imp().content_header)
        );
        let hero_row = hero_scroll
            .child()
            .and_downcast::<gtk::Viewport>()
            .and_then(|vp| vp.child())
            .or_else(|| hero_scroll.child())
            .and_downcast::<gtk::Box>()
            .expect("hero horizontal GtkBox");
        assert_eq!(hero_row.margin_bottom(), 0);
        assert_eq!(
            win.imp().library_heading_label.valign(),
            gtk::Align::BaselineFill
        );
        assert_eq!(
            win.imp().library_summary_label.valign(),
            gtk::Align::BaselineFill
        );
        let first_hero_btn = hero_row
            .first_child()
            .and_downcast::<gtk::Button>()
            .expect("portrait hero button");
        assert!(
            first_hero_btn
                .child()
                .and_downcast::<adw::Clamp>()
                .and_then(|c| c.child())
                .map(|w| !w.has_css_class("hesper-hero-composite-card"))
                .unwrap_or(false)
        );
        let second_hero_btn = first_hero_btn
            .next_sibling()
            .and_downcast::<gtk::Button>()
            .expect("composite square hero button");
        assert!(
            second_hero_btn
                .child()
                .and_downcast::<adw::Clamp>()
                .and_then(|c| c.child())
                .map(|w| w.has_css_class("hesper-hero-composite-card"))
                .unwrap_or(false)
        );

        for (tab, kind, grid) in [
            (LibraryTab::RecentlyAdded, SearchResultKind::Album, &*win.imp().library_recently_added_grid),
            (LibraryTab::Albums, SearchResultKind::Album, &*win.imp().library_albums_grid),
            (LibraryTab::MadeForYou, SearchResultKind::Playlist, &*win.imp().library_made_for_you_grid),
            (LibraryTab::Playlists, SearchResultKind::Playlist, &*win.imp().library_playlists_grid),
        ] {
            win.set_library(&LibraryViewModel {
                tab,
                signed_in: true,
                items: (0..7).map(|index| SearchResultItem {
                    id: format!("long-{index}"),
                    kind,
                    title: "这是一个非常非常长长长长长长长长长长的中英文混合专辑标题 Deluxe Super Edition (Remastered)".to_string(),
                    subtitle: "Very Long Artist & Featured Collaborators Name That Should Ellipsize".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                }).collect(),
                total: Some(7),
                has_more: false,
                page_failed: false,
                status_message: "Loaded 7".to_string(),
            });
            // The grid's two -8px CSS margins add 16px inside each allocation.
            for (width, columns) in [(540, 2), (541, 3), (820, 4), (1060, 5)] {
                let (_, height, _, _) = grid.measure(gtk::Orientation::Vertical, width);
                grid.allocate(width, height, -1, None);
                let card = |index| grid.observe_children().item(index).and_downcast::<gtk::Button>().unwrap();
                let art = |index| {
                    card(index)
                        .first_child()
                        .unwrap()
                        .first_child()
                        .unwrap()
                        .compute_bounds(grid)
                        .unwrap()
                };
                let title_x = |index| {
                    card(index)
                        .first_child()
                        .unwrap()
                        .first_child()
                        .unwrap()
                        .next_sibling()
                        .unwrap()
                        .first_child()
                        .unwrap()
                        .compute_bounds(grid)
                        .unwrap()
                        .x()
                };
                let first = art(0);
                let last = art(columns - 1);
                assert_eq!(first.width(), first.height(), "{tab:?} at {width}px");
                assert_eq!(
                    first.x(),
                    title_x(0),
                    "{tab:?} cover and title must share a left edge at {width}px"
                );
                assert_eq!(last.width(), last.height(), "{tab:?} at {width}px");
                assert!((first.width() - last.width()).abs() <= 1.0);
                assert_eq!(first.x(), grid.width() as f32 - last.x() - last.width());
                assert_eq!(first.y(), last.y(), "{tab:?} at {width}px");
                assert!(art(columns).y() > last.y(), "{tab:?} at {width}px");
                let tail_first = art((7 / columns) * columns);
                let tail_last = art(6);
                assert_eq!(tail_first.y(), tail_last.y());
                assert_eq!(tail_first.width(), first.width());
                assert_eq!(tail_last.width(), first.width());
                assert_eq!(
                    tail_first.x(),
                    8.0,
                    "{tab:?} short row must stay on the first column at {width}px"
                );
                assert_eq!(card(6).width(), card(0).width());
            }
        }

        win.set_new_data(&NewPageViewModel {
            selected_genre_id: Some("21".to_string()),
            genres: vec![GenreChipViewModel {
                id: "21".to_string(),
                name: "Rock & Indie".to_string(),
            }],
            shelves: vec![DiscoveryShelfViewModel {
                id: "ed-1".to_string(),
                title: "Featured".to_string(),
                is_hero: true,
                is_wide_hero: true,
                items: vec![
                    DiscoveryCardItem {
                        badge: None,
                        station_url: None,
                        id: "999".to_string(),
                        kind: DiscoveryCardKind::Album,
                        title: "Wide Feature".to_string(),
                        subtitle: "正在巡演中".to_string(),
                        artwork_url: None,
                        is_library: false,
                        has_portrait_artwork: false,
                        has_wide_artwork: true,
                    },
                    DiscoveryCardItem {
                        badge: None,
                        station_url: None,
                        id: "1000".to_string(),
                        kind: DiscoveryCardKind::Playlist,
                        title: "Square Only Feature".to_string(),
                        subtitle: "现在就听".to_string(),
                        artwork_url: None,
                        is_library: false,
                        has_portrait_artwork: false,
                        has_wide_artwork: false,
                    },
                ],
            }],
            top_songs: vec![top_song.clone()],
            top_albums: vec![],
            top_playlists: vec![],
            status_message: "Loaded New".to_string(),
        });
        assert_eq!(
            win.imp().new_stack.visible_child_name().as_deref(),
            Some("content")
        );
        assert_eq!(win.imp().new_genres_section.margin_top(), 10);
        assert_eq!(win.imp().new_genres_section.margin_bottom(), 18);
        let mut compact_btns = 0;
        let mut g_sib = win.imp().new_genres_overlay.first_child();
        while let Some(child) = g_sib {
            g_sib = child.next_sibling();
            if let Ok(compact_btn) = child.downcast::<gtk::Button>()
                && compact_btn.has_css_class("hesper-shelf-pager-btn-compact")
            {
                compact_btns += 1;
                assert_eq!(compact_btn.margin_bottom(), 0);
            }
        }
        assert_eq!(compact_btns, 2);
        let new_hero_row = win
            .imp()
            .new_shelves_box
            .first_child()
            .and_downcast::<gtk::Box>()
            .and_then(|s| s.last_child())
            .and_downcast::<gtk::Overlay>()
            .and_then(|ov| ov.child())
            .and_downcast::<gtk::ScrolledWindow>()
            .and_then(|sc| {
                sc.child()
                    .and_downcast::<gtk::Viewport>()
                    .and_then(|vp| vp.child())
                    .or_else(|| sc.child())
            })
            .and_downcast::<gtk::Box>()
            .expect("new wide hero GtkBox");
        let new_second_btn = new_hero_row
            .last_child()
            .and_downcast::<gtk::Button>()
            .expect("square composite wide hero card");
        assert!(
            new_second_btn
                .child()
                .and_then(|b| b.first_child())
                .and_then(|w| w.first_child())
                .is_some_and(|w| w.has_css_class("hesper-wide-composite-banner"))
        );
        assert!(shelf_click_step_px(1200.0) <= 440.0);
        assert!((shelf_click_step_px(800.0) - 360.0).abs() < 0.01);
        assert!(
            win.imp()
                .new_top_songs_section
                .property::<bool>("visible")
        );
        assert!(win.imp().new_top_songs_list.row_at_index(0).is_some());

        win.set_signed_in(false);
        win.set_radio_data(&RadioPageViewModel {
            signed_in: false,
            shelves: vec![DiscoveryShelfViewModel {
                id: "r1".to_string(),
                title: "Popular Stations".to_string(),
                is_hero: false,
                is_wide_hero: false,
                items: vec![DiscoveryCardItem {
                    badge: None,
                    station_url: None,
                    id: "ra.686227433".to_string(),
                    kind: DiscoveryCardKind::Station,
                    title: "Pure Hits".to_string(),
                    subtitle: "On-Demand Radio".to_string(),
                    artwork_url: None,
                    is_library: false,
                    has_portrait_artwork: false,
                    has_wide_artwork: false,
                }],
            }],
            status_message: "1 shelf".to_string(),
        });
        assert!(win.imp().radio_guest_banner.property::<bool>("visible"));

        // Search 空态（最多五列的类别浏览网格 16:9 HeightForWidth，无 Trending Songs） -> 结果 -> 清空回退空态，以及 BrowseDrilldown 与 Hyprland 500px 窄宽验证
        win.imp().search_entry.set_text("");
        win.set_search_landing(&SearchLandingViewModel {
            categories: vec![BrowseCategoryViewModel {
                id: "cat1".to_string(),
                name: "Pop & Hits".to_string(),
                artwork_url: None,
                bg_color: Some("e46689".to_string()),
                target: BrowseCategoryTargetUi::Grouping("100".to_string()),
            }],
            status_message: "Ready".to_string(),
        });
        let _ = top_song;
        let cat_btn = win
            .imp()
            .search_categories_grid
            .child_at_index(0)
            .and_then(|child| child.child())
            .and_downcast::<gtk::Button>()
            .expect("category card button");
        assert!(cat_btn.has_css_class("hesper-category-card"));
        for idx in 0..8 {
            assert!(!cat_btn.has_css_class(&format!("hesper-cat-bg-{idx}")));
        }
        let cat_frame = cat_btn
            .child()
            .and_downcast::<gtk::Overlay>()
            .and_then(|o| o.child())
            .and_downcast::<HesperArtworkFrame>()
            .expect("category artwork frame");
        assert_eq!(cat_frame.request_mode(), gtk::SizeRequestMode::HeightForWidth);
        assert_eq!(cat_frame.measure(gtk::Orientation::Vertical, 216).0, 122);
        assert_eq!(
            win.imp().search_results_stack.visible_child_name().as_deref(),
            Some("landing")
        );
        win.imp().search_entry.set_text("echo");
        win.set_search_results(&[SearchResultItem {
            id: "s-1".to_string(),
            kind: SearchResultKind::Song,
            title: "Echo".to_string(),
            subtitle: "Artist".to_string(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: Some(120_000),
            preview_only: false,
            track_row: None,
        }]);
        assert_eq!(
            win.imp().search_results_stack.visible_child_name().as_deref(),
            Some("list")
        );
        win.imp().search_entry.set_text("");
        assert_eq!(
            win.imp().search_results_stack.visible_child_name().as_deref(),
            Some("landing")
        );

        win.navigate_to(SidebarPage::Search);
        win.present_browse_drilldown(&BrowseDrilldownViewModel {
            title: "Pop & Hits".to_string(),
            subtitle: "Apple Music Editorial".to_string(),
            ..Default::default()
        });
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("browse_drilldown")
        );
        assert!(
            win.measure(gtk::Orientation::Horizontal, -1).0 <= 500,
            "browse_drilldown must fit <= 500px"
        );
        win.imp().content_back_button.emit_clicked();
        assert_eq!(
            win.imp().content_stack.visible_child_name().as_deref(),
            Some("search")
        );

        for page in [SidebarPage::Home, SidebarPage::New, SidebarPage::Radio] {
            win.navigate_to(page);
            assert!(win.measure(gtk::Orientation::Horizontal, -1).0 <= 500);
        }

        ran_clone.set(true);
        win.close();
        app.quit();
    });

    let code = app.run_with_args::<&str>(&[]);
    assert_eq!(code, glib::ExitCode::SUCCESS);
    assert!(ran.get());
}

#[test]
fn ui_polish_header_alignment_card_spacing_hero_fold_and_explicit_badge() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperUiPolishTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let ctx = glib::MainContext::default();
        let drain = || {
            while ctx.pending() {
                ctx.iteration(false);
            }
        };

        // 1. The brand has equal top and left insets within the sidebar.
        imp.new_stack.set_visible_child_name("content");
        win.navigate_to(SidebarPage::New);
        win.present();
        win.allocate(1120, 740, -1, None);
        drain();
        imp.split_view.set_collapsed(false);
        win.allocate(1120, 740, -1, None);
        let sb_hdr = imp.sidebar_header.compute_bounds(&win).unwrap();
        let ct_hdr = imp.content_header.compute_bounds(&win).unwrap();
        let brand = imp
            .sidebar_brand_box
            .compute_bounds(&*imp.split_view)
            .unwrap();
        assert!(
            (sb_hdr.height() - ct_hdr.height()).abs() <= 1.0,
            "sidebar header height ({}) must match content header height ({})",
            sb_hdr.height(),
            ct_hdr.height()
        );
        assert!(
            (brand.x() - 19.0).abs() <= 1.0 && (brand.y() - brand.x()).abs() <= 1.0,
            "sidebar brand must have matching ~19px insets (20px visual icon inset), got {brand:?}"
        );
        let sidebar = imp
            .split_view
            .sidebar()
            .unwrap()
            .compute_bounds(&win)
            .unwrap();
        let seek = imp.player_bar.seek_scale().compute_bounds(&win).unwrap();
        assert!(
            (sidebar.y() + sidebar.height() - seek.y() - seek.height() / 2.0).abs() <= 1.0,
            "the sidebar must meet the seek track: {sidebar:?}, {seek:?}"
        );

        // 2. Media card proximity spacing: cover->title (~8px) > title->subtitle (~2px).
        let (card, _) = win.build_cover_card_button_with_frame(
            None,
            "Album Title",
            "Artist Subtitle",
            CardGeometry::GridSquare,
            || UiAction::OpenFavoriteSongs,
        );
        let (_, nat_w, _, _) = card.measure(gtk::Orientation::Horizontal, -1);
        let (_, nat_h, _, _) = card.measure(gtk::Orientation::Vertical, nat_w);
        card.allocate(nat_w, nat_h, -1, None);
        let card_box = card.child().unwrap();
        let art = card_box.first_child().unwrap();
        let text_box = card_box.last_child().unwrap();
        let title_lbl = text_box.first_child().unwrap();
        let sub_lbl = text_box.last_child().unwrap();
        let art_b = art.compute_bounds(&card).unwrap();
        let title_b = title_lbl.compute_bounds(&card).unwrap();
        let sub_b = sub_lbl.compute_bounds(&card).unwrap();
        let cover_to_title = title_b.y() - (art_b.y() + art_b.height());
        let title_to_sub = sub_b.y() - (title_b.y() + title_b.height());
        assert!(
            (cover_to_title - 8.0).abs() <= 1.0,
            "expected ~8px cover-to-title gap, got {cover_to_title}"
        );
        assert!(
            (title_to_sub - 2.0).abs() <= 1.0,
            "expected ~2px title-to-subtitle gap, got {title_to_sub}"
        );
        assert!(cover_to_title > title_to_sub);

        // 3. Explicit SVG and multi-line Latest Release badge proximity.
        let song = |idx: usize| TrackListItem {
            track_id: format!("ts.{idx}"),
            title: format!("Top Song {idx}"),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            codec: "ALAC".into(),
            sample_rate_hz: 48_000,
            bit_depth: 24,
            is_playing: false,
            is_current: false,
            artwork_url: None,
            queue_index: idx,
            is_autoplay: false,
            row_metadata: TrackRowMetadata {
                explicit: idx == 0,
                ..Default::default()
            },
        };
        win.present_artist_detail(&ArtistDetailViewModel {
            id: "1001".into(),
            catalog_id: Some("1001".into()),
            name: "Test Artist".into(),
            genre: "Pop".into(),
            artwork_url: None,
            motion_artwork_url: None,
            logo_url: None,
            avatar_only: false,
            artwork_focal_y_permille: None,
            motion_focal_y_permille: None,
            biography: Some("Bio".into()),
            latest_release: Some(ArtistLatestReleaseViewModel {
                album: SearchResultItem {
                    id: "alb.latest".into(),
                    kind: SearchResultKind::Album,
                    title: "Midnight Echoes Deluxe Anniversary Edition".into(),
                    subtitle: "Test Artist".into(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                },
                release_date: Some("Dec 12, 2026".into()),
                track_count: Some(12),
                is_explicit: true,
                in_library: false,
            }),
            top_songs: (0..9).map(song).collect(),
            catalog_albums: Vec::new(),
            singles: Vec::new(),
            appears_on: Vec::new(),
        });
        drain();
        assert_eq!(
            imp.artist_latest_explicit.icon_name().as_deref(),
            Some("hesper-explicit-symbolic")
        );
        assert!(imp.artist_latest_explicit.get_visible());
        assert!(imp.artist_more_btn.get_visible());
        assert_eq!(
            imp.artist_more_btn.icon_name().as_deref(),
            Some("view-more-symbolic")
        );
        assert_eq!(
            imp.collection_more_btn.icon_name().as_deref(),
            Some("view-more-symbolic")
        );
        assert_eq!(
            imp.library_artist_more.icon_name().as_deref(),
            Some("view-more-symbolic")
        );
        assert!(
            imp.artist_more_btn.is_ancestor(&*imp.content_header),
            "artist_more_btn should live in the top-right content_header bar"
        );

        // Artist Hero controls must keep strictly 3 symmetric buttons (bio, play, favorite).
        let hero_btn_box = imp.artist_play_btn.parent().unwrap();
        let mut hero_buttons = 0usize;
        let mut hero_child = hero_btn_box.first_child();
        while let Some(w) = hero_child {
            hero_buttons += 1;
            hero_child = w.next_sibling();
        }
        assert_eq!(
            hero_buttons, 3,
            "Artist hero center controls should have exactly 3 symmetric buttons (ⓘ, ▶, ☆)"
        );

        // Verify Latest Release E badge sits on the metadata row right next to track count,
        // below the wrapping 2-line title (never floating beside a short first title line).
        let grid = &*imp.artist_highlights;
        for width in [760, 960] {
            win.sync_artist_highlights_layout(width);
            let (_, gh, _, _) = grid.measure(gtk::Orientation::Vertical, width);
            grid.allocate(width, gh, -1, None);
            let title_b = imp.artist_latest_title.compute_bounds(grid).unwrap();
            let exp_b = imp.artist_latest_explicit.compute_bounds(grid).unwrap();
            let count_b = imp.artist_latest_track_count.compute_bounds(grid).unwrap();
            assert!(
                exp_b.y() >= title_b.y() + title_b.height() - 1.0,
                "at width {width}px, E badge must sit below the wrapping title on the metadata row (title={title_b:?}, exp={exp_b:?})"
            );
            assert!(
                (exp_b.x() - title_b.x()).abs() <= 1.0,
                "at width {width}px, E badge should left-align with title/metadata column (title_x={}, exp_x={})",
                title_b.x(),
                exp_b.x()
            );
            let gap = count_b.x() - (exp_b.x() + exp_b.width());
            assert!(
                (gap - 6.0).abs() <= 1.5,
                "at width {width}px, E badge gap before track count should be ~6px, got {gap}px (exp={exp_b:?}, count={count_b:?})"
            );
            let exp_cy = exp_b.y() + exp_b.height() / 2.0;
            let count_cy = count_b.y() + count_b.height() / 2.0;
            assert!(
                (exp_cy - count_cy).abs() <= 1.5,
                "at width {width}px, E badge and track count must share one horizontal baseline (exp_cy={exp_cy}, count_cy={count_cy})"
            );
        }

        // Song count localization: En -> ZhCn -> En live update.
        assert_eq!(imp.artist_latest_track_count.label(), "12 songs");
        win.set_language(am_core::AppLanguage::ZhCn);
        assert_eq!(imp.artist_latest_track_count.label(), "12 首歌曲");
        win.set_language(am_core::AppLanguage::En);
        assert_eq!(imp.artist_latest_track_count.label(), "12 songs");

        // Clicking top-right artist_more_btn opens the 4-item official Artist header menu.
        imp.artist_more_btn.emit_clicked();
        drain();
        let pop = win.entity_context_menu_popover().expect("artist popover");
        assert!(!pop.has_arrow());
        pop.popdown();

        // Navigating away hides artist_more_btn in the top-right header bar.
        win.navigate_to(SidebarPage::Search);
        assert!(!imp.artist_more_btn.get_visible());
        win.close();
    });
}

#[test]
fn big_playlist_batches_lazily_keeps_single_eq_and_aligns_album_vs_playlist_rows() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperPlaylistPerfParityTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let ctx = glib::MainContext::default();
        let drain = || {
            while ctx.pending() {
                ctx.iteration(false);
            }
        };

        let count_rows = |list: &gtk::ListBox| -> usize {
            let mut n = 0usize;
            let mut child = list.first_child();
            while let Some(widget) = child {
                n += 1;
                child = widget.next_sibling();
            }
            n
        };

        let make_track = |idx: usize| TrackListItem {
            track_id: format!("pl-track-{idx}"),
            title: format!("Track {idx}"),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 215_000,
            codec: "ALAC".into(),
            sample_rate_hz: 48_000,
            bit_depth: 24,
            is_playing: false,
            is_current: false,
            artwork_url: None,
            queue_index: idx,
            is_autoplay: false,
            row_metadata: TrackRowMetadata {
                track_number: Some((idx + 1) as u32),
                ..Default::default()
            },
        };

        // 1. Cold big playlist (120 tracks): lazy TrackMenu + bounded initial mount,
        //    zero background idle storm, and smooth scroll-driven incremental mounting.
        let big_playlist = CollectionViewModel {
            id: "p.big120".into(),
            title: "Big Playlist".into(),
            subtitle: "120 songs".into(),
            description: None,
            can_edit: None,
            can_delete: None,
            catalog_id: None,
            is_favorite_songs: false,
            artwork_url: None,
            album: None,
            tracks: (0..120).map(make_track).collect(),
        };
        win.present_loaded_collection(&big_playlist, SidebarPage::Collection);
        assert!(
            !win.is_track_menu_initialized(),
            "TrackMenu popover must stay lazily uninitialized until first click/right-click"
        );
        assert_eq!(
            count_rows(&imp.collection_tracks_list),
            1 + COLLECTION_INITIAL_BATCH,
            "first frame should synchronously mount header + initial batch only"
        );
        drain();
        assert_eq!(
            count_rows(&imp.collection_tracks_list),
            1 + COLLECTION_INITIAL_BATCH,
            "draining idle loop must NOT eagerly mount all 120 tracks before scrolling"
        );
        assert!(count_rows(&imp.collection_tracks_list) <= 12);
        // Scrolling near the bottom appends the next batch smoothly on demand (at most one batch per frame).
        imp.collection_scroll
            .vadjustment()
            .configure(1200.0, 0.0, 1800.0, 1.0, 100.0, 600.0);
        drain();
        assert_eq!(
            count_rows(&imp.collection_tracks_list),
            1 + COLLECTION_INITIAL_BATCH + COLLECTION_SCROLL_BATCH,
            "scrolling near bottom should mount the next incremental batch"
        );
        assert!(
            !win.is_track_menu_initialized(),
            "incremental row mounting must still keep TrackMenu uninitialized"
        );

        // Equalizer tick audit: mark 1 track playing -> only that row's indicator is active.
        win.set_track_row_indicator_state(Some((
            "pl-track-3",
            "media-playback-pause-symbolic",
            true,
        )));
        let mounted_tracks = (COLLECTION_INITIAL_BATCH + COLLECTION_SCROLL_BATCH) as i32;
        let mut active_indicators = 0usize;
        for row_idx in 1..=mounted_tracks {
            let row = imp.collection_tracks_list.row_at_index(row_idx).unwrap();
            let grid = track_row_grid(&row);
            let overlay = grid.child_at(1, 0).and_downcast::<gtk::Overlay>().unwrap();
            let eq = overlay
                .last_child()
                .and_downcast::<crate::HesperEqIndicator>()
                .unwrap();
            if row_idx == 4 {
                assert!(eq.get_visible() && eq.is_playing());
                active_indicators += 1;
            } else {
                assert!(!eq.get_visible() && !eq.is_playing() && !eq.is_animating());
            }
        }
        assert_eq!(active_indicators, 1);

        // Finish pending window resizes before imposing the same 900px viewport on both
        // pages. A compositor configure after allocate() can change the measured width.
        win.present();
        drain();
        imp.collection_scroll.allocate(900, 760, -1, None);
        let pl_list_bounds = imp
            .collection_tracks_list
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        let pl_row = imp.collection_tracks_list.row_at_index(1).unwrap();
        let pl_row_bounds = pl_row.compute_bounds(&*imp.collection_scroll).unwrap();
        let pl_grid = track_row_grid(&pl_row);
        let pl_star_x = track_row_star(&pl_row)
            .compute_bounds(&*imp.collection_scroll)
            .unwrap()
            .x();
        let pl_dur_b = pl_grid
            .child_at(5, 0)
            .unwrap()
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        let pl_menu_b = pl_grid
            .child_at(6, 0)
            .unwrap()
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        assert!(
            (48.0..=52.0).contains(&pl_row_bounds.height()),
            "playlist row height should sit in 48..=52px, got {}px",
            pl_row_bounds.height()
        );

        // 2. Switch to Album page -> verify row height, play icon alignment, anti-flicker hold, and column parity.
        let album = CollectionViewModel {
            id: "150001".into(),
            title: "Aligned Album".into(),
            subtitle: "Artist".into(),
            description: None,
            can_edit: None,
            can_delete: None,
            catalog_id: None,
            is_favorite_songs: false,
            artwork_url: None,
            album: Some(AlbumDetailViewModel::default()),
            tracks: (0..5).map(make_track).collect(),
        };
        win.present_loaded_collection(&album, SidebarPage::Collection);
        drain();
        imp.collection_scroll.allocate(900, 760, -1, None);
        let alb_list_bounds = imp
            .collection_tracks_list
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        let alb_header = imp.collection_tracks_list.row_at_index(0).unwrap();
        assert!(alb_header.has_css_class("hesper-track-table-header"));
        let alb_row = imp.collection_tracks_list.row_at_index(1).unwrap();
        let alb_row_bounds = alb_row.compute_bounds(&*imp.collection_scroll).unwrap();
        let alb_grid = track_row_grid(&alb_row);
        let alb_star_x = track_row_star(&alb_row)
            .compute_bounds(&*imp.collection_scroll)
            .unwrap()
            .x();
        let alb_dur_b = alb_grid
            .child_at(5, 0)
            .unwrap()
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();
        let alb_menu_b = alb_grid
            .child_at(6, 0)
            .unwrap()
            .compute_bounds(&*imp.collection_scroll)
            .unwrap();

        assert_eq!(alb_list_bounds.x(), pl_list_bounds.x());
        assert_eq!(alb_list_bounds.width(), pl_list_bounds.width());
        assert_eq!(alb_star_x, pl_star_x);
        assert_eq!(alb_menu_b.x(), pl_menu_b.x());
        assert_eq!(alb_menu_b.width(), pl_menu_b.width());
        assert_eq!(
            alb_dur_b.x() + alb_dur_b.width(),
            pl_dur_b.x() + pl_dur_b.width()
        );
        assert!(
            (44.0..=46.0).contains(&alb_row_bounds.height()),
            "album row height should sit in 44..=46px, got {}px",
            alb_row_bounds.height()
        );

        // Verify album number & play icon strict left-axis alignment + anti-flicker hold while menu is open.
        let overlay = alb_grid
            .child_at(1, 0)
            .and_downcast::<gtk::Overlay>()
            .unwrap();
        let number_lbl = overlay.child().and_downcast::<gtk::Label>().unwrap();
        let hover_play = number_lbl
            .next_sibling()
            .and_downcast::<gtk::Image>()
            .unwrap();
        assert_eq!(number_lbl.xalign(), 0.0);
        assert_eq!(number_lbl.halign(), gtk::Align::Start);
        assert_eq!(hover_play.pixel_size(), 12);
        assert_eq!(hover_play.halign(), gtk::Align::Start);
        assert_eq!(hover_play.valign(), gtk::Align::Center);

        // Open menu via `⋮` button -> menu initializes lazily, hover_play holds visible (no flicker!), then restores on close.
        let menu_btn = alb_grid
            .child_at(6, 0)
            .and_downcast::<gtk::Button>()
            .unwrap();
        assert_eq!(
            menu_btn.icon_name().as_deref(),
            Some("view-more-symbolic"),
            "track row more button should use the vertical view-more-symbolic icon"
        );
        menu_btn.emit_clicked();
        drain();
        assert!(win.is_track_menu_initialized());
        assert!(
            hover_play.get_visible(),
            "hover play icon must stay visible while context menu is open (zero flicker)"
        );
        assert!(alb_row.has_css_class("is-menu-open"));
        let num_b = number_lbl.compute_bounds(&overlay).unwrap();
        let play_b = hover_play.compute_bounds(&overlay).unwrap();
        assert!(
            (num_b.x() - play_b.x()).abs() <= 0.5,
            "play icon left edge must align strictly with track number"
        );
        assert!(
            ((num_b.y() + num_b.height() * 0.5) - (play_b.y() + play_b.height() * 0.5)).abs()
                <= 0.5,
            "play icon vertical center must align strictly with track number"
        );
        let popover = win.track_menu_popover();
        popover.popdown();
        drain();
        assert!(!alb_row.has_css_class("is-menu-open"));
        if !alb_row.has_css_class("is-hovered") {
            assert!(!hover_play.get_visible());
        }

        // 3. Pin Album reorders Library Albums grid so pinned album moves first.
        let mk_album = |id: &str, title: &str| SearchResultItem {
            id: id.into(),
            kind: SearchResultKind::Album,
            title: title.into(),
            subtitle: "Artist".into(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: None,
        };
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Albums,
            signed_in: true,
            items: vec![mk_album("l.alb1", "First"), mk_album("l.alb2", "Second")],
            ..Default::default()
        });
        win.set_pinned_albums(&["l.alb2".into()]);
        assert_eq!(
            imp.library_tab_caches.borrow()[LibraryTab::Albums.index()].items[0].id,
            "l.alb2"
        );

        let mk_song = |id: &str, library_id: &str| SearchResultItem {
            id: id.into(),
            kind: SearchResultKind::Song,
            title: id.into(),
            subtitle: "Artist".into(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: None,
            preview_only: false,
            track_row: Some(LibraryTrackRowMetadata {
                album: String::new(),
                row_metadata: TrackRowMetadata {
                    library_id: Some(library_id.into()),
                    ..Default::default()
                },
            }),
        };
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Songs,
            signed_in: true,
            items: vec![mk_song("100", "i.first"), mk_song("200", "i.second")],
            ..Default::default()
        });
        win.set_pinned_songs(&["i.second".into()]);
        assert_eq!(
            imp.library_tab_caches.borrow()[LibraryTab::Songs.index()].items[0].id,
            "200"
        );
        // A paginated refresh retains the local order using the library mapping.
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Songs,
            signed_in: true,
            items: vec![
                mk_song("100", "i.first"),
                mk_song("200", "i.second"),
                mk_song("300", "i.third"),
            ],
            ..Default::default()
        });
        assert_eq!(
            imp.library_tab_caches.borrow()[LibraryTab::Songs.index()].items[0].id,
            "200"
        );

        win.close();
    });
}

#[test]
fn regression_audit_narrow_width_menus_i18n_and_visual_layout() {
    crate::run_gtk_test(|| {
        struct ResetLangOnDrop;
        impl Drop for ResetLangOnDrop {
            fn drop(&mut self) {
                am_core::set_active_language(am_core::AppLanguage::En);
            }
        }
        let _lang_guard = ResetLangOnDrop;
        crate::load_base_stylesheet();
        am_core::set_active_language(am_core::AppLanguage::ZhCn);
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperRegressionAuditTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        win.set_language(am_core::AppLanguage::ZhCn);
        let imp = win.imp();
        let ctx = glib::MainContext::default();
        let drain = || {
            while ctx.pending() {
                ctx.iteration(false);
            }
        };

        // 1. Measure AdwToastOverlay min width across every major page.
        let sample_song = |i: usize| SearchResultItem {
            id: format!("song.{i}"),
            kind: SearchResultKind::Song,
            title: format!("Very Long Song Title Example Number {i} With Extra Words"),
            subtitle: "Artist Name & Featured Collaborator".into(),
            artwork_url: None,
            audio_traits: Vec::new(),
            duration_ms: Some(215_000),
            preview_only: false,
            track_row: Some(LibraryTrackRowMetadata {
                album: "Very Long Album Name Deluxe Edition".into(),
                row_metadata: TrackRowMetadata {
                    explicit: true,
                    track_number: Some((i + 1) as u32),
                    ..Default::default()
                },
            }),
        };
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Songs,
            signed_in: true,
            items: (0..4).map(sample_song).collect(),
            total: Some(120),
            ..Default::default()
        });
        assert_eq!(imp.library_heading_label.label(), "歌曲");
        assert_eq!(imp.library_summary_label.label(), "120 首歌曲");

        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Artists,
            signed_in: true,
            items: vec![SearchResultItem {
                id: "r.1".into(),
                kind: SearchResultKind::Artist,
                title: "Artist One".into(),
                subtitle: "Pop".into(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            }],
            total: Some(350),
            ..Default::default()
        });
        win.navigate_to(SidebarPage::LibraryArtists);
        assert_eq!(imp.library_heading_label.label(), "艺人");
        assert_eq!(imp.library_summary_label.label(), "350 位艺人");

        // Populate Artist Detail (with Latest Release + Top Songs) and Collection (Album + Playlist).
        let mk_track = |i: usize| TrackListItem {
            track_id: format!("t.{i}"),
            title: format!("Track {i} Very Long Title"),
            artist: "Baekhyun".into(),
            album: "Delight".into(),
            duration_ms: 198_000,
            codec: "ALAC".into(),
            sample_rate_hz: 48_000,
            bit_depth: 24,
            is_playing: false,
            is_current: false,
            artwork_url: None,
            queue_index: i,
            is_autoplay: false,
            row_metadata: TrackRowMetadata {
                explicit: i == 0,
                track_number: Some((i + 1) as u32),
                album_id: Some("alb.1".into()),
                ..Default::default()
            },
        };
        win.present_artist_detail(&ArtistDetailViewModel {
            id: "100".into(),
            catalog_id: Some("100".into()),
            name: "伯贤".into(),
            genre: "K-Pop".into(),
            latest_release: Some(ArtistLatestReleaseViewModel {
                album: SearchResultItem {
                    id: "alb.latest".into(),
                    kind: SearchResultKind::Album,
                    title: "Hello, World - The 4th Mini Album".into(),
                    subtitle: "伯贤".into(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                },
                release_date: Some("2024".into()),
                track_count: Some(6),
                is_explicit: true,
                in_library: false,
            }),
            top_songs: (0..9).map(mk_track).collect(),
            ..Default::default()
        });

        // Collapse split view as in 750-789px Hyprland narrow tile and measure every page.
        imp.split_view.set_collapsed(true);
        imp.player_bar_bin.allocate(780, 86, -1, None);
        let mut max_toast_min = 0;
        for (name, page) in [
            ("Search", SidebarPage::Search),
            ("Home", SidebarPage::Home),
            ("New", SidebarPage::New),
            ("Radio", SidebarPage::Radio),
            ("LibraryRecentlyAdded", SidebarPage::LibraryRecentlyAdded),
            ("LibraryArtists", SidebarPage::LibraryArtists),
            ("LibraryAlbums", SidebarPage::LibraryAlbums),
            ("LibrarySongs", SidebarPage::LibrarySongs),
            ("LibraryMadeForYou", SidebarPage::LibraryMadeForYou),
            ("PlaylistsAll", SidebarPage::PlaylistsAll),
            ("Artist", SidebarPage::Artist),
            ("Settings", SidebarPage::Settings),
        ] {
            win.navigate_to(page);
            let (min_w, _, _, _) = imp.toast_overlay.measure(gtk::Orientation::Horizontal, -1);
            max_toast_min = max_toast_min.max(min_w);
            assert!(
                min_w <= 750,
                "page {name} toast_overlay min width {min_w}px exceeds 750px narrow budget"
            );
        }
        // Also check Album Detail & Lyrics page.
        win.present_loaded_collection(
            &CollectionViewModel {
                id: "alb.1".into(),
                title: "Delight".into(),
                subtitle: "伯贤".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
                artwork_url: None,
                album: Some(AlbumDetailViewModel::default()),
                tracks: (0..6).map(mk_track).collect(),
            },
            SidebarPage::Collection,
        );
        let (alb_min, _, _, _) = imp.toast_overlay.measure(gtk::Orientation::Horizontal, -1);
        max_toast_min = max_toast_min.max(alb_min);
        assert!(alb_min <= 750);

        // Check uncollapsed Artist Detail min width fits well under narrow thresholds.
        imp.split_view.set_collapsed(false);
        win.navigate_to(SidebarPage::Artist);
        let (art_uncol_min, _, _, _) = imp.toast_overlay.measure(gtk::Orientation::Horizontal, -1);
        assert!(art_uncol_min <= 750);

        // Check narrow player_bar (< 800px) hides quality badge & time, keeps volume + queue visible.
        imp.player_bar_bin.allocate(780, 86, -1, None);
        imp.player_bar.allocate(780, 86, -1, None);
        assert!(!imp.player_bar.quality_menu_button().get_visible());
        assert!(imp.player_bar.queue_drawer_button().get_visible());
        assert!(imp.player_bar.imp().volume_menu_button.get_visible());

        // Both volume surfaces inherit the same album colours as the quality menu.
        for popup in [
            imp.player_bar.imp().quality_popover.get(),
            imp.player_bar.imp().volume_menu_button.popover().unwrap(),
            imp.lyrics_page.volume_popover().clone(),
        ] {
            assert!(!popup.has_arrow());
            assert!(popup.has_css_class("hesper-context-menu"));
            assert!(popup.has_css_class("hesper-audio-popover"));
        }
        assert_eq!(
            imp.player_bar.imp().quality_headline_label.label(),
            "音频输出空闲"
        );
        assert!(!imp.player_bar.imp().quality_explanation_label.get_visible());
        assert_eq!(
            imp.settings_page
                .imp()
                .current_output_status_row
                .subtitle()
                .as_deref(),
            Some("音频输出空闲\n当前没有正在播放的 PipeWire 音频流。")
        );
        assert_eq!(imp.player_bar.compact_badge_text(), "音频");

        // Check Favorite Songs normalization to 喜爱的歌曲.
        win.present_loaded_collection(
            &CollectionViewModel {
                id: "p.fav".into(),
                title: "喜爱歌曲".into(),
                subtitle: "Library Playlist".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
                artwork_url: None,
                album: None,
                tracks: (0..2).map(mk_track).collect(),
            },
            SidebarPage::PlaylistsFavorites,
        );
        assert_eq!(imp.collection_title_label.label(), "喜爱的歌曲");
        assert_eq!(
            imp.collection_subtitle_label.label(),
            "资料库播放列表 · 2 首歌曲 · 7 分钟"
        );

        // Check Songs table headers translated to Chinese & proportions at 1000px.
        win.navigate_to(SidebarPage::LibrarySongs);
        imp.library_songs_scroll.allocate(1000, 600, -1, None);
        drain();
        let hdr_row = imp.library_songs_list.row_at_index(0).unwrap();
        let hdr_grid = track_row_grid(&hdr_row);
        let song_hdr_lbl = hdr_grid
            .child_at(2, 0)
            .unwrap()
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        let artist_hdr_lbl = hdr_grid
            .child_at(3, 0)
            .unwrap()
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        let album_hdr_lbl = hdr_grid
            .child_at(4, 0)
            .unwrap()
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        let time_hdr_lbl = hdr_grid
            .child_at(5, 0)
            .and_downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(song_hdr_lbl.label(), "歌曲");
        assert_eq!(artist_hdr_lbl.label(), "艺人");
        assert_eq!(album_hdr_lbl.label(), "专辑");
        assert_eq!(time_hdr_lbl.label(), "时长");

        // Check Artist Detail scrolled header remains transparent & title hidden.
        win.navigate_to(SidebarPage::Artist);
        imp.artist_scroll
            .vadjustment()
            .configure(300.0, 0.0, 1200.0, 1.0, 100.0, 500.0);
        assert_eq!(imp.content_header_backdrop.opacity(), 0.0);
        assert_eq!(imp.header_title.opacity(), 0.0);
        // Verify wide Artist Highlights strictly holds 3 columns x 3 rows even with long real-world song titles.
        win.set_artist_detail(Some(&ArtistDetailViewModel {
            id: "artist.wide3x3".into(),
            catalog_id: Some("artist.wide3x3".into()),
            name: "Baekhyun".into(),
            genre: "K-Pop".into(),
            artwork_url: None,
            motion_artwork_url: None,
            logo_url: None,
            avatar_only: false,
            artwork_focal_y_permille: None,
            motion_focal_y_permille: None,
            biography: None,
            latest_release: Some(ArtistLatestReleaseViewModel {
                album: SearchResultItem {
                    id: "alb.latest".into(),
                    kind: SearchResultKind::Album,
                    title: "Essence of Reverie (The 5th Mini Album)".into(),
                    subtitle: "Baekhyun".into(),
                    artwork_url: None,
                    duration_ms: None,
                    audio_traits: vec![],
                    preview_only: false,
                    track_row: None,
                },
                release_date: Some("2025".into()),
                track_count: Some(7),
                is_explicit: false,
                in_library: false,
            }),
            top_songs: (0..9)
                .map(|idx| TrackListItem {
                    track_id: format!("wide-top-{idx}"),
                    title: format!("Very Long Real-World Song Title Featuring Special Guest Remastered Edition #{idx}"),
                    artist: "Baekhyun".into(),
                    album: "Essence of Reverie - The 5th Mini Album".into(),
                    duration_ms: 210_000,
                    codec: "ALAC".into(),
                    sample_rate_hz: 48_000,
                    bit_depth: 24,
                    is_playing: false,
                    is_current: false,
                    artwork_url: None,
                    queue_index: idx,
                    is_autoplay: false,
                    row_metadata: TrackRowMetadata::default(),
                })
                .collect(),
            catalog_albums: vec![],
            singles: vec![],
            appears_on: vec![],
        }));
        win.sync_artist_highlights_layout(960);
        let (_, wide_h, _, _) = imp
            .artist_highlights
            .measure(gtk::Orientation::Vertical, 960);
        imp.artist_highlights.allocate(960, wide_h, -1, None);
        let s0_y = imp
            .artist_top_songs_list
            .child_at_index(0)
            .unwrap()
            .compute_bounds(&*imp.artist_top_songs_list)
            .unwrap()
            .y();
        let s2_y = imp
            .artist_top_songs_list
            .child_at_index(2)
            .unwrap()
            .compute_bounds(&*imp.artist_top_songs_list)
            .unwrap()
            .y();
        let s3_y = imp
            .artist_top_songs_list
            .child_at_index(3)
            .unwrap()
            .compute_bounds(&*imp.artist_top_songs_list)
            .unwrap()
            .y();
        assert_eq!(
            s0_y, s2_y,
            "wide Artist Top Songs must keep 3 columns per row even with long titles"
        );
        assert!(s3_y > s0_y, "4th song must wrap to row 2");
        assert!(
            imp.artist_top_songs_list
                .child_at_index(8)
                .unwrap()
                .get_visible()
        );
        // Verify 3x3 last-row divider suppression tags only the bottom row of each column.
        for idx in 0..9 {
            let child = imp.artist_top_songs_list.child_at_index(idx).unwrap();
            assert_eq!(
                child.has_css_class("hesper-artist-top-songs-last-row"),
                idx >= 6,
                "3x3 child {idx} last-row class mismatch"
            );
        }
        assert_eq!(imp.artist_artwork.vertical_focal_point(), 0.0);
        assert_eq!(imp.artist_blurred_artwork.vertical_focal_point(), 0.0);
        // Narrow 2-col hides the 9th song so bottom-right corner never looks orphaned.
        win.sync_artist_highlights_layout(550);
        assert!(
            !imp.artist_top_songs_list
                .child_at_index(8)
                .unwrap()
                .get_visible()
        );
        win.sync_artist_highlights_layout(960);

        // Populate every sidebar row before measuring their common alignment axis.
        win.set_sidebar_playlists(&[
            SidebarPlaylistItem {
                id: "p.u1".into(),
                name: "User Playlist 1".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
            },
            SidebarPlaylistItem {
                id: "p.u2".into(),
                name: "User Playlist 2".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
            },
        ]);
        // Check sidebar brand [App Logo + Hesper] left-aligns with sidebar nav icons and tightens vertical gap.
        win.present();
        win.allocate(1120, 740, -1, None);
        drain();
        imp.split_view.set_collapsed(false);
        win.allocate(1120, 740, -1, None);
        let brand_bounds = imp
            .sidebar_brand_box
            .compute_bounds(&*imp.split_view)
            .unwrap();
        assert_eq!(imp.sidebar_brand_logo.pixel_size(), 20);
        let svg_inset = 20.0 * (8.0 / 128.0);
        let rendered_left = brand_bounds.x() + svg_inset;
        let rendered_top = brand_bounds.y() + svg_inset;
        assert!(
            (rendered_left - 20.0).abs() <= 0.5 && (rendered_top - rendered_left).abs() <= 0.5,
            "rendered brand icon edges must be equal ~20px, got left={rendered_left}, top={rendered_top}"
        );
        let brand_logo_bounds = imp
            .sidebar_brand_logo
            .compute_bounds(&*imp.split_view)
            .unwrap();
        let first_nav_icon = imp.nav_search_row.child().unwrap().first_child().unwrap();
        let first_nav_label = imp.nav_search_row.child().unwrap().last_child().unwrap();
        let icon_bounds = first_nav_icon.compute_bounds(&*imp.split_view).unwrap();
        let nav_label_bounds = first_nav_label.compute_bounds(&*imp.split_view).unwrap();
        let brand_title_bounds = imp
            .sidebar_title_label
            .compute_bounds(&*imp.split_view)
            .unwrap();
        let search_row_bounds = imp.nav_search_row.compute_bounds(&*imp.split_view).unwrap();
        let sidebar_w = imp
            .split_view
            .sidebar()
            .unwrap()
            .compute_bounds(&*imp.split_view)
            .unwrap()
            .width();
        assert_eq!(sidebar_w, SIDEBAR_WIDTH_PX as f32);
        assert!(
            (brand_logo_bounds.center().x() - icon_bounds.center().x()).abs() <= 0.5,
            "sidebar brand icon center x ({}) must match nav icon center x ({})",
            brand_logo_bounds.center().x(),
            icon_bounds.center().x()
        );
        assert!(
            (brand_title_bounds.x() - nav_label_bounds.x()).abs() <= 0.5,
            "Hesper title x ({}) must strictly align with Search label x ({})",
            brand_title_bounds.x(),
            nav_label_bounds.x()
        );
        // Verify selected pill has symmetric left/right margins and equal left/top/bottom icon inset.
        let pill_left_margin = search_row_bounds.x();
        let pill_right_margin = sidebar_w - (search_row_bounds.x() + search_row_bounds.width());
        assert!(
            (pill_left_margin - pill_right_margin).abs() <= 1.0,
            "sidebar pill margins must be symmetric (left={pill_left_margin}, right={pill_right_margin})"
        );
        let icon_pad_left = icon_bounds.x() - search_row_bounds.x();
        let icon_pad_top = icon_bounds.y() - search_row_bounds.y();
        let icon_pad_bottom = (search_row_bounds.y() + search_row_bounds.height())
            - (icon_bounds.y() + icon_bounds.height());
        assert!(
            (icon_pad_left - icon_pad_top).abs() <= 0.5
                && (icon_pad_left - icon_pad_bottom).abs() <= 0.5,
            "sidebar pill icon inset must be equal on left/top/bottom, got left={icon_pad_left} top={icon_pad_top} bottom={icon_pad_bottom}"
        );
        let settings_icon = imp.nav_settings_row.child().unwrap().first_child().unwrap();
        let settings_label = imp.nav_settings_row.child().unwrap().last_child().unwrap();
        let settings_icon_b = settings_icon.compute_bounds(&*imp.split_view).unwrap();
        let settings_label_b = settings_label.compute_bounds(&*imp.split_view).unwrap();
        assert!(
            (settings_icon_b.center().x() - brand_logo_bounds.center().x()).abs() <= 0.5
                && (settings_label_b.x() - brand_title_bounds.x()).abs() <= 0.5,
            "Settings row icon center/label x must strictly align with Hesper brand row"
        );
        let brand_to_search_gap =
            search_row_bounds.y() - (brand_bounds.y() + brand_bounds.height());
        assert!(
            (16.0..=22.0).contains(&brand_to_search_gap),
            "brand-to-Search vertical gap should match section rhythm (~16-20px), got {brand_to_search_gap}px"
        );
        // Verify Playlists section rows flow seamlessly without an extra gap before user playlists,
        // and user playlist icons/labels share the exact same vertical alignment axis.
        let user_row0 = imp.nav_playlists_user_list.row_at_index(0).unwrap();
        let user_icon_b = user_row0
            .child()
            .unwrap()
            .first_child()
            .unwrap()
            .compute_bounds(&*imp.split_view)
            .unwrap();
        let user_label_b = user_row0
            .child()
            .unwrap()
            .first_child()
            .unwrap()
            .next_sibling()
            .unwrap()
            .compute_bounds(&*imp.split_view)
            .unwrap();
        assert!(
            (user_icon_b.center().x() - brand_logo_bounds.center().x()).abs() <= 0.5
                && (user_label_b.x() - brand_title_bounds.x()).abs() <= 0.5,
            "user playlist icon center/label x must align with Hesper brand row"
        );
        let all_pl_y = imp
            .nav_playlists_all_row
            .compute_bounds(&*imp.split_view)
            .unwrap()
            .y();
        let fav_pl_y = imp
            .nav_playlists_favorites_row
            .compute_bounds(&*imp.split_view)
            .unwrap()
            .y();
        let user_pl0_y = imp
            .nav_playlists_user_list
            .row_at_index(0)
            .unwrap()
            .compute_bounds(&*imp.split_view)
            .unwrap()
            .y();
        let static_pitch = fav_pl_y - all_pl_y;
        let bridge_pitch = user_pl0_y - fav_pl_y;
        assert!(
            (bridge_pitch - static_pitch).abs() <= 0.5,
            "gap between Favorite Songs and first user playlist ({bridge_pitch}px) must match static row pitch ({static_pitch}px)"
        );

        // Check bottom seek scale spans full width (no mid-bar start cutoff) and reserves unclipped vertical room.
        imp.split_view.set_collapsed(false);
        win.allocate(1120, 740, -1, None);
        assert_eq!(imp.player_bar.seek_scale().margin_start(), 0);
        let seek_bounds = imp
            .player_bar
            .seek_scale()
            .compute_bounds(&*imp.player_bar)
            .unwrap();
        assert!(
            seek_bounds.height() >= 12.0,
            "top seek scale must reserve vertical room (>= 12px) for 10px unclipped hover thumb, got {}px",
            seek_bounds.height()
        );
        imp.split_view.set_collapsed(true);
        assert_eq!(imp.player_bar.seek_scale().margin_start(), 0);
        imp.split_view.set_collapsed(false);

        // Check floating top-right refresh button appears only on refreshable pages & Settings layout polish.
        win.navigate_to(SidebarPage::Search);
        assert!(!imp.content_refresh_btn.get_visible());
        win.navigate_to(SidebarPage::Settings);
        assert!(!imp.content_refresh_btn.get_visible());
        assert_eq!(imp.settings_page.settings_heading_label().label(), "设置");
        assert!(!imp.settings_page.hires_conf_row().is_expanded());
        assert_eq!(imp.settings_page.settings_clamp_max_width(), Some(760));
        win.navigate_to(SidebarPage::LibrarySongs);
        assert!(imp.content_refresh_btn.get_visible());
        assert!(imp.content_refresh_btn.is_ancestor(&*imp.content_header));

        // Check Library Artists divider & right detail header align flush with left scroll top (no excess top band).
        win.navigate_to(SidebarPage::LibraryArtists);
        assert_eq!(imp.library_artists_divider.margin_top(), 0);
        assert_eq!(imp.library_artists_divider.margin_bottom(), 12);
        drain();
        let _ = imp.content_stack.measure(gtk::Orientation::Horizontal, -1);
        let _ = imp.content_stack.measure(gtk::Orientation::Vertical, 880);
        imp.content_stack.allocate(880, 650, -1, None);
        let heading_x = imp
            .library_heading_label
            .compute_bounds(&*imp.content_stack)
            .unwrap()
            .x();
        let artist_row = imp.library_artists_list.row_at_index(0).unwrap();
        let artist_row_x = artist_row.compute_bounds(&*imp.content_stack).unwrap().x();
        let avatar_x = artist_row
            .child()
            .unwrap()
            .first_child()
            .unwrap()
            .compute_bounds(&*imp.content_stack)
            .unwrap()
            .x();
        assert_eq!(heading_x, TRACK_TABLE_CONTENT_MARGIN as f32);
        assert!(
            (avatar_x - heading_x).abs() <= 0.5,
            "artist avatar x ({avatar_x}) must align with heading x ({heading_x})"
        );
        assert_eq!(avatar_x - artist_row_x, 6.0);
        let master_scroll_bounds = imp
            .library_artists_master_scroll
            .compute_bounds(&*imp.content_stack)
            .unwrap();
        let detail_header_bounds = imp
            .library_artist_play
            .parent()
            .and_then(|p| p.parent())
            .unwrap()
            .compute_bounds(&*imp.content_stack)
            .unwrap();
        assert!(
            (detail_header_bounds.y() - master_scroll_bounds.y()).abs() <= 0.5,
            "artist detail header top y ({}) must align flush with left scroll top y ({})",
            detail_header_bounds.y(),
            master_scroll_bounds.y()
        );

        // Check Library Artists detail `⋮` omits redundant Play/Shuffle.
        imp.library_artist_more.emit_clicked();
        drain();
        let artist_pop = win.entity_context_menu_popover().expect("artist popover");
        let stack = context_menu::popover_stack(&artist_pop);
        let actions = stack.visible_child().unwrap();
        let mut lib_artist_labels = Vec::new();
        let mut cur = actions.first_child();
        while let Some(w) = cur {
            if let Some(btn) = w.downcast_ref::<gtk::Button>()
                && btn.get_visible()
                && let Some(lbl) = context_menu::button_menu_label(btn)
            {
                lib_artist_labels.push(lbl);
            }
            cur = w.next_sibling();
        }
        assert!(
            !lib_artist_labels.contains(&"播放".to_string())
                && !lib_artist_labels.contains(&"随机播放".to_string()),
            "library artist detail header menu must omit redundant Play/Shuffle: {lib_artist_labels:?}"
        );
        artist_pop.popdown();

        // Check Album track row `⋮` omits redundant Go to Album and never leaves multiple rows stuck on ▶.
        win.present_loaded_collection(
            &CollectionViewModel {
                id: "alb.hover".into(),
                title: "Hover Test Album".into(),
                subtitle: "伯贤".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
                artwork_url: None,
                album: Some(AlbumDetailViewModel::default()),
                tracks: (0..4).map(mk_track).collect(),
            },
            SidebarPage::Collection,
        );
        drain();
        let row0 = imp.collection_tracks_list.row_at_index(1).unwrap();
        let row1 = imp.collection_tracks_list.row_at_index(2).unwrap();
        let row_play_and_num = |row: &gtk::ListBoxRow| {
            let grid = track_row_grid(row);
            let overlay = grid.child_at(1, 0).and_downcast::<gtk::Overlay>().unwrap();
            let num = overlay.child().and_downcast::<gtk::Label>().unwrap();
            let play = num.next_sibling().and_downcast::<gtk::Image>().unwrap();
            let menu_btn = grid.child_at(6, 0).and_downcast::<gtk::Button>().unwrap();
            (num, play, menu_btn)
        };
        let (num0, play0, menu0) = row_play_and_num(&row0);
        let (num1, play1, menu1) = row_play_and_num(&row1);
        menu0.emit_clicked();
        drain();
        assert!(play0.get_visible());
        assert_eq!(num0.opacity(), 0.0);
        // Verify Album track menu hides Go to Album.
        let tpop = win.track_menu_popover();
        let tstack = context_menu::popover_stack(&tpop);
        let tactions = tstack.visible_child().unwrap();
        let mut track_labels = Vec::new();
        let mut cur = tactions.first_child();
        while let Some(w) = cur {
            if let Some(btn) = w.downcast_ref::<gtk::Button>()
                && btn.get_visible()
                && let Some(lbl) = context_menu::button_menu_label(btn)
            {
                track_labels.push(lbl);
            }
            cur = w.next_sibling();
        }
        assert!(
            !track_labels.contains(&"显示专辑".to_string())
                && !track_labels.contains(&"前往专辑".to_string()),
            "album track menu must omit redundant Show Album: {track_labels:?}"
        );
        assert_eq!(
            track_labels,
            vec![
                "添加到资料库",
                "添加到歌单",
                "插播",
                "最后播放",
                "创建电台",
                "个人收藏",
                "减少推荐",
                "前往艺人",
                "查看制作人员",
            ],
            "album track menu must match Apple Music Web order, official zh-CN labels, include Go to Artist, omit redundant Go to Album, and omit share links for non-catalog track IDs"
        );
        assert!(win.has_css_class(crate::LANG_CLASS_ZH));
        assert!(!win.has_css_class(crate::LANG_CLASS_EN));
        // Opening row 1's menu immediately releases row 0 back to its track number.
        menu1.emit_clicked();
        drain();
        assert!(!play0.get_visible());
        assert_eq!(num0.opacity(), 1.0);
        assert!(play1.get_visible());
        assert_eq!(num1.opacity(), 0.0);
        tpop.popdown();
        drain();
        assert!(!row0.has_css_class("is-menu-open"));
        assert!(!row1.has_css_class("is-menu-open"));
        if !row0.has_css_class("is-hovered") {
            assert!(!play0.get_visible());
            assert_eq!(num0.opacity(), 1.0);
        }
        if !row1.has_css_class("is-hovered") {
            assert!(!play1.get_visible());
            assert_eq!(num1.opacity(), 1.0);
        }

        // Check M3 dynamic palette emits --hesper-secondary-container and 3-tier surfaces.
        let css = crate::generate_palette_css(&crate::default_palette_for_scheme(true));
        assert!(css.contains("--hesper-secondary-container:"));
        assert!(css.contains("--hesper-sidebar-bg:"));
        assert!(css.contains("--hesper-playerbar-bg:"));
        assert!(css.contains("--hesper-page-glow:"));

        // Check 4-view track table column header vertical alignment & strict left/right symmetry.
        let assert_header_aligns = |scroll: &gtk::ScrolledWindow,
                                    list: &gtk::ListBox,
                                    cols: &[i32],
                                    check_right_col: i32,
                                    menu_col: i32| {
            let header_row = list.row_at_index(0).expect("header row");
            let data_row = list.row_at_index(1).expect("first data row");
            assert!(header_row.has_css_class("hesper-track-table-header"));
            let h_grid = track_row_grid(&header_row);
            let d_grid = track_row_grid(&data_row);
            for &col in cols {
                let hb = h_grid
                    .child_at(col, 0)
                    .expect("header col")
                    .compute_bounds(list)
                    .unwrap();
                let db = d_grid
                    .child_at(col, 0)
                    .expect("data col")
                    .compute_bounds(list)
                    .unwrap();
                assert!(
                    (hb.x() - db.x()).abs() <= 0.5,
                    "col {col} x mismatch: header={} vs data={}",
                    hb.x(),
                    db.x()
                );
            }
            let h_dur = h_grid
                .child_at(check_right_col, 0)
                .unwrap()
                .compute_bounds(list)
                .unwrap();
            let d_dur = d_grid
                .child_at(check_right_col, 0)
                .unwrap()
                .compute_bounds(list)
                .unwrap();
            assert!(
                ((h_dur.x() + h_dur.width()) - (d_dur.x() + d_dur.width())).abs() <= 0.5,
                "duration right edge mismatch"
            );
            let viewport_w = scroll.width() as f32;
            let hover_b = d_grid.compute_bounds(scroll).unwrap();
            let hover_left = hover_b.x();
            let hover_right = viewport_w - (hover_b.x() + hover_b.width());
            assert!(
                (hover_left - track_table::TRACK_TABLE_HOVER_MARGIN as f32).abs() <= 0.5
                    && (hover_right - TRACK_TABLE_LIST_MARGIN_END as f32).abs() <= 0.5,
                "hover box margins must match unified constants ({}px / {}px), got left={hover_left} right={hover_right}",
                track_table::TRACK_TABLE_HOVER_MARGIN,
                TRACK_TABLE_LIST_MARGIN_END
            );
            let lead_b = d_grid
                .child_at(1, 0)
                .unwrap()
                .compute_bounds(scroll)
                .unwrap();
            let menu_b = d_grid
                .child_at(menu_col, 0)
                .unwrap()
                .compute_bounds(scroll)
                .unwrap();
            // 校验悬停框左沿到封面/序号的边距严格等于上/下内边距（6px 三边等距同心包裹）。
            let left_pad = lead_b.x() - hover_b.x();
            assert!(
                (left_pad - track_table::ROW_INSET as f32).abs() <= 0.5,
                "hover box left inset to cover/number must equal {}px, got {left_pad}px",
                track_table::ROW_INSET
            );
            let visual_left = lead_b.x();
            assert_eq!((menu_b.width(), menu_b.height()), (28.0, 28.0));
            // 扣除圆形按钮右侧透明留白，按三点图标视觉右沿校验左右严格等距。
            let visual_dots_right = viewport_w
                - (menu_b.x() + menu_b.width() - track_table::MENU_ICON_RIGHT_INSET as f32);
            assert!(
                (visual_left - TRACK_TABLE_CONTENT_MARGIN as f32).abs() <= 0.5
                    && (visual_dots_right - TRACK_TABLE_CONTENT_MARGIN as f32).abs() <= 0.5
                    && (visual_left - visual_dots_right).abs() <= 1.0,
                "visual edges (left cover/number vs right `⋮` dots) must be strictly equal at {}px, got left={visual_left} right={visual_dots_right}",
                TRACK_TABLE_CONTENT_MARGIN
            );
        };
        imp.collection_scroll.allocate(900, 760, -1, None);
        drain();
        // Currently showing Album ("Hover Test Album"): verify Song(2), Time(5) & symmetry
        assert_header_aligns(
            &imp.collection_scroll,
            &imp.collection_tracks_list,
            &[2],
            5,
            6,
        );
        // Verify Album artist link button has 8px horizontal hover padding while text aligns with title.
        if let Some(first_artist_child) = imp.collection_artist_links.child_at_index(0) {
            let artist_row = first_artist_child.child().unwrap();
            let artist_btn = artist_row
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            let artist_lbl = artist_btn.child().unwrap();
            let title_x = imp
                .collection_title_label
                .compute_bounds(&*imp.collection_scroll)
                .unwrap()
                .x();
            let btn_x = artist_btn
                .compute_bounds(&*imp.collection_scroll)
                .unwrap()
                .x();
            let lbl_x = artist_lbl
                .compute_bounds(&*imp.collection_scroll)
                .unwrap()
                .x();
            assert!(
                (lbl_x - title_x).abs() <= 0.5,
                "album artist label x ({lbl_x}) must align with album title x ({title_x})"
            );
            assert!(
                (lbl_x - btn_x - 8.0).abs() <= 0.5,
                "album artist button must have 8px left hover padding, got {}",
                lbl_x - btn_x
            );
        }

        // Verify Artist Top Songs loading status left-aligns with heading & subtitle.
        win.show_artist_top_songs();
        let top_scroll = imp.artist_top_songs_scroll.borrow().clone().unwrap();
        top_scroll.allocate(900, 760, -1, None);
        drain();
        let top_sub = imp.artist_top_songs_artist_label.borrow().clone().unwrap();
        let top_status = imp.artist_top_songs_status.borrow().clone().unwrap();
        let top_sub_x = top_sub.compute_bounds(&top_scroll).unwrap().x();
        let top_status_x = top_status.compute_bounds(&top_scroll).unwrap().x();
        assert!(
            (top_status_x - top_sub_x).abs() <= 0.5,
            "top songs loading status x ({top_status_x}) must align with artist subtitle x ({top_sub_x})"
        );

        // Switch to Playlist -> verify Song(2), Artist(3), Album(4) & Time(5) alignment
        win.present_loaded_collection(
            &CollectionViewModel {
                id: "pl.align".into(),
                title: "Align Playlist".into(),
                subtitle: "Curator".into(),
                description: None,
                can_edit: None,
                can_delete: None,
                catalog_id: None,
                is_favorite_songs: false,
                artwork_url: None,
                album: None,
                tracks: (0..3).map(mk_track).collect(),
            },
            SidebarPage::Collection,
        );
        imp.collection_scroll.allocate(900, 760, -1, None);
        drain();
        assert_header_aligns(
            &imp.collection_scroll,
            &imp.collection_tracks_list,
            &[2, 3, 4],
            5,
            6,
        );

        // Verify Artist Top Songs table uses the exact same symmetric horizontal margins.
        win.show_artist_top_songs();
        let top_req = imp.artist_top_songs_request.get();
        let top_artist_id = imp.current_artist_id.borrow().clone().unwrap();
        assert!(win.set_artist_top_songs(
            &top_artist_id,
            top_req,
            Some(&(0..3).map(mk_track).collect::<Vec<_>>()),
        ));
        let top_table = imp.artist_top_songs_table.borrow().clone().unwrap();
        top_scroll.allocate(900, 760, -1, None);
        drain();
        assert_header_aligns(&top_scroll, &top_table, &[2, 3], 4, 5);

        // Verify Songs page uses identical unified symmetric margins, Time header aligns,
        // and top-level heading strictly aligns at (36, 36) with cover left edge (zero jump across pages).
        let songs_container = imp
            .library_songs_list
            .parent()
            .and_downcast::<gtk::Box>()
            .unwrap();
        assert_eq!(
            songs_container.margin_start(),
            TRACK_TABLE_LIST_MARGIN_START
        );
        assert_eq!(songs_container.margin_end(), TRACK_TABLE_LIST_MARGIN_END);
        // Verify top-level pages (without back button / drawer toggle) place heading at equal (36, 36) insets
        // aligned with Songs cover left edge, with zero jump when switching top-level pages.
        imp.nav_history.borrow_mut().clear();
        imp.split_view.set_collapsed(false);
        win.navigate_to(SidebarPage::LibrarySongs);
        win.sync_content_header();
        imp.content_stack.allocate(900, 760, -1, None);
        imp.library_songs_scroll.allocate(900, 760, -1, None);
        drain();
        assert!(!imp.content_stack.has_css_class("hesper-has-top-back"));
        assert_header_aligns(
            &imp.library_songs_scroll,
            &imp.library_songs_list,
            &[2, 3, 4],
            5,
            6,
        );
        // Verify GSK render nodes for Songs track row enforce exact concentric radii:
        // R_inner = 6px (cover thumb), P = 6px (top/bottom/left inset), R_outer = 12px.
        {
            let settings = gtk::Settings::for_display(&gtk::prelude::WidgetExt::display(&win));
            let prev_anim = settings.is_gtk_enable_animations();
            settings.set_gtk_enable_animations(false);
            let song_row = imp.library_songs_list.row_at_index(1).unwrap();
            song_row.add_css_class("is-hovered");
            imp.library_songs_scroll.allocate(900, 760, -1, None);
            drain();
            let song_grid = track_row_grid(&song_row);
            let song_grid_b = song_grid
                .compute_bounds(&*imp.library_songs_scroll)
                .unwrap();
            let song_lead_b = song_grid
                .child_at(1, 0)
                .unwrap()
                .compute_bounds(&*imp.library_songs_scroll)
                .unwrap();
            let pad_top = song_lead_b.y() - song_grid_b.y();
            let pad_bottom =
                (song_grid_b.y() + song_grid_b.height()) - (song_lead_b.y() + song_lead_b.height());
            let pad_left = song_lead_b.x() - song_grid_b.x();
            assert!(
                (pad_top - 6.0).abs() <= 0.5
                    && (pad_bottom - 6.0).abs() <= 0.5
                    && (pad_left - 6.0).abs() <= 0.5,
                "track row padding must be 6px on top/bottom/left, got top={pad_top} bottom={pad_bottom} left={pad_left}"
            );
            // Snapshot the current allocation directly. WidgetPaintable can still
            // hold an empty frame immediately after a tab switch.
            let snap = gtk::Snapshot::new();
            imp.library_songs_list.snapshot_child(&song_row, &snap);
            let mut clip_radii: Vec<(f32, f32, f32)> = Vec::new();
            fn collect_rounded_clips(node: &gtk::gsk::RenderNode, out: &mut Vec<(f32, f32, f32)>) {
                if let Some(rc) = node.downcast_ref::<gtk::gsk::RoundedClipNode>() {
                    let rr = rc.clip();
                    let b = rr.bounds();
                    let r = rr.corner()[0].width();
                    out.push((b.width(), b.height(), r));
                    collect_rounded_clips(&rc.child(), out);
                } else if let Some(cn) = node.downcast_ref::<gtk::gsk::ContainerNode>() {
                    for i in 0..cn.n_children() {
                        collect_rounded_clips(&cn.child(i), out);
                    }
                } else if let Some(tn) = node.downcast_ref::<gtk::gsk::TransformNode>() {
                    collect_rounded_clips(&tn.child(), out);
                } else if let Some(cl) = node.downcast_ref::<gtk::gsk::ClipNode>() {
                    collect_rounded_clips(&cl.child(), out);
                } else if let Some(op) = node.downcast_ref::<gtk::gsk::OpacityNode>() {
                    collect_rounded_clips(&op.child(), out);
                } else if let Some(dbg) = node.downcast_ref::<gtk::gsk::DebugNode>() {
                    collect_rounded_clips(&dbg.child(), out);
                }
            }
            if let Some(root) = snap.to_node() {
                collect_rounded_clips(&root, &mut clip_radii);
            }
            let outer_ok = clip_radii.iter().any(|(w, h, r)| {
                *w > 200.0 && (*h - 48.0).abs() <= 2.0 && (*r - 12.0).abs() <= 0.2
            });
            let inner_ok = clip_radii.iter().any(|(w, h, r)| {
                (*w - 36.0).abs() <= 1.0 && (*h - 36.0).abs() <= 1.0 && (*r - 6.0).abs() <= 0.2
            });
            song_row.remove_css_class("is-hovered");
            settings.set_gtk_enable_animations(prev_anim);
            assert!(
                outer_ok && inner_ok,
                "track row GSK render nodes must have exact R_outer=12px and R_inner=6px, got {clip_radii:?}"
            );
        }
        // Draining the main context above can apply a compositor resize.
        imp.split_view.set_collapsed(false);
        win.sync_content_header();
        imp.content_stack.allocate(900, 760, -1, None);
        let songs_heading_b = imp
            .library_heading_label
            .compute_bounds(&*imp.content_stack)
            .unwrap();
        assert!(
            (songs_heading_b.x() - TRACK_TABLE_CONTENT_MARGIN as f32).abs() <= 0.5
                && (songs_heading_b.y() - TRACK_TABLE_CONTENT_MARGIN as f32).abs() <= 1.0,
            "top-level Songs heading must sit at equal (36, 36) insets, got {songs_heading_b:?}"
        );
        let songs_cover_x = track_row_grid(&imp.library_songs_list.row_at_index(1).unwrap())
            .child_at(1, 0)
            .unwrap()
            .compute_bounds(&*imp.content_stack)
            .unwrap()
            .x();
        assert!(
            (songs_heading_b.x() - songs_cover_x).abs() <= 0.5,
            "Songs heading x ({}) must strictly align with track cover x ({songs_cover_x})",
            songs_heading_b.x()
        );
        // Verify ALL top-level page headers (Home / New / Radio / Library) share spacing=12,
        // align title & summary on text baseline, and use a unified 20px title-to-content gap.
        for summary in [
            &*imp.home_status_label,
            &*imp.new_status_label,
            &*imp.radio_status_label,
            &*imp.library_summary_label,
        ] {
            let header_box = summary
                .parent()
                .and_downcast::<gtk::Box>()
                .expect("header horizontal box");
            assert_eq!(header_box.spacing(), 12);
            let title = summary
                .prev_sibling()
                .and_downcast::<gtk::Label>()
                .expect("page title label before summary");
            assert_eq!(
                title.valign(),
                gtk::Align::BaselineFill,
                "top-level page title `{}` must use BaselineFill",
                title.label()
            );
            assert_eq!(
                summary.valign(),
                gtk::Align::BaselineFill,
                "top-level page summary `{}` must use BaselineFill",
                summary.label()
            );
        }
        assert_eq!(imp.library_stack.margin_top(), 20);
        // Verify full-row Albums grid (12 items) and partial-row Made For You grid (5 items)
        // place columns 0..5 at identical X coordinates and card widths (zero jump across pages).
        {
            let mk_card = |idx: usize, kind: SearchResultKind, title: &str| SearchResultItem {
                id: format!("grid-{idx}"),
                kind,
                title: title.to_string(),
                subtitle: "Subtitle".to_string(),
                artwork_url: None,
                audio_traits: Vec::new(),
                duration_ms: None,
                preview_only: false,
                track_row: None,
            };
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::Albums,
                signed_in: true,
                items: (0..12)
                    .map(|i| {
                        mk_card(
                            i,
                            SearchResultKind::Album,
                            "超长专辑标题 Deluxe Super Expanded Edition (Remastered)",
                        )
                    })
                    .collect(),
                total: Some(12),
                ..Default::default()
            });
            win.set_library(&LibraryViewModel {
                tab: LibraryTab::MadeForYou,
                signed_in: true,
                items: (0..5)
                    .map(|i| mk_card(i, SearchResultKind::Playlist, "精选"))
                    .collect(),
                total: Some(5),
                ..Default::default()
            });
            let alb_grid = &*imp.library_albums_grid;
            let mfy_grid = &*imp.library_made_for_you_grid;
            assert_eq!(alb_grid.column_spacing(), 12);
            assert_eq!(mfy_grid.column_spacing(), 12);
            let grid_w = 1167;
            let (_, ah, _, _) = alb_grid.measure(gtk::Orientation::Vertical, grid_w);
            alb_grid.allocate(grid_w, ah, -1, None);
            let (_, mh, _, _) = mfy_grid.measure(gtk::Orientation::Vertical, grid_w);
            mfy_grid.allocate(grid_w, mh, -1, None);
            for col in 0..5u32 {
                let a_card = alb_grid
                    .observe_children()
                    .item(col)
                    .and_downcast::<gtk::Widget>()
                    .unwrap()
                    .compute_bounds(alb_grid)
                    .unwrap();
                let m_card = mfy_grid
                    .observe_children()
                    .item(col)
                    .and_downcast::<gtk::Widget>()
                    .unwrap()
                    .compute_bounds(mfy_grid)
                    .unwrap();
                assert!(
                    (a_card.x() - m_card.x()).abs() <= 0.1
                        && (a_card.width() - m_card.width()).abs() <= 0.1,
                    "col {col} mismatch between full-row Albums ({a_card:?}) and 5-item Made For You ({m_card:?})"
                );
            }
        }
        // Switch to New page and verify its top-level heading sits at the exact same (36, 36) origin.
        win.set_new_data(&NewPageViewModel {
            top_songs: vec![mk_track(0)],
            ..Default::default()
        });
        win.navigate_to(SidebarPage::New);
        imp.content_stack.allocate(900, 760, -1, None);
        let new_heading_b = imp
            .new_status_label
            .prev_sibling()
            .unwrap()
            .compute_bounds(&*imp.content_stack)
            .unwrap();
        assert!(
            (new_heading_b.x() - songs_heading_b.x()).abs() <= 0.5
                && (new_heading_b.y() - songs_heading_b.y()).abs() <= 1.0,
            "New heading ({new_heading_b:?}) must match Songs heading ({songs_heading_b:?}) with zero jump"
        );

        // Boxed lists use the same outer gutter, keeping their row padding inside.
        let assert_list_gutters = |list: &gtk::ListBox| {
            for width in [500, 1024] {
                imp.content_stack.allocate(width, 760, -1, None);
                let rect = list.compute_bounds(&*imp.content_stack).unwrap();
                assert_eq!(rect.x(), TRACK_TABLE_CONTENT_MARGIN as f32);
                assert_eq!(width as f32 - rect.x() - rect.width(), rect.x());
            }
        };
        assert_list_gutters(&imp.new_top_songs_list);
        win.present_browse_drilldown(&BrowseDrilldownViewModel {
            title: "Charts".into(),
            songs: vec![mk_track(0)],
            ..Default::default()
        });
        assert_list_gutters(&imp.browse_drilldown_songs_list);

        // Verify bottom quality popover temporary switcher works without mutating Settings global priority.
        while win.action_receiver().try_recv().is_ok() {}
        win.set_audio_quality_priority(am_core::AudioQualityPriority::HiResLossless);
        win.set_track_quality_state(Some(&crate::TrackQualityState {
            track_id: "track-q".to_string(),
            stream_description: "ALAC 24-bit / 192 kHz".to_string(),
            switching: false,
            options: vec![
                crate::TrackQualityOption {
                    tier: am_core::AudioQualityPriority::DolbyAtmos,
                    available: true,
                    active: false,
                    detail: Some("E-AC-3 JOC".to_string()),
                },
                crate::TrackQualityOption {
                    tier: am_core::AudioQualityPriority::HiResLossless,
                    available: true,
                    active: true,
                    detail: Some("24-bit / 192 kHz".to_string()),
                },
                crate::TrackQualityOption {
                    tier: am_core::AudioQualityPriority::Lossless48k,
                    available: true,
                    active: false,
                    detail: Some("24-bit / 48 kHz".to_string()),
                },
                crate::TrackQualityOption {
                    tier: am_core::AudioQualityPriority::HighQualityAac,
                    available: false,
                    active: false,
                    detail: None,
                },
            ],
        }));
        assert!(imp.player_bar.quality_switcher_section().get_visible());
        let first_opt = imp
            .player_bar
            .quality_options_box()
            .first_child()
            .and_downcast::<gtk::Button>()
            .unwrap();
        let fourth_opt = imp
            .player_bar
            .quality_options_box()
            .last_child()
            .and_downcast::<gtk::Button>()
            .unwrap();
        assert!(first_opt.is_sensitive());
        assert!(!fourth_opt.is_sensitive());
        first_opt.emit_clicked();
        assert_eq!(
            win.action_receiver().try_recv().ok(),
            Some(UiAction::SwitchCurrentTrackQuality(
                am_core::AudioQualityPriority::DolbyAtmos
            ))
        );
        // Global Settings quality priority must remain untouched (Hi-Res Lossless = index 1)
        assert_eq!(
            imp.settings_page.imp().audio_quality_row.selected(),
            am_core::AudioQualityPriority::HiResLossless.to_index()
        );

        // Verify Settings Atmos output mode & symmetric always-visible Reset buttons.
        win.set_atmos_renderer_hint(true);
        win.set_atmos_output_config(am_core::AtmosOutputMode::Binaural, None, None);
        let s_imp = imp.settings_page.imp();
        assert!(s_imp.custom_hrtf_row.get_visible());
        assert!(!s_imp.custom_speaker_layout_row.get_visible());
        assert!(s_imp.reset_hrtf_btn.get_visible());
        assert!(!s_imp.reset_hrtf_btn.is_sensitive());

        win.set_atmos_output_config(
            am_core::AtmosOutputMode::Binaural,
            Some("my_ku100.sofa"),
            None,
        );
        assert!(s_imp.reset_hrtf_btn.is_sensitive());
        assert!(
            s_imp
                .custom_hrtf_row
                .subtitle()
                .unwrap_or_default()
                .contains("my_ku100.sofa")
        );

        win.set_atmos_output_config(
            am_core::AtmosOutputMode::Speakers7_1_4,
            Some("my_ku100.sofa"),
            None,
        );
        assert!(!s_imp.custom_hrtf_row.get_visible());
        assert!(s_imp.custom_speaker_layout_row.get_visible());
        assert!(s_imp.reset_speaker_layout_btn.get_visible());
        assert!(!s_imp.reset_speaker_layout_btn.is_sensitive());

        win.set_atmos_output_config(
            am_core::AtmosOutputMode::Speakers7_1_4,
            None,
            Some("living_room.yaml"),
        );
        assert!(s_imp.reset_speaker_layout_btn.is_sensitive());
        assert!(
            s_imp
                .custom_speaker_layout_row
                .subtitle()
                .unwrap_or_default()
                .contains("living_room.yaml")
        );

        assert!(max_toast_min <= 520, "max_toast_min={max_toast_min}");
        am_core::set_active_language(am_core::AppLanguage::En);
        win.close();
    });
}

#[test]
fn hero_alpha_mask_context_menu_density_and_lyrics_library_toggle() {
    crate::run_gtk_test(|| {
        struct ResetLangOnDrop;
        impl Drop for ResetLangOnDrop {
            fn drop(&mut self) {
                am_core::set_active_language(am_core::AppLanguage::En);
            }
        }
        let _lang_guard = ResetLangOnDrop;
        crate::load_base_stylesheet();
        am_core::set_active_language(am_core::AppLanguage::En);
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperHeroMenuLyricsTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let ctx = glib::MainContext::default();
        let drain = || {
            while ctx.pending() {
                ctx.iteration(false);
            }
        };
        win.set_default_size(1200, 760);
        win.present();
        drain();

        // 1. Artist Hero alpha-masked single-pass fade renders the real colored artwork on top
        // and eliminates 1px Porter-Duff gray frame at 1.5x odd dimensions.
        if let Some(renderer) = win.renderer() {
            // Vivid red RGBA [220, 40, 60, 255] -> clearly distinguishable from white mask [255, 255, 255]!
            let mut red_pixels = Vec::with_capacity(64 * 64 * 4);
            for _ in 0..(64 * 64) {
                red_pixels.extend_from_slice(&[220, 40, 60, 255]);
            }
            let tex_bytes = glib::Bytes::from_owned(red_pixels);
            let tex =
                gdk::MemoryTexture::new(64, 64, gdk::MemoryFormat::R8g8b8a8, &tex_bytes, 64 * 4);
            let test_frame = crate::HesperArtworkFrame::new();
            test_frame.add_css_class("hesper-artist-artwork");
            test_frame.set_responsive_dimensions(32, 32, 300, 300, None);
            test_frame.set_vertical_focal_point(0.21);
            let scrim = gdk::RGBA::new(0.10, 0.08, 0.16, 1.0);
            test_frame.set_bottom_scrim_color(Some(scrim));
            test_frame.set_texture(Some(tex.upcast_ref()));
            test_frame.set_hexpand(true);
            test_frame.set_halign(gtk::Align::Fill);
            test_frame.set_valign(gtk::Align::Fill);
            test_frame.set_vexpand(true);
            let host = gtk::Window::new();
            host.add_css_class("hesper-window");
            host.add_css_class("hesper-dark");
            host.set_child(Some(&test_frame));
            host.set_default_size(517, 497);
            host.present();
            // Snapshot the exact allocation directly. A WidgetPaintable can
            // still hold an empty or differently sized compositor frame.
            test_frame.allocate(517, 497, -1, None);
            assert_eq!((test_frame.width(), test_frame.height()), (517, 497));
            let snap_odd = gtk::Snapshot::new();
            snap_odd.scale(1.5, 1.5);
            snap_odd.append_color(&scrim, &gtk::graphene::Rect::new(0.0, 0.0, 560.0, 540.0));
            snap_odd.translate(&gtk::graphene::Point::new(20.0, 0.0));
            host.snapshot_child(&test_frame, &snap_odd);
            if let Some(odd_root) = snap_odd.to_node() {
                let rendered = renderer.render_texture(
                    &odd_root,
                    Some(&gtk::graphene::Rect::new(0.0, 0.0, 840.0, 810.0)),
                );
                let rw = rendered.width() as usize;
                let rh = rendered.height() as usize;
                let mut buf = vec![0u8; rw * rh * 4];
                rendered.download(&mut buf, rw * 4);
                let px = |x: usize, y: usize| -> [u8; 4] {
                    let i = (y * rw + x) * 4;
                    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
                };
                let bg = px(5, 745);
                let top_hero = px(300, 120);
                let mid_fade = px(300, 520);
                // MemoryTexture downloaded as B8G8R8A8_PREMULTIPLIED: vivid red has R(idx 2) >> G(idx 1) and R >> B(idx 0).
                assert!(
                    top_hero[2] >= 180 && top_hero[1] <= 80 && top_hero[0] <= 90,
                    "upper Hero must render the vivid red artwork pixels (not white mask!), got BGRA {top_hero:?}"
                );
                assert!(
                    mid_fade[2] > bg[2] && mid_fade[2] < top_hero[2],
                    "lower-middle Hero must smoothly fade red artwork into page background, got mid={mid_fade:?} top={top_hero:?} bg={bg:?}"
                );
                for y in 744..=747 {
                    for x in [29, 30, 31, 300, 804, 805, 806] {
                        assert_eq!(
                            px(x, y),
                            bg,
                            "odd 517x497 Hero @1.5x must have zero 1px gray conflation line at ({x},{y})"
                        );
                    }
                }
            }
            host.close();
        }

        // 2. Context menu omits separators, narrows to ~184-192px, and balances 4-side padding.
        win.set_language(am_core::AppLanguage::ZhCn);
        win.set_pinned_playlists(&["p.compact".into()]);
        win.open_entity_context_menu_at(
            gdk::Rectangle::new(40, 40, 1, 1),
            EntityContextTarget::Playlist {
                id: "p.compact".into(),
                title: "Compact Playlist".into(),
                is_library_playlist: true,
                is_favorite_songs: false,
                show_open_playlist: true,
            },
        );
        drain();
        let pop = win.entity_context_menu_popover().unwrap();
        let pop_contents = pop.first_child().unwrap();
        let (_, cw_nat, _, _) = pop_contents.measure(gtk::Orientation::Horizontal, -1);
        let (_, ch_nat, _, _) = pop_contents.measure(gtk::Orientation::Vertical, cw_nat);
        assert!(
            (184..=192).contains(&cw_nat),
            "zh-CN context menu popover width should sit cleanly in 184-192px without truncation, got {cw_nat}px"
        );
        assert!(
            ch_nat <= 340,
            "context menu popover height should stay compact <= 340px, got {ch_nat}px"
        );
        let stack = context_menu::popover_stack(&pop);
        let actions = stack.visible_child().unwrap();
        let mut item_count = 0usize;
        let mut sep_count = 0usize;
        let mut c = actions.first_child();
        while let Some(child) = c {
            if child.is::<gtk::Separator>() {
                sep_count += 1;
            } else {
                let (_, nw, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
                let (_, nh, _, _) = child.measure(gtk::Orientation::Vertical, nw);
                assert!(
                    nh <= 30,
                    "each zh-CN context menu row must stay compact <= 30px, got {nh}px"
                );
                item_count += 1;
            }
            c = child.next_sibling();
        }
        assert_eq!(item_count, 6);
        assert_eq!(sep_count, 0);
        pop.popdown();
        win.set_language(am_core::AppLanguage::En);

        // 3. Fullscreen lyrics `⋮` menu dynamically toggles Add to Library <-> Remove from Library.
        let rx = win.action_receiver();
        while rx.try_recv().is_ok() {}
        win.set_track_menu_capabilities(TrackMenuCapabilities::all());
        win.set_active_track_id(Some("999001"));
        assert_eq!(imp.lyrics_page.track_library_id(), None);
        let lib_btn = imp
            .lyrics_page
            .track_menu_item_button(crate::TrackMenuAction::AddToLibrary);
        lib_btn.emit_clicked();
        assert_eq!(
            rx.try_recv(),
            Ok(UiAction::AddTrackToLibrary {
                track_id: "999001".into()
            })
        );

        win.set_track_row_library_id("999001", Some("i.lib999"));
        assert_eq!(
            imp.lyrics_page.track_library_id().as_deref(),
            Some("i.lib999")
        );
        lib_btn.emit_clicked();
        assert_eq!(
            rx.try_recv(),
            Ok(UiAction::RemoveTrackFromLibrary {
                track_id: "999001".into(),
                library_id: "i.lib999".into(),
            })
        );

        // Switching to a library track `i.` defaults to Remove from Library immediately.
        win.set_active_track_id(Some("i.direct123"));
        assert_eq!(
            imp.lyrics_page.track_library_id().as_deref(),
            Some("i.direct123")
        );
        win.set_language(am_core::AppLanguage::ZhCn);
        assert_eq!(
            imp.lyrics_page.imp().menu_add_to_library_label.label(),
            "从资料库中删除"
        );
        win.set_track_row_library_id("i.direct123", None);
        assert_eq!(
            imp.lyrics_page.imp().menu_add_to_library_label.label(),
            "添加到资料库"
        );

        win.close();
    });
}

#[test]
fn content_header_buttons_keep_8px_spacing_across_states() {
    fn collect_visible_buttons(
        root: &gtk::Widget,
        rel_to: &gtk::Widget,
        out: &mut Vec<gtk::graphene::Rect>,
    ) {
        if !root.is_visible() {
            return;
        }
        if root.is::<gtk::Button>() {
            if let Some(b) = root.compute_bounds(rel_to)
                && b.width() > 0.0
                && b.height() > 0.0
            {
                out.push(b);
            }
            return;
        }
        let mut child = root.first_child();
        while let Some(c) = child {
            collect_visible_buttons(&c, rel_to, out);
            child = c.next_sibling();
        }
    }

    fn assert_side_gaps(
        header: &adw::HeaderBar,
        side_bounds: &mut [gtk::graphene::Rect],
        label: &str,
    ) {
        side_bounds.sort_by(|a, b| a.x().total_cmp(&b.x()));
        for pair in side_bounds.windows(2) {
            let gap = pair[1].x() - (pair[0].x() + pair[0].width());
            assert!(
                (gap - 8.0).abs() <= 0.5,
                "{label}: expected 8px horizontal gap between adjacent header buttons, got {gap}px ({pair:?}) in {header:?}"
            );
        }
    }

    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperHeaderSpacingTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let ctx = glib::MainContext::default();
        let drain = || {
            while ctx.pending() {
                ctx.iteration(false);
            }
        };
        win.set_default_size(1100, 720);
        win.present();
        let header = &*imp.content_header;
        let assert_start_button = |button: &gtk::Button, left: f32| {
            let bounds = button.compute_bounds(&*imp.content_header_overlay).unwrap();
            assert!(
                (bounds.x() - left).abs() <= 0.5
                    && (bounds.y() - 8.0).abs() <= 0.5
                    && (bounds.width() - 32.0).abs() <= 0.5
                    && (bounds.height() - 32.0).abs() <= 0.5,
                "expected 32×32 header button at ({left}, 8) within content, got {bounds:?}"
            );
        };
        header.set_decoration_layout(Some(":close"));
        for _ in 0..100 {
            drain();
            let mut btns = Vec::new();
            collect_visible_buttons(header.upcast_ref(), header.upcast_ref(), &mut btns);
            if !btns.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Songs,
            signed_in: true,
            items: Vec::new(),
            total: None,
            has_more: false,
            page_failed: false,
            status_message: String::new(),
        });
        let layout_win = |min_start_btns: usize, min_end_btns: usize| {
            for _ in 0..100 {
                drain();
                let header_w = header.width() as f32;
                let mut btns = Vec::new();
                collect_visible_buttons(header.upcast_ref(), header.upcast_ref(), &mut btns);
                let start_count = btns.iter().filter(|b| b.x() < header_w * 0.5).count();
                let end_count = btns.iter().filter(|b| b.x() >= header_w * 0.5).count();
                if header_w > 0.0 && start_count >= min_start_btns && end_count >= min_end_btns {
                    return btns;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let mut btns = Vec::new();
            collect_visible_buttons(header.upcast_ref(), header.upcast_ref(), &mut btns);
            btns
        };

        for deco in [":close", ":minimize,maximize,close"] {
            let expected_wc = if deco == ":close" { 1 } else { 3 };
            header.set_decoration_layout(Some(deco));

            // 1. Search: only window controls (`[×]` or `[−][□][×]`)
            imp.split_view.set_collapsed(false);
            win.navigate_to(SidebarPage::Search);
            let btns = layout_win(0, expected_wc);
            let header_w = header.width() as f32;
            let mut end_btns: Vec<_> = btns
                .iter()
                .copied()
                .filter(|b| b.x() >= header_w * 0.5)
                .collect();
            assert_eq!(end_btns.len(), expected_wc, "search ({deco}): {end_btns:?}");
            assert_side_gaps(header, &mut end_btns, &format!("search ({deco})"));

            // 2. LibrarySongs: `[↻]` + window controls
            win.navigate_to(SidebarPage::LibrarySongs);
            assert!(
                imp.content_refresh_btn.get_visible(),
                "content_refresh_btn must be visible on LibrarySongs"
            );
            let btns = layout_win(0, 1 + expected_wc);
            let header_w = header.width() as f32;
            let mut end_btns: Vec<_> = btns
                .iter()
                .copied()
                .filter(|b| b.x() >= header_w * 0.5)
                .collect();
            assert_eq!(
                end_btns.len(),
                1 + expected_wc,
                "library ({deco}): {end_btns:?}"
            );
            assert_side_gaps(header, &mut end_btns, &format!("library ({deco})"));

            // 3. Artist detail: `[⋮]` + window controls
            win.present_artist_detail(&ArtistDetailViewModel {
                id: "ar.1".into(),
                catalog_id: None,
                name: "Artist".into(),
                genre: "Pop".into(),
                artwork_url: None,
                motion_artwork_url: None,
                logo_url: None,
                avatar_only: false,
                artwork_focal_y_permille: None,
                motion_focal_y_permille: None,
                biography: None,
                latest_release: None,
                top_songs: Vec::new(),
                catalog_albums: Vec::new(),
                singles: Vec::new(),
                appears_on: Vec::new(),
            });
            assert!(imp.artist_more_btn.get_visible());
            let btns = layout_win(1, 1 + expected_wc);
            assert_start_button(&imp.content_back_button, 8.0);
            let header_w = header.width() as f32;
            let mut end_btns: Vec<_> = btns
                .iter()
                .copied()
                .filter(|b| b.x() >= header_w * 0.5)
                .collect();
            assert_eq!(
                end_btns.len(),
                1 + expected_wc,
                "artist ({deco}): {end_btns:?}"
            );
            assert_side_gaps(header, &mut end_btns, &format!("artist ({deco})"));

            // 4. Narrow collapsed state with `[☰]` and `[<]` on start side
            imp.split_view.set_collapsed(true);
            let btns = layout_win(2, 1 + expected_wc);
            assert!(imp.content_menu_button.get_visible());
            assert!(imp.content_back_button.get_visible());
            assert_start_button(&imp.content_menu_button, 8.0);
            assert_start_button(&imp.content_back_button, 48.0);
            let header_w = header.width() as f32;
            let mut start_btns: Vec<_> = btns
                .iter()
                .copied()
                .filter(|b| b.x() < header_w * 0.5)
                .collect();
            let mut end_btns: Vec<_> = btns
                .iter()
                .copied()
                .filter(|b| b.x() >= header_w * 0.5)
                .collect();
            assert_eq!(start_btns.len(), 2, "narrow start ({deco}): {start_btns:?}");
            assert_eq!(
                end_btns.len(),
                1 + expected_wc,
                "narrow end ({deco}): {end_btns:?}"
            );
            assert_side_gaps(header, &mut start_btns, &format!("narrow start ({deco})"));
            assert_side_gaps(header, &mut end_btns, &format!("narrow end ({deco})"));
            imp.split_view.set_collapsed(false);
        }

        win.close();
    });
}

#[test]
fn drawer_repeat_and_autoplay_round_trip_in_both_languages() {
    use am_core::{AppLanguage, ResolvedLanguage};

    let labels = [
        (RepeatMode::All, "All", "列表循环"),
        (RepeatMode::One, "One", "单曲循环"),
        (RepeatMode::Off, "Repeat", "循环"),
    ];
    for (repeat, en, zh) in labels {
        assert_eq!(drawer_repeat_label(repeat, ResolvedLanguage::En), en);
        assert_eq!(drawer_repeat_label(repeat, ResolvedLanguage::ZhCn), zh);
    }
    crate::run_gtk_test(move || {
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperDrawerControlsTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let rx = win.action_receiver();
        let mut controls = PlaybackControlState::default();
        win.set_language(AppLanguage::ZhCn);
        win.set_playback_controls(controls);
        while rx.try_recv().is_ok() {}
        for (enabled, tooltip) in [(true, "∞ 自动播放：开"), (false, "∞ 自动播放：关")]
        {
            imp.drawer_autoplay_btn.emit_clicked();
            assert_eq!(rx.try_recv(), Ok(UiAction::SetAutoplay(enabled)));
            controls.autoplay = enabled;
            win.set_playback_controls(controls);
            assert_eq!(imp.drawer_repeat_label.label(), "循环");
            assert_eq!(
                imp.drawer_autoplay_btn.tooltip_text().as_deref(),
                Some(tooltip)
            );
            for (repeat, en, zh) in labels {
                imp.drawer_repeat_btn.emit_clicked();
                assert_eq!(rx.try_recv(), Ok(UiAction::CycleRepeatMode));
                assert_eq!(controls.cycle_repeat(), repeat);
                win.set_playback_controls(controls);
                assert_eq!(imp.drawer_repeat_label.label(), zh);
                assert_eq!(imp.drawer_autoplay_btn.is_active(), enabled);
                assert_eq!(
                    imp.drawer_repeat_btn.has_css_class("hesper-mode-active"),
                    repeat != RepeatMode::Off
                );
                win.set_language(AppLanguage::En);
                assert_eq!(imp.drawer_repeat_label.label(), en);
                win.set_language(AppLanguage::ZhCn);
                assert_eq!(imp.drawer_repeat_label.label(), zh);
                assert!(rx.is_empty());
            }
        }
        win.set_language(AppLanguage::En);
        win.close();
    });
}

#[test]
fn drawer_rows_match_layout_alignment_divider_and_double_click_playback() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperDrawerPolishTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let ctx = glib::MainContext::default();
        let drain = || {
            while ctx.pending() {
                ctx.iteration(false);
            }
        };
        let rx = win.action_receiver();
        while rx.try_recv().is_ok() {}

        assert!(!imp.drawer_up_next_list.activates_on_single_click());
        assert!(!imp.drawer_history_list.activates_on_single_click());

        let make_track =
            |id: &str, title: &str, queue_index: usize, is_current: bool, is_autoplay: bool| {
                TrackListItem {
                    track_id: id.to_string(),
                    title: title.to_string(),
                    artist: "Artist Name".to_string(),
                    album: "Album Name".to_string(),
                    duration_ms: 204_000,
                    codec: "ALAC".to_string(),
                    sample_rate_hz: 44_100,
                    bit_depth: 16,
                    is_playing: is_current,
                    is_current,
                    artwork_url: None,
                    queue_index,
                    is_autoplay,
                    row_metadata: TrackRowMetadata::default(),
                }
            };

        let q_cur = TrackListItem {
            title: "中文标题测试 (Live)".to_string(),
            artist: "测试艺人名称".to_string(),
            row_metadata: TrackRowMetadata {
                explicit: true,
                ..Default::default()
            },
            ..make_track("q0", "Current Song", 0, true, false)
        };
        let q_ap = make_track("q1", "Autoplay Song", 1, false, true);
        let h_item = TrackListItem {
            title: "历史中文曲目测试".to_string(),
            artist: "历史艺人".to_string(),
            row_metadata: TrackRowMetadata {
                explicit: true,
                ..Default::default()
            },
            ..make_track("h0", "History Song", 0, false, false)
        };

        win.set_queue(&[q_cur.clone(), q_ap.clone()], Some("来自 Favorites"));
        win.set_history(std::slice::from_ref(&h_item));
        win.set_queue_drawer_open(true);
        win.present();
        let drawer_box = imp.queue_drawer_split.sidebar().expect("drawer sidebar");
        let drawer_meta_box = imp.drawer_source_label.parent().expect("drawer meta box");
        let modes_box = imp.drawer_shuffle_btn.parent().expect("drawer modes box");
        assert!(imp.drawer_close_btn.has_css_class("hesper-drawer-close"));
        for _ in 0..40 {
            drain();
            if drawer_box.is_mapped() || drawer_box.width() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let layout_drawer = || {
            drain();
            let _ = drawer_box.measure(gtk::Orientation::Horizontal, -1);
            let _ = drawer_box.measure(gtk::Orientation::Vertical, 360);
            drawer_box.allocate(360, 600, -1, None);
        };
        layout_drawer();

        let row_parts = |row: &gtk::ListBoxRow| {
            let outer = row.child().and_downcast::<gtk::Box>().expect("outer box");
            let thumb = outer
                .first_child()
                .and_downcast::<HesperArtworkFrame>()
                .expect("direct artwork frame without star lead");
            let meta_box = thumb
                .next_sibling()
                .and_downcast::<gtk::Box>()
                .expect("meta box");
            let trail_stack = meta_box
                .next_sibling()
                .and_downcast::<gtk::Stack>()
                .expect("trail stack");
            let dur_label = trail_stack
                .child_by_name("duration")
                .and_downcast::<gtk::Label>()
                .expect("duration label");
            (outer, thumb, meta_box, trail_stack, dur_label)
        };

        // 1. Up Next layout metrics (no star lead, concentric 6px inset on left/top/bottom, consistent title font)
        let q_row0 = imp.drawer_up_next_list.row_at_index(0).unwrap();
        let q_div_after = imp.drawer_up_next_list.row_at_index(1).unwrap();
        let q_row2 = imp.drawer_up_next_list.row_at_index(2).unwrap();
        let (q_outer, q_thumb, q_meta, q_stack, q_dur) = row_parts(&q_row0);
        let (q_outer2, q_thumb2, _, _, q_dur2) = row_parts(&q_row2);
        let q_title_lbl = q_meta
            .first_child()
            .unwrap()
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        let q_title_lbl2 = q_row2
            .child()
            .unwrap()
            .first_child()
            .unwrap()
            .next_sibling()
            .unwrap()
            .first_child()
            .unwrap()
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        assert!(q_title_lbl.has_css_class("heading"));
        assert!(q_title_lbl2.has_css_class("heading"));
        assert!(!q_title_lbl.has_css_class("caption-heading"));

        let drawer_ref = &drawer_box;
        let clear_b = imp.drawer_clear_btn.compute_bounds(drawer_ref).unwrap();
        let close_b = imp.drawer_close_btn.compute_bounds(drawer_ref).unwrap();
        assert_eq!(close_b.width(), clear_b.width());
        assert_eq!(close_b.height(), clear_b.height());
        let modes_b = modes_box.compute_bounds(drawer_ref).unwrap();
        let q_outer_b = q_outer.compute_bounds(drawer_ref).unwrap();
        let q_thumb_b = q_thumb.compute_bounds(drawer_ref).unwrap();
        let q_meta_b = q_meta.compute_bounds(drawer_ref).unwrap();
        for row in [&q_row0, &q_row2] {
            let (_, thumb, meta, _, _) = row_parts(row);
            let cover = thumb.compute_bounds(row).unwrap();
            let top = meta
                .first_child()
                .unwrap()
                .first_child()
                .unwrap()
                .compute_bounds(row)
                .unwrap();
            let bottom = meta.last_child().unwrap().compute_bounds(row).unwrap();
            let gap = top.x() - cover.x() - cover.width();
            let line_gap = bottom.y() - top.y() - top.height();
            let upper = top.y();
            let lower = row.height() as f32 - bottom.y() - bottom.height();
            eprintln!("drawer gap={gap} top={upper} bottom={lower} lines={line_gap}");
            assert_eq!((cover.width(), cover.height()), (44.0, 44.0));
            assert_eq!((gap, line_gap), (12.0, 2.0));
            assert!((upper - lower).abs() <= 1.0);
        }
        let q_dur_b = q_dur.compute_bounds(drawer_ref).unwrap();
        let q_outer2_b = q_outer2.compute_bounds(drawer_ref).unwrap();
        let q_thumb2_b = q_thumb2.compute_bounds(drawer_ref).unwrap();
        let q_dur2_b = q_dur2.compute_bounds(drawer_ref).unwrap();
        assert!(
            q_meta_b.height() <= 44.5,
            "CJK + explicit drawer meta_box height ({}) must stay <= 44px so it never stretches the 44x44 cover row",
            q_meta_b.height()
        );
        for (label, outer_b, thumb_b) in [
            ("queue current CJK", q_outer_b, q_thumb_b),
            ("queue autoplay", q_outer2_b, q_thumb2_b),
        ] {
            let left_inset = thumb_b.x() - outer_b.x();
            let top_inset = thumb_b.y() - outer_b.y();
            let bot_inset = (outer_b.y() + outer_b.height()) - (thumb_b.y() + thumb_b.height());
            assert!(
                (left_inset - 6.0).abs() <= 0.5
                    && (top_inset - 6.0).abs() <= 0.5
                    && (bot_inset - 6.0).abs() <= 0.5,
                "{label}: expected concentric 6px insets (left={left_inset}, top={top_inset}, bottom={bot_inset})"
            );
        }
        assert!(((q_dur_b.x() + q_dur_b.width()) - (q_dur2_b.x() + q_dur2_b.width())).abs() <= 0.5);

        // Unified vertical rhythm, mode pill spacing/height, & strict left alignment
        let header_box = modes_box.prev_sibling().expect("drawer header box");
        let header_b = header_box.compute_bounds(drawer_ref).unwrap();
        let segments_box = header_box.first_child().unwrap();
        let segments_b = segments_box.compute_bounds(drawer_ref).unwrap();
        let up_next_tab_b = imp.drawer_tab_up_next.compute_bounds(drawer_ref).unwrap();
        let history_tab_b = imp.drawer_tab_history.compute_bounds(drawer_ref).unwrap();
        let shuffle_b = imp.drawer_shuffle_btn.compute_bounds(drawer_ref).unwrap();
        let repeat_b = imp.drawer_repeat_btn.compute_bounds(drawer_ref).unwrap();
        let autoplay_b = imp.drawer_autoplay_btn.compute_bounds(drawer_ref).unwrap();
        let meta_b = drawer_meta_box.compute_bounds(drawer_ref).unwrap();
        let div_child_box = q_div_after
            .child()
            .and_downcast::<gtk::Box>()
            .expect("autoplay divider inner box");
        let div_child_b = div_child_box.compute_bounds(drawer_ref).unwrap();
        let div_icon = div_child_box.first_child().expect("autoplay icon");
        let label_slot = div_icon.next_sibling().expect("autoplay label slot");
        let div_label = label_slot
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        let div_line = label_slot.next_sibling().expect("autoplay separator");
        div_label.set_label("正在自动播放类似音乐");
        layout_drawer();
        let div_icon_cy = div_icon.compute_bounds(drawer_ref).unwrap().center().y();
        let (ink, _) = div_label.layout().extents();
        let div_label_cy = div_label.compute_bounds(drawer_ref).unwrap().y()
            + div_label.layout_offsets().1 as f32
            + (ink.y() as f32 + ink.height() as f32 * 0.5) / gtk::pango::SCALE as f32;
        let div_line_cy = div_line.compute_bounds(drawer_ref).unwrap().center().y();
        assert!(
            (div_icon_cy - div_label_cy).abs() <= 0.5 && (div_line_cy - div_label_cy).abs() <= 0.5,
            "autoplay divider icon ({div_icon_cy}), label ({div_label_cy}), and line ({div_line_cy}) must share the same vertical center"
        );
        assert!(
            (modes_b.x() - header_b.x()).abs() <= 0.5
                && ((modes_b.x() + modes_b.width()) - (header_b.x() + header_b.width())).abs()
                    <= 0.5,
            "mode pills row ({modes_b:?}) must align with drawer header row ({header_b:?})"
        );
        assert!(
            (segments_b.height() - 36.0).abs() <= 0.5
                && (up_next_tab_b.height() - 36.0).abs() <= 0.5
                && (history_tab_b.height() - 36.0).abs() <= 0.5
                && (shuffle_b.height() - 36.0).abs() <= 0.5,
            "segments box ({}), segment buttons ({}, {}), and mode pills ({}) must all be 36px tall",
            segments_b.height(),
            up_next_tab_b.height(),
            history_tab_b.height(),
            shuffle_b.height()
        );
        assert!(
            (up_next_tab_b.x() - segments_b.x()).abs() <= 0.5
                && (up_next_tab_b.y() - segments_b.y()).abs() <= 0.5
                && ((history_tab_b.x() + history_tab_b.width())
                    - (segments_b.x() + segments_b.width()))
                .abs()
                    <= 0.5
                && (history_tab_b.x() - (up_next_tab_b.x() + up_next_tab_b.width())).abs() <= 0.5,
            "segment buttons must fill .hesper-drawer-segments flush with zero outer padding or inter-button gap (segments={segments_b:?}, up_next={up_next_tab_b:?}, history={history_tab_b:?})"
        );
        let mode_gap_1 = repeat_b.x() - (shuffle_b.x() + shuffle_b.width());
        let mode_gap_2 = autoplay_b.x() - (repeat_b.x() + repeat_b.width());
        let modes_v_gap = modes_b.y() - (header_b.y() + header_b.height());
        assert!(
            (modes_v_gap - 12.0).abs() <= 0.5
                && (mode_gap_1 - 12.0).abs() <= 0.5
                && (mode_gap_2 - 12.0).abs() <= 0.5,
            "expected 12px horizontal & vertical rhythm around mode pills (v={modes_v_gap}, h1={mode_gap_1}, h2={mode_gap_2})"
        );
        assert!(
            ((meta_b.y() - (modes_b.y() + modes_b.height())) - 12.0).abs() <= 0.5,
            "expected 12px gap from mode pills to drawer_meta_box, got {}px",
            meta_b.y() - (modes_b.y() + modes_b.height())
        );
        assert!(
            ((q_outer_b.y() - (meta_b.y() + meta_b.height())) - 8.0).abs() <= 0.5,
            "expected 8px gap from drawer_meta_box to first track card, got {}px",
            q_outer_b.y() - (meta_b.y() + meta_b.height())
        );
        assert!(
            (div_child_b.x() - meta_b.x()).abs() <= 0.5,
            "divider x ({}) must align with drawer subtitle x ({})",
            div_child_b.x(),
            meta_b.x()
        );
        assert!(
            (div_child_b.x() - q_outer_b.x()).abs() <= 0.5,
            "divider x ({}) must align with row card outer x ({})",
            div_child_b.x(),
            q_outer_b.x()
        );
        let gap_after_manual = div_child_b.y() - (q_outer_b.y() + q_outer_b.height());
        assert!(
            (gap_after_manual - 8.0).abs() <= 0.5,
            "expected unified 8px box-model spacing above divider after manual row, got {gap_after_manual}px"
        );
        let gap_div_to_autoplay = q_outer2_b.y() - (div_child_b.y() + div_child_b.height());
        assert!(
            (gap_div_to_autoplay - 8.0).abs() <= 0.5,
            "expected 8px spacing below divider before first autoplay card, got {gap_div_to_autoplay}px"
        );

        // 2. History tab layout metrics must match Up Next pixel-for-pixel
        imp.drawer_tab_history.set_active(true);
        layout_drawer();

        let h_row0 = imp.drawer_history_list.row_at_index(0).unwrap();
        let (h_outer, h_thumb, h_meta, h_stack, h_dur) = row_parts(&h_row0);
        let h_outer_b = h_outer.compute_bounds(drawer_ref).unwrap();
        let h_thumb_b = h_thumb.compute_bounds(drawer_ref).unwrap();
        let h_meta_b = h_meta.compute_bounds(drawer_ref).unwrap();
        let h_dur_b = h_dur.compute_bounds(drawer_ref).unwrap();
        let h_left = h_thumb_b.x() - h_outer_b.x();
        let h_top = h_thumb_b.y() - h_outer_b.y();
        let h_bot = (h_outer_b.y() + h_outer_b.height()) - (h_thumb_b.y() + h_thumb_b.height());
        assert!(
            (h_left - 6.0).abs() <= 0.5 && (h_top - 6.0).abs() <= 0.5 && (h_bot - 6.0).abs() <= 0.5,
            "history CJK thumb must keep 6px concentric insets (left={h_left}, top={h_top}, bottom={h_bot})"
        );

        assert!(
            (h_outer_b.x() - q_outer_b.x()).abs() <= 0.5
                && ((h_outer_b.x() + h_outer_b.width()) - (q_outer_b.x() + q_outer_b.width()))
                    .abs()
                    <= 0.5,
            "history outer edges ({h_outer_b:?}) must match queue outer edges ({q_outer_b:?})"
        );
        assert!(
            (h_thumb_b.x() - q_thumb_b.x()).abs() <= 0.5,
            "history thumb x ({}) must match queue thumb x ({})",
            h_thumb_b.x(),
            q_thumb_b.x()
        );
        assert!(
            (h_meta_b.x() - q_meta_b.x()).abs() <= 0.5
                && ((h_meta_b.x() + h_meta_b.width()) - (q_meta_b.x() + q_meta_b.width())).abs()
                    <= 0.5,
            "history text bounds ({h_meta_b:?}) must match queue text bounds ({q_meta_b:?})"
        );
        assert!(
            ((h_dur_b.x() + h_dur_b.width()) - (q_dur_b.x() + q_dur_b.width())).abs() <= 0.5,
            "history duration right edge ({}) must match queue duration right edge ({})",
            h_dur_b.x() + h_dur_b.width(),
            q_dur_b.x() + q_dur_b.width()
        );

        let h_meta_box_b = imp
            .drawer_history_meta_box
            .compute_bounds(drawer_ref)
            .unwrap();
        assert!(
            ((h_outer_b.y() - (h_meta_box_b.y() + h_meta_box_b.height())) - 8.0).abs() <= 0.5,
            "expected 8px gap from history subtitle to first history card, got {}px",
            h_outer_b.y() - (h_meta_box_b.y() + h_meta_box_b.height())
        );
        assert!(
            imp.drawer_history_meta_box
                .ancestor(gtk::ScrolledWindow::static_type())
                .is_some(),
            "history count header must scroll inside drawer_history_scroll just like Up Next source header"
        );

        // 3. Autoplay-only Up Next hides stale source row (drawer_meta_box) and keeps unified 12px top gap + 8px below divider
        imp.drawer_tab_up_next.set_active(true);
        win.set_queue(&[q_ap], Some("来自 Radio"));
        layout_drawer();

        assert!(
            !imp.drawer_meta_box.is_visible(),
            "autoplay-only Up Next must hide stale source row"
        );
        let first_div = imp.drawer_up_next_list.row_at_index(0).unwrap();
        let first_ap_row = imp.drawer_up_next_list.row_at_index(1).unwrap();
        let (first_ap_outer, _, _, _, _) = row_parts(&first_ap_row);
        assert!(first_div.has_css_class("hesper-drawer-divider"));
        let modes_b2 = modes_box.compute_bounds(drawer_ref).unwrap();
        let first_div_row_b = first_div.compute_bounds(drawer_ref).unwrap();
        let first_div_child_b = first_div
            .child()
            .unwrap()
            .compute_bounds(drawer_ref)
            .unwrap();
        let first_ap_outer_b = first_ap_outer.compute_bounds(drawer_ref).unwrap();
        assert!((first_div_child_b.x() - modes_b2.x()).abs() <= 0.5);
        assert!(
            (first_div_child_b.y() - first_div_row_b.y()).abs() <= 0.5,
            "first-child divider must have 0px top padding, got {}px",
            first_div_child_b.y() - first_div_row_b.y()
        );
        let gap_modes_to_first_div = first_div_child_b.y() - (modes_b2.y() + modes_b2.height());
        assert!(
            (gap_modes_to_first_div - 12.0).abs() <= 0.5,
            "expected unified 12px gap from mode pills to leading autoplay divider when source row is hidden, got {gap_modes_to_first_div}px"
        );
        let gap_first_div_to_ap =
            first_ap_outer_b.y() - (first_div_child_b.y() + first_div_child_b.height());
        assert!(
            (gap_first_div_to_ap - 8.0).abs() <= 0.5,
            "expected 8px gap from leading autoplay divider to first autoplay card, got {gap_first_div_to_ap}px"
        );

        // 4. Interaction: single-click is ignored; double-click + keyboard activate play; trailing buttons do not double-click-play
        let find_left_click_gesture = |row: &gtk::ListBoxRow| -> gtk::GestureClick {
            let controllers = row.observe_controllers();
            for i in 0..controllers.n_items() {
                if let Some(obj) = controllers.item(i)
                    && let Ok(g) = obj.downcast::<gtk::GestureClick>()
                    && g.button() == 1
                {
                    return g;
                }
            }
            panic!("missing left-click GestureClick on drawer row");
        };

        while rx.try_recv().is_ok() {}
        let up_next_row = imp.drawer_up_next_list.row_at_index(1).unwrap();
        let (_, _, _, up_trail, _) = row_parts(&up_next_row);
        let up_gesture = find_left_click_gesture(&up_next_row);
        // Single click -> no action
        up_gesture.emit_by_name::<()>("pressed", &[&1i32, &20.0f64, &20.0f64]);
        assert!(rx.try_recv().is_err());
        // Double-click inside trailing button area -> no playback action
        let trail_b = up_trail.compute_bounds(&up_next_row).unwrap();
        up_gesture.emit_by_name::<()>(
            "pressed",
            &[
                &2i32,
                &f64::from(trail_b.x() + trail_b.width() * 0.5),
                &f64::from(trail_b.y() + trail_b.height() * 0.5),
            ],
        );
        assert!(rx.try_recv().is_err());
        // Double-click on row body -> PlayQueueIndex(1)
        up_gesture.emit_by_name::<()>("pressed", &[&2i32, &20.0f64, &20.0f64]);
        assert_eq!(rx.try_recv(), Ok(UiAction::PlayQueueIndex(1)));
        // Keyboard activation -> PlayQueueIndex(1)
        up_next_row.activate();
        assert_eq!(rx.try_recv(), Ok(UiAction::PlayQueueIndex(1)));
        // Trailing remove button -> RemoveQueueIndex(1) only
        up_trail
            .child_by_name("actions")
            .and_downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        assert_eq!(rx.try_recv(), Ok(UiAction::RemoveQueueIndex(1)));
        assert!(rx.try_recv().is_err());

        // History row interactions
        imp.drawer_tab_history.set_active(true);
        layout_drawer();

        let hist_row = imp.drawer_history_list.row_at_index(0).unwrap();
        let (_, _, _, hist_trail, _) = row_parts(&hist_row);
        let hist_gesture = find_left_click_gesture(&hist_row);
        hist_gesture.emit_by_name::<()>("pressed", &[&1i32, &20.0f64, &20.0f64]);
        assert!(rx.try_recv().is_err());
        let h_trail_b = hist_trail.compute_bounds(&hist_row).unwrap();
        hist_gesture.emit_by_name::<()>(
            "pressed",
            &[
                &2i32,
                &f64::from(h_trail_b.x() + h_trail_b.width() * 0.5),
                &f64::from(h_trail_b.y() + h_trail_b.height() * 0.5),
            ],
        );
        assert!(rx.try_recv().is_err());
        hist_gesture.emit_by_name::<()>("pressed", &[&2i32, &20.0f64, &20.0f64]);
        assert_eq!(
            rx.try_recv(),
            Ok(UiAction::ReplayHistoryTrack {
                track_id: "h0".into()
            })
        );
        hist_row.activate();
        assert_eq!(
            rx.try_recv(),
            Ok(UiAction::ReplayHistoryTrack {
                track_id: "h0".into()
            })
        );
        let h_actions = hist_trail
            .child_by_name("actions")
            .and_downcast::<gtk::Box>()
            .unwrap();
        let enqueue_btn = h_actions
            .first_child()
            .and_downcast::<gtk::Button>()
            .unwrap();
        let remove_btn = enqueue_btn
            .next_sibling()
            .and_downcast::<gtk::Button>()
            .unwrap();
        enqueue_btn.emit_clicked();
        assert_eq!(
            rx.try_recv(),
            Ok(UiAction::EnqueueTrack {
                track_id: "h0".into()
            })
        );
        remove_btn.emit_clicked();
        assert_eq!(rx.try_recv(), Ok(UiAction::RemoveHistoryIndex(0)));
        assert!(rx.try_recv().is_err());
        let _ = (q_stack, h_stack);

        imp.drawer_tab_up_next.set_active(true);
        let mut episode = make_track("episode", "Episode", 0, true, false);
        episode.artist.clear();
        win.set_queue(&[episode], None);
        layout_drawer();
        let row = imp.drawer_up_next_list.row_at_index(0).unwrap();
        let (_, cover, meta, _, _) = row_parts(&row);
        let middle = |w: &gtk::Widget| w.compute_bounds(&row).unwrap().center().y();
        assert!(!meta.last_child().unwrap().get_visible());
        assert!((middle(&meta.first_child().unwrap()) - middle(cover.upcast_ref())).abs() <= 0.5);

        let mut radio = make_track("live:ra.1", "Radio", 0, true, false);
        radio.artist = "  ".into();
        win.set_queue(std::slice::from_ref(&radio), None);
        layout_drawer();
        let row = imp.drawer_up_next_list.row_at_index(0).unwrap();
        let (_, cover, meta, _, _) = row_parts(&row);
        let title = meta.first_child().and_downcast::<gtk::Stack>().unwrap();
        let slide = meta.last_child().and_downcast::<gtk::Revealer>().unwrap();
        let fade = slide.child().and_downcast::<gtk::Revealer>().unwrap();
        let artist = fade.child().and_downcast::<gtk::Stack>().unwrap();
        let shown = |stack: &gtk::Stack| {
            stack
                .visible_child()
                .and_downcast::<gtk::Label>()
                .unwrap()
                .label()
        };
        let middle = |w: &gtk::Widget| w.compute_bounds(&row).unwrap().center().y();
        assert!(!slide.reveals_child());
        assert!((middle(title.upcast_ref()) - middle(cover.upcast_ref())).abs() <= 0.5);
        assert_eq!(
            slide.transition_type(),
            gtk::RevealerTransitionType::SlideDown
        );
        assert_eq!(
            fade.transition_type(),
            gtk::RevealerTransitionType::Crossfade
        );
        for stack in [&title, &artist] {
            assert_eq!(stack.transition_duration(), 200);
            assert_eq!(stack.transition_type(), gtk::StackTransitionType::Crossfade);
        }
        let update = |id: &str, title: &str, artist: &str| {
            win.bind_playback_snapshot(&PlaybackSnapshot {
                state: PlaybackState::Playing,
                current_track: Some(am_core::TrackMetadata {
                    track_id: id.into(),
                    title: title.into(),
                    artist: artist.into(),
                    album: String::new(),
                    codec: "aac".into(),
                    sample_rate_hz: 48000,
                    bit_depth: 16,
                    channels: 2,
                    duration_ms: 0,
                }),
                ..Default::default()
            });
        };
        update(&radio.track_id, "Song", "Artist");
        assert!(slide.reveals_child() && fade.reveals_child());
        assert_eq!(shown(&title), "Song");
        assert_eq!(shown(&artist), "Artist");
        update(&radio.track_id, "Next", "Other");
        let page = title.visible_child();
        update(&radio.track_id, "Next", "Other");
        assert_eq!(title.visible_child(), page);
        update("live:ra.2", "Stale", "");
        assert_eq!(shown(&title), "Next");
        assert_eq!(shown(&artist), "Other");
        update(&radio.track_id, "Show", " ");
        assert!(!slide.reveals_child() && !fade.reveals_child());
        assert_eq!(shown(&artist), "Other");
        assert_eq!(row, imp.drawer_up_next_list.row_at_index(0).unwrap());
        win.set_queue(&[], None);
        win.set_queue(&[radio], None);
        let rebuilt = row_parts(&imp.drawer_up_next_list.row_at_index(0).unwrap()).2;
        assert_eq!(
            shown(&rebuilt.first_child().and_downcast().unwrap()),
            "Show"
        );

        win.close();
    });
}

#[test]
fn drawer_reorderable_alignment_clear_state_and_menu_hold() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        am_core::set_active_language(am_core::AppLanguage::En);
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperDrawerReorderAlignTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        win.set_queue_drawer_open(true);
        win.set_playback_controls(am_core::PlaybackControlState {
            shuffle: false,
            repeat: am_core::RepeatMode::Off,
            autoplay: true,
        });

        // Empty Up Next & History disable Clear button with tab-specific tooltips
        win.set_queue(&[], None);
        win.set_history(&[]);
        assert!(!imp.drawer_clear_btn.is_sensitive());
        assert_eq!(
            imp.drawer_clear_btn.tooltip_text().as_deref(),
            Some("Clear Up Next")
        );
        imp.drawer_tab_history.set_active(true);
        assert!(!imp.drawer_clear_btn.is_sensitive());
        assert_eq!(
            imp.drawer_clear_btn.tooltip_text().as_deref(),
            Some("Clear History")
        );
        imp.drawer_tab_up_next.set_active(true);

        let make_track =
            |id: &str, idx: usize, is_current: bool, is_autoplay: bool| TrackListItem {
                track_id: id.into(),
                title: format!("Track {id}"),
                artist: "Artist".into(),
                album: "Album".into(),
                artwork_url: None,
                duration_ms: 185_000,
                codec: "ALAC".into(),
                sample_rate_hz: 44_100,
                bit_depth: 16,
                is_playing: is_current,
                queue_index: idx,
                is_current,
                is_autoplay,
                row_metadata: Default::default(),
            };
        let pixels = glib::Bytes::from_owned(vec![245u8; 16 * 16 * 4]);
        let cached: gdk::Texture =
            gdk::MemoryTexture::new(16, 16, gdk::MemoryFormat::R8g8b8a8, &pixels, 64).upcast();
        let cover_url = "https://example.invalid/queue-cover";
        win.set_artwork_thumbnail(cover_url, thumbnail_bucket_px(44, 44), &cached);
        let mut manual = make_track("manual", 1, false, false);
        manual.artwork_url = Some(cover_url.into());
        win.set_queue(
            &[
                make_track("cur", 0, true, false),
                manual.clone(),
                make_track("auto", 2, false, true),
            ],
            Some("From Album"),
        );
        assert!(imp.drawer_clear_btn.is_sensitive());

        // Keep the drawer mapped between snapshots even when other GTK tests
        // share a tiling compositor and would collapse the window mid-drag.
        win.set_resizable(false);
        win.present();
        let drawer_box = imp.queue_drawer_split.sidebar().expect("drawer sidebar");
        let layout_drawer = || {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            let _ = drawer_box.measure(gtk::Orientation::Horizontal, -1);
            let _ = drawer_box.measure(gtk::Orientation::Vertical, 360);
            drawer_box.allocate(360, 600, -1, None);
        };
        layout_drawer();

        // Row 0 = current, Row 1 = reorderable manual, Row 2 = autoplay divider, Row 3 = autoplay
        let r_cur = imp.drawer_up_next_list.row_at_index(0).unwrap();
        let r_man = imp.drawer_up_next_list.row_at_index(1).unwrap();
        let r_div = imp.drawer_up_next_list.row_at_index(2).unwrap();
        let r_ap = imp.drawer_up_next_list.row_at_index(3).unwrap();
        assert!(r_div.has_css_class("hesper-drawer-divider"));

        let thumb_and_meta_x = |row: &gtk::ListBoxRow| -> (f32, f32) {
            let outer = row.child().and_downcast::<gtk::Box>().unwrap();
            let thumb = outer
                .first_child()
                .and_downcast::<HesperArtworkFrame>()
                .expect("direct artwork frame without left drag-handle shift");
            let meta = thumb.next_sibling().and_downcast::<gtk::Box>().unwrap();
            (
                thumb.compute_bounds(&drawer_box).unwrap().x(),
                meta.compute_bounds(&drawer_box).unwrap().x(),
            )
        };
        let (cur_tx, cur_mx) = thumb_and_meta_x(&r_cur);
        let (man_tx, man_mx) = thumb_and_meta_x(&r_man);
        let (ap_tx, ap_mx) = thumb_and_meta_x(&r_ap);
        assert!(
            (man_tx - cur_tx).abs() <= 0.5 && (ap_tx - cur_tx).abs() <= 0.5,
            "thumb X must align across current ({cur_tx}), manual ({man_tx}), and autoplay ({ap_tx})"
        );
        assert!(
            (man_mx - cur_mx).abs() <= 0.5 && (ap_mx - cur_mx).abs() <= 0.5,
            "meta X must align across current ({cur_mx}), manual ({man_mx}), and autoplay ({ap_mx})"
        );

        // Both manual and autoplay upcoming rows drag directly from row body (no 6-dot grip icon) and show only remove button on hover
        let man_outer = r_man.child().and_downcast::<gtk::Box>().unwrap();
        let ap_outer = r_ap.child().and_downcast::<gtk::Box>().unwrap();
        assert_eq!(man_outer.observe_controllers().n_items(), 1);
        assert_eq!(ap_outer.observe_controllers().n_items(), 1);
        let man_stack = man_outer.last_child().and_downcast::<gtk::Stack>().unwrap();
        let man_dur = man_stack
            .child_by_name("duration")
            .and_downcast::<gtk::Label>()
            .unwrap();
        let man_remove = man_stack
            .child_by_name("actions")
            .and_downcast::<gtk::Button>()
            .expect("reorderable row hover shows only remove button");
        assert_eq!(
            man_remove.icon_name().as_deref(),
            Some("list-remove-symbolic")
        );
        let stack_b_before = man_stack.compute_bounds(&drawer_box).unwrap();
        let dur_b = man_dur.compute_bounds(&drawer_box).unwrap();
        man_stack.set_visible_child_name("actions");
        layout_drawer();
        let stack_b_after = man_stack.compute_bounds(&drawer_box).unwrap();
        let remove_b = man_remove.compute_bounds(&drawer_box).unwrap();
        assert_eq!((remove_b.width(), remove_b.height()), (28.0, 28.0));
        assert!(
            (stack_b_before.width() - stack_b_after.width()).abs() <= 0.5
                && (stack_b_before.x() - stack_b_after.x()).abs() <= 0.5,
            "fixed-width right slot must not shift on hover: before={stack_b_before:?} after={stack_b_after:?}"
        );
        assert!(
            ((remove_b.x() + remove_b.width()) - (dur_b.x() + dur_b.width())).abs() <= 0.5,
            "remove button right edge ({}) must align with duration right edge ({})",
            remove_b.x() + remove_b.width(),
            dur_b.x() + dur_b.width()
        );
        assert!(
            (remove_b.center().y() - dur_b.center().y()).abs() <= 0.5,
            "remove button vertical center ({}) must align with duration vertical center ({})",
            remove_b.center().y(),
            dur_b.center().y()
        );
        let render_preview = || {
            let (preview, offset) = build_queue_drag_preview(man_outer.upcast_ref()).unwrap();
            assert!(offset.x() > 0.0 && offset.y() > 0.0);
            assert!(preview.intrinsic_width() > man_outer.width());
            let snapshot = gtk::Snapshot::new();
            preview.snapshot(
                &snapshot,
                preview.intrinsic_width().into(),
                preview.intrinsic_height().into(),
            );
            snapshot.to_node().unwrap().serialize()
        };
        let thumb = man_outer
            .first_child()
            .and_downcast::<HesperArtworkFrame>()
            .unwrap();
        assert_eq!(
            thumb.picture().unwrap().paintable().as_ref(),
            Some(cached.upcast_ref())
        );
        let hover_preview = render_preview();
        assert_eq!(man_stack.visible_child_name().as_deref(), Some("actions"));
        man_stack.set_visible_child_name("duration");
        layout_drawer();
        assert_eq!(
            hover_preview,
            render_preview(),
            "hover controls leaked into drag preview"
        );

        // ScrolledWindow spans full drawer width while list rows keep symmetric 12px left/right margins
        let scroll_parent = imp
            .drawer_up_next_list
            .ancestor(gtk::ScrolledWindow::static_type())
            .expect("drawer_up_next_list inside ScrolledWindow");
        let scroll_b = scroll_parent.compute_bounds(&drawer_box).unwrap();
        let man_outer_b = man_outer.compute_bounds(&drawer_box).unwrap();
        let left_margin = man_outer_b.x() - scroll_b.x();
        let right_margin =
            (scroll_b.x() + scroll_b.width()) - (man_outer_b.x() + man_outer_b.width());
        assert!(
            (left_margin - 12.0).abs() <= 0.5 && (right_margin - 12.0).abs() <= 0.5,
            "expected symmetric 12px drawer list margins inside full-width ScrolledWindow (left={left_margin}, right={right_margin})"
        );

        let group = imp.active_queue_drag_group.borrow().clone().unwrap();
        let original = r_ap
            .compute_bounds(&*imp.drawer_up_next_list)
            .unwrap()
            .center()
            .y();
        group.begin_drag(&r_ap);
        group.update_drop_from_y(0.0).unwrap();
        layout_drawer();
        assert_eq!(
            (r_cur.index(), r_ap.index(), r_man.index(), r_div.index()),
            (0, 1, 2, 3)
        );
        assert!(r_ap.has_css_class("is-dragging"));
        assert_eq!(
            r_ap.child()
                .unwrap()
                .compute_bounds(&drawer_box)
                .unwrap()
                .y(),
            man_outer_b.y()
        );
        group.update_drop_from_y(f64::from(original)).unwrap();
        assert_eq!(r_ap.index(), 3);
        group.update_drop_from_y(0.0).unwrap();
        let controllers = imp.drawer_up_next_list.observe_controllers();
        let target = (0..controllers.n_items())
            .filter_map(|i| controllers.item(i).and_downcast::<gtk::DropTarget>())
            .next()
            .unwrap();
        target.emit_by_name::<()>("leave", &[]);
        assert_eq!(r_ap.index(), 1);
        assert!(r_ap.has_css_class("is-dragging"));
        group.finish_drag();
        assert_eq!(r_ap.index(), 3);
        assert!(!r_ap.has_css_class("is-dragging"));
        assert!(group.update_drop_from_y(0.0).is_none());

        group.begin_drag(&r_man);
        group.update_drop_from_y(1000.0).unwrap();
        assert_eq!(r_man.index(), 1, "manual songs cannot cross the divider");
        group.finish_drag();

        // Divider includes localized label and trailing hairline separator
        let div_box = r_div.child().and_downcast::<gtk::Box>().unwrap();
        let div_lbl = div_box
            .first_child()
            .and_then(|w| w.next_sibling())
            .and_then(|w| w.first_child())
            .and_downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(div_lbl.label().as_str(), "Continue Playing Similar Music");
        assert!(div_box.last_child().unwrap().is::<gtk::Separator>());

        let rx = win.action_receiver();
        while rx.try_recv().is_ok() {}
        let list = &*imp.drawer_up_next_list;
        let drop_row = |row: &gtk::ListBoxRow, y| {
            layout_drawer();
            let kind = group.rows.borrow()[row.index() as usize].kind.get();
            let mut payload = QueueDragPayload::new(&group, kind).unwrap();
            group.begin_drag(row);
            group.update_drop_from_y(y).unwrap();
            layout_drawer();
            let before = row.compute_bounds(list).unwrap();
            assert!(win.drop_queue_row(&group, &mut payload, y));
            assert!(row.has_css_class("is-dragging"));
            group.finish_drag();
            assert!(!row.has_css_class("is-dragging"));
            layout_drawer();
            assert_eq!(row.compute_bounds(list).unwrap(), before);
            rx.try_recv().unwrap()
        };
        // Promoting the sole recommendation removes just its divider.
        assert_eq!(
            drop_row(&r_ap, 0.0),
            UiAction::MoveQueueIndex {
                from: 2,
                to: 1,
                promote_to_manual: true,
                expected: vec![(0, "cur".into()), (1, "manual".into()), (2, "auto".into())],
            }
        );
        assert!(r_div.parent().is_none());
        manual.queue_index = 2;
        win.set_queue(
            &[
                make_track("cur", 0, true, false),
                make_track("auto", 1, false, false),
                manual.clone(),
            ],
            Some("From Album"),
        );
        assert_eq!(list.row_at_index(0).as_ref(), Some(&r_cur));
        assert_eq!(list.row_at_index(1).as_ref(), Some(&r_ap));
        assert_eq!(list.row_at_index(2).as_ref(), Some(&r_man));
        r_man.activate();
        man_remove.emit_clicked();
        assert_eq!(rx.try_recv(), Ok(UiAction::PlayQueueIndex(2)));
        assert_eq!(rx.try_recv(), Ok(UiAction::RemoveQueueIndex(2)));
        // Reuse the same native source and texture on a second drag.
        assert_eq!(
            drop_row(&r_ap, 1000.0),
            UiAction::MoveQueueIndex {
                from: 1,
                to: 2,
                promote_to_manual: false,
                expected: vec![(0, "cur".into()), (1, "auto".into()), (2, "manual".into())],
            }
        );
        manual.queue_index = 1;
        win.set_queue(
            &[
                make_track("cur", 0, true, false),
                manual,
                make_track("auto", 2, false, false),
            ],
            Some("From Album"),
        );
        assert_eq!(list.row_at_index(1).as_ref(), Some(&r_man));
        assert_eq!(list.row_at_index(2).as_ref(), Some(&r_ap));
        assert_eq!(
            thumb.picture().unwrap().paintable().as_ref(),
            Some(cached.upcast_ref())
        );
        man_remove.emit_clicked();
        assert_eq!(rx.try_recv(), Ok(UiAction::RemoveQueueIndex(1)));

        // A long queue starting mid-album must not unparent even one
        // track on release or on the following backend acknowledgment.
        let mut tracks: Vec<_> = (40..240)
            .map(|i| make_track(&i.to_string(), i, i == 40, false))
            .collect();
        win.set_queue(&tracks, None);
        layout_drawer();
        let group = imp.active_queue_drag_group.borrow().clone().unwrap();
        let rows: Vec<_> = (0..200).map(|i| list.row_at_index(i).unwrap()).collect();
        let changes = Rc::new(Cell::new(0));
        for row in &rows {
            let changes = Rc::clone(&changes);
            row.connect_parent_notify(move |_| changes.set(changes.get() + 1));
        }
        let scroll = &imp.drawer_up_next_scroll;
        let adj = scroll.vadjustment();
        let scroller = imp.queue_drag_scroller.get().unwrap();
        let controllers = win.observe_controllers();
        let motion = (0..controllers.n_items())
            .filter_map(|i| {
                controllers
                    .item(i)
                    .and_downcast::<gtk::DropControllerMotion>()
            })
            .find(|m| m.propagation_phase() == gtk::PropagationPhase::Capture)
            .unwrap();
        let point_at = |y: f32| {
            let point = scroll
                .compute_point(&win, &gtk::graphene::Point::new(120.0, y))
                .unwrap();
            motion.emit_by_name::<()>("motion", &[&f64::from(point.x()), &f64::from(point.y())]);
        };
        let bottom = scroll.height() as f32;
        point_at(bottom - 3.0);
        assert!(scroller.tick.borrow().is_none(), "ignore unrelated drags");
        group.begin_drag(&rows[1]);
        point_at(bottom - 3.0);
        let start = rows[1].index();
        assert!(start > 1 && scroller.tick.borrow().is_some());
        target.emit_by_name::<()>("leave", &[]);
        point_at(bottom + 24.0);
        motion.emit_by_name::<()>("leave", &[]);
        assert!(rows[1].has_css_class("is-dragging"));
        assert!(scroller.tick.borrow().is_some());
        for _ in 0..10 {
            assert!(scroller.advance(scroll, &group, 0.03));
        }
        let moved = rows[1].index();
        assert!(moved > start && adj.value() > 200.0);
        point_at(bottom / 2.0);
        assert!(scroller.tick.borrow().is_none());
        point_at(-12.0);
        assert!(scroller.tick.borrow().is_some());
        let returning = rows[1].index();
        assert!(returning < moved);
        for _ in 0..12 {
            scroller.advance(scroll, &group, 0.03);
        }
        assert_eq!(adj.value(), adj.lower());
        assert_eq!(rows[1].index(), 1);
        group.finish_drag();
        assert!(scroller.tick.borrow().is_none());
        assert!(!rows[1].has_css_class("is-dragging"));
        layout_drawer();
        let kind = group.rows.borrow()[199].kind.get();
        let mut payload = QueueDragPayload::new(&group, kind).unwrap();
        group.begin_drag(&rows[199]);
        group.update_drop_from_y(0.0).unwrap();
        assert_eq!(rows[199].index(), 1);
        // The final drop event can carry a stale coordinate from before
        // the scroller's last frame. Commit the visible preview instead.
        assert!(win.drop_queue_row(&group, &mut payload, 200.0));
        group.finish_drag();
        assert!(matches!(
            rx.try_recv(),
            Ok(UiAction::MoveQueueIndex {
                from: 239,
                to: 41,
                ..
            })
        ));
        tracks[1..].rotate_right(1);
        for (i, track) in tracks.iter_mut().enumerate() {
            track.queue_index = 40 + i;
        }
        tracks[0].is_playing = false;
        win.set_queue(&tracks, None);
        assert_eq!(changes.get(), 0);
        assert_eq!(list.row_at_index(1).as_ref(), Some(&rows[199]));
        assert_eq!(list.row_at_index(199).as_ref(), Some(&rows[198]));

        win.close();
    });
}

#[test]
fn horizontal_cover_pager_reaches_last_card_and_pages_back() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let rail = CoverRail::new();
        for _ in 0..20 {
            rail.append(&gtk::Button::with_label("Card"));
        }
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&rail)
            .build();
        rail.bind_scrolled_window(&scroll);
        let overlay = build_horizontal_edge_pager_overlay(&scroll, false);
        let prev = scroll.next_sibling().and_downcast::<gtk::Button>().unwrap();
        let next = overlay.last_child().and_downcast::<gtk::Button>().unwrap();
        let host = gtk::Window::builder()
            .resizable(false)
            .default_width(740)
            .default_height(160)
            .child(&overlay)
            .build();
        host.present();

        let adj = scroll.hadjustment();
        let ctx = glib::MainContext::default();
        let wait_for = |ready: &dyn Fn() -> bool| {
            let until = std::time::Instant::now() + Duration::from_secs(2);
            while !ready() {
                assert!(
                    std::time::Instant::now() < until,
                    "pager did not settle, value={} upper={} page={}",
                    adj.value(),
                    adj.upper(),
                    adj.page_size()
                );
                ctx.iteration(false);
                std::thread::sleep(Duration::from_millis(3));
            }
        };
        wait_for(&|| {
            scroll.is_mapped()
                && adj.page_size() > 0.0
                && adj.upper() > adj.page_size()
                && rail
                    .last_child()
                    .unwrap()
                    .compute_bounds(&rail)
                    .is_some_and(|r| f64::from(r.x() + r.width()) == adj.upper())
        });

        // Drive the real capture controllers, including edge hit-testing.
        let motion = overlay
            .observe_controllers()
            .iter::<glib::Object>()
            .flatten()
            .find_map(|c| c.downcast::<gtk::EventControllerMotion>().ok())
            .unwrap();
        let click = |btn: &gtk::Button| {
            let center = btn.compute_bounds(&overlay).unwrap().center();
            let (x, y) = (f64::from(center.x()), f64::from(center.y()));
            motion.emit_by_name::<()>("motion", &[&x, &y]);
            assert!(btn.can_target());
            let hit = overlay.pick(x, y, gtk::PickFlags::DEFAULT).unwrap();
            assert!(hit == *btn || hit.is_ancestor(btn));
            let gesture = btn
                .observe_controllers()
                .iter::<glib::Object>()
                .flatten()
                .filter_map(|c| c.downcast::<gtk::GestureClick>().ok())
                .find(|c| c.propagation_phase() == gtk::PropagationPhase::Capture)
                .unwrap();
            gesture.emit_by_name::<()>("pressed", &[&1, &2.0f64, &2.0f64]);
            gesture.emit_by_name::<()>("released", &[&1, &2.0f64, &2.0f64]);
        };
        let end = adj.upper() - adj.page_size();
        adj.set_value(end - 80.0);
        click(&next);
        wait_for(&|| adj.value() == end);
        assert!(!next.can_target());
        click(&prev);
        let target = end - shelf_click_step_px(adj.page_size());
        wait_for(&|| (adj.value() - target).abs() < 0.001);
        adj.set_value(0.0);
        assert!(!prev.can_target());
        host.close();
    });
}

#[test]
fn square_cards_match_size_and_pitch_across_home_new_radio_and_albums() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperCardParityTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let ctx = glib::MainContext::default();
        let drain = || {
            while ctx.pending() {
                ctx.iteration(false);
            }
        };

        let make_discovery = |prefix: &str| -> Vec<DiscoveryCardItem> {
            (0..20)
                .map(|idx| DiscoveryCardItem {
                    badge: None,
                    station_url: None,
                    id: format!("{prefix}.{idx}"),
                    kind: DiscoveryCardKind::Album,
                    title: format!("Square Card {idx}"),
                    subtitle: "Artist".to_string(),
                    artwork_url: None,
                    is_library: false,
                    has_portrait_artwork: false,
                    has_wide_artwork: false,
                })
                .collect()
        };
        let make_shelf = |prefix: &str| DiscoveryShelfViewModel {
            id: format!("shelf-{prefix}"),
            title: format!("Shelf {prefix}"),
            is_hero: false,
            is_wide_hero: false,
            items: make_discovery(prefix),
        };

        win.set_signed_in(true);
        win.set_home_data(&HomePageViewModel {
            signed_in: true,
            shelves: vec![make_shelf("home")],
            status_message: "1 section".into(),
        });
        win.set_new_data(&NewPageViewModel {
            genres: Vec::new(),
            selected_genre_id: None,
            shelves: vec![make_shelf("new")],
            top_songs: Vec::new(),
            top_albums: make_discovery("top-alb"),
            top_playlists: Vec::new(),
            status_message: "1 section".into(),
        });
        win.set_radio_data(&RadioPageViewModel {
            signed_in: true,
            shelves: vec![make_shelf("radio")],
            status_message: "1 section".into(),
        });
        let albums = LibraryViewModel {
            tab: LibraryTab::Albums,
            signed_in: true,
            items: (0..20)
                .map(|idx| SearchResultItem {
                    id: format!("l.alb.{idx}"),
                    kind: SearchResultKind::Album,
                    title: format!("Saved Album {idx}"),
                    subtitle: "Artist".to_string(),
                    artwork_url: None,
                    audio_traits: Vec::new(),
                    duration_ms: None,
                    preview_only: false,
                    track_row: None,
                })
                .collect(),
            total: Some(20),
            has_more: false,
            page_failed: false,
            status_message: "20 albums".into(),
        };
        win.set_library(&albums);
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::RecentlyAdded,
            ..albums.clone()
        });
        win.set_search_landing(&SearchLandingViewModel {
            categories: (0..20)
                .map(|index| BrowseCategoryViewModel {
                    id: index.to_string(),
                    name: format!("Category {index}"),
                    artwork_url: None,
                    bg_color: None,
                    target: BrowseCategoryTargetUi::Grouping(index.to_string()),
                })
                .collect(),
            status_message: String::new(),
        });
        let measure_first_two = |container: &gtk::Widget, ref_widget: &gtk::Widget| {
            let first = container.first_child().expect("first square card");
            let second = first.next_sibling().expect("second square card");
            let art0 = first
                .first_child()
                .and_then(|box_w| box_w.first_child())
                .expect("card artwork");
            let b0 = first.compute_bounds(ref_widget).unwrap();
            let b1 = second.compute_bounds(ref_widget).unwrap();
            let a0 = art0.compute_bounds(ref_widget).unwrap();
            let width = ref_widget.width() as f32;
            let right_edge = std::iter::successors(Some(first), WidgetExt::next_sibling)
                .map(|card| card.first_child().unwrap().first_child().unwrap())
                .map(|cover| cover.compute_bounds(ref_widget).unwrap())
                .map(|bounds| bounds.x() + bounds.width())
                .filter(|edge| *edge <= width)
                .fold(0.0, f32::max);
            assert_eq!(a0.x(), TRACK_TABLE_CONTENT_MARGIN as f32);
            assert_eq!(width - right_edge, a0.x());
            assert!(b1.x() - b0.x() - a0.width() >= 22.0);
            (a0.width(), a0.height(), b0.width(), b1.x() - b0.x())
        };

        let allocate_content = |width: i32| {
            let _ = imp.content_stack.measure(gtk::Orientation::Horizontal, -1);
            let _ = imp.content_stack.measure(gtk::Orientation::Vertical, width);
            imp.content_stack.allocate(width, 800, -1, None);
            drain();
            let _ = imp.content_stack.measure(gtk::Orientation::Horizontal, -1);
            let _ = imp.content_stack.measure(gtk::Orientation::Vertical, width);
            imp.content_stack.allocate(width, 800, -1, None);
        };

        // Include both sides of the fifth column threshold and ultra-wide displays.
        const TILED: i32 = 1500 - SIDEBAR_WIDTH_PX;
        const DOCKED: i32 = 1707 - SIDEBAR_WIDTH_PX;
        for content_w in [
            500, 565, 612, 613, 760, 820, 844, 864, 1024, 1177, 1178, 1184, TILED, 1344, DOCKED,
            1664, 1707, 2304, 3584,
        ] {
            win.navigate_to(SidebarPage::LibraryAlbums);
            allocate_content(content_w);
            let albums_metrics = measure_first_two(
                imp.library_albums_grid.upcast_ref(),
                imp.library_albums_scroll.upcast_ref(),
            );
            if matches!(content_w, 1033 | 1034) {
                let grid = &*imp.library_albums_grid;
                let fifth = std::iter::successors(grid.first_child(), WidgetExt::next_sibling)
                    .nth(4)
                    .unwrap();
                let first = grid.first_child().unwrap().compute_bounds(grid).unwrap();
                assert_eq!(
                    fifth.compute_bounds(grid).unwrap().y() == first.y(),
                    content_w == 1034
                );
            }
            win.navigate_to(SidebarPage::LibraryRecentlyAdded);
            allocate_content(content_w);
            let recent = measure_first_two(
                imp.library_recently_added_grid.upcast_ref(),
                imp.library_recently_added_scroll.upcast_ref(),
            );
            assert_eq!(recent, albums_metrics);
            win.navigate_to(SidebarPage::Search);
            allocate_content(content_w);
            let grid = &*imp.search_categories_grid;
            assert!(grid.is_homogeneous());
            assert_eq!(grid.max_children_per_line(), 5);
            let first = grid.first_child().unwrap().compute_bounds(grid).unwrap();
            let row: Vec<_> = std::iter::successors(grid.first_child(), WidgetExt::next_sibling)
                .take_while(|cell| cell.compute_bounds(grid).unwrap().y() == first.y())
                .map(|cell| {
                    let button = cell
                        .downcast::<gtk::FlowBoxChild>()
                        .unwrap()
                        .child()
                        .unwrap();
                    let overlay = button.first_child().unwrap();
                    overlay.compute_bounds(&*imp.content_stack).unwrap()
                })
                .collect();
            assert_eq!(row[0].x(), TRACK_TABLE_CONTENT_MARGIN as f32);
            let last = row.last().unwrap();
            assert_eq!(last.x() + last.width(), content_w as f32 - row[0].x());
            // Homogeneous FlowBox measures the row from the smaller cells,
            // then distributes any leftover pixels to its leading columns.
            assert_eq!(last.height(), (last.width() * 9.0 / 16.0).round());
            assert!(
                row.iter().all(|art| art.height() == last.height()
                    && (art.width() - last.width()).abs() <= 1.0)
            );
            for pair in row.windows(2) {
                assert_eq!(pair[1].x() - pair[0].bottom_right().x(), 28.0);
            }
            if content_w >= TILED {
                assert_eq!(row.len(), 5, "content={content_w}");
            }
            assert!(
                (albums_metrics.0 - albums_metrics.1).abs() <= 0.5,
                "albums artwork must remain square at {content_w}px: {albums_metrics:?}"
            );

            for (name, page, shelf_box, scroll_ref) in [
                (
                    "home",
                    SidebarPage::Home,
                    imp.home_shelves_box.upcast_ref::<gtk::Widget>(),
                    imp.home_scroll.upcast_ref::<gtk::Widget>(),
                ),
                (
                    "new",
                    SidebarPage::New,
                    imp.new_shelves_box.upcast_ref::<gtk::Widget>(),
                    imp.new_scroll.upcast_ref::<gtk::Widget>(),
                ),
                (
                    "radio",
                    SidebarPage::Radio,
                    imp.radio_shelves_box.upcast_ref::<gtk::Widget>(),
                    imp.radio_scroll.upcast_ref::<gtk::Widget>(),
                ),
            ] {
                win.navigate_to(page);
                allocate_content(content_w);
                let section = shelf_box.first_child().expect("shelf section");
                let overlay = section
                    .last_child()
                    .and_downcast::<gtk::Overlay>()
                    .expect("shelf overlay");
                let scroll = overlay
                    .child()
                    .and_downcast::<gtk::ScrolledWindow>()
                    .expect("shelf scroll");
                let rail = scroll
                    .child()
                    .and_then(|vp| vp.first_child())
                    .expect("cover rail");
                let adj = scroll.hadjustment();
                let last = rail.last_child().unwrap().compute_bounds(&rail).unwrap();
                assert!(adj.upper() > adj.page_size(), "{name} at {content_w}px");
                assert_eq!(adj.upper(), f64::from(last.x() + last.width()));
                let rail_metrics = measure_first_two(&rail, scroll_ref);
                assert!(
                    (rail_metrics.0 - albums_metrics.0).abs() <= 1.0
                        && (rail_metrics.1 - albums_metrics.1).abs() <= 1.0
                        && (rail_metrics.2 - albums_metrics.2).abs() <= 1.0
                        && (rail_metrics.3 - albums_metrics.3).abs() <= 1.0,
                    "{name} square cards ({rail_metrics:?}) must match library albums ({albums_metrics:?}) at {content_w}px"
                );
            }

            // Also verify New -> Top Albums rail matches Library Albums.
            win.navigate_to(SidebarPage::New);
            allocate_content(content_w);
            let top_albums_metrics = measure_first_two(
                imp.new_top_albums_box.upcast_ref(),
                imp.new_scroll.upcast_ref(),
            );
            assert!(
                (top_albums_metrics.0 - albums_metrics.0).abs() <= 1.0
                    && (top_albums_metrics.3 - albums_metrics.3).abs() <= 1.0,
                "new top albums rail ({top_albums_metrics:?}) must match library albums ({albums_metrics:?}) at {content_w}px"
            );

            win.present_artist_detail(&ArtistDetailViewModel {
                id: "r.alpha".into(),
                name: "Artist".into(),
                catalog_albums: albums.items.clone(),
                singles: albums.items.clone(),
                appears_on: albums.items.clone(),
                ..Default::default()
            });
            allocate_content(content_w);
            for grid in [
                &imp.artist_catalog_albums_grid,
                &imp.artist_singles_grid,
                &imp.artist_appears_on_grid,
            ] {
                let artist_albums =
                    measure_first_two(grid.upcast_ref(), imp.content_stack.upcast_ref());
                assert_eq!(artist_albums, albums_metrics);
            }
        }

        win.close();
    });
}

#[test]
fn category_card_rim_stays_above_the_scrim_at_fractional_scale() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperCategoryRimTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let card = win.build_category_card_button(&BrowseCategoryViewModel {
            id: "pop".into(),
            name: "Pop".into(),
            artwork_url: None,
            bg_color: None,
            target: BrowseCategoryTargetUi::Grouping("100".into()),
        });
        let overlay = card.child().and_downcast::<gtk::Overlay>().unwrap();
        let frame = overlay
            .child()
            .and_downcast::<HesperArtworkFrame>()
            .unwrap();
        // The gradient cannot darken pure black, so only the rim can light the edges.
        let black = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[0, 0, 0, 255]),
            4,
        );
        frame.set_texture(Some(black.upcast_ref()));
        let host = gtk::Window::builder().child(&card).build();
        host.add_css_class("hesper-dark");
        host.present();
        card.allocate(272, 160, -1, None);
        assert_eq!((overlay.width(), overlay.height()), (256, 144));
        let snap = gtk::Snapshot::new();
        snap.scale(1.5, 1.5);
        card.snapshot_child(&overlay, &snap);
        let renderer = host.renderer().unwrap();
        let texture = renderer.render_texture(
            snap.to_node().unwrap(),
            Some(&gtk::graphene::Rect::new(0.0, 0.0, 384.0, 216.0)),
        );
        let mut buf = vec![0; 384 * 216 * 4];
        texture.download(&mut buf, 384 * 4);
        let pixel = |x: usize, y: usize| buf[(y * 384 + x) * 4];
        // 8% white over black yields 20/255. Allow for antialiasing on
        // the 18px device-radius arcs. The third pixel must be black.
        let edges = [
            pixel(192, 0),
            pixel(192, 215),
            pixel(0, 108),
            pixel(383, 108),
        ];
        let corners = [pixel(5, 5), pixel(378, 5), pixel(5, 210), pixel(378, 210)];
        let inside = [
            pixel(192, 2),
            pixel(192, 213),
            pixel(2, 108),
            pixel(381, 108),
        ];
        assert!(edges.iter().all(|c| (18..=22).contains(c)), "{edges:?}");
        assert!(corners.iter().all(|c| (14..=22).contains(c)), "{corners:?}");
        assert_eq!(inside, [0; 4]);

        // Hover must leave the 8px gutter outside the artwork transparent.
        card.set_state_flags(gtk::StateFlags::PRELIGHT, false);
        let hover = gtk::Snapshot::new();
        host.snapshot_child(&card, &hover);
        let hovered = renderer.render_texture(
            hover.to_node().unwrap(),
            Some(&gtk::graphene::Rect::new(0.0, 0.0, 272.0, 160.0)),
        );
        hovered.download(&mut buf, 272 * 4);
        assert_eq!(buf[(80 * 272 + 4) * 4 + 3], 0);
        host.close();
        win.close();
    });
}

#[test]
fn search_page_aligns_bar_below_close_row_and_uses_cover_grid_cards() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperSearchParityTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let drain = || {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
        };

        assert!(!imp.search_submit_button.get_visible());
        assert_eq!(imp.search_entry.search_delay(), 320);

        win.navigate_to(SidebarPage::Search);
        win.set_search_landing(&SearchLandingViewModel {
            categories: vec![BrowseCategoryViewModel {
                id: "cat1".into(),
                name: "Pop".into(),
                artwork_url: None,
                bg_color: Some("e46689".into()),
                target: BrowseCategoryTargetUi::Grouping("100".into()),
            }],
            status_message: String::new(),
        });
        imp.content_stack.allocate(1120, 760, -1, None);
        drain();

        let entry_b = imp
            .search_entry
            .compute_bounds(&*imp.content_stack)
            .unwrap();
        let heading_b = imp
            .search_categories_heading
            .compute_bounds(&*imp.content_stack)
            .unwrap();
        assert!(
            (entry_b.x() - heading_b.x()).abs() <= 0.5,
            "search entry x ({}) must align strictly with Browse Categories heading x ({})",
            entry_b.x(),
            heading_b.x()
        );
        assert!(
            entry_b.y() >= 48.0,
            "search bar y ({}) must sit cleanly below top window close button row",
            entry_b.y()
        );

        // Scope toggle must live inside the same horizontal search bar container (never an overlay),
        // keeping ultra-long typed queries strictly to the left of the segmented switch at both desktop and narrow tile widths.
        let search_bar = imp.search_entry.parent().expect("search_bar_box");
        assert!(search_bar.is::<gtk::Box>());
        let scope_box = imp.search_library.parent().expect("search_scope_switch");
        assert_eq!(scope_box.parent().as_ref(), Some(&search_bar));
        let long_query = "Extremely Long Apple Music Search Query That Must Never Overlap Or Hide Behind The Trailing Segmented Scope Switch 1234567890";
        imp.search_entry.set_text(long_query);
        for check_w in [1120, 500] {
            imp.content_stack.allocate(check_w, 760, -1, None);
            drain();
            let bar_bounds = search_bar.compute_bounds(&search_bar).unwrap();
            let entry_bounds = imp.search_entry.compute_bounds(&search_bar).unwrap();
            let scope_bounds = scope_box.compute_bounds(&search_bar).unwrap();
            assert!(
                entry_bounds.width() >= 120.0,
                "search_entry must retain usable width at {check_w}px, got {}",
                entry_bounds.width()
            );
            assert!(
                entry_bounds.x() + entry_bounds.width() <= scope_bounds.x() + 0.01,
                "search_entry right edge ({}) must stay strictly left of scope switch ({}) at {check_w}px",
                entry_bounds.x() + entry_bounds.width(),
                scope_bounds.x()
            );
            let top_inset = scope_bounds.y() - bar_bounds.y();
            let bottom_inset =
                (bar_bounds.y() + bar_bounds.height()) - (scope_bounds.y() + scope_bounds.height());
            let right_inset =
                (bar_bounds.x() + bar_bounds.width()) - (scope_bounds.x() + scope_bounds.width());
            assert!(
                (top_inset - bottom_inset).abs() <= 0.5 && (top_inset - right_inset).abs() <= 0.5,
                "search scope switch insets at {check_w}px must be equal: top={top_inset} right={right_inset} bottom={bottom_inset}"
            );
            assert!(
                (scope_bounds.center().y() - bar_bounds.center().y()).abs() <= 0.5,
                "search scope switch must be vertically centered in search bar at {check_w}px"
            );
            assert!(
                !scope_box.has_css_class("linked"),
                "search_scope_switch must not carry linked class (avoids nested borders)"
            );
        }
        imp.content_stack.allocate(1120, 760, -1, None);
        drain();

        // Search results split Albums/Playlists/Artists into CoverGrid matching Library Albums card size.
        imp.search_entry.set_text("Result");
        win.set_search_results(&[
            SearchResultItem {
                id: "101".into(),
                kind: SearchResultKind::Song,
                title: "Result Song".into(),
                subtitle: "Artist".into(),
                artwork_url: None,
                audio_traits: vec![],
                duration_ms: Some(180_000),
                preview_only: false,
                track_row: None,
            },
            SearchResultItem {
                id: "201".into(),
                kind: SearchResultKind::Album,
                title: "Result Album".into(),
                subtitle: "Artist".into(),
                artwork_url: None,
                audio_traits: vec![],
                duration_ms: None,
                preview_only: false,
                track_row: None,
            },
        ]);
        imp.content_stack.allocate(1120, 760, -1, None);
        drain();

        let list = find_search_widget::<gtk::ListBox>(&*imp.search_results_cards_box).unwrap();
        let songs = list.compute_bounds(&*imp.content_stack).unwrap();
        assert_eq!(songs.x(), TRACK_TABLE_CONTENT_MARGIN as f32);
        assert_eq!(1120.0 - songs.x() - songs.width(), songs.x());
        assert!(!list.has_css_class("boxed-list"));
        let row = list.row_at_index(0).unwrap();
        let header = row.first_child().unwrap();
        let bounds = header.compute_bounds(&row).unwrap();
        assert_eq!(bounds.x(), 0.0);
        assert_eq!(bounds.width(), songs.width());
        let lead = header.first_child().unwrap().first_child().unwrap();
        let lead_bounds = lead.compute_bounds(&row).unwrap();
        assert_eq!(lead_bounds.x() - bounds.x(), 6.0);
        assert_eq!(lead_bounds.y() - bounds.y(), 6.0);
        assert_eq!(bounds.height() - lead_bounds.height(), 12.0);
        let mut child = imp.search_entry.first_child();
        while let Some(part) = child {
            child = part.next_sibling();
            if part.should_layout() {
                let part = part.compute_bounds(&*imp.search_entry).unwrap();
                assert_eq!(part.center().y(), entry_b.height() / 2.0);
            }
        }
        let search_grid =
            find_search_widget::<CoverRail>(&*imp.search_results_cards_box).expect("album rail");
        let search_card = search_grid
            .first_child()
            .and_downcast::<gtk::Button>()
            .expect("Search result album card");
        let search_card_b = search_card.compute_bounds(&*imp.content_stack).unwrap();

        // Compare against Library Albums CoverGrid at the exact same 1120px content width.
        win.set_signed_in(true);
        win.set_library(&LibraryViewModel {
            tab: LibraryTab::Albums,
            signed_in: true,
            items: vec![SearchResultItem {
                id: "l.alb1".into(),
                kind: SearchResultKind::Album,
                title: "Lib Album".into(),
                subtitle: "Artist".into(),
                artwork_url: None,
                audio_traits: vec![],
                duration_ms: None,
                preview_only: false,
                track_row: None,
            }],
            total: Some(1),
            has_more: false,
            page_failed: false,
            status_message: String::new(),
        });
        win.navigate_to(SidebarPage::LibraryAlbums);
        imp.content_stack.allocate(1120, 760, -1, None);
        drain();

        let lib_card = imp
            .library_albums_grid
            .first_child()
            .and_downcast::<gtk::Button>()
            .expect("Library album card");
        let lib_card_b = lib_card.compute_bounds(&*imp.content_stack).unwrap();
        assert!(
            (search_card_b.width() - lib_card_b.width()).abs() <= 1.0,
            "Search result card width ({}) must match Library Albums card width ({})",
            search_card_b.width(),
            lib_card_b.width()
        );

        win.close();
    });
}

#[test]
fn radio_wide_hero_room_links_and_station_grid_stay_in_app() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperRadioLayoutTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let card = |id: &str, kind| DiscoveryCardItem {
            badge: None,
            station_url: None,
            id: id.into(),
            kind,
            title: format!("Title {id}"),
            subtitle: String::new(),
            artwork_url: None,
            is_library: false,
            has_portrait_artwork: false,
            has_wide_artwork: false,
        };
        let shelf = |id: &str, hero, items| DiscoveryShelfViewModel {
            id: id.into(),
            title: id.into(),
            is_hero: hero,
            is_wide_hero: hero,
            items,
        };
        let show = BrowseCategoryTargetUi::RadioShow("show".into());
        let mut hero = card("show", DiscoveryCardKind::Browse(show.clone()));
        hero.has_wide_artwork = true;
        hero.badge = Some("推荐单集".into());
        hero.subtitle = "Episode description".into();
        let rooms = (0..7)
            .map(|i| {
                let id = i.to_string();
                card(
                    &id,
                    DiscoveryCardKind::Browse(BrowseCategoryTargetUi::Room(id.clone())),
                )
            })
            .collect();
        let episode_url = "https://music.apple.com/cn/station/sample/ra.42";
        let episode = card(
            "ra.42",
            DiscoveryCardKind::RadioEpisode(Some(episode_url.into())),
        );
        let replay = episode.clone();
        let live_id = am_core::live_track_id("ra.7");
        let live_url = "https://music.apple.com/cn/station/live/ra.7";
        let mut unlabelled = card(&live_id, DiscoveryCardKind::Station);
        unlabelled.station_url = Some(live_url.into());
        unlabelled.has_wide_artwork = true;
        let mut program = card("program", DiscoveryCardKind::Browse(show.clone()));
        program.has_wide_artwork = true;
        let square = card("square", DiscoveryCardKind::Browse(show.clone()));
        win.set_signed_in(true);
        win.set_radio_data(&RadioPageViewModel {
            signed_in: true,
            shelves: vec![
                shelf("Featured", true, vec![hero, unlabelled, episode]),
                shelf("Explore More", false, rooms),
                shelf(
                    "Mixed",
                    false,
                    vec![program.clone(), square.clone(), square.clone()],
                ),
                shelf("Other", false, vec![program, square]),
            ],
            status_message: String::new(),
        });
        win.navigate_to(SidebarPage::Radio);
        let changes = Rc::new(Cell::new(0));
        imp.nav_discovery_list.connect_row_selected({
            let changes = changes.clone();
            move |_, _| changes.set(changes.get() + 1)
        });
        win.navigate_to(SidebarPage::Radio);
        assert_eq!(
            changes.get(),
            0,
            "syncing Radio should preserve its selection"
        );
        let rail = find_search_widget::<CoverRail>(&*imp.radio_shelves_box).unwrap();
        assert!(rail.wide());
        let feature = rail.first_child().and_downcast::<gtk::Button>().unwrap();
        let body = feature.child().unwrap();
        let caption = body.first_child().unwrap();
        let labels: Vec<_> = std::iter::successors(caption.first_child(), WidgetExt::next_sibling)
            .map(|w| w.downcast::<gtk::Label>().unwrap().text())
            .collect();
        assert_eq!(labels, ["推荐单集", "Title show", "Episode description"]);
        assert!(caption.has_css_class("hesper-radio-caption"));
        assert_eq!(body.downcast_ref::<gtk::Box>().unwrap().spacing(), 15);
        let art = body.last_child().unwrap();
        assert!(art.has_css_class("hesper-wide-hero-art"));
        let programs =
            find_search_widget::<CoverRail>(&imp.radio_shelves_box.last_child().unwrap()).unwrap();
        assert!(programs.wide());
        let mixed = find_search_widget::<CoverRail>(
            &imp.radio_shelves_box
                .last_child()
                .unwrap()
                .prev_sibling()
                .unwrap(),
        )
        .unwrap();
        assert!(!mixed.wide());
        assert_eq!(
            find_search_widget::<gtk::Picture>(&mixed.first_child().unwrap())
                .unwrap()
                .content_fit(),
            gtk::ContentFit::Contain
        );
        let body = programs.first_child().unwrap().first_child().unwrap();
        let program_art = body.first_child().unwrap();
        assert!(program_art.has_css_class("hesper-wide-hero-art"));
        assert_eq!(
            find_search_widget::<gtk::Picture>(&program_art)
                .unwrap()
                .content_fit(),
            gtk::ContentFit::Cover
        );
        let title = find_search_widget::<gtk::Label>(&body.last_child().unwrap()).unwrap();
        assert_eq!(title.text(), "Title program");
        let unlabelled = feature
            .next_sibling()
            .unwrap()
            .first_child()
            .unwrap()
            .last_child()
            .unwrap();
        assert!(unlabelled.has_css_class("hesper-wide-hero-art"));
        let episode = rail.last_child().and_downcast::<gtk::Button>().unwrap();
        let fallback = episode.child().unwrap().last_child().unwrap();
        assert!(
            fallback
                .first_child()
                .unwrap()
                .has_css_class("hesper-wide-composite-banner")
        );
        let links = find_search_widget::<gtk::FlowBox>(&*imp.radio_shelves_box).unwrap();
        assert!(links.is_homogeneous());
        let room = links
            .child_at_index(0)
            .unwrap()
            .child()
            .and_downcast::<gtk::Button>()
            .unwrap();
        assert!(room.has_css_class("hesper-radio-room"));
        assert_eq!(
            room.child()
                .unwrap()
                .last_child()
                .and_downcast::<gtk::Image>()
                .unwrap()
                .icon_name()
                .as_deref(),
            Some("go-next-symbolic")
        );
        for (width, count) in [(500, 2), (1120, 3)] {
            imp.content_stack.allocate(width, 800, -1, None);
            imp.content_stack.allocate(width, 800, -1, None);
            assert!(program_art.height() > 0);
            assert_eq!(program_art.width(), (program_art.height() * 68 + 19) / 39);
            let bounds = program_art.compute_bounds(&programs).unwrap();
            assert!(title.compute_bounds(&programs).unwrap().y() >= bounds.y() + bounds.height());
            assert!(art.height() > 0);
            assert_eq!(art.width(), (art.height() * 68 + 19) / 39);
            assert_eq!(art.height(), fallback.height());
            assert_eq!(
                art.compute_bounds(&rail).unwrap().y(),
                unlabelled.compute_bounds(&rail).unwrap().y()
            );
            let bounds = |i| {
                links
                    .child_at_index(i)
                    .unwrap()
                    .compute_bounds(&links)
                    .unwrap()
            };
            assert_eq!(bounds(0).y(), bounds(count - 1).y());
            assert!(bounds(count).y() > bounds(0).y());
            assert!((bounds(0).width() - bounds(count - 1).width()).abs() <= 1.0);
        }
        let rx = win.action_receiver();
        while rx.try_recv().is_ok() {}
        feature.emit_clicked();
        assert!(
            matches!(rx.try_recv(), Ok(UiAction::OpenBrowseCategory { target, .. }) if target == show)
        );
        episode.emit_clicked();
        assert!(
            matches!(rx.try_recv(), Ok(UiAction::OpenRadioEpisode { title, url: Some(url) }) if title == "Title ra.42" && url == episode_url)
        );
        room.emit_clicked();
        assert!(
            matches!(rx.try_recv(), Ok(UiAction::OpenBrowseCategory { target: BrowseCategoryTargetUi::Room(id), .. }) if id == "0")
        );

        let secondary = |button: &gtk::Button| {
            button
                .observe_controllers()
                .iter::<glib::Object>()
                .flatten()
                .filter_map(|c| c.downcast::<gtk::GestureClick>().ok())
                .find(|c| c.button() == gdk::BUTTON_SECONDARY)
        };
        assert!(secondary(&feature).is_none());
        assert!(secondary(&room).is_none());
        // Exercise the real gesture and menu actions without mapping a native
        // popup for each synthetic click in the same GTK event dispatch.
        let copy = |button: &gtk::Button, id: &str, expected: Option<&str>| {
            while rx.try_recv().is_ok() {}
            secondary(button)
                .expect("radio context menu")
                .emit_by_name::<()>("pressed", &[&1, &2.0f64, &2.0f64]);
            let pop = win.entity_context_menu_popover().unwrap();
            let stack = find_search_widget::<gtk::Stack>(&pop).unwrap();
            let actions = stack.visible_child().unwrap();
            let copy_link = actions.first_child().and_downcast::<gtk::Button>().unwrap();
            assert!(copy_link.next_sibling().is_none());
            assert_eq!(
                find_search_widget::<gtk::Label>(&copy_link).unwrap().text(),
                am_core::tr("Copy Link")
            );
            copy_link.emit_clicked();
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::CopyStationLink { station_id, url })
                if station_id == id && url.as_deref() == expected)
            );
        };
        copy(&episode, "ra.42", Some(episode_url));
        copy(
            &feature
                .next_sibling()
                .and_downcast::<gtk::Button>()
                .unwrap(),
            &live_id,
            Some(live_url),
        );

        let intro = "A host & guests <on air> ".repeat(8);
        win.present_browse_drilldown(&BrowseDrilldownViewModel {
            title: "Show".into(),
            subtitle: "广播节目".into(),
            hero_artwork_url: Some("https://example.org/hero.jpg".into()),
            hero_artwork_size: Some((4320, 1800)),
            description: Some(format!("{intro}\n\n Another\nline ")),
            shelves: vec![shelf("Episodes", false, vec![replay])],
            ..Default::default()
        });
        let heading = &*imp.browse_drilldown_title_label;
        let subtitle = &*imp.browse_drilldown_subtitle_label;
        assert_eq!(
            heading.next_sibling().as_ref(),
            Some(subtitle.upcast_ref::<gtk::Widget>())
        );
        assert!(subtitle.has_css_class("caption") && subtitle.has_css_class("dim-label"));
        let header = imp.browse_drilldown_shelves_box.first_child().unwrap();
        assert!(header.has_css_class("hesper-radio-header"));
        let banner = header
            .first_child()
            .and_downcast::<HesperArtworkFrame>()
            .unwrap();
        let paragraphs = header.last_child().unwrap();
        let text = paragraphs
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        let second = text.next_sibling().and_downcast::<gtk::Label>().unwrap();
        assert_eq!(text.text(), intro.trim());
        assert!(text.wraps() && !text.uses_markup());
        assert_eq!(second.text(), "Another\nline");
        assert_eq!(
            banner.picture().unwrap().content_fit(),
            gtk::ContentFit::Cover
        );
        let shelves = &*imp.browse_drilldown_shelves_box;
        for width in [500, 1120, 1480, 2080] {
            imp.content_stack.allocate(width, 800, -1, None);
            let title_bounds = heading.compute_bounds(shelves).unwrap();
            let sub_bounds = subtitle.compute_bounds(shelves).unwrap();
            assert_eq!(
                sub_bounds.x() - title_bounds.x() - title_bounds.width(),
                12.0
            );
            let baseline = |label: &gtk::Label| {
                label.compute_bounds(shelves).unwrap().y()
                    + label.layout_offsets().1 as f32
                    + label.layout().baseline() as f32 / gtk::pango::SCALE as f32
            };
            assert!((baseline(heading) - baseline(subtitle)).abs() <= 1.0);
            assert_eq!(banner.width(), shelves.width());
            assert_eq!(
                banner.height(),
                ((banner.width() as f64 / 2.4).round() as i32).min(360)
            );
            let image = banner.compute_bounds(shelves).unwrap();
            let first = text.compute_bounds(shelves).unwrap();
            let last = second.compute_bounds(shelves).unwrap();
            let next = header
                .next_sibling()
                .unwrap()
                .compute_bounds(shelves)
                .unwrap();
            let title_row = heading.parent().unwrap().compute_bounds(shelves).unwrap();
            assert_eq!(image.y() - title_row.bottom_left().y(), 20.0);
            assert_eq!(first.y() - image.y() - image.height(), 12.0);
            assert_eq!(last.y() - first.y() - first.height(), 8.0);
            assert_eq!(next.y() - last.y() - last.height(), 24.0);
        }
        let replay_rail =
            find_search_widget::<CoverRail>(&*imp.browse_drilldown_shelves_box).unwrap();
        copy(
            &replay_rail
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap(),
            "ra.42",
            Some(episode_url),
        );

        let stations = (0..8)
            .map(|i| card(&format!("ra.{i}"), DiscoveryCardKind::Station))
            .collect();
        win.present_browse_drilldown(&BrowseDrilldownViewModel {
            title: "Test Room".into(),
            shelves: vec![shelf("Stations", false, stations)],
            ..Default::default()
        });
        let grid = imp
            .browse_drilldown_shelves_box
            .first_child()
            .and_downcast::<CoverGrid>()
            .unwrap();
        let station = grid.first_child().and_downcast::<gtk::Button>().unwrap();
        imp.content_stack.allocate(500, 800, -1, None);
        copy(&station, "ra.0", None);
        let cover = station.child().unwrap().first_child().unwrap();
        assert!(cover.width() > 0);
        assert_eq!(cover.width(), cover.height());
        assert!(
            grid.last_child()
                .unwrap()
                .compute_bounds(&grid)
                .unwrap()
                .y()
                > 0.0
        );
        while rx.try_recv().is_ok() {}
        station.emit_clicked();
        assert!(
            matches!(rx.try_recv(), Ok(UiAction::OpenDiscoveryItem(item)) if item.kind == DiscoveryCardKind::Station && item.id == "ra.0")
        );
        win.close();
    });
}

#[test]
fn new_wide_hero_scrolls_with_square_artwork_height_and_gaps() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperWideHeroAlignTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let drain = || {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
        };

        let make_wide = |idx: usize, has_wide: bool| DiscoveryCardItem {
            badge: None,
            station_url: None,
            id: format!("w-{idx}"),
            kind: DiscoveryCardKind::Album,
            title: format!("Featured Release {idx} With A Long Title To Exercise Ellipsis"),
            subtitle: "Editorial Spotlight".into(),
            artwork_url: None,
            is_library: false,
            has_portrait_artwork: false,
            has_wide_artwork: has_wide,
        };
        let make_sq = |idx: usize| DiscoveryCardItem {
            badge: None,
            station_url: None,
            id: format!("a-{idx}"),
            kind: DiscoveryCardKind::Album,
            title: format!("Top Album {idx}"),
            subtitle: "Artist".into(),
            artwork_url: None,
            is_library: false,
            has_portrait_artwork: false,
            has_wide_artwork: false,
        };
        win.set_new_data(&NewPageViewModel {
            selected_genre_id: None,
            genres: Vec::new(),
            shelves: vec![DiscoveryShelfViewModel {
                id: "ed-1".into(),
                title: "Featured".into(),
                is_hero: true,
                is_wide_hero: true,
                items: (0..6).map(|i| make_wide(i, i % 2 == 0)).collect(),
            }],
            top_songs: Vec::new(),
            top_albums: (0..12).map(make_sq).collect(),
            top_playlists: Vec::new(),
            status_message: "ok".into(),
        });
        win.navigate_to(SidebarPage::New);
        win.present();

        let wide_rail = imp
            .new_shelves_box
            .first_child()
            .and_downcast::<gtk::Box>()
            .and_then(|s| s.last_child())
            .and_downcast::<gtk::Overlay>()
            .and_then(|ov| ov.child())
            .and_downcast::<gtk::ScrolledWindow>()
            .and_then(|sc| sc.child().and_downcast::<gtk::Viewport>())
            .and_then(|vp| vp.child())
            .and_downcast::<CoverRail>()
            .expect("wide hero CoverRail");
        let sq_rail = &*imp.new_top_albums_box;
        let content = &*imp.content_stack;

        const TILED: i32 = 1500 - SIDEBAR_WIDTH_PX;
        const DOCKED: i32 = 1707 - SIDEBAR_WIDTH_PX;
        for content_w in [500, 760, 864, 1024, TILED, 1344, DOCKED, 1664] {
            drain();
            imp.new_scroll.hadjustment().set_value(0.0);
            content.allocate(content_w, 800, -1, None);
            content.allocate(content_w, 800, -1, None);

            let artwork = |rail: &CoverRail| {
                std::iter::successors(rail.first_child(), WidgetExt::next_sibling)
                    .map(|card| {
                        assert!(card.has_css_class("hesper-cover-card"));
                        card.first_child().unwrap().first_child().unwrap()
                    })
                    .collect::<Vec<_>>()
            };
            let wide = artwork(&wide_rail);
            let square = artwork(sq_rail);
            let bounds = |w: &gtk::Widget| w.compute_bounds(content).unwrap();
            let gap =
                |pair: &[gtk::Widget]| bounds(&pair[1]).x() - bounds(&pair[0]).bottom_right().x();
            let side = square[0].height();
            assert_eq!(bounds(&wide[0]).x(), TRACK_TABLE_CONTENT_MARGIN as f32);
            assert_eq!(bounds(&wide[0]).x(), bounds(&square[0]).x());
            for art in &wide {
                assert_eq!(art.height(), side, "content={content_w}");
                assert_eq!(art.width(), (side * 68 + 19) / 39);
            }
            for (a, b) in wide.windows(2).zip(square.windows(2)) {
                assert_eq!(gap(a), gap(b), "content={content_w}");
            }
            let banner = wide[1].first_child().unwrap();
            let thumb = banner.first_child().unwrap().first_child().unwrap();
            assert_eq!(thumb.width(), thumb.height());
            assert!(thumb.height() <= banner.height());

            let viewport = wide_rail.parent().and_downcast::<gtk::Viewport>().unwrap();
            let adj = viewport.hadjustment().unwrap();
            assert!(adj.upper() > adj.page_size());
            if content_w == DOCKED {
                let right = bounds(viewport.upcast_ref()).bottom_right().x();
                assert!(wide.iter().any(|art| {
                    let b = bounds(art);
                    b.x() < right && b.bottom_right().x() > right
                }));
                assert_eq!(
                    f64::from(bounds(wide.last().unwrap()).bottom_right().x() + 8.0 - right),
                    adj.upper() - adj.page_size()
                );
            }
        }
        win.close();
    });
}

#[test]
fn settings_follow_resolved_stream_decoder_device_and_output_changes() {
    crate::run_gtk_test(|| {
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperOutputDetailsTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let rows = win.imp().settings_page.imp();
        let mut snapshot = PlaybackSnapshot {
            state: PlaybackState::Playing,
            current_track: Some(am_core::TrackMetadata {
                track_id: "song".into(),
                title: "Title".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                codec: "alac".into(),
                sample_rate_hz: 96_000,
                bit_depth: 24,
                channels: 2,
                duration_ms: 180_000,
            }),
            badge: BitPerfectBadge::BitPerfect {
                rate_hz: 96_000,
                bit_depth: 24,
            },
            route_mode: OutputRouteMode::PcmBitPerfect,
            active_sink_name: "USB DAC & Headphones".into(),
            ..Default::default()
        };
        win.bind_playback_snapshot(&snapshot);
        let stream = || rows.current_stream_row.subtitle().unwrap();
        let status = || rows.current_output_status_row.subtitle().unwrap();
        assert_eq!(stream(), "ALAC 24-bit / 96 kHz");
        assert_eq!(
            rows.current_output_device_row.subtitle().unwrap(),
            crate::format_offset_sink_subtitle(
                "USB DAC & Headphones",
                OutputRouteMode::PcmBitPerfect
            )
        );
        let details = crate::describe_badge(&snapshot.badge);
        assert!(status().contains(&details.headline));
        assert!(status().contains(&details.explanation));

        win.set_track_quality_state(Some(&crate::TrackQualityState {
            track_id: "song".into(),
            stream_description: "Hi-Res ALAC 24-bit / 96 kHz".into(),
            ..Default::default()
        }));
        assert_eq!(stream(), "Hi-Res ALAC 24-bit / 96 kHz");
        let track = snapshot.current_track.as_mut().unwrap();
        track.track_id = "local".into();
        track.codec = "flac".into();
        snapshot.active_sink_name.clear();
        snapshot.route_mode = OutputRouteMode::PcmStandard;
        win.bind_playback_snapshot(&snapshot);
        assert_eq!(stream(), "FLAC 24-bit / 96 kHz");
        assert_eq!(
            rows.current_output_device_row.subtitle().unwrap(),
            crate::format_offset_sink_subtitle("", OutputRouteMode::PcmStandard)
        );

        let error = am_core::PlaybackError::AudioFailure("DAC <unavailable> & offline".into());
        snapshot.state = PlaybackState::Error(error.clone());
        win.bind_playback_snapshot(&snapshot);
        let details = crate::describe_playback_error(&error);
        assert!(status().contains(&details.headline));
        assert!(status().contains(&details.explanation));
        win.bind_playback_snapshot(&PlaybackSnapshot::default());
        assert_eq!(stream(), "—");
        assert!(status().contains(am_core::tr("Audio Output Idle")));
        win.close();
    });
}

#[test]
fn window_syncs_atmos_quality_state_to_player_bar_and_lyrics_page() {
    crate::run_gtk_test(|| {
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperWindowAtmosSyncTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        let snap = PlaybackSnapshot {
            state: PlaybackState::Playing,
            current_track: Some(am_core::TrackMetadata {
                track_id: "win-atmos".into(),
                title: "Atmos Track".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                codec: "UNKNOWN".into(),
                sample_rate_hz: 0,
                bit_depth: 0,
                channels: 0,
                duration_ms: 210_000,
            }),
            badge: BitPerfectBadge::Inactive,
            ..Default::default()
        };
        win.bind_playback_snapshot(&snap);
        win.set_track_quality_state(Some(&crate::TrackQualityState {
            track_id: "win-atmos".into(),
            options: vec![crate::TrackQualityOption {
                tier: am_core::AudioQualityPriority::DolbyAtmos,
                available: true,
                active: true,
                detail: Some("Dolby Atmos".into()),
            }],
            ..Default::default()
        }));
        assert_eq!(imp.player_bar.compact_badge_text(), "Atmos");
        assert_eq!(imp.lyrics_page.quality_badge_text(), "Atmos");
        win.close();
    });
}

#[test]
fn artist_header_geometry_matches_all_three_states() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperPortraitTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        for (avatar_only, video) in [(true, false), (false, false), (false, true)] {
            win.present_artist_detail(&ArtistDetailViewModel {
                id: "504189".into(),
                name: "赫伯特·冯·卡拉扬".into(),
                avatar_only,
                motion_artwork_url: video.then(|| "movie.m3u8".into()),
                logo_url: Some("logo.png".into()),
                top_songs: sample_playlist().tracks,
                ..Default::default()
            });
            for (width, portrait_h, top, diameter, gap, still_h) in [
                (500, 400, 40, 174, 41, 470),
                (999, 400, 40, 174, 41, 470),
                (1000, 486, 94, 190, 57, 472),
                (1200, 486, 94, 190, 57, 566),
                (1259, 486, 94, 190, 57, 594),
                (1260, 486, 94, 190, 57, 529),
                (1440, 486, 94, 190, 57, 604),
                (800, 400, 40, 174, 41, 470),
            ] {
                win.allocate(width, 500, -1, None);
                let hero = &*imp.artist_hero;
                let page = hero.parent().unwrap();
                let content_width = imp.artist_scroll.width();
                let page_height = page.measure(gtk::Orientation::Vertical, content_width).1;
                page.allocate(content_width, page_height, -1, None);
                let bounds = |w: &gtk::Widget| w.compute_bounds(hero).unwrap();
                let height = if avatar_only {
                    portrait_h
                } else if video {
                    if width >= 1260 {
                        if width == 1260 { 528 } else { 604 }
                    } else {
                        (content_width as f64 * 0.47188).max(470.).round() as i32
                    }
                } else {
                    still_h
                };
                let name = bounds(imp.artist_title_label.upcast_ref());
                let info = bounds(imp.artist_bio_btn.upcast_ref());
                let play = bounds(imp.artist_play_btn.upcast_ref());
                let star = bounds(imp.artist_favorite_btn.upcast_ref());
                let shelf = bounds(imp.artist_highlights.upcast_ref());
                assert_eq!(
                    hero.height(),
                    height,
                    "{width} {content_width} {avatar_only} {video}"
                );
                assert_eq!(bounds(imp.artist_actions.upcast_ref()).width(), 160.);
                if avatar_only {
                    let avatar = bounds(imp.artist_avatar.upcast_ref());
                    assert_eq!(
                        (avatar.y(), avatar.width(), avatar.height()),
                        (top as f32, diameter as f32, diameter as f32)
                    );
                    assert_eq!(name.y() - avatar.bottom_left().y(), gap as f32);
                } else {
                    let inset = if video { (height - 470).min(20) } else { 20 };
                    for layer in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
                        let rect = bounds(layer.upcast_ref());
                        assert_eq!((rect.y(), rect.height()), (0., (height - inset) as f32));
                        assert_eq!(layer.vertical_focal_point(), 0.);
                    }
                }
                assert_eq!(name.height(), 50.);
                assert_eq!(play.y() - name.bottom_left().y(), 16.);
                for (item, side) in [(info, 36.), (play, 56.), (star, 36.)] {
                    assert_eq!((item.width(), item.height()), (side, side));
                    assert_eq!(item.center().y(), play.center().y());
                }
                assert_eq!(play.x() - info.top_right().x(), 16.);
                assert_eq!(star.x() - play.top_right().x(), 16.);
                assert_eq!(hero.height() as f32 - play.bottom_left().y(), 23.);
                assert_eq!(shelf.y() - play.bottom_left().y(), 35.);
                let texture = gdk::MemoryTexture::new(
                    4,
                    2,
                    gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from_owned([255; 32]),
                    16,
                );
                imp.artist_logo.set_texture(Some(texture.upcast_ref()));
                page.allocate(content_width, page_height, -1, None);
                let logo = bounds(imp.artist_logo.upcast_ref());
                assert_eq!(
                    logo.height(),
                    if avatar_only && width < 1000 {
                        76.
                    } else {
                        94.
                    }
                );
                assert_eq!(logo.width(), 282.min(content_width - 44) as f32);
                assert_eq!(play.y() - logo.bottom_left().y(), 16.);
                assert_eq!(bounds(imp.artist_play_btn.upcast_ref()), play);
                let wide = gdk::MemoryTexture::new(
                    5,
                    1,
                    gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from_owned([255; 20]),
                    20,
                );
                imp.artist_logo.set_texture(Some(wide.upcast_ref()));
                page.allocate(content_width, page_height, -1, None);
                let wordmark = bounds(imp.artist_logo.upcast_ref());
                assert_eq!(wordmark.height(), (wordmark.width() / 5.).round());
                assert_eq!(play.y() - wordmark.bottom_left().y(), 16.);
                imp.artist_logo.set_texture(None);
                assert_eq!(imp.artist_title_label.opacity(), 1.);
            }
        }
        win.close();
    });
}

#[test]
fn album_and_playlist_tints_reach_the_song_area() {
    crate::run_gtk_test(|| {
        crate::load_base_stylesheet();
        let app = adw::Application::builder()
            .application_id("io.github.scsfu.HesperCollectionTintTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
        let imp = win.imp();
        for album in [
            Some(AlbumDetailViewModel {
                artwork_color: Some("ee7733".into()),
                ..Default::default()
            }),
            None,
        ] {
            let collection = CollectionViewModel {
                title: "Test".into(),
                album,
                ..sample_playlist()
            };
            win.present_loaded_collection(&collection, SidebarPage::Collection);
            win.present();
            imp.collection_stack.allocate(960, 760, -1, None);
            imp.collection_stack.allocate(960, 760, -1, None);
            let tint = gtk::Snapshot::new();
            imp.collection_stage
                .snapshot_child(&*imp.collection_tint, &tint);
            let node = tint.to_node().unwrap();
            let repeat = node.downcast_ref::<gtk::gsk::RepeatNode>().unwrap();
            assert_eq!(repeat.child_bounds().width(), 4.0);
            assert!(repeat.child().is::<gtk::gsk::TextureNode>());
            let snap = gtk::Snapshot::new();
            imp.collection_stack
                .snapshot_child(&*imp.collection_stage, &snap);
            let mut surface =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::A8, 960, 760).unwrap();
            snap.to_node()
                .unwrap()
                .draw(&gtk::cairo::Context::new(&surface).unwrap());
            let pixels = surface.data().unwrap();
            let alpha = |y: usize| pixels[960 * y + 6];
            let end = imp
                .collection_tracks_list
                .compute_bounds(&*imp.collection_stage)
                .unwrap()
                .y() as usize;
            assert!(alpha(0) > 0 && alpha(200) as f32 > alpha(0) as f32 * 0.65);
            assert!(alpha(end) > alpha(520) && alpha(520) > alpha(759));
            // Compare the gutter and the unpainted start of the table, at the same dither phase.
            for y in [end + 4, end + 60] {
                assert!(alpha(y).abs_diff(pixels[960 * y + 30]) <= 1);
            }
        }
        win.close();
    });
}
