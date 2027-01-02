use super::*;

const LIBRARY_SONGS_BATCH: usize = 36;

pub(super) enum LibraryContainer<'a> {
    List(&'a gtk::ListBox),
    Grid(&'a CoverGrid),
}

impl HesperWindow {
    pub(super) fn library_tab_widgets(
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
    pub(super) fn switch_library_tab_immediate(&self, tab: LibraryTab) {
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

    fn enqueue_library_track_rows(&self, list: &gtk::ListBox, items: &[SearchResultItem]) {
        let imp = self.imp();
        {
            let mut pending = imp.library_songs_pending_rows.borrow_mut();
            pending.extend(items.iter().cloned());
        }
        let existing_rows = list.observe_children().n_items();
        if existing_rows == 0 {
            self.append_next_library_songs_batch(LIBRARY_SONGS_BATCH);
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
        self.append_next_library_songs_batch(LIBRARY_SONGS_BATCH)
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
        self.sync_search_playlists();
        self.refresh_track_menu_playlists();

        let current = imp.current_page.borrow().clone();
        if matches!(current, SidebarPage::UserPlaylist(_)) {
            self.sync_sidebar_selection(&current);
        }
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
        let catalog_id = self
            .playlist_metadata(playlist_id)
            .and_then(|(_, _, id)| id);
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
        if let Some(id) = catalog_id {
            self.sync_search_add(SearchResultKind::Playlist, &id, false);
        }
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
