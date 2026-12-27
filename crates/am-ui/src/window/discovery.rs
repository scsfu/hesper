use super::collection::build_track_list_row;
use super::*;

const CATEGORY_ARTWORK_ASPECT: f64 = 16.0 / 9.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CardGeometry<'a> {
    GridSquare,
    HeroPoster,
    HeroSquareComposite,
    WideHero {
        radio_badge: Option<&'a str>,
        composite: bool,
    },
}

fn discovery_action(item: &DiscoveryCardItem) -> UiAction {
    match &item.kind {
        DiscoveryCardKind::Browse(target) => UiAction::OpenBrowseCategory {
            title: item.title.clone(),
            target: target.clone(),
        },
        DiscoveryCardKind::RadioEpisode(url) => UiAction::OpenRadioEpisode {
            title: item.title.clone(),
            url: url.clone(),
        },
        DiscoveryCardKind::AppleMusic(url) => UiAction::OpenAppleMusic(url.clone()),
        _ => UiAction::OpenDiscoveryItem(item.clone()),
    }
}

impl HesperWindow {
    /// 绑定并渲染「主页（Home）」个性化推荐货架（首栏 Hero 竖版海报 + 其余方卡货架）。
    pub fn set_home_data(&self, vm: &HomePageViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        clear_box_children(&imp.home_shelves_box);
        imp.home_loaded_once.set(true);
        imp.home_status_label.set_label(&vm.status_message);

        if !vm.signed_in && !imp.signed_in.get() {
            imp.home_stack.set_visible_child_name("signed_out");
            return;
        }
        if vm.shelves.is_empty() {
            imp.home_stack.set_visible_child_name("empty");
            return;
        }
        self.populate_discovery_shelves(&imp.home_shelves_box, &vm.shelves);
        imp.home_stack.set_visible_child_name("content");
    }

    /// 绑定并渲染「新发现（New）」流派筛选胶囊、编辑精选货架及 Top Songs/Albums/Playlists 榜单。
    pub fn set_new_data(&self, vm: &NewPageViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        *imp.selected_new_genre_id.borrow_mut() = vm.selected_genre_id.clone();
        imp.new_status_label.set_label(&vm.status_message);

        clear_box_children(&imp.new_genres_box);
        let has_genres = !vm.genres.is_empty();
        imp.new_genres_section.set_visible(has_genres);
        if has_genres {
            let append_genre_chip = |label: &str, gid: Option<String>, selected: bool| {
                let btn = gtk::Button::builder()
                    .label(label)
                    .focus_on_click(false)
                    .build();
                btn.add_css_class("flat");
                btn.add_css_class("hesper-genre-chip");
                if selected {
                    btn.add_css_class("is-selected");
                }
                let tx = imp.action_tx.clone();
                let target_gid = gid;
                btn.connect_clicked(move |_| {
                    let _ = tx.try_send(UiAction::LoadNew {
                        force: false,
                        genre_id: target_gid.clone(),
                    });
                });
                imp.new_genres_box.append(&btn);
            };
            append_genre_chip(
                am_core::tr("All Genres"),
                None,
                vm.selected_genre_id.is_none(),
            );
            for g in &vm.genres {
                let selected = vm.selected_genre_id.as_deref() == Some(g.id.as_str());
                append_genre_chip(&g.name, Some(g.id.clone()), selected);
            }
        }

        clear_box_children(&imp.new_shelves_box);
        self.populate_discovery_shelves(&imp.new_shelves_box, &vm.shelves);

        clear_list_box(&imp.new_top_songs_list);
        imp.new_top_songs_section
            .set_visible(!vm.top_songs.is_empty());
        for (idx, track) in vm.top_songs.iter().enumerate() {
            let row = build_track_list_row(
                track,
                self,
                self.create_track_row_thumb(&track.track_id, track.artwork_url.as_deref(), false),
                UiAction::PlayNewChartSongs { start_index: idx },
            );
            imp.new_top_songs_list.append(&row);
        }

        clear_box_children(imp.new_top_albums_box.upcast_ref());
        imp.new_top_albums_section
            .set_visible(!vm.top_albums.is_empty());
        if !vm.top_albums.is_empty() {
            self.append_square_discovery_cards(imp.new_top_albums_box.upcast_ref(), &vm.top_albums);
        }

        clear_box_children(imp.new_top_playlists_box.upcast_ref());
        imp.new_top_playlists_section
            .set_visible(!vm.top_playlists.is_empty());
        if !vm.top_playlists.is_empty() {
            self.append_square_discovery_cards(
                imp.new_top_playlists_box.upcast_ref(),
                &vm.top_playlists,
            );
        }

        let is_empty = vm.shelves.is_empty()
            && vm.top_songs.is_empty()
            && vm.top_albums.is_empty()
            && vm.top_playlists.is_empty();
        imp.new_stack
            .set_visible_child_name(if is_empty { "empty" } else { "content" });
    }

    /// 渲染广播页的直播、点播、节目及编辑推荐。
    pub fn set_radio_data(&self, vm: &RadioPageViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        imp.radio_status_label.set_label(&vm.status_message);
        imp.radio_guest_banner
            .set_visible(!vm.signed_in && !imp.signed_in.get());

        clear_box_children(&imp.radio_shelves_box);
        self.populate_discovery_shelves(&imp.radio_shelves_box, &vm.shelves);

        let is_empty = vm.shelves.is_empty();
        imp.radio_stack
            .set_visible_child_name(if is_empty { "empty" } else { "content" });
    }

    /// 搜索页独立的类别浏览网格，按可用宽度排列，最多五列。
    pub fn set_search_landing(&self, vm: &SearchLandingViewModel) {
        let imp = self.imp();
        self.prune_dead_thumb_slots();
        imp.search_landing_status_label
            .set_label(&vm.status_message);
        imp.search_landing_status_label
            .set_visible(vm.categories.is_empty());

        clear_flow_box(&imp.search_categories_grid);
        imp.search_categories_grid
            .add_css_class("hesper-cover-grid");
        imp.search_categories_section
            .set_visible(!vm.categories.is_empty());
        for cat in &vm.categories {
            let btn = self.build_category_card_button(cat);
            imp.search_categories_grid.insert(&btn, -1);
            if let Some(fb_child) = btn.parent().and_downcast::<gtk::FlowBoxChild>() {
                fb_child.set_focusable(false);
                fb_child.set_halign(gtk::Align::Fill);
                fb_child.set_hexpand(true);
            }
        }

        if imp.search_entry.text().trim().is_empty() {
            imp.search_results_stack.set_visible_child_name("landing");
        }
    }

    /// 绑定并推入搜索类别或广播下钻详情页。
    pub fn present_browse_drilldown(&self, vm: &BrowseDrilldownViewModel) {
        self.begin_detail_request();
        let imp = self.imp();
        self.prune_dead_thumb_slots();

        imp.browse_drilldown_title_label.set_label(&vm.title);
        imp.browse_drilldown_subtitle_label.set_label(&vm.subtitle);
        imp.browse_drilldown_subtitle_label
            .set_visible(!vm.subtitle.trim().is_empty());

        clear_box_children(&imp.browse_drilldown_shelves_box);
        let banner = vm
            .hero_artwork_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let description = vm
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if banner.is_some() || description.is_some() {
            let header = gtk::Box::new(gtk::Orientation::Vertical, 12);
            header.add_css_class("hesper-radio-header");
            if let Some(url) = banner {
                let artwork = HesperArtworkFrame::new();
                artwork.set_responsive_dimensions(160, 1200, 40, 300, Some(4.0));
                artwork.add_css_class("hesper-wide-hero-art");
                artwork.set_valign(gtk::Align::Start);
                self.watch_thumbnail(&artwork);
                self.bind_frame_to_url(&artwork, url, 1200);
                header.append(&artwork);
            }
            if let Some(text) = description {
                let intro = gtk::Label::builder()
                    .label(text)
                    .xalign(0.0)
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .width_chars(1)
                    .max_width_chars(80)
                    .build();
                header.append(&intro);
            }
            imp.browse_drilldown_shelves_box.append(&header);
        }
        // A room is a single collection. Use the page title and let the
        // station grid wrap instead of adding a duplicate heading and rail.
        if let [shelf] = vm.shelves.as_slice()
            && !shelf.items.is_empty()
            && shelf
                .items
                .iter()
                .all(|item| item.kind == DiscoveryCardKind::Station)
        {
            let grid: CoverGrid = glib::Object::new();
            grid.add_css_class("hesper-cover-grid");
            self.append_square_discovery_cards(grid.upcast_ref(), &shelf.items);
            imp.browse_drilldown_shelves_box.append(&grid);
        } else {
            self.populate_discovery_shelves(&imp.browse_drilldown_shelves_box, &vm.shelves);
        }

        clear_list_box(&imp.browse_drilldown_songs_list);
        imp.browse_drilldown_songs_section
            .set_visible(!vm.songs.is_empty());
        for (idx, track) in vm.songs.iter().enumerate() {
            let row = build_track_list_row(
                track,
                self,
                self.create_track_row_thumb(&track.track_id, track.artwork_url.as_deref(), false),
                UiAction::PlayDrilldownSongs { start_index: idx },
            );
            imp.browse_drilldown_songs_list.append(&row);
        }

        let is_empty = vm.shelves.is_empty()
            && vm.songs.is_empty()
            && banner.is_none()
            && description.is_none();
        if is_empty {
            imp.browse_drilldown_empty_status.set_title(&vm.title);
            imp.browse_drilldown_stack.set_visible_child_name("empty");
        } else {
            imp.browse_drilldown_stack.set_visible_child_name("content");
        }

        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        if prev != SidebarPage::BrowseDrilldown {
            self.push_nav_history(prev);
        }
        imp.current_detail.set(None);
        *imp.current_page.borrow_mut() = SidebarPage::BrowseDrilldown;
        self.sync_sidebar_selection(&SidebarPage::BrowseDrilldown);
        imp.content_stack.set_visible_child_name("browse_drilldown");
        imp.content_nav_page.set_title(&vm.title);
        imp.header_title.set_subtitle(&vm.subtitle);
        self.close_navigation_drawer();
        self.sync_content_header();
    }

    pub(super) fn append_catalog_result_rows(
        &self,
        list: &gtk::ListBox,
        items: &[SearchResultItem],
        make_action: fn(SearchResultItem) -> UiAction,
    ) {
        let tx = &self.imp().action_tx;
        for item in items {
            // 必须先关闭 use_markup 再设置 title/subtitle，防止含 `&` 的艺人/曲目名触发 Pango 解析错误并变空白
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(&item.title);
            row.set_subtitle(&item.subtitle);
            row.set_activatable(true);

            if item.kind == SearchResultKind::Song {
                row.add_css_class("hesper-song-action-row");
                row.set_title_lines(1);
                row.set_subtitle_lines(1);
                if let Some(header) = row.first_child() {
                    let mut sibling = header.first_child();
                    while let Some(part) = sibling {
                        sibling = part.next_sibling();
                        if part.has_css_class("title") {
                            let mut child = part.first_child();
                            while let Some(node) = child {
                                child = node.next_sibling();
                                if let Some(label) = node.downcast_ref::<gtk::Label>() {
                                    label.set_single_line_mode(true);
                                    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                                    label.set_wrap(false);
                                    label.set_lines(1);
                                }
                            }
                            break;
                        }
                    }
                }
                self.register_track_row_widget(&item.id, row.upcast_ref());
                let thumb =
                    self.create_track_row_thumb(&item.id, item.artwork_url.as_deref(), true);
                row.add_prefix(&thumb);
            } else if item.artwork_url.is_some() {
                let thumb =
                    self.create_bound_thumb(item.artwork_url.as_deref(), 40, "hesper-drawer-thumb");
                row.add_prefix(&thumb);
            } else {
                let icon_name = match item.kind {
                    SearchResultKind::Song => "audio-x-generic-symbolic",
                    SearchResultKind::Album => "media-optical-symbolic",
                    SearchResultKind::Playlist => "view-list-symbolic",
                    SearchResultKind::Artist => "audio-input-microphone-symbolic",
                };
                row.add_prefix(&gtk::Image::from_icon_name(icon_name));
            }

            if let Some(dur) = item.duration_ms {
                let dur_label = gtk::Label::builder()
                    .label(format_duration_ms(dur))
                    .valign(gtk::Align::Center)
                    .build();
                dur_label.add_css_class("caption");
                dur_label.add_css_class("dim-label");
                row.add_suffix(&dur_label);
            }
            if item.preview_only {
                let badge = gtk::Label::builder()
                    .label(am_core::tr("Preview"))
                    .valign(gtk::Align::Center)
                    .halign(gtk::Align::Center)
                    .vexpand(false)
                    .hexpand(false)
                    .build();
                badge.add_css_class("hesper-preview-badge");
                row.add_suffix(&badge);
            }

            if item.kind == SearchResultKind::Song {
                let default_metadata = TrackRowMetadata::default();
                let target = self.track_menu_target(&track_table::TrackTableRow {
                    track_id: &item.id,
                    title: &item.title,
                    artist: &item.subtitle,
                    album: item.track_row.as_ref().map_or("", |r| r.album.as_str()),
                    duration_ms: item.duration_ms,
                    artwork_url: item.artwork_url.as_deref(),
                    metadata: item
                        .track_row
                        .as_ref()
                        .map_or(&default_metadata, |r| &r.row_metadata),
                });
                let more_btn = self.build_track_menu(target.clone(), None);
                row.add_suffix(&more_btn);
                let row_weak = row.downgrade();
                self.attach_right_click_menu(&row, move |win, rect| {
                    let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
                    win.open_track_menu_at(anchor.as_ref(), rect, &target);
                });
            } else {
                let ctx_item = item.clone();
                self.attach_right_click_menu(&row, move |win, rect| {
                    if let Some(target) = win.entity_target_from_item(&ctx_item) {
                        win.open_entity_context_menu_at(rect, target);
                    }
                });
            }

            if item.kind != SearchResultKind::Song {
                let action_btn = gtk::Button::builder()
                    .icon_name("go-next-symbolic")
                    .valign(gtk::Align::Center)
                    .focus_on_click(false)
                    .build();
                action_btn.add_css_class("flat");
                action_btn.add_css_class("circular");
                action_btn.add_css_class("hesper-utility-btn");
                row.add_suffix(&action_btn);

                let tx_btn = tx.clone();
                let item_btn = item.clone();
                action_btn.connect_clicked(move |_| {
                    let _ = tx_btn.try_send(make_action(item_btn.clone()));
                });
            }

            if let Some(prefetch) = detail_prefetch_for_open(make_action(item.clone())) {
                self.wire_detail_prefetch(&row, move || Some(prefetch.clone()));
            }
            let tx_row = tx.clone();
            let item_row = item.clone();
            row.connect_activated(move |_| {
                let _ = tx_row.try_send(make_action(item_row.clone()));
            });

            list.append(&row);
        }
    }

    pub(super) fn build_cover_card_button<F>(
        &self,
        artwork_url: Option<&str>,
        title: &str,
        subtitle: &str,
        geometry: CardGeometry<'_>,
        make_action: F,
    ) -> gtk::Button
    where
        F: Fn() -> UiAction + 'static,
    {
        self.build_cover_card_button_with_frame(artwork_url, title, subtitle, geometry, make_action)
            .0
    }

    pub(super) fn build_cover_card_button_with_frame<F>(
        &self,
        artwork_url: Option<&str>,
        title: &str,
        subtitle: &str,
        geometry: CardGeometry<'_>,
        make_action: F,
    ) -> (gtk::Button, HesperArtworkFrame)
    where
        F: Fn() -> UiAction + 'static,
    {
        let (art_w, art_h, art_css, max_chars) = match geometry {
            CardGeometry::GridSquare => (COVER_CARD_PX, COVER_CARD_PX, "hesper-cover-card-art", 1),
            CardGeometry::HeroPoster => (224, 298, "hesper-hero-card-art", 22),
            CardGeometry::HeroSquareComposite => (224, 224, "hesper-hero-composite-art", 20),
            CardGeometry::WideHero {
                composite: true, ..
            } => (175, 175, "hesper-wide-composite-art", 1),
            CardGeometry::WideHero { .. } => (
                WIDE_ARTWORK_WIDTH,
                WIDE_ARTWORK_HEIGHT,
                "hesper-wide-hero-art",
                1,
            ),
        };

        let is_grid = geometry == CardGeometry::GridSquare;
        let is_wide_hero = matches!(geometry, CardGeometry::WideHero { .. });
        let is_flexible = is_grid || is_wide_hero;
        let is_composite = geometry == CardGeometry::HeroSquareComposite;
        let card_box = gtk::Box::new(gtk::Orientation::Vertical, if is_composite { 0 } else { 8 });
        if !is_flexible {
            card_box.set_size_request(art_w, -1);
            card_box.set_halign(gtk::Align::Start);
            card_box.set_hexpand(false);
        }
        if is_composite {
            card_box.add_css_class("hesper-hero-composite-card");
        }

        let thumb = self.create_bound_thumb_dimensions(artwork_url, art_w, art_h, art_css);
        let localized_sub =
            am_core::translate_ui_text(subtitle, am_core::active_language()).unwrap_or(subtitle);
        if let CardGeometry::WideHero {
            composite: true, ..
        } = geometry
        {
            card_box.append(&Self::wide_square_banner(&thumb, title, localized_sub));
        } else {
            if is_grid {
                thumb.set_responsive_dimensions(
                    COVER_MIN_SIDE,
                    art_w,
                    COVER_MIN_SIDE,
                    art_h,
                    Some(1.0),
                );
                thumb.set_halign(gtk::Align::Fill);
                thumb.set_valign(gtk::Align::Start);
            } else if is_wide_hero {
                thumb.set_responsive_dimensions(160, art_w, 1, art_h, Some(WIDE_ARTWORK_ASPECT));
                thumb.set_halign(gtk::Align::Fill);
                thumb.set_valign(gtk::Align::Start);
            } else {
                thumb.set_halign(gtk::Align::Start);
            }
            card_box.append(&thumb);
        }
        let text_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        if is_composite {
            text_box.add_css_class("hesper-hero-composite-footer");
        }

        let append_label = |text: &str, class: &str| {
            let label = gtk::Label::builder()
                .label(text)
                .xalign(0.0)
                .single_line_mode(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .width_chars(1)
                .max_width_chars(max_chars)
                .build();
            label.add_css_class(class);
            text_box.append(&label);
        };
        // Reserve all three caption lines on radio, including cards with
        // missing metadata, so the artwork remains aligned across the rail.
        let radio_badge = match geometry {
            CardGeometry::WideHero { radio_badge, .. } => radio_badge,
            _ => None,
        };
        if let Some(badge) = radio_badge {
            card_box.set_spacing(15);
            text_box.set_spacing(0);
            text_box.add_css_class("hesper-radio-caption");
            append_label(badge, "hesper-wide-composite-badge");
        }
        append_label(title, "hesper-card-title");
        if radio_badge.is_some() || !subtitle.trim().is_empty() {
            append_label(localized_sub, "hesper-card-subtitle");
        }
        if radio_badge.is_some() {
            card_box.prepend(&text_box);
        } else {
            card_box.append(&text_box);
        }

        let btn = gtk::Button::builder()
            .focus_on_click(false)
            .valign(gtk::Align::Start)
            .build();
        if is_flexible {
            btn.set_child(Some(&card_box));
        } else {
            let clamped = adw::Clamp::builder()
                .maximum_size(art_w)
                .tightening_threshold(art_w)
                .halign(gtk::Align::Start)
                .hexpand(false)
                .child(&card_box)
                .build();
            btn.set_child(Some(&clamped));
            btn.set_halign(gtk::Align::Start);
            btn.set_hexpand(false);
        }
        btn.add_css_class("flat");
        btn.add_css_class("hesper-cover-card");
        match geometry {
            CardGeometry::GridSquare => {}
            CardGeometry::WideHero {
                composite: true, ..
            } => {
                btn.add_css_class("hesper-cover-card-wide-composite");
            }
            CardGeometry::HeroPoster | CardGeometry::WideHero { .. } => {
                btn.add_css_class("hesper-cover-card-hero");
            }
            CardGeometry::HeroSquareComposite => {
                btn.add_css_class("hesper-cover-card-composite");
            }
        }

        if let Some(prefetch) = detail_prefetch_for_open(make_action()) {
            self.wire_detail_prefetch(&btn, move || Some(prefetch.clone()));
        }
        let tx_btn = self.imp().action_tx.clone();
        btn.connect_clicked(move |_| {
            let _ = tx_btn.try_send(make_action());
        });
        (btn, thumb)
    }

    pub(super) fn build_category_card_button(&self, cat: &BrowseCategoryViewModel) -> gtk::Button {
        let frame = HesperArtworkFrame::new();
        frame.set_responsive_dimensions(132, 208, 74, 117, Some(CATEGORY_ARTWORK_ASPECT));
        frame.add_css_class("hesper-category-card-frame");
        frame.set_hexpand(true);
        frame.set_halign(gtk::Align::Fill);
        frame.set_valign(gtk::Align::Fill);
        if let Some(url) = cat
            .artwork_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.watch_thumbnail(&frame);
            // The five-column FlowBox can stretch a category to 424lp at
            // 2304lp content width. Keep its full 640×360sr source at 150%.
            self.bind_frame_to_url(&frame, url, 640);
        }

        let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
        scrim.set_valign(gtk::Align::Fill);
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        scrim.set_can_target(false);
        scrim.add_css_class("hesper-category-card-scrim");

        let title_lbl = gtk::Label::new(Some(&cat.name));
        title_lbl.set_xalign(0.0);
        title_lbl.set_halign(gtk::Align::Fill);
        title_lbl.set_valign(gtk::Align::End);
        title_lbl.set_vexpand(true);
        title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_lbl.set_single_line_mode(true);
        title_lbl.set_width_chars(1);
        title_lbl.add_css_class("hesper-category-card-title");
        scrim.append(&title_lbl);

        let overlay = gtk::Overlay::new();
        overlay.set_overflow(gtk::Overflow::Hidden);
        overlay.set_hexpand(true);
        overlay.set_child(Some(&frame));
        overlay.add_overlay(&scrim);
        // Keep the inset stroke above both the artwork and the title gradient.
        let rim = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        rim.set_can_target(false);
        rim.add_css_class("hesper-category-card-rim");
        overlay.add_overlay(&rim);

        let btn = gtk::Button::builder()
            .child(&overlay)
            .focus_on_click(false)
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        btn.add_css_class("flat");
        btn.add_css_class("hesper-category-card");
        btn.set_overflow(gtk::Overflow::Hidden);

        let tx_btn = self.imp().action_tx.clone();
        let title = cat.name.clone();
        let target = cat.target.clone();
        btn.connect_clicked(move |_| {
            let _ = tx_btn.try_send(UiAction::OpenBrowseCategory {
                title: title.clone(),
                target: target.clone(),
            });
        });
        btn
    }

    fn wide_square_banner(thumb: &HesperArtworkFrame, title: &str, subtitle: &str) -> gtk::Box {
        let banner_wrap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        banner_wrap.set_layout_manager(Some(glib::Object::new::<cover_grid::WideBannerLayout>()));
        banner_wrap.set_halign(gtk::Align::Fill);
        banner_wrap.set_hexpand(true);
        banner_wrap.set_valign(gtk::Align::Start);

        let banner = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        banner.set_halign(gtk::Align::Fill);
        banner.set_hexpand(true);
        banner.set_valign(gtk::Align::Fill);
        banner.set_vexpand(true);
        banner.add_css_class("hesper-wide-composite-banner");

        // The artwork slot must shrink with the 68:39 banner. A fixed
        // 175px thumbnail overflows the banner on smaller screens.
        thumb.set_responsive_size(COVER_MIN_SIDE, 175);
        thumb.set_halign(gtk::Align::Fill);
        thumb.set_valign(gtk::Align::Fill);
        let slot = gtk::AspectFrame::new(0.0, 0.5, 1.0, false);
        slot.set_child(Some(thumb));
        banner.append(&slot);

        let meta_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        meta_box.set_hexpand(true);
        meta_box.set_valign(gtk::Align::Center);

        if !subtitle.trim().is_empty() {
            let badge_lbl = gtk::Label::new(Some(subtitle));
            badge_lbl.set_xalign(0.0);
            badge_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            badge_lbl.set_single_line_mode(true);
            badge_lbl.set_width_chars(1);
            badge_lbl.add_css_class("hesper-wide-composite-badge");
            meta_box.append(&badge_lbl);
        }

        let inner_title = gtk::Label::new(Some(title));
        inner_title.set_xalign(0.0);
        inner_title.set_wrap(true);
        inner_title.set_lines(2);
        inner_title.set_width_chars(1);
        inner_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        inner_title.add_css_class("hesper-card-title");
        meta_box.append(&inner_title);

        banner.append(&meta_box);
        banner_wrap.append(&banner);
        banner_wrap
    }

    fn append_square_discovery_cards(&self, container: &gtk::Box, items: &[DiscoveryCardItem]) {
        for item in items {
            self.append_discovery_card(container, item, CardGeometry::GridSquare);
        }
    }

    fn append_discovery_card(
        &self,
        container: &gtk::Box,
        item: &DiscoveryCardItem,
        geometry: CardGeometry<'_>,
    ) {
        let action = discovery_action(item);
        let btn = self.build_cover_card_button(
            item.artwork_url.as_deref(),
            &item.title,
            &item.subtitle,
            geometry,
            move || action.clone(),
        );
        match item.kind {
            DiscoveryCardKind::AppleMusic(_) => {
                btn.set_tooltip_text(Some(am_core::tr("Open in Apple Music")));
            }
            DiscoveryCardKind::Browse(_) => {}
            _ => self.attach_discovery_card_context_menu(&btn, item),
        }
        container.append(&btn);
    }

    fn radio_room_links(&self, items: &[DiscoveryCardItem]) -> gtk::FlowBox {
        let links = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .column_spacing(12)
            .row_spacing(12)
            .min_children_per_line(2)
            .max_children_per_line(3)
            .build();
        for item in items {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let label = gtk::Label::builder()
                .label(&item.title)
                .xalign(0.0)
                .hexpand(true)
                .single_line_mode(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .width_chars(1)
                .max_width_chars(1)
                .build();
            row.append(&label);
            let arrow = gtk::Image::from_icon_name("go-next-symbolic");
            arrow.add_css_class("dim-label");
            row.append(&arrow);
            let btn = gtk::Button::builder()
                .child(&row)
                .css_classes(["flat", "hesper-radio-room"])
                .focus_on_click(false)
                .hexpand(true)
                .build();
            let tx = self.imp().action_tx.clone();
            let action = discovery_action(item);
            btn.connect_clicked(move |_| {
                let _ = tx.try_send(action.clone());
            });
            links.insert(&btn, -1);
            if let Some(child) = btn.parent() {
                child.set_focusable(false);
            }
        }
        links
    }

    fn populate_discovery_shelves(
        &self,
        container: &gtk::Box,
        shelves: &[DiscoveryShelfViewModel],
    ) {
        for shelf in shelves {
            if shelf.items.is_empty() {
                continue;
            }
            let section = gtk::Box::new(gtk::Orientation::Vertical, 10);
            let shelf_title = am_core::translate_ui_text(&shelf.title, am_core::active_language())
                .unwrap_or(&shelf.title);
            let title_lbl = gtk::Label::new(Some(shelf_title));
            title_lbl.set_xalign(0.0);
            title_lbl.set_valign(gtk::Align::Center);
            title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            title_lbl.set_width_chars(1);
            title_lbl.set_max_width_chars(48);
            title_lbl.add_css_class("hesper-shelf-title");
            section.append(&title_lbl);

            if shelf.items.iter().all(|item| {
                matches!(
                    item.kind,
                    DiscoveryCardKind::Browse(BrowseCategoryTargetUi::Room(_))
                )
            }) {
                section.append(&self.radio_room_links(&shelf.items));
                container.append(&section);
                continue;
            }
            let scroll = if shelf.is_hero && !shelf.is_wide_hero {
                let row_box = gtk::Box::new(
                    gtk::Orientation::Horizontal,
                    cover_grid::COVER_CARD_COLUMN_SPACING,
                );
                for item in &shelf.items {
                    let geometry = if item.has_portrait_artwork {
                        CardGeometry::HeroPoster
                    } else {
                        CardGeometry::HeroSquareComposite
                    };
                    self.append_discovery_card(&row_box, item, geometry);
                }
                gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::External)
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .child(&row_box)
                    .build()
            } else {
                let rail = CoverRail::new();
                rail.set_wide(shelf.is_wide_hero);
                let radio = container == &*self.imp().radio_shelves_box;
                for item in &shelf.items {
                    let geometry = if shelf.is_wide_hero {
                        CardGeometry::WideHero {
                            radio_badge: radio.then(|| item.badge.as_deref().unwrap_or_default()),
                            composite: !item.has_wide_artwork,
                        }
                    } else {
                        CardGeometry::GridSquare
                    };
                    self.append_discovery_card(rail.upcast_ref(), item, geometry);
                }
                let scroll = gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::External)
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .child(&rail)
                    .build();
                rail.bind_scrolled_window(&scroll);
                scroll
            };
            let overlay = build_horizontal_edge_pager_overlay(&scroll, false);
            overlay.add_css_class("hesper-cover-rail");
            section.append(&overlay);
            container.append(&section);
        }
    }

    pub(super) fn append_square_cover_cards(
        &self,
        grid: &CoverGrid,
        items: &[SearchResultItem],
        make_action: fn(SearchResultItem) -> UiAction,
    ) {
        grid.add_css_class("hesper-cover-grid");
        self.append_cover_buttons(grid.upcast_ref(), items, make_action);
    }

    pub(super) fn append_cover_buttons(
        &self,
        grid: &gtk::Box,
        items: &[SearchResultItem],
        make_action: fn(SearchResultItem) -> UiAction,
    ) {
        for item in items {
            let item_clone = item.clone();
            let (btn, thumb) = self.build_cover_card_button_with_frame(
                item.artwork_url.as_deref(),
                &item.title,
                &item.subtitle,
                CardGeometry::GridSquare,
                move || make_action(item_clone.clone()),
            );
            if item.kind == SearchResultKind::Artist {
                thumb.add_css_class("hesper-search-avatar");
            }
            if matches!(
                item.kind,
                SearchResultKind::Album | SearchResultKind::Playlist
            ) {
                self.imp()
                    .collection_thumb_slots
                    .borrow_mut()
                    .entry(item.id.clone())
                    .or_default()
                    .push(thumb.downgrade());
            }
            let ctx_item = item.clone();
            self.attach_right_click_menu(&btn, move |win, rect| {
                if let Some(target) = win.entity_target_from_item(&ctx_item) {
                    win.open_entity_context_menu_at(rect, target);
                }
            });
            grid.append(&btn);
        }
    }
}

pub(super) fn shelf_click_step_px(page_size: f64) -> f64 {
    (page_size * 0.45).clamp(240.0, 440.0)
}

pub(super) fn radial_pager_alpha(
    pointer: Option<(f64, f64)>,
    center: Option<(f64, f64)>,
    can_scroll_dir: bool,
) -> f64 {
    if !can_scroll_dir {
        return 0.0;
    }
    let (Some((mx, my)), Some((bx, by))) = (pointer, center) else {
        return 0.0;
    };
    const R_OUT: f64 = 140.0;
    const R_IN: f64 = 36.0;
    let d = ((mx - bx).powi(2) + (my - by).powi(2)).sqrt();
    let t = ((R_OUT - d) / (R_OUT - R_IN)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn hold_scroll_step(
    cur: f64,
    lower: f64,
    max_val: f64,
    direction: f64,
    dt_sec: f64,
) -> Option<(f64, bool)> {
    if dt_sec <= 0.0 {
        return None;
    }
    let next = (cur + direction * 720.0 * dt_sec).clamp(lower, max_val);
    let at_edge =
        (direction < 0.0 && next <= lower + 0.5) || (direction > 0.0 && next >= max_val - 0.5);
    Some((next, at_edge))
}

pub(super) fn attach_horizontal_edge_pagers(
    overlay: &gtk::Overlay,
    scroll: &gtk::ScrolledWindow,
    compact: bool,
) {
    let build_btn = |is_start: bool| -> gtk::Button {
        let btn = gtk::Button::builder()
            .icon_name(if is_start {
                "go-previous-symbolic"
            } else {
                "go-next-symbolic"
            })
            .tooltip_text(if is_start { "Previous" } else { "Next" })
            .halign(if is_start {
                gtk::Align::Start
            } else {
                gtk::Align::End
            })
            .valign(gtk::Align::Center)
            .opacity(0.0)
            .can_target(false)
            .focus_on_click(false)
            .focusable(false)
            .build();
        if is_start {
            btn.set_margin_start(12);
        } else {
            // 右侧避让主页面纵向滚动条
            btn.set_margin_end(12);
        }
        if !compact {
            // 卡片货架按钮垂直对齐封面视觉中心
            btn.set_margin_bottom(36);
        }
        btn.add_css_class("flat");
        btn.add_css_class("circular");
        btn.add_css_class("hesper-shelf-pager-btn");
        btn.add_css_class(if is_start {
            "hesper-shelf-pager-start"
        } else {
            "hesper-shelf-pager-end"
        });
        if compact {
            btn.add_css_class("hesper-shelf-pager-btn-compact");
        }
        btn
    };

    overlay.add_css_class("hesper-horizontal-pager");
    let prev_btn = build_btn(true);
    let next_btn = build_btn(false);
    overlay.add_overlay(&prev_btn);
    overlay.add_overlay(&next_btn);

    let hadj = scroll.hadjustment();
    let pointer_pos: std::rc::Rc<std::cell::Cell<Option<(f64, f64)>>> =
        std::rc::Rc::new(std::cell::Cell::new(None));
    let prev_pressed = std::rc::Rc::new(std::cell::Cell::new(false));
    let next_pressed = std::rc::Rc::new(std::cell::Cell::new(false));
    let prev_target_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let prev_current_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let next_target_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let next_current_alpha = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let fade_tick_active = std::rc::Rc::new(std::cell::Cell::new(false));

    let button_center = |btn: &gtk::Button, ov: &gtk::Overlay| -> Option<(f64, f64)> {
        let bounds = btn.compute_bounds(ov)?;
        let w = bounds.width() as f64;
        let h = bounds.height() as f64;
        if w > 0.0 && h > 0.0 {
            Some((bounds.x() as f64 + w * 0.5, bounds.y() as f64 + h * 0.5))
        } else {
            None
        }
    };

    let sync_buttons = {
        let overlay_w = overlay.downgrade();
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let prev_pressed_c = std::rc::Rc::clone(&prev_pressed);
        let next_pressed_c = std::rc::Rc::clone(&next_pressed);
        let prev_target_c = std::rc::Rc::clone(&prev_target_alpha);
        let prev_curr_c = std::rc::Rc::clone(&prev_current_alpha);
        let next_target_c = std::rc::Rc::clone(&next_target_alpha);
        let next_curr_c = std::rc::Rc::clone(&next_current_alpha);
        let fade_active_c = std::rc::Rc::clone(&fade_tick_active);
        let adj_c = hadj.clone();
        let prev_c = prev_btn.clone();
        let next_c = next_btn.clone();
        move || {
            let max_val = (adj_c.upper() - adj_c.page_size()).max(adj_c.lower());
            let scrollable = max_val > adj_c.lower() + 2.0;
            let can_left = scrollable && adj_c.value() > adj_c.lower() + 1.0;
            let can_right = scrollable && adj_c.value() + adj_c.page_size() < adj_c.upper() - 1.0;

            let ov_opt = overlay_w.upgrade();
            let (left_center, right_center) = if let Some(ref ov) = ov_opt {
                (button_center(&prev_c, ov), button_center(&next_c, ov))
            } else {
                (None, None)
            };

            let ptr = pointer_c.get();
            let left_alpha = if can_left && prev_pressed_c.get() {
                1.0
            } else {
                radial_pager_alpha(ptr, left_center, can_left)
            };
            let right_alpha = if can_right && next_pressed_c.get() {
                1.0
            } else {
                radial_pager_alpha(ptr, right_center, can_right)
            };

            prev_target_c.set(left_alpha);
            next_target_c.set(right_alpha);
            prev_c.set_can_target(left_alpha > 0.05);
            next_c.set_can_target(right_alpha > 0.05);

            if (prev_curr_c.get() - left_alpha).abs() <= 0.005
                && (next_curr_c.get() - right_alpha).abs() <= 0.005
            {
                prev_curr_c.set(left_alpha);
                next_curr_c.set(right_alpha);
                prev_c.set_opacity(left_alpha);
                next_c.set_opacity(right_alpha);
                return;
            }

            if !fade_active_c.get()
                && let Some(ov) = ov_opt
            {
                fade_active_c.set(true);
                let prev_w = prev_c.downgrade();
                let next_w = next_c.downgrade();
                let pt_c = std::rc::Rc::clone(&prev_target_c);
                let pc_c = std::rc::Rc::clone(&prev_curr_c);
                let nt_c = std::rc::Rc::clone(&next_target_c);
                let nc_c = std::rc::Rc::clone(&next_curr_c);
                let active_c = std::rc::Rc::clone(&fade_active_c);
                let last_time: std::cell::Cell<Option<i64>> = std::cell::Cell::new(None);
                ov.add_tick_callback(move |ov, clock| {
                    let (Some(pb), Some(nb)) = (prev_w.upgrade(), next_w.upgrade()) else {
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    };
                    if !ov.is_mapped() {
                        let p_val = pt_c.get();
                        let n_val = nt_c.get();
                        pc_c.set(p_val);
                        nc_c.set(n_val);
                        pb.set_opacity(p_val);
                        nb.set_opacity(n_val);
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    }
                    let now = clock.frame_time();
                    let prev_t = match last_time.get() {
                        Some(t) => t,
                        None => {
                            last_time.set(Some(now));
                            return glib::ControlFlow::Continue;
                        }
                    };
                    last_time.set(Some(now));
                    let dt_sec = ((now - prev_t) as f64 / 1_000_000.0).clamp(0.0, 0.05);
                    if dt_sec <= 0.0 {
                        return glib::ControlFlow::Continue;
                    }
                    let k = 1.0 - (-dt_sec / 0.045).exp();
                    let step_alpha =
                        |curr_cell: &std::cell::Cell<f64>, target: f64| -> (f64, bool) {
                            let cur = curr_cell.get();
                            let next_val = cur + (target - cur) * k;
                            if (target - next_val).abs() <= 0.005 {
                                curr_cell.set(target);
                                (target, true)
                            } else {
                                curr_cell.set(next_val);
                                (next_val, false)
                            }
                        };
                    let (p_val, p_done) = step_alpha(&pc_c, pt_c.get());
                    let (n_val, n_done) = step_alpha(&nc_c, nt_c.get());
                    pb.set_opacity(p_val);
                    nb.set_opacity(n_val);
                    if p_done && n_done {
                        active_c.set(false);
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                });
            }
        }
    };
    sync_buttons();

    {
        let sync_c = sync_buttons.clone();
        hadj.connect_changed(move |_| sync_c());
    }
    {
        let sync_c = sync_buttons.clone();
        hadj.connect_value_changed(move |_| sync_c());
    }

    let motion = gtk::EventControllerMotion::new();
    motion.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let sync_c = sync_buttons.clone();
        motion.connect_enter(move |_, x, y| {
            pointer_c.set(Some((x, y)));
            sync_c();
        });
    }
    {
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let sync_c = sync_buttons.clone();
        motion.connect_motion(move |_, x, y| {
            pointer_c.set(Some((x, y)));
            sync_c();
        });
    }
    {
        let pointer_c = std::rc::Rc::clone(&pointer_pos);
        let sync_c = sync_buttons;
        motion.connect_leave(move |_| {
            pointer_c.set(None);
            sync_c();
        });
    }
    overlay.add_controller(motion);

    let anim_gen = std::rc::Rc::new(std::cell::Cell::new(0u64));
    let wire_step = |btn: &gtk::Button,
                     direction: f64,
                     press_active: std::rc::Rc<std::cell::Cell<bool>>| {
        let is_holding = std::rc::Rc::new(std::cell::Cell::new(false));
        let hold_timer: std::rc::Rc<std::cell::RefCell<Option<glib::SourceId>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));

        let gesture = gtk::GestureClick::new();
        gesture.set_button(1);
        gesture.set_propagation_phase(gtk::PropagationPhase::Capture);

        let make_stop_hold = || {
            let press_c = std::rc::Rc::clone(&press_active);
            let hold_c = std::rc::Rc::clone(&is_holding);
            let timer_c = std::rc::Rc::clone(&hold_timer);
            let gen_c = std::rc::Rc::clone(&anim_gen);
            let btn_w = btn.downgrade();
            move || {
                press_c.set(false);
                if let Some(b) = btn_w.upgrade() {
                    b.remove_css_class("is-pressed");
                }
                if let Some(id) = timer_c.borrow_mut().take() {
                    id.remove();
                }
                if hold_c.replace(false) {
                    gen_c.set(gen_c.get().wrapping_add(1));
                }
            }
        };

        {
            let scroll_w = scroll.downgrade();
            let adj_c = hadj.clone();
            let gen_c = std::rc::Rc::clone(&anim_gen);
            let press_c = std::rc::Rc::clone(&press_active);
            let hold_c = std::rc::Rc::clone(&is_holding);
            let timer_c = std::rc::Rc::clone(&hold_timer);
            let btn_w = btn.downgrade();
            gesture.connect_pressed(move |g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
                press_c.set(true);
                hold_c.set(false);
                if let Some(b) = btn_w.upgrade() {
                    b.add_css_class("is-pressed");
                }
                if let Some(id) = timer_c.borrow_mut().take() {
                    id.remove();
                }

                let scroll_w2 = scroll_w.clone();
                let adj2 = adj_c.clone();
                let gen2 = std::rc::Rc::clone(&gen_c);
                let press2 = std::rc::Rc::clone(&press_c);
                let hold2 = std::rc::Rc::clone(&hold_c);
                let timer2 = std::rc::Rc::clone(&timer_c);
                let btn_w2 = btn_w.clone();

                let sid = glib::timeout_add_local_once(
                    std::time::Duration::from_millis(220),
                    move || {
                        *timer2.borrow_mut() = None;
                        let (Some(sc), Some(b)) = (scroll_w2.upgrade(), btn_w2.upgrade()) else {
                            press2.set(false);
                            return;
                        };
                        if !press2.get() || !b.can_target() {
                            return;
                        }
                        hold2.set(true);
                        let my_gen = gen2.get().wrapping_add(1);
                        gen2.set(my_gen);
                        let last_time: std::cell::Cell<Option<i64>> = std::cell::Cell::new(None);
                        let btn_tick_w = btn_w2.clone();
                        sc.add_tick_callback(move |sc, clock| {
                            if !sc.is_mapped()
                                || !press2.get()
                                || !hold2.get()
                                || gen2.get() != my_gen
                            {
                                press2.set(false);
                                hold2.set(false);
                                if let Some(b) = btn_tick_w.upgrade() {
                                    b.remove_css_class("is-pressed");
                                }
                                return glib::ControlFlow::Break;
                            }
                            let now = clock.frame_time();
                            let prev_t = match last_time.get() {
                                Some(t) => t,
                                None => {
                                    last_time.set(Some(now));
                                    return glib::ControlFlow::Continue;
                                }
                            };
                            last_time.set(Some(now));
                            let dt_sec = ((now - prev_t) as f64 / 1_000_000.0).clamp(0.0, 0.05);
                            let lower = adj2.lower();
                            let max_val = (adj2.upper() - adj2.page_size()).max(lower);
                            let cur = adj2.value();
                            let Some((next, at_edge)) =
                                hold_scroll_step(cur, lower, max_val, direction, dt_sec)
                            else {
                                return glib::ControlFlow::Continue;
                            };
                            adj2.set_value(next);
                            if at_edge {
                                press2.set(false);
                                hold2.set(false);
                                if let Some(b) = btn_tick_w.upgrade() {
                                    b.remove_css_class("is-pressed");
                                }
                                glib::ControlFlow::Break
                            } else {
                                glib::ControlFlow::Continue
                            }
                        });
                    },
                );
                *timer_c.borrow_mut() = Some(sid);
            });
        }

        {
            let stop = make_stop_hold();
            let hold_c = std::rc::Rc::clone(&is_holding);
            let scroll_w = scroll.downgrade();
            let adj_c = hadj.clone();
            let gen_c = std::rc::Rc::clone(&anim_gen);
            let btn_w = btn.downgrade();
            gesture.connect_released(move |_, _, x, y| {
                let was_holding = hold_c.get();
                stop();
                if was_holding {
                    return;
                }
                let Some(b) = btn_w.upgrade() else {
                    return;
                };
                if x < 0.0 || y < 0.0 || x > b.width() as f64 || y > b.height() as f64 {
                    return;
                }
                let Some(sc) = scroll_w.upgrade() else {
                    return;
                };
                let start = adj_c.value();
                let step = shelf_click_step_px(adj_c.page_size());
                let max_val = (adj_c.upper() - adj_c.page_size()).max(adj_c.lower());
                let target = (start + direction * step).clamp(adj_c.lower(), max_val);
                if (target - start).abs() < 0.5 {
                    return;
                }
                let my_gen = gen_c.get().wrapping_add(1);
                gen_c.set(my_gen);
                let start_time: std::cell::Cell<Option<i64>> = std::cell::Cell::new(None);
                let adj_anim = adj_c.clone();
                let gen_anim = std::rc::Rc::clone(&gen_c);
                sc.add_tick_callback(move |sc, clock| {
                    if !sc.is_mapped() || gen_anim.get() != my_gen {
                        return glib::ControlFlow::Break;
                    }
                    let now = clock.frame_time();
                    let t0 = match start_time.get() {
                        Some(v) => v,
                        None => {
                            start_time.set(Some(now));
                            now
                        }
                    };
                    let progress = ((now - t0) as f64 / 220_000.0).clamp(0.0, 1.0);
                    let eased = 1.0 - (1.0 - progress).powi(3);
                    adj_anim.set_value(start + (target - start) * eased);
                    if progress >= 1.0 {
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                });
            });
        }
        {
            let stop = make_stop_hold();
            gesture.connect_unpaired_release(move |_, _, _, _, _| stop());
        }
        {
            let stop = make_stop_hold();
            gesture.connect_cancel(move |_, _| stop());
        }
        {
            let stop = make_stop_hold();
            btn.connect_unmap(move |_| stop());
        }
        btn.add_controller(gesture);
    };
    wire_step(&prev_btn, -1.0, prev_pressed);
    wire_step(&next_btn, 1.0, next_pressed);
}

pub(super) fn build_horizontal_edge_pager_overlay(
    scroll: &gtk::ScrolledWindow,
    compact: bool,
) -> gtk::Overlay {
    let overlay = gtk::Overlay::builder().child(scroll).build();
    attach_horizontal_edge_pagers(&overlay, scroll, compact);
    overlay
}
