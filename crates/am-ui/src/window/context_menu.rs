//! 播放列表、专辑与艺人的共享上下文菜单（同时供右键手势与 `⋮` 按钮复用，对齐 Apple Music 官方菜单操作）。

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::window) enum EntityContextTarget {
    Album {
        id: String,
        title: String,
        subtitle: String,
        in_library: bool,
        show_go_to_album: bool,
    },
    Playlist {
        id: String,
        title: String,
        is_library_playlist: bool,
        is_favorite_songs: bool,
        show_open_playlist: bool,
    },
    Artist {
        id: String,
        catalog_id: Option<String>,
        title: String,
        is_favorite: Option<bool>,
        show_play_actions: bool,
        show_go_to_artist: bool,
        show_suggest_less: bool,
    },
    Station {
        id: String,
        url: Option<String>,
    },
}

#[derive(Default)]
pub(in crate::window) struct EntityContextMenuState {
    menu: OnceCell<EntityContextMenu>,
}

struct EntityContextMenu {
    popover: gtk::Popover,
    playlist_popover: gtk::Popover,
    stack: gtk::Stack,
    actions: gtk::Box,
    playlists: gtk::Box,
    cascading_playlists: gtk::Box,
    back_label: gtk::Label,
    target: RefCell<Option<EntityContextTarget>>,
}

impl HesperWindow {
    /// 为任意卡片或列表行挂载右键（鼠标副键 Button 3）上下文菜单触发手势。
    pub(super) fn attach_right_click_menu<F>(&self, widget: &impl IsA<gtk::Widget>, on_open: F)
    where
        F: Fn(&HesperWindow, gdk::Rectangle) + 'static,
    {
        let gesture = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .build();
        let win_weak = self.downgrade();
        let widget_weak = widget.as_ref().downgrade();
        gesture.connect_pressed(move |gesture, _n_press, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let (Some(win), Some(widget)) = (win_weak.upgrade(), widget_weak.upgrade()) else {
                return;
            };
            let overlay = &*win.imp().track_menu_overlay;
            let point = widget
                .compute_point(overlay, &gtk::graphene::Point::new(x as f32, y as f32))
                .unwrap_or_else(gtk::graphene::Point::zero);
            let rect =
                gdk::Rectangle::new(point.x().round() as i32, point.y().round() as i32, 1, 1);
            on_open(&win, rect);
        });
        widget.as_ref().add_controller(gesture);
    }

    pub(super) fn open_entity_context_menu_for_widget(
        &self,
        anchor: &impl IsA<gtk::Widget>,
        target: EntityContextTarget,
    ) {
        let Some(bounds) = anchor
            .as_ref()
            .compute_bounds(&*self.imp().track_menu_overlay)
        else {
            return;
        };
        let rect = gdk::Rectangle::new(
            bounds.x().round() as i32,
            bounds.y().round() as i32,
            bounds.width().round() as i32,
            bounds.height().round() as i32,
        );
        self.open_entity_context_menu_at(rect, target);
    }

    pub(super) fn open_entity_context_menu_at(
        &self,
        rect: gdk::Rectangle,
        target: EntityContextTarget,
    ) {
        let menu = self
            .imp()
            .entity_context_menu
            .menu
            .get_or_init(|| EntityContextMenu::new(self));
        menu.open(self, rect, target);
    }

    pub(super) fn entity_target_from_item(
        &self,
        item: &SearchResultItem,
    ) -> Option<EntityContextTarget> {
        let imp = self.imp();
        match item.kind {
            SearchResultKind::Album => Some(EntityContextTarget::Album {
                id: item.id.clone(),
                title: item.title.clone(),
                subtitle: item.subtitle.clone(),
                in_library: item.id.starts_with("l.") || self.search_saved(item.kind, &item.id),
                show_go_to_album: true,
            }),
            SearchResultKind::Playlist => {
                let id = self
                    .search_playlist_library_id(&item.id)
                    .unwrap_or_else(|| item.id.clone());
                Some(EntityContextTarget::Playlist {
                    is_library_playlist: id.starts_with("p."),
                    is_favorite_songs: imp.favorite_playlist_id.borrow().as_deref() == Some(&id),
                    id,
                    title: item.title.clone(),
                    show_open_playlist: true,
                })
            }
            SearchResultKind::Artist => {
                let is_selected = imp
                    .library_artist_selection
                    .borrow()
                    .as_ref()
                    .is_some_and(|sel| sel.id == item.id);
                let catalog_id = if !item.id.starts_with("r.") {
                    Some(item.id.clone())
                } else if is_selected {
                    imp.library_artist_catalog_id.borrow().clone()
                } else {
                    None
                };
                let is_favorite = if is_selected {
                    imp.library_artist_is_favorite.get()
                } else {
                    None
                };
                Some(EntityContextTarget::Artist {
                    id: item.id.clone(),
                    catalog_id,
                    title: item.title.clone(),
                    is_favorite,
                    show_play_actions: true,
                    show_go_to_artist: true,
                    show_suggest_less: true,
                })
            }
            SearchResultKind::Song => None,
        }
    }

    pub(super) fn entity_target_from_discovery_item(
        &self,
        item: &DiscoveryCardItem,
    ) -> Option<EntityContextTarget> {
        let imp = self.imp();
        match item.kind {
            DiscoveryCardKind::Album => Some(EntityContextTarget::Album {
                id: item.id.clone(),
                title: item.title.clone(),
                subtitle: item.subtitle.clone(),
                in_library: item.is_library || item.id.starts_with("l."),
                show_go_to_album: true,
            }),
            DiscoveryCardKind::Playlist => Some(EntityContextTarget::Playlist {
                id: item.id.clone(),
                title: item.title.clone(),
                is_library_playlist: item.is_library || item.id.starts_with("p."),
                is_favorite_songs: imp.favorite_playlist_id.borrow().as_deref()
                    == Some(item.id.as_str()),
                show_open_playlist: true,
            }),
            DiscoveryCardKind::Artist => Some(EntityContextTarget::Artist {
                id: item.id.clone(),
                catalog_id: (!item.id.starts_with("r.")).then(|| item.id.clone()),
                title: item.title.clone(),
                is_favorite: None,
                show_play_actions: true,
                show_go_to_artist: true,
                show_suggest_less: true,
            }),
            DiscoveryCardKind::Station => Some(EntityContextTarget::Station {
                id: item.id.clone(),
                url: item.station_url.clone(),
            }),
            DiscoveryCardKind::RadioEpisode(ref url) => Some(EntityContextTarget::Station {
                id: item.id.clone(),
                url: url.clone(),
            }),
            DiscoveryCardKind::Song
            | DiscoveryCardKind::Browse(_)
            | DiscoveryCardKind::AppleMusic(_) => None,
        }
    }

    pub(super) fn attach_discovery_card_context_menu(
        &self,
        widget: &impl IsA<gtk::Widget>,
        item: &DiscoveryCardItem,
    ) {
        if item.kind == DiscoveryCardKind::Song {
            let default_meta = TrackRowMetadata::default();
            let target = self.track_menu_target(&track_table::TrackTableRow {
                track_id: &item.id,
                title: &item.title,
                artist: &item.subtitle,
                album: "",
                duration_ms: None,
                artwork_url: item.artwork_url.as_deref(),
                metadata: &default_meta,
            });
            let widget_weak = widget.as_ref().downgrade();
            self.attach_right_click_menu(widget, move |win, rect| {
                let anchor = widget_weak.upgrade();
                win.open_track_menu_at(anchor.as_ref(), rect, &target);
            });
            return;
        }
        let ctx_item = item.clone();
        self.attach_right_click_menu(widget, move |win, rect| {
            if let Some(target) = win.entity_target_from_discovery_item(&ctx_item) {
                win.open_entity_context_menu_at(rect, target);
            }
        });
    }

    #[cfg(test)]
    pub(super) fn entity_context_menu_popover(&self) -> Option<gtk::Popover> {
        self.imp()
            .entity_context_menu
            .menu
            .get()
            .map(|menu| menu.popover.clone())
    }
}

impl EntityContextMenu {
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
        stack.add_named(&actions, Some("actions"));

        let picker = gtk::Box::new(gtk::Orientation::Vertical, 0);
        picker.add_css_class("hesper-context-menu");
        let back_label = context_menu_label(am_core::tr("‹  Back"));
        let back = context_menu_plain_button(&back_label);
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

        let playlist_popover = gtk::Popover::new();
        playlist_popover.set_has_arrow(false);
        playlist_popover.set_position(gtk::PositionType::Right);
        playlist_popover.set_valign(gtk::Align::Start);
        playlist_popover.add_css_class("hesper-context-menu");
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
        win.imp().track_menu_overlay.add_overlay(&popover);
        let playlist_popover_weak = playlist_popover.downgrade();
        popover.connect_closed(move |_| {
            if let Some(playlist_popover) = playlist_popover_weak.upgrade() {
                playlist_popover.popdown();
            }
        });

        Self {
            popover,
            playlist_popover,
            stack,
            actions,
            playlists,
            cascading_playlists,
            back_label,
            target: RefCell::new(None),
        }
    }

    fn open(&self, win: &HesperWindow, rect: gdk::Rectangle, target: EntityContextTarget) {
        while let Some(child) = self.actions.first_child() {
            self.actions.remove(&child);
        }
        self.back_label.set_label(am_core::tr("‹  Back"));
        *self.target.borrow_mut() = Some(target.clone());
        if let EntityContextTarget::Artist { id, catalog_id, .. } = &target {
            win.ensure_artist_favorite_state(id, catalog_id.as_deref());
        }

        match &target {
            EntityContextTarget::Album { id, .. } | EntityContextTarget::Playlist { id, .. }
                if win.search_guest() =>
            {
                let is_playlist = matches!(&target, EntityContextTarget::Playlist { .. });
                if is_public_numeric_catalog_id(id)
                    || (is_playlist && is_public_playlist_catalog_id(id))
                {
                    self.append_action(
                        win,
                        am_core::tr("Copy Link"),
                        "hesper-link-symbolic",
                        UiAction::CopyCollectionLink {
                            collection_id: id.clone(),
                            is_playlist,
                        },
                    );
                }
            }
            EntityContextTarget::Album {
                id,
                in_library,
                show_go_to_album,
                ..
            } => {
                // 组 1（资料库/置顶）：对齐 Apple Music 官方网页版专辑菜单顺序
                if *in_library {
                    // Local album pins are keyed by the library ID. Catalog
                    // search can return a membership flag without that ID.
                    if id.starts_with("l.")
                        || *win.imp().current_page.borrow() != SidebarPage::Search
                    {
                        let is_pinned = win.is_album_pinned(id);
                        self.append_action(
                            win,
                            if is_pinned {
                                am_core::tr("Unpin Album")
                            } else {
                                am_core::tr("Pin Album")
                            },
                            "view-pin-symbolic",
                            UiAction::TogglePinAlbum {
                                album_id: id.clone(),
                                pinned: !is_pinned,
                            },
                        );
                    }
                    self.append_action(
                        win,
                        am_core::tr("Remove from Library"),
                        "user-trash-symbolic",
                        UiAction::RemoveAlbumFromLibrary {
                            album_id: id.clone(),
                        },
                    );
                } else {
                    self.append_action(
                        win,
                        am_core::tr("Add to Library"),
                        "list-add-symbolic",
                        UiAction::AddAlbumToLibrary {
                            album_id: id.clone(),
                        },
                    );
                }
                // 歌单与播放队列：添加到歌单 → 插播 → 最后播放
                self.append_playlist_picker_trigger(win, id, false);
                self.append_action(
                    win,
                    am_core::tr("Play Next"),
                    "hesper-play-next-symbolic",
                    UiAction::EnqueueCollectionNext {
                        collection_id: id.clone(),
                        is_playlist: false,
                    },
                );
                self.append_action(
                    win,
                    am_core::tr("Play Last"),
                    "hesper-play-last-symbolic",
                    UiAction::EnqueueCollection {
                        collection_id: id.clone(),
                    },
                );
                // 个人偏好：个人收藏/取消收藏；已收藏时对齐官方隐藏「减少推荐」
                let album_favorited = win.is_collection_favorited(id);
                self.append_action(
                    win,
                    if album_favorited {
                        am_core::tr("Undo Favorite")
                    } else {
                        am_core::tr("Favorite")
                    },
                    if album_favorited {
                        "starred-symbolic"
                    } else {
                        "hesper-artist-star-outline-symbolic"
                    },
                    UiAction::SetEntityFavorite {
                        kind: EntityRatingKind::Album,
                        id: id.clone(),
                        favorite: !album_favorited,
                    },
                );
                if !album_favorited {
                    self.append_action(
                        win,
                        am_core::tr("Suggest Less"),
                        "hesper-suggest-less-symbolic",
                        UiAction::SuggestLessEntity {
                            kind: EntityRatingKind::Album,
                            id: id.clone(),
                        },
                    );
                }
                // 分享：仅公开目录 ID 展示拷贝链接（不显示无意义的拷贝嵌入代码）。
                let catalog_id = if is_public_numeric_catalog_id(id) {
                    Some(id.clone())
                } else if !*show_go_to_album {
                    win.current_collection_catalog_id()
                        .filter(|cid| is_public_numeric_catalog_id(cid))
                } else {
                    None
                };
                if let Some(catalog_id) = catalog_id {
                    self.append_action(
                        win,
                        am_core::tr("Copy Link"),
                        "hesper-link-symbolic",
                        UiAction::CopyCollectionLink {
                            collection_id: catalog_id,
                            is_playlist: false,
                        },
                    );
                }
            }
            EntityContextTarget::Playlist {
                id,
                title,
                is_library_playlist,
                is_favorite_songs,
                ..
            } => {
                let (can_edit, can_delete, mapped_catalog_id) =
                    win.playlist_metadata(id).unwrap_or((None, None, None));
                let catalog_id = mapped_catalog_id
                    .filter(|cid| is_public_playlist_catalog_id(cid))
                    .or_else(|| is_public_playlist_catalog_id(id).then(|| id.clone()));
                // 组 1（管理与资料库）：编辑、置顶与删除权限独立判定。
                if *is_library_playlist && !*is_favorite_songs && can_edit == Some(true) {
                    self.append_edit_playlist_action(win, id, title);
                }
                if *is_library_playlist && !*is_favorite_songs && !id.is_empty() {
                    let is_pinned = win.is_playlist_pinned(id);
                    self.append_action(
                        win,
                        if is_pinned {
                            am_core::tr("Unpin Playlist")
                        } else {
                            am_core::tr("Pin Playlist")
                        },
                        "view-pin-symbolic",
                        UiAction::TogglePinPlaylist {
                            playlist_id: id.clone(),
                            pinned: !is_pinned,
                        },
                    );
                } else if !is_library_playlist
                    && !is_favorite_songs
                    && !win.search_saved(SearchResultKind::Playlist, id)
                {
                    self.append_action(
                        win,
                        am_core::tr("Add to Library"),
                        "list-add-symbolic",
                        UiAction::AddPlaylistToLibrary {
                            playlist_id: id.clone(),
                        },
                    );
                }
                if *is_library_playlist && !*is_favorite_songs && can_delete == Some(true) {
                    let owned_playlist = can_edit == Some(true);
                    let action = if owned_playlist {
                        UiAction::DeletePlaylist {
                            playlist_id: id.clone(),
                        }
                    } else {
                        UiAction::RemovePlaylistFromLibrary {
                            playlist_id: id.clone(),
                        }
                    };
                    self.append_confirmed_delete_action(win, action, owned_playlist);
                }
                // 歌单与播放队列：添加到歌单 → 插播 → 最后播放
                self.append_playlist_picker_trigger(win, id, true);
                self.append_action(
                    win,
                    am_core::tr("Play Next"),
                    "hesper-play-next-symbolic",
                    UiAction::EnqueueCollectionNext {
                        collection_id: id.clone(),
                        is_playlist: true,
                    },
                );
                self.append_action(
                    win,
                    am_core::tr("Play Last"),
                    "hesper-play-last-symbolic",
                    UiAction::EnqueueCollection {
                        collection_id: id.clone(),
                    },
                );
                // 个人偏好
                if !is_favorite_songs {
                    let playlist_favorited = win.is_collection_favorited(id);
                    self.append_action(
                        win,
                        if playlist_favorited {
                            am_core::tr("Undo Favorite")
                        } else {
                            am_core::tr("Favorite")
                        },
                        if playlist_favorited {
                            "starred-symbolic"
                        } else {
                            "hesper-artist-star-outline-symbolic"
                        },
                        UiAction::SetEntityFavorite {
                            kind: EntityRatingKind::Playlist,
                            id: id.clone(),
                            favorite: !playlist_favorited,
                        },
                    );
                    if !playlist_favorited {
                        self.append_action(
                            win,
                            am_core::tr("Suggest Less"),
                            "hesper-suggest-less-symbolic",
                            UiAction::SuggestLessEntity {
                                kind: EntityRatingKind::Playlist,
                                id: id.clone(),
                            },
                        );
                    }
                }
                // 分享：仅具备公开目录 ID 的歌单展示拷贝链接（不显示无意义的拷贝嵌入代码）。
                if let Some(catalog_id) = catalog_id {
                    self.append_action(
                        win,
                        am_core::tr("Copy Link"),
                        "hesper-link-symbolic",
                        UiAction::CopyCollectionLink {
                            collection_id: catalog_id,
                            is_playlist: true,
                        },
                    );
                }
            }
            EntityContextTarget::Artist {
                id,
                catalog_id,
                is_favorite,
                show_suggest_less,
                ..
            } => {
                let public_catalog_id = catalog_id
                    .as_deref()
                    .filter(|cid| is_public_numeric_catalog_id(cid))
                    .map(ToOwned::to_owned)
                    .or_else(|| is_public_numeric_catalog_id(id).then(|| id.clone()));
                let canonical_artist_id = public_catalog_id.clone().unwrap_or_else(|| id.clone());
                let is_library_artist = id.starts_with("r.");
                let resolved_favorite =
                    win.artist_favorite_for_menu(id, catalog_id.as_deref(), *is_favorite);
                // 组 1（置顶艺人）：对齐 Apple Music 官方资料库-艺人顶部置顶组
                if is_library_artist {
                    let is_pinned = win.is_artist_pinned(id);
                    self.append_action(
                        win,
                        if is_pinned {
                            am_core::tr("Unpin Artist")
                        } else {
                            am_core::tr("Pin Artist")
                        },
                        "view-pin-symbolic",
                        UiAction::TogglePinArtist {
                            artist_id: id.clone(),
                            pinned: !is_pinned,
                        },
                    );
                }
                // 电台与偏好：对齐官网 getArtistItemsConfig（创建电台 → 个人收藏/取消收藏 → 未收藏时显示减少推荐）。
                if win.imp().signed_in.get() {
                    let show_station = public_catalog_id.is_some();
                    if show_station {
                        self.append_action(
                            win,
                            am_core::tr("Create Station"),
                            "hesper-station-symbolic",
                            UiAction::CreateArtistStation {
                                artist_id: canonical_artist_id.clone(),
                            },
                        );
                    }
                    if let Some(favorited) = resolved_favorite {
                        self.append_action(
                            win,
                            if favorited {
                                am_core::tr("Undo Favorite")
                            } else {
                                am_core::tr("Favorite")
                            },
                            if favorited {
                                "starred-symbolic"
                            } else {
                                "hesper-artist-star-outline-symbolic"
                            },
                            UiAction::ToggleArtistFavoriteContext {
                                artist_id: canonical_artist_id.clone(),
                                favorite: !favorited,
                            },
                        );
                    }
                    if *show_suggest_less
                        && public_catalog_id.is_some()
                        && resolved_favorite != Some(true)
                    {
                        self.append_action(
                            win,
                            am_core::tr("Suggest Less"),
                            "hesper-suggest-less-symbolic",
                            UiAction::SuggestLessEntity {
                                kind: EntityRatingKind::Artist,
                                id: canonical_artist_id.clone(),
                            },
                        );
                    }
                }
                // 分享：仅公开目录艺人展示拷贝链接。
                if let Some(public_id) = public_catalog_id {
                    self.append_action(
                        win,
                        am_core::tr("Copy Link"),
                        "hesper-link-symbolic",
                        UiAction::CopyArtistLink {
                            artist_id: public_id,
                        },
                    );
                }
            }
            EntityContextTarget::Station { id, url } => {
                if url.is_some() || is_public_station_catalog_id(id) {
                    self.append_action(
                        win,
                        am_core::tr("Copy Link"),
                        "hesper-link-symbolic",
                        UiAction::CopyStationLink {
                            station_id: id.clone(),
                            url: url.clone(),
                        },
                    );
                }
            }
        }

        if self.actions.first_child().is_none() {
            return;
        }
        self.stack.set_visible_child_name("actions");
        self.popover.set_pointing_to(Some(&rect));
        self.popover.popup();
    }

    fn attach_submenu_dismiss(&self, button: &gtk::Button) {
        let picker_weak = self.playlist_popover.downgrade();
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

    fn append_action(&self, win: &HesperWindow, text: &str, icon_name: &str, action: UiAction) {
        let label = context_menu_label(text);
        let icon = context_menu_icon(icon_name);
        let button = context_menu_action_button(&label, &icon);
        self.attach_submenu_dismiss(&button);
        let win_weak = win.downgrade();
        let pop_weak = self.popover.downgrade();
        button.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.emit_action(action.clone());
            }
            if let Some(pop) = pop_weak.upgrade() {
                pop.popdown();
            }
        });
        self.actions.append(&button);
    }

    fn append_confirmed_delete_action(
        &self,
        win: &HesperWindow,
        action: UiAction,
        owned_playlist: bool,
    ) {
        let label = context_menu_label(am_core::tr("Remove from Library"));
        let icon = context_menu_icon("user-trash-symbolic");
        let button = context_menu_action_button(&label, &icon);
        self.attach_submenu_dismiss(&button);
        let win_weak = win.downgrade();
        let pop_weak = self.popover.downgrade();
        let heading = am_core::tr(if owned_playlist {
            "Delete Playlist"
        } else {
            "Remove Playlist"
        });
        let body = am_core::tr(if owned_playlist {
            "Delete playlist from your library?"
        } else {
            "Remove playlist from your library?"
        });
        let action = action.clone();
        button.connect_clicked(move |_| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let dialog = adw::AlertDialog::builder()
                .heading(heading)
                .body(body)
                .default_response("cancel")
                .close_response("cancel")
                .build();
            dialog.add_response("cancel", am_core::tr("Cancel"));
            dialog.add_response("delete", am_core::tr("Delete"));
            dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
            let win_weak = win.downgrade();
            let pop_weak = pop_weak.clone();
            let action = action.clone();
            dialog.connect_response(None, move |_, response| {
                if let Some(action) = confirmed_delete_action(&action, response)
                    && let Some(win) = win_weak.upgrade()
                {
                    win.emit_action(action);
                }
                if let Some(popover) = pop_weak.upgrade() {
                    popover.popdown();
                }
            });
            dialog.present(Some(&win));
        });
        self.actions.append(&button);
    }

    fn append_edit_playlist_action(&self, win: &HesperWindow, playlist_id: &str, title: &str) {
        let label = context_menu_label(am_core::tr("Edit"));
        let icon = context_menu_icon("document-edit-symbolic");
        let button = context_menu_action_button(&label, &icon);
        self.attach_submenu_dismiss(&button);
        let win_weak = win.downgrade();
        let pop_weak = self.popover.downgrade();
        let playlist_id = playlist_id.to_owned();
        let title = title.to_owned();
        let description = win.playlist_description(&playlist_id).unwrap_or_default();
        button.connect_clicked(move |_| {
            if let Some(pop) = pop_weak.upgrade() {
                pop.popdown();
            }
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let dialog = build_playlist_form_dialog(
                am_core::tr("Edit Playlist"),
                am_core::tr("Save"),
                "save",
                Some(&title),
                &description,
                {
                    let playlist_id = playlist_id.clone();
                    let win_weak = win.downgrade();
                    move |name, description| {
                        if let Some(win) = win_weak.upgrade() {
                            win.emit_action(UiAction::SavePlaylistEdits {
                                playlist_id,
                                name,
                                description,
                            });
                        }
                    }
                },
            );
            dialog.present(Some(&win));
        });
        self.actions.append(&button);
    }

    fn append_playlist_picker_trigger(
        &self,
        win: &HesperWindow,
        collection_id: &str,
        is_playlist: bool,
    ) {
        self.populate_playlists(win, collection_id, is_playlist);
        let label = context_menu_label(am_core::tr("Add to Playlist"));
        let icon = context_menu_icon("go-next-symbolic");
        let button = context_menu_action_button(&label, &icon);
        let win_weak = win.downgrade();
        let menu_weak = self.popover.downgrade();
        let playlist_popover_weak = self.playlist_popover.downgrade();
        let stack_weak = self.stack.downgrade();
        button.connect_clicked(move |button| {
            if let (Some(win), Some(menu), Some(playlist_popover), Some(stack)) = (
                win_weak.upgrade(),
                menu_weak.upgrade(),
                playlist_popover_weak.upgrade(),
                stack_weak.upgrade(),
            ) {
                show_playlist_picker(
                    &win,
                    &menu,
                    &playlist_popover,
                    &stack,
                    button.upcast_ref::<gtk::Widget>(),
                );
            }
        });
        let win_weak = win.downgrade();
        let menu_weak = self.popover.downgrade();
        let playlist_popover_weak = self.playlist_popover.downgrade();
        let stack_weak = self.stack.downgrade();
        let motion = gtk::EventControllerMotion::new();
        motion.connect_enter(move |controller, x, y| {
            if let (Some(win), Some(menu), Some(playlist_popover), Some(stack)) = (
                win_weak.upgrade(),
                menu_weak.upgrade(),
                playlist_popover_weak.upgrade(),
                stack_weak.upgrade(),
            ) {
                let Some(button) = controller.widget() else {
                    return;
                };
                let _ = (x, y);
                show_playlist_picker(&win, &menu, &playlist_popover, &stack, &button);
            }
        });
        button.add_controller(motion);
        self.actions.append(&button);
    }

    fn populate_playlists(&self, win: &HesperWindow, collection_id: &str, is_playlist: bool) {
        while let Some(child) = self.playlists.first_child() {
            self.playlists.remove(&child);
        }
        while let Some(child) = self.cascading_playlists.first_child() {
            self.cascading_playlists.remove(&child);
        }
        let editable_targets = collect_editable_playlist_targets(win);
        let new_playlist = context_menu_action_button(
            &context_menu_label(am_core::tr("New Playlist")),
            &context_menu_icon("list-add-symbolic"),
        );
        let win_weak = win.downgrade();
        let main_pop_weak = self.popover.downgrade();
        let collection_id_owned = collection_id.to_owned();
        new_playlist.connect_clicked(move |_| {
            if let Some(pop) = main_pop_weak.upgrade() {
                pop.popdown();
            }
            if let Some(win) = win_weak.upgrade() {
                let collection_id_owned = collection_id_owned.clone();
                present_new_playlist_dialog(&win, move |name, description| {
                    UiAction::CreatePlaylistAndAdd {
                        name,
                        description,
                        source_collection_id: collection_id_owned.clone(),
                        is_playlist,
                    }
                });
            }
        });
        self.playlists.append(&new_playlist);
        let cascade_new_playlist = context_menu_action_button(
            &context_menu_label(am_core::tr("New Playlist")),
            &context_menu_icon("list-add-symbolic"),
        );
        let win_weak = win.downgrade();
        let collection_id_owned = collection_id.to_owned();
        let main_pop_weak = self.popover.downgrade();
        let pop_weak = self.playlist_popover.downgrade();
        cascade_new_playlist.connect_clicked(move |_| {
            if let Some(popover) = pop_weak.upgrade() {
                popover.popdown();
            }
            if let Some(main_pop) = main_pop_weak.upgrade() {
                main_pop.popdown();
            }
            if let Some(win) = win_weak.upgrade() {
                let collection_id_owned = collection_id_owned.clone();
                present_new_playlist_dialog(&win, move |name, description| {
                    UiAction::CreatePlaylistAndAdd {
                        name,
                        description,
                        source_collection_id: collection_id_owned.clone(),
                        is_playlist,
                    }
                });
            }
        });
        self.cascading_playlists.append(&cascade_new_playlist);

        if editable_targets.is_empty() {
            self.playlists
                .append(&context_menu_placeholder_label(am_core::tr(
                    "No playlists available",
                )));
            self.cascading_playlists
                .append(&context_menu_placeholder_label(am_core::tr(
                    "No playlists available",
                )));
            return;
        }

        for (pid, pname) in editable_targets {
            let label = context_menu_label(&pname);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(30);
            let button = context_menu_plain_button(&label);
            let col_id = collection_id.to_owned();
            let pid_clone = pid.clone();
            let pname_clone = pname.clone();
            let win_weak = win.downgrade();
            let main_pop_weak = self.popover.downgrade();
            let pop_weak = self.playlist_popover.downgrade();
            button.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.emit_action(UiAction::AddCollectionToPlaylist {
                        collection_id: col_id.clone(),
                        is_playlist,
                        playlist_id: pid_clone.clone(),
                        playlist_name: pname_clone.clone(),
                    });
                }
                if let Some(pop) = pop_weak.upgrade() {
                    pop.popdown();
                }
                if let Some(main_pop) = main_pop_weak.upgrade() {
                    main_pop.popdown();
                }
            });
            self.playlists.append(&button);

            let cascade_label = context_menu_label(&pname);
            cascade_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            cascade_label.set_max_width_chars(30);
            let cascade_button = context_menu_plain_button(&cascade_label);
            let col_id = collection_id.to_owned();
            let win_weak = win.downgrade();
            let main_pop_weak = self.popover.downgrade();
            let pop_weak = self.playlist_popover.downgrade();
            cascade_button.connect_clicked(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    win.emit_action(UiAction::AddCollectionToPlaylist {
                        collection_id: col_id.clone(),
                        is_playlist,
                        playlist_id: pid.clone(),
                        playlist_name: pname.clone(),
                    });
                }
                if let Some(pop) = pop_weak.upgrade() {
                    pop.popdown();
                }
                if let Some(main_pop) = main_pop_weak.upgrade() {
                    main_pop.popdown();
                }
            });
            self.cascading_playlists.append(&cascade_button);
        }
    }
}

fn confirmed_delete_action(action: &UiAction, response: &str) -> Option<UiAction> {
    (response == "delete").then(|| action.clone())
}

pub(super) fn show_playlist_picker(
    win: &HesperWindow,
    menu: &gtk::Popover,
    picker: &gtk::Popover,
    stack: &gtk::Stack,
    anchor: &impl IsA<gtk::Widget>,
) {
    let overlay = &*win.imp().track_menu_overlay;
    let (_, picker_width, _, _) = picker.measure(gtk::Orientation::Horizontal, -1);
    let menu_width = menu
        .width()
        .max(menu.measure(gtk::Orientation::Horizontal, -1).1);
    let available = overlay.width();
    let combined_width = menu_width.saturating_add(picker_width).saturating_add(12);
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    stack.set_transition_duration(180);
    stack.set_interpolate_size(true);
    let Some(menu_overlay) = menu.child().and_downcast::<gtk::Overlay>() else {
        return;
    };
    let Some(bounds) = anchor.compute_bounds(&menu_overlay) else {
        return;
    };
    let rect = gdk::Rectangle::new(
        bounds.x().round() as i32,
        bounds.y().round() as i32,
        bounds.width().round() as i32,
        bounds.height().round() as i32,
    );
    if available > 0 && available < combined_width {
        picker.popdown();
        stack.set_visible_child_name("playlists");
    } else {
        stack.set_visible_child_name("actions");
        picker.set_valign(gtk::Align::Start);
        picker.set_offset(0, 0);
        picker.set_pointing_to(Some(&rect));
        picker.popup();
        let picker_weak = picker.downgrade();
        picker.add_tick_callback(move |_, _| {
            let Some(picker) = picker_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !picker.is_visible() {
                return glib::ControlFlow::Break;
            }
            let (Some(content), Some(child)) = (picker.first_child(), picker.child()) else {
                return glib::ControlFlow::Break;
            };
            if let Some(bounds) = child.compute_bounds(&content) {
                // Align the first option with the parent row while accounting
                // for the popover's actual themed content inset.
                picker.set_offset(0, -(bounds.y().round() as i32));
            }
            glib::ControlFlow::Break
        });
    }
}

impl HesperWindow {
    pub(super) fn refresh_artist_context_menu(&self, artist_id: &str, catalog_id: Option<&str>) {
        let Some(menu) = self.imp().entity_context_menu.menu.get() else {
            return;
        };
        if !menu.popover.is_visible() {
            return;
        }
        let Some(EntityContextTarget::Artist {
            id,
            catalog_id: old_catalog_id,
            title,
            show_play_actions,
            show_go_to_artist,
            show_suggest_less,
            ..
        }) = menu.target.borrow().clone()
        else {
            return;
        };
        let resolved_catalog_id = self
            .artist_catalog_id_for_menu(&id)
            .or(old_catalog_id)
            .or_else(|| catalog_id.map(ToOwned::to_owned));
        let matches_artist = artist_id.is_empty()
            || id == artist_id
            || catalog_id
                .is_some_and(|catalog_id| resolved_catalog_id.as_deref() == Some(catalog_id));
        if !matches_artist {
            return;
        }
        let is_favorite = self.artist_favorite_for_menu(&id, resolved_catalog_id.as_deref(), None);
        let target = EntityContextTarget::Artist {
            id,
            catalog_id: resolved_catalog_id,
            title,
            is_favorite,
            show_play_actions,
            show_go_to_artist,
            show_suggest_less,
        };
        let (has_pointing_to, rect) = menu.popover.pointing_to();
        menu.open(
            self,
            if has_pointing_to {
                rect
            } else {
                gdk::Rectangle::new(0, 0, 1, 1)
            },
            target,
        );
    }
}

fn build_playlist_form_fields(
    initial_name: Option<&str>,
    initial_description: &str,
) -> (gtk::Box, gtk::Entry, gtk::TextBuffer) {
    let name_label = gtk::Label::builder()
        .label(am_core::tr("Name"))
        .xalign(0.0)
        .build();
    name_label.add_css_class("hesper-dialog-field-label");

    let name_entry = gtk::Entry::builder()
        .placeholder_text(am_core::tr("Playlist Name"))
        .hexpand(true)
        .build();
    if let Some(name) = initial_name {
        name_entry.set_text(name);
    }
    name_entry.add_css_class("hesper-dialog-entry");

    let name_group = gtk::Box::new(gtk::Orientation::Vertical, 6);
    name_group.append(&name_label);
    name_group.append(&name_entry);

    let description_label = gtk::Label::builder()
        .label(am_core::tr("Description"))
        .xalign(0.0)
        .build();
    description_label.add_css_class("hesper-dialog-field-label");

    let description_view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(12)
        .right_margin(12)
        .hexpand(true)
        .vexpand(true)
        .build();
    description_view.add_css_class("hesper-dialog-textarea");
    description_view.buffer().set_text(initial_description);

    let description_scroll = gtk::ScrolledWindow::builder()
        .min_content_height(96)
        .max_content_height(152)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .overlay_scrolling(true)
        .hexpand(true)
        .child(&description_view)
        .build();
    description_scroll.add_css_class("hesper-dialog-textarea-wrap");
    description_scroll.set_overflow(gtk::Overflow::Hidden);

    let desc_group = gtk::Box::new(gtk::Orientation::Vertical, 6);
    desc_group.append(&description_label);
    desc_group.append(&description_scroll);

    let fields = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(14)
        .width_request(408)
        .margin_top(8)
        .margin_bottom(6)
        .margin_start(2)
        .margin_end(2)
        .build();
    fields.append(&name_group);
    fields.append(&desc_group);

    let buffer = description_view.buffer();
    (fields, name_entry, buffer)
}

pub(crate) fn build_playlist_form_dialog<F>(
    heading: &str,
    submit_label: &str,
    submit_id: &'static str,
    initial_name: Option<&str>,
    initial_description: &str,
    on_submit: F,
) -> adw::AlertDialog
where
    F: FnOnce(String, String) + 'static,
{
    let (fields, name_entry, description_buffer) =
        build_playlist_form_fields(initial_name, initial_description);
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .default_response(submit_id)
        .close_response("cancel")
        .prefer_wide_layout(true)
        .content_width(460)
        .build();
    dialog.add_css_class("hesper-playlist-dialog");
    dialog.add_css_class("hesper-m3-dialog");
    dialog.set_extra_child(Some(&fields));
    dialog.add_response("cancel", am_core::tr("Cancel"));
    dialog.add_response(submit_id, submit_label);
    dialog.set_response_appearance(submit_id, adw::ResponseAppearance::Suggested);
    dialog.set_response_enabled(submit_id, !name_entry.text().trim().is_empty());

    let dialog_changed = dialog.downgrade();
    name_entry.connect_changed(move |entry| {
        if let Some(d) = dialog_changed.upgrade() {
            d.set_response_enabled(submit_id, !entry.text().trim().is_empty());
        }
    });
    let dialog_activate = dialog.downgrade();
    name_entry.connect_activate(move |entry| {
        if !entry.text().trim().is_empty()
            && let Some(d) = dialog_activate.upgrade()
        {
            d.emit_by_name::<()>("response", &[&submit_id]);
            d.force_close();
        }
    });

    let submit_cb = RefCell::new(Some(on_submit));
    dialog.connect_response(None, move |_, response| {
        if response != submit_id {
            return;
        }
        let name = name_entry.text().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let (start, end) = description_buffer.bounds();
        let description = description_buffer.text(&start, &end, true).to_string();
        if let Some(cb) = submit_cb.borrow_mut().take() {
            cb(name, description);
        }
    });
    dialog
}

pub(super) fn present_new_playlist_dialog<F>(win: &HesperWindow, make_action: F)
where
    F: FnOnce(String, String) -> UiAction + 'static,
{
    let win_weak = win.downgrade();
    let dialog = build_playlist_form_dialog(
        am_core::tr("New Playlist"),
        am_core::tr("Create"),
        "create",
        None,
        "",
        move |name, description| {
            if let Some(win) = win_weak.upgrade() {
                win.emit_action(make_action(name, description));
            }
        },
    );
    dialog.present(Some(win));
}

pub(super) fn is_public_numeric_catalog_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

pub(super) fn is_public_playlist_catalog_id(id: &str) -> bool {
    !id.is_empty() && (id.starts_with("pl.") || is_public_numeric_catalog_id(id))
}

pub(super) fn is_public_station_catalog_id(id: &str) -> bool {
    let id = am_core::live_station_id(id).unwrap_or(id);
    !id.is_empty() && (id.starts_with("ra.") || is_public_numeric_catalog_id(id))
}

/// 收集所有可写入的目标播放列表（严格对齐 Apple Music Web 的 `canEdit` 过滤；
/// 若当前已打开某可编辑歌单而侧栏缓存尚未完成，也补齐当前歌单，避免误报「暂无可用歌单」）。
pub(super) fn collect_editable_playlist_targets(win: &HesperWindow) -> Vec<(String, String)> {
    let imp = win.imp();
    let mut targets: Vec<(String, String)> = imp
        .sidebar_playlists
        .borrow()
        .iter()
        .filter(|playlist| playlist.can_edit == Some(true) && !playlist.is_favorite_songs)
        .map(|playlist| (playlist.id.clone(), playlist.name.clone()))
        .collect();
    if imp.current_collection_is_playlist.get()
        && imp.current_collection_can_edit.get() == Some(true)
        && !imp.current_collection_is_favorite_songs.get()
        && let Some(cur_id) = imp.current_collection_id.borrow().clone()
        && !cur_id.is_empty()
        && !targets.iter().any(|(id, _)| id == &cur_id)
    {
        let title = imp.collection_title_label.label().to_string();
        if !title.trim().is_empty() {
            targets.push((cur_id, title));
        }
    }
    targets
}

pub(super) fn context_menu_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build()
}

pub(super) fn context_menu_placeholder_label(text: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    label.add_css_class("hesper-context-menu-placeholder");
    label
}

pub(super) fn context_menu_icon(icon_name: &str) -> gtk::Image {
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(15);
    icon.set_valign(gtk::Align::Center);
    icon.add_css_class("hesper-context-menu-icon");
    icon
}

pub(super) fn context_menu_action_button(label: &gtk::Label, icon: &gtk::Image) -> gtk::Button {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.set_hexpand(true);
    row.append(label);
    row.append(icon);
    let button = gtk::Button::builder()
        .child(&row)
        .focus_on_click(false)
        .build();
    button.add_css_class("flat");
    button.add_css_class("hesper-context-menu-item");
    button
}

pub(super) fn context_menu_plain_button(label: &gtk::Label) -> gtk::Button {
    let button = gtk::Button::builder()
        .child(label)
        .focus_on_click(false)
        .build();
    button.add_css_class("flat");
    button.add_css_class("hesper-context-menu-item");
    button
}

#[cfg(test)]
pub(super) fn button_menu_label(btn: &gtk::Button) -> Option<String> {
    if let Some(lbl) = btn.child().and_downcast::<gtk::Label>() {
        return Some(lbl.label().to_string());
    }
    let row = btn.child().and_downcast::<gtk::Box>()?;
    row.first_child()
        .and_downcast::<gtk::Label>()
        .map(|lbl| lbl.label().to_string())
}

#[cfg(test)]
pub(super) fn button_menu_icon_name(btn: &gtk::Button) -> Option<String> {
    let row = btn.child().and_downcast::<gtk::Box>()?;
    row.last_child()
        .and_downcast::<gtk::Image>()
        .and_then(|img| img.icon_name())
        .map(|name| name.to_string())
}

#[cfg(test)]
pub(super) fn popover_stack(popover: &gtk::Popover) -> gtk::Stack {
    popover
        .child()
        .and_downcast::<gtk::Overlay>()
        .unwrap()
        .child()
        .and_downcast::<gtk::Stack>()
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::AtomicClockStore;

    #[test]
    fn playlist_description_scrolls_within_the_text_insets() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let (fields, _, _) = build_playlist_form_fields(Some("Mix"), &"line\n".repeat(40));
            fields.add_css_class("hesper-window");
            fields.allocate(440, 208, -1, None);
            let scroll = fields
                .last_child()
                .unwrap()
                .last_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap();
            assert_eq!(scroll.vscrollbar_policy(), gtk::PolicyType::Automatic);
            assert!(scroll.is_overlay_scrolling());
            let text = scroll.child().and_downcast::<gtk::TextView>().unwrap();
            assert_eq!((text.top_margin(), text.bottom_margin()), (10, 10));
            assert_eq!((text.left_margin(), text.right_margin()), (12, 12));
            let bar = scroll.vscrollbar();
            assert!(bar.is_child_visible());
            assert!((3..=4).contains(&bar.width()));
        });
    }

    #[test]
    fn playlist_delete_requires_explicit_confirmation() {
        let action = UiAction::DeletePlaylist {
            playlist_id: "p.owned".into(),
        };
        assert_eq!(confirmed_delete_action(&action, "cancel"), None);
        assert_eq!(
            confirmed_delete_action(&action, "delete"),
            Some(action.clone())
        );
        let readonly_action = UiAction::RemovePlaylistFromLibrary {
            playlist_id: "p.readonly".into(),
        };
        assert_eq!(confirmed_delete_action(&readonly_action, "close"), None);
        assert_eq!(
            confirmed_delete_action(&readonly_action, "delete"),
            Some(readonly_action)
        );
    }

    fn collect_menu_entries(popover: &gtk::Popover) -> Vec<(String, Option<String>)> {
        let stack = popover_stack(popover);
        let actions = stack.visible_child().unwrap();
        let mut entries = Vec::new();
        let mut child = actions.first_child();
        while let Some(w) = child {
            if let Some(btn) = w.downcast_ref::<gtk::Button>()
                && btn.get_visible()
                && let Some(label) = button_menu_label(btn)
            {
                entries.push((label, button_menu_icon_name(btn)));
            }
            child = w.next_sibling();
        }
        entries
    }

    fn collect_menu_labels(popover: &gtk::Popover) -> Vec<String> {
        collect_menu_entries(popover)
            .into_iter()
            .map(|(label, _)| label)
            .collect()
    }

    fn collect_box_labels(container: &gtk::Box) -> Vec<String> {
        let mut labels = Vec::new();
        let mut child = container.first_child();
        while let Some(widget) = child {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && button.get_visible()
                && let Some(label) = button_menu_label(button)
            {
                labels.push(label);
            }
            child = widget.next_sibling();
        }
        labels
    }

    #[test]
    fn playlist_menu_uses_independent_permissions_and_only_editable_targets() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            am_core::set_active_language(am_core::AppLanguage::En);
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperPlaylistPermissionMenuTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            win.set_sidebar_playlists(&[
                SidebarPlaylistItem {
                    id: "p.editable".into(),
                    name: "Editable".into(),
                    description: Some("Description".into()),
                    is_favorite_songs: false,
                    can_edit: Some(true),
                    can_delete: Some(true),
                    catalog_id: Some("101".into()),
                },
                SidebarPlaylistItem {
                    id: "p.readonly".into(),
                    name: "Read only".into(),
                    description: None,
                    is_favorite_songs: false,
                    can_edit: Some(false),
                    can_delete: Some(true),
                    catalog_id: Some("102".into()),
                },
                SidebarPlaylistItem {
                    id: "p.unknown".into(),
                    name: "Unknown permissions".into(),
                    description: None,
                    is_favorite_songs: false,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                },
                SidebarPlaylistItem {
                    id: "p.favorite".into(),
                    name: "Favorite Songs".into(),
                    description: None,
                    is_favorite_songs: true,
                    can_edit: Some(true),
                    can_delete: Some(true),
                    catalog_id: Some("103".into()),
                },
            ]);

            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Playlist {
                    id: "p.readonly".into(),
                    title: "Read only".into(),
                    is_library_playlist: true,
                    is_favorite_songs: false,
                    show_open_playlist: false,
                },
            );
            let pop = win.entity_context_menu_popover().unwrap();
            let labels = collect_menu_labels(&pop);
            assert!(!labels.contains(&"Edit".to_string()));
            assert!(labels.contains(&"Pin Playlist".to_string()));
            assert!(labels.contains(&"Remove from Library".to_string()));
            assert!(labels.contains(&"Copy Link".to_string()));
            let menu = win.imp().entity_context_menu.menu.get().unwrap();
            assert_eq!(menu.playlist_popover.position(), gtk::PositionType::Right);
            assert_eq!(menu.playlist_popover.valign(), gtk::Align::Start);
            assert_eq!(
                collect_box_labels(&menu.playlists),
                vec!["New Playlist", "Editable"]
            );
            assert_eq!(
                collect_box_labels(&menu.cascading_playlists),
                vec!["New Playlist", "Editable"]
            );

            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Playlist {
                    id: "p.editable".into(),
                    title: "Editable".into(),
                    is_library_playlist: true,
                    is_favorite_songs: false,
                    show_open_playlist: false,
                },
            );
            let labels = collect_menu_labels(&pop);
            assert_eq!(
                &labels[..3],
                &["Edit", "Pin Playlist", "Remove from Library"]
            );
            assert_eq!(
                collect_box_labels(&menu.playlists),
                vec!["New Playlist", "Editable"],
                "opening an editable playlist's menu must still list editable playlists instead of showing an empty placeholder"
            );
            assert_eq!(
                collect_box_labels(&menu.cascading_playlists),
                vec!["New Playlist", "Editable"]
            );

            // Verify Apple Music web parity: zero separators in popup menus or submenus.
            let assert_zero_separators = |container: &gtk::Box| {
                let mut w = container.first_child();
                while let Some(child) = w {
                    assert!(
                        !child.is::<gtk::Separator>(),
                        "Apple Music web parity requires zero separators in popup menus"
                    );
                    w = child.next_sibling();
                }
            };
            assert_zero_separators(&menu.actions);
            assert_zero_separators(&menu.cascading_playlists);

            let track_target = track_table::TrackMenuTarget {
                id: "track.1".into(),
                fallback_library_id: None,
                artist_action: None,
                album_action: None,
                playlist_remove: None,
            };
            win.open_track_menu_at(None, gdk::Rectangle::new(10, 10, 1, 1), &track_target);
            let track_pop = win.track_menu_popover();
            assert_eq!(
                win.imp().track_table_state.playlist_popover_valign(),
                Some(gtk::Align::Start)
            );
            let track_stack = popover_stack(&track_pop);
            let track_actions = track_stack
                .child_by_name("actions")
                .and_downcast::<gtk::Box>()
                .unwrap();
            let mut child = track_actions.first_child();
            while let Some(widget) = child {
                if let Some(button) = widget.downcast_ref::<gtk::Button>()
                    && button_menu_label(button).as_deref() == Some("Add to Playlist")
                {
                    button.emit_clicked();
                    break;
                }
                child = widget.next_sibling();
            }
            let picker = track_stack
                .child_by_name("playlists")
                .and_downcast::<gtk::Box>()
                .unwrap();
            let scrolled = picker
                .last_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap();
            let viewport = scrolled.child().and_downcast::<gtk::Viewport>().unwrap();
            let playlist_box = viewport.child().and_downcast::<gtk::Box>().unwrap();
            assert_eq!(
                collect_box_labels(&playlist_box),
                vec!["New Playlist", "Editable"]
            );

            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Playlist {
                    id: "p.favorite".into(),
                    title: "Favorite Songs".into(),
                    is_library_playlist: true,
                    is_favorite_songs: true,
                    show_open_playlist: false,
                },
            );
            let labels = collect_menu_labels(&pop);
            assert!(!labels.contains(&"Edit".to_string()));
            assert!(!labels.contains(&"Pin Playlist".to_string()));
            assert!(!labels.contains(&"Remove from Library".to_string()));
            assert!(!collect_box_labels(&menu.playlists).contains(&"Favorite Songs".to_string()));

            let rx = win.action_receiver();
            let editable_track = track_table::TrackMenuTarget {
                id: "12345".into(),
                fallback_library_id: None,
                artist_action: None,
                album_action: None,
                playlist_remove: Some(("p.editable".into(), 2)),
            };
            win.open_track_menu_at(None, gdk::Rectangle::new(10, 10, 1, 1), &editable_track);
            let track_pop = win.track_menu_popover();
            let track_stack = popover_stack(&track_pop);
            let track_actions = track_stack
                .child_by_name("actions")
                .and_downcast::<gtk::Box>()
                .unwrap();
            let track_labels = collect_box_labels(&track_actions);
            assert_eq!(track_labels[0], "Remove from Playlist");
            assert_eq!(track_labels.last().map(String::as_str), Some("Copy Link"));
            assert!(!track_labels.contains(&"Copy Embed Code".to_string()));
            assert_zero_separators(&track_actions);
            let remove_button = track_actions
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            while rx.try_recv().is_ok() {}
            remove_button.emit_clicked();
            assert_eq!(
                rx.try_recv().ok(),
                Some(UiAction::RemoveTrackFromPlaylist {
                    playlist_id: "p.editable".into(),
                    track_id: "12345".into(),
                    position: 2,
                })
            );

            let nonpublic_track = track_table::TrackMenuTarget {
                id: "i.private".into(),
                fallback_library_id: Some("i.private".into()),
                artist_action: None,
                album_action: None,
                playlist_remove: None,
            };
            win.open_track_menu_at(None, gdk::Rectangle::new(10, 10, 1, 1), &nonpublic_track);
            let track_stack = popover_stack(&track_pop);
            let track_actions = track_stack
                .child_by_name("actions")
                .and_downcast::<gtk::Box>()
                .unwrap();
            let track_labels = collect_box_labels(&track_actions);
            assert!(!track_labels.contains(&"Remove from Playlist".to_string()));
            assert!(!track_labels.contains(&"Create Station".to_string()));
            assert!(!track_labels.contains(&"Copy Link".to_string()));
            assert!(!track_labels.contains(&"Copy Embed Code".to_string()));
            assert_zero_separators(&track_actions);

            // When truly zero editable playlists exist, placeholder uses dedicated uniform menu CSS.
            win.set_sidebar_playlists(&[]);
            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Playlist {
                    id: "pl.editorial1".into(),
                    title: "Editorial".into(),
                    is_library_playlist: false,
                    is_favorite_songs: false,
                    show_open_playlist: false,
                },
            );
            let ed_labels = collect_menu_labels(&pop);
            assert!(
                ed_labels.contains(&"Copy Link".to_string())
                    && !ed_labels.contains(&"Copy Embed Code".to_string()),
                "public catalog playlist `pl.*` must expose Copy Link without Copy Embed Code: {ed_labels:?}"
            );
            let placeholder = menu
                .cascading_playlists
                .last_child()
                .and_downcast::<gtk::Label>()
                .expect("empty playlist submenu placeholder");
            assert!(placeholder.has_css_class("hesper-context-menu-placeholder"));
            assert!(!placeholder.has_css_class("dim-label"));

            // Library song on /library/songs mapped to public catalog ID strictly shows official 8 items (including Create Station & View Credits with info-circle icon).
            win.navigate_to(SidebarPage::LibrarySongs);
            win.set_track_row_library_id("67890", Some("i.private"));
            win.open_track_menu_at(None, gdk::Rectangle::new(10, 10, 1, 1), &nonpublic_track);
            let track_actions = popover_stack(&track_pop)
                .child_by_name("actions")
                .and_downcast::<gtk::Box>()
                .unwrap();
            let mapped_labels = collect_box_labels(&track_actions);
            assert_eq!(
                mapped_labels,
                vec![
                    "Pin Song",
                    "Remove from Library",
                    "Add to Playlist",
                    "Play Next",
                    "Play Last",
                    "Create Station",
                    "Favorite",
                    "View Credits",
                ]
            );
            assert_zero_separators(&track_actions);
            // Search omits navigation even with both links available. Home retains both.
            win.set_signed_in(true);
            win.navigate_to(SidebarPage::Search);
            let catalog_song_with_nav = track_table::TrackMenuTarget {
                id: "67890".into(),
                fallback_library_id: Some("i.private".into()),
                artist_action: Some(UiAction::OpenTrackRelated {
                    track_id: "67890".into(),
                    kind: SearchResultKind::Artist,
                    title: "Artist".into(),
                    artist: "Artist".into(),
                }),
                album_action: Some(UiAction::OpenTrackRelated {
                    track_id: "67890".into(),
                    kind: SearchResultKind::Album,
                    title: "Album".into(),
                    artist: "Artist".into(),
                }),
                playlist_remove: None,
            };
            win.open_track_menu_at(
                None,
                gdk::Rectangle::new(10, 10, 1, 1),
                &catalog_song_with_nav,
            );
            let catalog_labels = collect_box_labels(&track_actions);
            assert_eq!(
                catalog_labels,
                vec![
                    "Pin Song",
                    "Remove from Library",
                    "Add to Playlist",
                    "Play Next",
                    "Play Last",
                    "Create Station",
                    "Favorite",
                    "Suggest Less",
                    "View Credits",
                    "Copy Link",
                ]
            );
            assert!(!catalog_labels.contains(&"Copy Embed Code".to_string()));
            assert_zero_separators(&track_actions);
            win.navigate_to(SidebarPage::Home);
            win.open_track_menu_at(
                None,
                gdk::Rectangle::new(10, 10, 1, 1),
                &catalog_song_with_nav,
            );
            let home_labels = collect_box_labels(&track_actions);
            assert!(home_labels.contains(&"Go to Artist".into()));
            assert!(home_labels.contains(&"Go to Album".into()));
            win.navigate_to(SidebarPage::LibrarySongs);
            win.open_track_menu_at(None, gdk::Rectangle::new(10, 10, 1, 1), &nonpublic_track);
            let credits_button = track_actions
                .first_child()
                .and_then(|mut child| {
                    loop {
                        if let Some(button) = child.downcast_ref::<gtk::Button>()
                            && button_menu_label(button).as_deref() == Some("View Credits")
                        {
                            return Some(button.clone());
                        }
                        child = child.next_sibling()?;
                    }
                })
                .expect("library track should expose View Credits");
            assert_eq!(
                button_menu_icon_name(&credits_button).as_deref(),
                Some("hesper-credits-symbolic")
            );
            while rx.try_recv().is_ok() {}
            credits_button.emit_clicked();
            assert_eq!(
                rx.try_recv().ok(),
                Some(UiAction::OpenTrackInfo {
                    track_id: "i.private".into(),
                })
            );
            win.close();
        });
    }

    #[test]
    fn entity_context_menu_builds_real_actions_with_icons_for_playlist_album_and_artist() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            am_core::set_active_language(am_core::AppLanguage::En);
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperContextMenuTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let rx = win.action_receiver();
            while rx.try_recv().is_ok() {}

            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Playlist {
                    id: "123".into(),
                    title: "Late Night".into(),
                    is_library_playlist: true,
                    is_favorite_songs: false,
                    show_open_playlist: true,
                },
            );
            let pop = win.entity_context_menu_popover().expect("popover mounted");
            assert!(
                !pop.has_arrow(),
                "context menu popover should omit the sharp pointer triangle"
            );
            let entries = collect_menu_entries(&pop);
            assert_eq!(
                entries.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>(),
                vec![
                    "Pin Playlist",
                    "Add to Playlist",
                    "Play Next",
                    "Play Last",
                    "Favorite",
                    "Suggest Less",
                    "Copy Link",
                ]
            );
            assert!(
                entries.iter().all(|(_, icon)| icon.is_some()),
                "every entity menu action should carry a right-aligned symbolic icon"
            );
            assert_eq!(
                entries.last().and_then(|(_, icon)| icon.as_deref()),
                Some("hesper-link-symbolic"),
                "Copy Link should use the symbolic link icon"
            );
            pop.popdown();

            // Pinning flips label to Unpin Playlist and uses the unified Chinese wording.
            win.set_pinned_playlists(&["p.mix1".into()]);
            am_core::set_active_language(am_core::AppLanguage::ZhCn);
            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Playlist {
                    id: "p.mix1".into(),
                    title: "Late Night".into(),
                    is_library_playlist: true,
                    is_favorite_songs: false,
                    show_open_playlist: false,
                },
            );
            let zh_pl_labels = collect_menu_labels(&pop);
            assert_eq!(
                zh_pl_labels,
                vec![
                    "取消置顶播放列表",
                    "添加到歌单",
                    "插播",
                    "最后播放",
                    "个人收藏",
                    "减少推荐",
                ]
            );
            pop.popdown();
            am_core::set_active_language(am_core::AppLanguage::En);

            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Album {
                    id: "321".into(),
                    title: "Saved Album".into(),
                    subtitle: "Artist".into(),
                    in_library: true,
                    show_go_to_album: true,
                },
            );
            assert_eq!(
                collect_menu_labels(&pop),
                vec![
                    "Pin Album",
                    "Remove from Library",
                    "Add to Playlist",
                    "Play Next",
                    "Play Last",
                    "Favorite",
                    "Suggest Less",
                    "Copy Link",
                ]
            );
            pop.popdown();

            win.set_pinned_albums(&["l.alb1".into()]);
            win.set_collection_favorite("l.alb1", true);
            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Album {
                    id: "l.alb1".into(),
                    title: "Saved Album".into(),
                    subtitle: "Artist".into(),
                    in_library: true,
                    show_go_to_album: false,
                },
            );
            let album_hdr_labels = collect_menu_labels(&pop);
            // Favorited album omits Suggest Less, matching Apple Music Web.
            assert_eq!(
                album_hdr_labels,
                vec![
                    "Unpin Album",
                    "Remove from Library",
                    "Add to Playlist",
                    "Play Next",
                    "Play Last",
                    "Undo Favorite",
                ]
            );
            pop.popdown();

            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Station {
                    id: "ra.12345".into(),
                    url: None,
                },
            );
            let station_entries = collect_menu_entries(&pop);
            assert_eq!(
                station_entries
                    .iter()
                    .map(|(l, _)| l.as_str())
                    .collect::<Vec<_>>(),
                vec!["Copy Link"]
            );
            assert_eq!(
                station_entries[0].1.as_deref(),
                Some("hesper-link-symbolic")
            );
            pop.popdown();

            win.set_signed_in(false);
            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Artist {
                    id: "1001".into(),
                    catalog_id: Some("1001".into()),
                    title: "Artist".into(),
                    is_favorite: None,
                    show_play_actions: true,
                    show_go_to_artist: true,
                    show_suggest_less: true,
                },
            );
            assert_eq!(collect_menu_labels(&pop), vec!["Copy Link"]);
            pop.popdown();

            win.set_signed_in(true);
            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Artist {
                    id: "r.art1".into(),
                    catalog_id: Some("1001".into()),
                    title: "(G)I-DLE".into(),
                    is_favorite: Some(false),
                    show_play_actions: true,
                    show_go_to_artist: true,
                    show_suggest_less: true,
                },
            );
            let artist_entries = collect_menu_entries(&pop);
            assert_eq!(
                artist_entries
                    .iter()
                    .map(|(l, _)| l.as_str())
                    .collect::<Vec<_>>(),
                vec![
                    "Pin Artist",
                    "Create Station",
                    "Favorite",
                    "Suggest Less",
                    "Copy Link"
                ]
            );
            assert_eq!(
                artist_entries[1].1.as_deref(),
                Some("hesper-station-symbolic")
            );
            pop.popdown();

            // Artist detail shares the same action set, omitting pin for catalog-only IDs and exposing Suggest Less when unfavorited.
            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Artist {
                    id: "1001".into(),
                    catalog_id: Some("1001".into()),
                    title: "(G)I-DLE".into(),
                    is_favorite: Some(false),
                    show_play_actions: false,
                    show_go_to_artist: false,
                    show_suggest_less: true,
                },
            );
            assert_eq!(
                collect_menu_labels(&pop),
                vec!["Create Station", "Favorite", "Suggest Less", "Copy Link"]
            );
            pop.popdown();

            // Library artist menu reflects pin, sign-in, favorite, and public-link state.
            win.set_pinned_artists(&["r.art1".into()]);
            am_core::set_active_language(am_core::AppLanguage::ZhCn);
            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Artist {
                    id: "r.art1".into(),
                    catalog_id: Some("1001".into()),
                    title: "(G)I-DLE".into(),
                    is_favorite: Some(true),
                    show_play_actions: false,
                    show_go_to_artist: false,
                    show_suggest_less: false,
                },
            );
            let zh_labels = collect_menu_labels(&pop);
            assert_eq!(
                zh_labels,
                vec!["取消置顶艺人", "创建电台", "取消收藏", "拷贝链接"]
            );
            pop.popdown();
            am_core::set_active_language(am_core::AppLanguage::En);
            win.close();
        });
    }

    #[test]
    fn playlist_submenu_placeholder_matches_action_item_alignment_and_metrics() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            am_core::set_active_language(am_core::AppLanguage::ZhCn);
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperSubmenuPlaceholderAlign")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            win.set_signed_in(true);
            win.set_sidebar_playlists(&[]);

            let sub_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
            sub_box.add_css_class("hesper-context-menu");
            let new_lbl = context_menu_label(am_core::tr("New Playlist"));
            let new_btn =
                context_menu_action_button(&new_lbl, &context_menu_icon("list-add-symbolic"));
            sub_box.append(&new_btn);
            let empty_lbl = context_menu_placeholder_label(am_core::tr("No playlists available"));
            sub_box.append(&empty_lbl);

            let pop = gtk::Popover::builder()
                .child(&sub_box)
                .has_arrow(false)
                .build();
            pop.add_css_class("hesper-context-menu");
            pop.set_parent(&win);
            sub_box.size_allocate(&gtk::Allocation::new(0, 0, 180, 72), -1);
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }

            let new_btn_b = new_btn.compute_bounds(&sub_box).unwrap();
            let new_lbl_b = new_lbl.compute_bounds(&sub_box).unwrap();
            let empty_b = empty_lbl.compute_bounds(&sub_box).unwrap();
            assert!(
                (new_lbl_b.x() - (empty_b.x() + 8.0)).abs() <= 1.0,
                "placeholder text start ({}) must align with action label x ({})",
                empty_b.x() + 8.0,
                new_lbl_b.x()
            );
            assert!(
                (empty_b.height() - new_btn_b.height()).abs() <= 2.0,
                "placeholder height ({}) should match action item height ({})",
                empty_b.height(),
                new_btn_b.height()
            );
            assert!(
                empty_b.height() <= 30.0,
                "placeholder height ({}) must stay compact",
                empty_b.height()
            );
            pop.unparent();
            am_core::set_active_language(am_core::AppLanguage::En);
            win.close();
        });
    }
}
