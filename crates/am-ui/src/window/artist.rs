use super::*;

const ARTIST_HERO_PARALLAX_PX: i32 = 38;
pub(super) const ARTIST_TOP_SONGS_PREVIEW: usize = 9;
const ARTIST_HIGHLIGHTS_SIDE_BY_SIDE_PX: i32 = 940;
const ARTIST_TOP_SONGS_WIDE_PX: i32 = 820;
const ARTIST_TOP_SONGS_TWO_COLUMNS_MIN_PX: i32 = 280;
pub(super) const ARTIST_HERO_MAX_HEIGHT: i32 = 702;
const ARTIST_HIGHLIGHTS_FOLD_RESERVE_PX: f64 = 262.0;

pub(super) fn artist_hero_target_height(viewport_height: f64) -> i32 {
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

impl HesperWindow {
    pub(super) fn sync_artist_highlights_layout(&self, width: i32) {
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
        imp.artist_latest_release_section.set_hexpand(!wide);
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

    pub(super) fn sync_artist_hero_height(&self, viewport_height: f64) -> bool {
        let imp = self.imp();
        let hero = &imp.artist_hero;
        // A motion hero requests its native 16:9 height for the allocated width,
        // plus the natural height of the controls below it. Only a static
        // editorial photo should be cropped to make room above the fold.
        let mut height = if hero.has_css_class("is-cinematic") {
            -1
        } else {
            artist_hero_target_height(viewport_height)
        };
        if imp.artist_avatar.get_visible() {
            height = height.clamp(380, 520);
            let side = (height - 264).clamp(112, 232);
            if imp.artist_avatar.width_request() != side {
                imp.artist_avatar.set_fixed_size(side);
            }
        }
        if hero.height_request() != height {
            hero.set_height_request(height);
            self.sync_artist_scroll();
            true
        } else {
            false
        }
    }

    pub(super) fn sync_artist_scroll(&self) {
        let imp = self.imp();
        let offset = imp.artist_scroll.vadjustment().value();
        let avatar = imp.artist_avatar.get_visible();
        let cinematic = imp.artist_hero.has_css_class("is-cinematic");
        let height = if cinematic {
            f64::from(imp.artist_artwork.height().max(1))
        } else {
            f64::from(imp.artist_hero.height_request().max(ARTIST_HERO_MIN_HEIGHT))
        };
        let progress = (offset / height).clamp(0.0, 1.0);
        let ease = |value: f64| {
            let t = value.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        // Fade the stationary backdrop, not just the moving portrait header.
        imp.artist_gradient
            .set_opacity(if avatar { 1.0 - ease(progress) } else { 0.0 });
        let overscan = if cinematic {
            0
        } else {
            ARTIST_HERO_PARALLAX_PX
        };
        let parallax = (progress * f64::from(overscan)) as f32;
        for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
            artwork.set_vertical_parallax(parallax, overscan);
        }
        imp.artist_blurred_artwork
            .set_opacity(ease(progress / 0.68));
        imp.artist_scroll_shade
            .set_opacity(ease((progress - 0.10) / 0.90));
        let controls = if cinematic {
            1.0 - ease((offset - height) / f64::from(imp.artist_hero_controls.height().max(1)))
        } else {
            1.0 - ease(progress / 0.88)
        };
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

    pub(super) fn present_artist_top_songs(&self) {
        if !self.is_browsing_page(&SidebarPage::Artist)
            || self.imp().current_artist_top_songs.borrow().is_empty()
        {
            return;
        }
        self.push_nav_history(SidebarPage::Artist);
        self.show_artist_top_songs();
    }

    pub(super) fn show_artist_top_songs(&self) {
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
            let more = gtk::Button::builder()
                .label(am_core::tr("Show More Results"))
                .halign(gtk::Align::Center)
                .focus_on_click(false)
                .visible(false)
                .build();
            let weak = self.downgrade();
            more.connect_clicked(move |button| {
                if let Some(win) = weak.upgrade() {
                    button.set_sensitive(false);
                    win.request_artist_songs();
                }
            });
            content.append(&more);
            imp.artist_load_more.set(more).unwrap();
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
        imp.artist_load_more.get().unwrap().set_visible(false);
        self.render_artist_top_songs(&artist_id, request, 0, &[], Some("Loading top songs…"));
        self.request_artist_songs();
    }

    fn request_artist_songs(&self) {
        let imp = self.imp();
        let Some(artist_id) = imp.current_artist_id.borrow().clone() else {
            return;
        };
        let request = imp.artist_top_songs_request.get();
        let artist_name = imp.artist_title_label.label().to_string();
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
        self.set_artist_top_songs_page(artist_id, request, 0, false, tracks)
    }

    pub fn set_artist_top_songs_page(
        &self,
        artist_id: &str,
        request: u64,
        start: usize,
        has_more: bool,
        tracks: Option<&[TrackListItem]>,
    ) -> bool {
        let imp = self.imp();
        if imp.artist_top_songs_request.get() != request
            || imp.current_artist_id.borrow().as_deref() != Some(artist_id)
        {
            return false;
        }
        if let Some(more) = imp.artist_load_more.get() {
            more.set_visible(has_more);
            more.set_sensitive(true);
            more.set_label(am_core::tr(if tracks.is_none() {
                "Retry Loading"
            } else {
                "Show More Results"
            }));
        }
        let status = match tracks {
            _ if start != 0 => None,
            None => Some("Top songs could not be loaded."),
            Some([]) => Some("No top songs available."),
            Some(_) => None,
        };
        self.render_artist_top_songs(
            artist_id,
            request,
            start,
            tracks.unwrap_or_default(),
            status,
        );
        true
    }

    fn render_artist_top_songs(
        &self,
        artist_id: &str,
        request: u64,
        start: usize,
        tracks: &[TrackListItem],
        status: Option<&'static str>,
    ) {
        let imp = self.imp();
        if let Some(actions) = imp.artist_top_songs_actions.borrow().as_ref() {
            actions.set_sensitive(start > 0 || !tracks.is_empty());
        }
        if let Some(label) = imp.artist_top_songs_status.borrow().as_ref() {
            label.set_visible(status.is_some());
            label.set_label(status.map(am_core::tr).unwrap_or_default());
        }
        if let Some(table) = imp.artist_top_songs_table.borrow().as_ref() {
            if start == 0 {
                clear_list_box(table);
                self.prune_dead_thumb_slots();
                self.prune_track_table_widgets();
                self.prune_dead_track_row_refs();
                if !tracks.is_empty() {
                    self.append_artist_top_songs_header(table);
                }
            }
            for (track_index, track) in tracks.iter().enumerate() {
                table.append(&self.build_track_table_row(
                    track.into(),
                    TrackTableLayout::ArtistTopSongs,
                    UiAction::PlayArtistTopSongsPage {
                        artist_id: artist_id.to_owned(),
                        request,
                        shuffle: false,
                        track_index: Some(start + track_index),
                    },
                ));
            }
        }
    }

    /// 更新艺人详情页（资料库内专辑 + 歌曲排行 + Catalog 专辑 + 单曲）。
    pub fn set_artist_detail(&self, detail: Option<&ArtistDetailViewModel>) {
        let imp = self.imp();
        self.bind_artist_motion(detail.and_then(|d| d.motion_artwork_url.as_deref()));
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
            self.unbind_thumbnail(&imp.artist_avatar);
            self.unbind_thumbnail(&imp.artist_logo);
            imp.artist_logo_url.take();
            self.bind_static_artwork_url(&imp.artist_artwork, None);
            self.bind_static_artwork_url(&imp.artist_blurred_artwork, None);
            imp.artist_play_btn.set_sensitive(false);
            self.sync_artist_favorite_button(None);
            imp.artist_stack.set_visible_child_name("empty");
            return;
        };

        let artist_changed = imp.current_artist_id.borrow().as_deref() != Some(artist.id.as_str());
        if artist_changed {
            imp.artist_scroll.vadjustment().set_value(0.0);
        }
        let (viewport_w, viewport_h) = self.current_artist_viewport_size();
        let avatar = artist.avatar_only;
        let changed_layout = avatar != imp.artist_avatar.get_visible();
        imp.artist_avatar.set_visible(avatar);
        imp.artist_artwork
            .set_opacity(if avatar { 0.0 } else { 1.0 });
        imp.artist_blurred_artwork.set_visible(!avatar);
        imp.artist_scroll_shade.set_visible(!avatar);
        let cinematic = !avatar && artist.motion_artwork_url.is_some();
        // Keep a single set of accessible, connected controls. On a video
        // they participate in normal layout and cannot cover the subject.
        let controls = imp.artist_hero_controls.get();
        let below_media = controls.parent().as_ref() == Some(imp.artist_hero.upcast_ref());
        if cinematic != below_media {
            if cinematic {
                imp.artist_media.remove_overlay(&controls);
                imp.artist_hero.append(&controls);
            } else {
                imp.artist_hero.remove(&controls);
                imp.artist_media.add_overlay(&controls);
            }
        }
        if cinematic != imp.artist_hero.has_css_class("is-cinematic") {
            let (min_h, ratio) = if cinematic {
                (24, Some(16.0 / 9.0))
            } else {
                (ARTIST_HERO_MIN_HEIGHT - 2, None)
            };
            for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
                artwork.set_responsive_dimensions(32, 32, min_h, min_h, ratio);
            }
        }
        for (class, enabled) in [("is-avatar", avatar), ("is-cinematic", cinematic)] {
            if enabled {
                imp.artist_hero.add_css_class(class);
            } else {
                imp.artist_hero.remove_css_class(class);
            }
        }
        imp.artist_hero_controls.set_valign(if avatar {
            gtk::Align::Center
        } else {
            gtk::Align::End
        });
        controls.set_margin_top(if avatar {
            64
        } else if cinematic {
            12
        } else {
            0
        });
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
        let focal_y = |value: Option<u16>| {
            value.map_or(ARTIST_HERO_DEFAULT_FOCAL_Y, |permille| {
                f32::from(permille.min(1000)) / 1000.0
            })
        };
        for artwork in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
            artwork.set_picture_fit(if cinematic {
                gtk::ContentFit::Contain
            } else {
                gtk::ContentFit::Cover
            });
            artwork.set_vertical_focal_point(focal_y(artist.artwork_focal_y_permille));
            artwork.set_motion_focal_point(focal_y(artist.motion_focal_y_permille));
        }
        // 渐进式更新会多次提交同一张 Hero。保留已绑定的两层，避免淘汰后重新经过占位图。
        let url = artist
            .artwork_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty());
        if artist_changed || changed_layout || imp.artist_artwork_url.borrow().as_deref() != url {
            let (poster, unused) = if avatar {
                (&*imp.artist_avatar, &*imp.artist_artwork)
            } else {
                (&*imp.artist_artwork, &*imp.artist_avatar)
            };
            self.unbind_thumbnail(unused);
            self.bind_static_artwork_url_with_size(poster, url, ARTIST_HERO_THUMBNAIL_PX);
            self.bind_static_artwork_url_with_size(
                &imp.artist_blurred_artwork,
                url.filter(|_| !avatar),
                ARTIST_BLUR_THUMBNAIL_PX,
            );
        }
        let logo = artist.logo_url.as_deref();
        imp.artist_logo.set_visible(logo.is_some());
        imp.artist_title_label
            .set_height_request(if logo.is_some() { 84 } else { -1 });
        if artist_changed || imp.artist_logo_url.borrow().as_deref() != logo {
            imp.artist_logo_url.replace(artist.logo_url.clone());
            self.bind_static_artwork_url_with_size(&imp.artist_logo, logo, 720);
        }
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
        // Late library/favorite enrichment must not reset an open chart.
        let keep_chart = *imp.current_page.borrow() == SidebarPage::ArtistTopSongs
            && imp.current_artist_id.borrow().as_ref() == Some(&detail.id)
            && imp.content_stack.visible_child_name().as_deref() == Some("artist_top_songs");
        self.set_artist_detail(Some(detail));
        if keep_chart {
            return;
        }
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

    pub(super) fn artist_header_luminance(&self, background: f32) -> Option<f32> {
        let imp = self.imp();
        let adjustment = imp.artist_scroll.vadjustment();
        let scroll = adjustment.value() as f32;
        if imp.artist_avatar.get_visible() {
            // The toolbar sits over the dark palette gradient, never the
            // unscaled source portrait.
            let tint = imp.artist_gradient.opacity() as f32;
            return Some(background + tint * (0.3 - background));
        }
        let allocated_height = imp.artist_artwork.height();
        let height = if allocated_height > 1 {
            allocated_height
        } else {
            imp.artist_hero.height_request().max(ARTIST_HERO_MIN_HEIGHT)
        } as f32;
        let width = imp.artist_artwork.width().max(1) as f32;
        let progress = (scroll / height).clamp(0.0, 1.0);
        let cinematic = imp.artist_hero.has_css_class("is-cinematic");
        let overscan = if cinematic {
            0.0
        } else {
            (ARTIST_HERO_PARALLAX_PX as f32).min(height - 1.0)
        };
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
        let (sharp_luminance, blurred_luminance) =
            if let Some((sharp, blur)) = imp.motion.luminance.borrow().as_ref() {
                (sample(sharp), sample(blur))
            } else {
                let keys = imp.artist_artwork_keys.borrow();
                let (sharp_key, blur_key) = keys.as_ref()?;
                let mut profiles = imp.thumbnails.cache.borrow_mut();
                let sharp = sample(profiles.get(sharp_key)?.luminance.as_ref()?);
                let blur = profiles
                    .get(blur_key)
                    .and_then(|v| v.luminance.as_ref())
                    .map_or(sharp, sample);
                (sharp, blur)
            };
        let blurred = imp.artist_blurred_artwork.opacity() as f32;
        let image = sharp_luminance + (blurred_luminance - sharp_luminance) * blurred;
        let fade_start = if cinematic { 0.82 } else { 0.45 };
        let fade_progress =
            ((scroll + header_height * 0.5) / height - fade_start) / (1.0 - fade_start);
        let fade_progress = fade_progress.clamp(0.0, 1.0);
        let gradient = fade_progress * fade_progress * (3.0 - 2.0 * fade_progress);
        let shade = imp.artist_scroll_shade.opacity() as f32;
        let shade = shade + (1.0 - shade) * gradient;
        Some(image + (background - image) * shade)
    }

    pub(super) fn current_artist_context_target(&self) -> Option<EntityContextTarget> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artist_stage_keeps_controls_below_uncropped_video_and_fades_avatar_backdrop() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperArtistStageTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(am_core::AtomicClockStore::new()));
            let imp = win.imp();
            let poster = "https://example.com/preview.jpg";
            win.present_artist_detail(&ArtistDetailViewModel {
                id: "1".into(),
                name: "Artist".into(),
                motion_artwork_url: Some("https://example.com/hero.m3u8".into()),
                artwork_url: Some(poster.into()),
                logo_url: Some("https://example.com/logo.png".into()),
                ..Default::default()
            });
            let current = || imp.global_palette.borrow().clone().unwrap();
            let dark = current().is_dark;
            assert_eq!(current(), crate::palette::neutral_artist_palette(dark));
            let preview =
                crate::palette_pair_from_seed(material_colors::color::Rgb::new(198, 65, 106), &[]);
            win.set_detail_artwork_palette(poster, preview.clone());
            let other =
                crate::palette_pair_from_seed(material_colors::color::Rgb::new(25, 180, 100), &[]);
            win.set_detail_artwork_palette("https://example.com/portrait.jpg", other.clone());
            win.set_palette_pair(Some(other));
            assert_eq!(&current(), preview.for_scheme(dark));

            let scroll = imp.artist_scroll.vadjustment();
            for (width, viewport) in [(480, 900.0), (1280, 500.0), (1600, 820.0)] {
                scroll.configure(0.0, 0.0, 2400.0, 1.0, 100.0, viewport);
                let hero = &*imp.artist_hero;
                let (height, _, _, _) = hero.measure(gtk::Orientation::Vertical, width);
                hero.allocate(width, height, -1, None);
                let video = imp.artist_artwork.compute_bounds(hero).unwrap();
                let controls = imp.artist_hero_controls.compute_bounds(hero).unwrap();
                assert_eq!(video.width(), width as f32);
                assert_eq!(video.height(), width as f32 * 9.0 / 16.0);
                assert!(controls.y() >= video.y() + video.height());
                scroll.set_value(f64::from(video.height()) * 0.9);
                assert_eq!(imp.artist_hero_controls.opacity(), 1.0);
            }
            win.present_artist_detail(&ArtistDetailViewModel {
                id: "2".into(),
                avatar_only: true,
                ..Default::default()
            });
            assert_eq!(imp.artist_gradient.parent(), imp.artist_scroll.parent());
            scroll.configure(0.0, 0.0, 2000.0, 1.0, 100.0, 760.0);
            let height = f64::from(imp.artist_hero.height_request());
            for (fraction, opacity) in [(0.0, 1.0), (0.5, 0.5), (1.0, 0.0), (2.0, 0.0), (0.0, 1.0)]
            {
                scroll.set_value(height * fraction);
                assert!((imp.artist_gradient.opacity() - opacity).abs() < 0.01);
            }
            win.close();
        });
    }
}
