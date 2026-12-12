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
        item: DiscoveryCardItem,
    },
}

#[derive(Default)]
pub(in crate::window) struct EntityContextMenuState {
    menu: OnceCell<EntityContextMenu>,
}

struct EntityContextMenu {
    popover: gtk::Popover,
    stack: gtk::Stack,
    actions: gtk::Box,
    playlists: gtk::Box,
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
                in_library: item.id.starts_with("l."),
                show_go_to_album: true,
            }),
            SearchResultKind::Playlist => Some(EntityContextTarget::Playlist {
                id: item.id.clone(),
                title: item.title.clone(),
                is_library_playlist: item.id.starts_with("p."),
                is_favorite_songs: imp.favorite_playlist_id.borrow().as_deref()
                    == Some(item.id.as_str()),
                show_open_playlist: true,
            }),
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
            DiscoveryCardKind::Station => Some(EntityContextTarget::Station { item: item.clone() }),
            DiscoveryCardKind::Song => None,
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

        popover.set_child(Some(&stack));
        win.imp().track_menu_overlay.add_overlay(&popover);

        Self {
            popover,
            stack,
            actions,
            playlists,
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

        match &target {
            EntityContextTarget::Album {
                id,
                title,
                subtitle,
                in_library,
                show_go_to_album,
            } => {
                // 组 1（资料库/置顶）：对齐 Apple Music 官方网页版专辑菜单顺序
                if *in_library {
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
                // 组 2（歌单与播放队列）：添加到歌单 → [卡片快捷播放/随机] → 插播 → 最后播放
                self.append_playlist_picker_trigger(win, id, false);
                if *show_go_to_album {
                    self.append_action(
                        win,
                        am_core::tr("Play"),
                        "media-playback-start-symbolic",
                        UiAction::PlayCollection {
                            collection_id: id.clone(),
                        },
                    );
                    self.append_action(
                        win,
                        am_core::tr("Shuffle"),
                        "media-playlist-shuffle-symbolic",
                        UiAction::ShuffleCollection {
                            collection_id: id.clone(),
                        },
                    );
                }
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
                // 组 3（个人偏好）：个人收藏/取消收藏；已收藏时对齐官方隐藏「减少推荐」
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
                // 组 4（导航与分享）：专辑详情页隐藏冗余「前往专辑」
                if *show_go_to_album {
                    let open_item = SearchResultItem {
                        id: id.clone(),
                        kind: SearchResultKind::Album,
                        title: title.clone(),
                        subtitle: subtitle.clone(),
                        artwork_url: None,
                        audio_traits: Vec::new(),
                        duration_ms: None,
                        preview_only: false,
                        track_row: None,
                    };
                    self.append_action(
                        win,
                        am_core::tr("Go to Album"),
                        "media-optical-symbolic",
                        if *in_library {
                            UiAction::OpenLibraryItem(open_item)
                        } else {
                            UiAction::OpenSearchResult(open_item)
                        },
                    );
                }
                self.append_action(
                    win,
                    am_core::tr("Copy Link"),
                    "hesper-link-symbolic",
                    UiAction::CopyCollectionLink {
                        collection_id: id.clone(),
                        is_playlist: false,
                    },
                );
            }
            EntityContextTarget::Playlist {
                id,
                title,
                is_library_playlist,
                is_favorite_songs,
                show_open_playlist,
            } => {
                // 组 1（资料库/置顶）：对齐 Apple Music 官方播放列表菜单（含「喜爱的歌曲」置顶）
                if *is_library_playlist && !id.is_empty() {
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
                } else if !is_library_playlist && !is_favorite_songs {
                    self.append_action(
                        win,
                        am_core::tr("Add to Library"),
                        "list-add-symbolic",
                        UiAction::AddPlaylistToLibrary {
                            playlist_id: id.clone(),
                        },
                    );
                }
                // 组 2（歌单与播放队列）：添加到歌单 → [卡片快捷播放/随机] → 插播 → 最后播放
                self.append_playlist_picker_trigger(win, id, true);
                if *show_open_playlist {
                    self.append_action(
                        win,
                        am_core::tr("Play"),
                        "media-playback-start-symbolic",
                        UiAction::PlayCollection {
                            collection_id: id.clone(),
                        },
                    );
                    self.append_action(
                        win,
                        am_core::tr("Shuffle"),
                        "media-playlist-shuffle-symbolic",
                        UiAction::ShuffleCollection {
                            collection_id: id.clone(),
                        },
                    );
                }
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
                if *show_open_playlist {
                    self.append_action(
                        win,
                        am_core::tr("Open Playlist"),
                        "view-list-symbolic",
                        if *is_favorite_songs {
                            UiAction::OpenFavoriteSongs
                        } else if *is_library_playlist {
                            UiAction::OpenLibraryPlaylist {
                                playlist_id: id.clone(),
                                title: title.clone(),
                            }
                        } else {
                            UiAction::OpenSearchResult(SearchResultItem {
                                id: id.clone(),
                                kind: SearchResultKind::Playlist,
                                title: title.clone(),
                                subtitle: String::new(),
                                artwork_url: None,
                                audio_traits: Vec::new(),
                                duration_ms: None,
                                preview_only: false,
                                track_row: None,
                            })
                        },
                    );
                }
                if !is_favorite_songs {
                    self.append_action(
                        win,
                        am_core::tr("Copy Link"),
                        "hesper-link-symbolic",
                        UiAction::CopyCollectionLink {
                            collection_id: id.clone(),
                            is_playlist: true,
                        },
                    );
                }
            }
            EntityContextTarget::Artist {
                id,
                catalog_id,
                title,
                is_favorite,
                show_play_actions,
                show_go_to_artist,
                show_suggest_less,
            } => {
                let canonical_artist_id = catalog_id.clone().unwrap_or_else(|| id.clone());
                let is_library_artist = id.starts_with("r.");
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
                // 卡片右键快捷播放（详情页隐藏）
                if *show_play_actions {
                    self.append_action(
                        win,
                        am_core::tr("Play"),
                        "media-playback-start-symbolic",
                        UiAction::PlayArtistContext {
                            artist_id: id.clone(),
                            name: title.clone(),
                            shuffle: false,
                        },
                    );
                    self.append_action(
                        win,
                        am_core::tr("Shuffle"),
                        "media-playlist-shuffle-symbolic",
                        UiAction::PlayArtistContext {
                            artist_id: id.clone(),
                            name: title.clone(),
                            shuffle: true,
                        },
                    );
                }
                // 组 2（电台与个人偏好）：创建电台 + 个人收藏/取消收藏 [+ 减少推荐] 同组对齐官方
                self.append_action(
                    win,
                    am_core::tr("Create Station"),
                    "hesper-station-symbolic",
                    UiAction::CreateArtistStation {
                        artist_id: canonical_artist_id.clone(),
                    },
                );
                let favorited = *is_favorite == Some(true);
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
                if *show_suggest_less && !favorited {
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
                // 组 3（导航与分享）：详情页隐藏冗余「前往艺人」
                if *show_go_to_artist {
                    let open_item = SearchResultItem {
                        id: canonical_artist_id.clone(),
                        kind: SearchResultKind::Artist,
                        title: title.clone(),
                        subtitle: String::new(),
                        artwork_url: None,
                        audio_traits: Vec::new(),
                        duration_ms: None,
                        preview_only: false,
                        track_row: None,
                    };
                    self.append_action(
                        win,
                        am_core::tr("Go to Artist"),
                        "audio-input-microphone-symbolic",
                        if canonical_artist_id.starts_with("r.") {
                            UiAction::OpenLibraryItem(open_item)
                        } else {
                            UiAction::OpenSearchResult(open_item)
                        },
                    );
                }
                self.append_action(
                    win,
                    am_core::tr("Copy Link"),
                    "hesper-link-symbolic",
                    UiAction::CopyArtistLink {
                        artist_id: canonical_artist_id,
                    },
                );
            }
            EntityContextTarget::Station { item } => {
                self.append_action(
                    win,
                    am_core::tr("Play"),
                    "media-playback-start-symbolic",
                    UiAction::OpenDiscoveryItem(item.clone()),
                );
                self.append_action(
                    win,
                    am_core::tr("Suggest Less"),
                    "hesper-suggest-less-symbolic",
                    UiAction::SuggestLessEntity {
                        kind: EntityRatingKind::Station,
                        id: item.id.clone(),
                    },
                );
                self.append_action(
                    win,
                    am_core::tr("Copy Link"),
                    "hesper-link-symbolic",
                    UiAction::CopyStationLink {
                        station_id: item.id.clone(),
                    },
                );
            }
        }

        self.stack.set_visible_child_name("actions");
        self.popover.set_pointing_to(Some(&rect));
        self.popover.popup();
    }

    fn append_action(&self, win: &HesperWindow, text: &str, icon_name: &str, action: UiAction) {
        let label = context_menu_label(text);
        let icon = context_menu_icon(icon_name);
        let button = context_menu_action_button(&label, &icon);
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
        let stack_weak = self.stack.downgrade();
        button.connect_clicked(move |_| {
            if let Some(stack) = stack_weak.upgrade() {
                stack.set_visible_child_name("playlists");
            }
        });
        self.actions.append(&button);
    }

    fn populate_playlists(&self, win: &HesperWindow, collection_id: &str, is_playlist: bool) {
        while let Some(child) = self.playlists.first_child() {
            self.playlists.remove(&child);
        }
        let playlists = win.imp().sidebar_playlists.borrow();
        let mut added = 0usize;
        for playlist in playlists.iter() {
            if is_playlist && playlist.id == collection_id {
                continue;
            }
            let label = context_menu_label(&playlist.name);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(30);
            let button = context_menu_plain_button(&label);
            let col_id = collection_id.to_owned();
            let pid = playlist.id.clone();
            let pname = playlist.name.clone();
            let win_weak = win.downgrade();
            let pop_weak = self.popover.downgrade();
            button.connect_clicked(move |_| {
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
            });
            self.playlists.append(&button);
            added += 1;
        }
        if added == 0 {
            let label = context_menu_label(am_core::tr("No playlists available"));
            label.add_css_class("dim-label");
            self.playlists.append(&label);
        }
    }
}

pub(super) fn context_menu_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build()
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
mod tests {
    use super::*;
    use am_core::AtomicClockStore;

    fn collect_menu_entries(popover: &gtk::Popover) -> Vec<(String, Option<String>)> {
        let stack = popover.child().and_downcast::<gtk::Stack>().unwrap();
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
                    id: "p.mix1".into(),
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
                    "Play",
                    "Shuffle",
                    "Play Next",
                    "Play Last",
                    "Favorite",
                    "Suggest Less",
                    "Open Playlist",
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
                "Copy Link should use the official chain-link symbolic icon"
            );
            pop.popdown();

            // Pinning flips label to Unpin Playlist and translates cleanly in zh_CN.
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
                    "拷贝链接",
                ]
            );
            pop.popdown();
            am_core::set_active_language(am_core::AppLanguage::En);

            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Album {
                    id: "l.alb1".into(),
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
                    "Play",
                    "Shuffle",
                    "Play Next",
                    "Play Last",
                    "Favorite",
                    "Suggest Less",
                    "Go to Album",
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
                    "Copy Link",
                ]
            );
            pop.popdown();

            win.open_entity_context_menu_at(
                gdk::Rectangle::new(10, 10, 1, 1),
                EntityContextTarget::Station {
                    item: DiscoveryCardItem {
                        id: "ra.12345".into(),
                        kind: DiscoveryCardKind::Station,
                        title: "Pop Station".into(),
                        subtitle: "Apple Music".into(),
                        artwork_url: None,
                        is_library: false,
                        has_portrait_artwork: false,
                        has_wide_artwork: false,
                    },
                },
            );
            let station_entries = collect_menu_entries(&pop);
            assert_eq!(
                station_entries
                    .iter()
                    .map(|(l, _)| l.as_str())
                    .collect::<Vec<_>>(),
                vec!["Play", "Suggest Less", "Copy Link"]
            );
            assert_eq!(
                station_entries[1].1.as_deref(),
                Some("hesper-suggest-less-symbolic")
            );
            assert_eq!(
                station_entries[2].1.as_deref(),
                Some("hesper-link-symbolic")
            );
            pop.popdown();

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
                    "Play",
                    "Shuffle",
                    "Create Station",
                    "Favorite",
                    "Suggest Less",
                    "Go to Artist",
                    "Copy Link",
                ]
            );
            assert_eq!(
                artist_entries[3].1.as_deref(),
                Some("hesper-station-symbolic")
            );
            pop.popdown();

            // Artist Detail header menu keeps strictly the 4 official Apple Music web items.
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

            // Library Artists detail header matches Apple Music Web: Pin --- Station + Favorite --- Copy Link.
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
}
