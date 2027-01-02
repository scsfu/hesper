use super::*;

// Keep the ordered dither in a four-pixel texture. A Cairo recording
// would replay the repeating alpha mask over the full viewport on each
// frame of the outgoing stack page.
mod tint {
    use super::*;

    #[derive(Default)]
    pub struct CollectionTint;

    #[glib::object_subclass]
    impl ObjectSubclass for CollectionTint {
        const NAME: &'static str = "HesperCollectionTint";
        type Type = super::CollectionTint;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for CollectionTint {}

    impl WidgetImpl for CollectionTint {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let (width, height) = (widget.width(), widget.height());
            if width <= 0 || height <= 0 {
                return;
            }
            let Some(window) = widget.root().and_downcast::<HesperWindow>() else {
                return;
            };
            let imp = window.imp();
            let color = imp.collection_artwork_color.get().or_else(|| {
                let tint = imp.global_palette.borrow().as_ref()?.surface_tint;
                Some((f64::from(tint.r), f64::from(tint.g), f64::from(tint.b)))
            });
            if let Some(rgb) = color {
                let texture = tint_strip(height, rgb);
                let bounds = gtk::graphene::Rect::new(0., 0., width as f32, height as f32);
                let tile = gtk::graphene::Rect::new(0., 0., 4., height as f32);
                snapshot.push_repeat(&bounds, Some(&tile));
                snapshot.append_texture(&texture, &tile);
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct CollectionTint(ObjectSubclass<tint::CollectionTint>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

fn tint_strip(height: i32, (r, g, b): (f64, f64, f64)) -> gdk::MemoryTexture {
    let [r, g, b] = [r, g, b].map(|c| (c * 255.).round() as u8);
    const BAYER: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    let mut pixels = Vec::with_capacity(height as usize * 16);
    for y in 0..height {
        let t = (f64::from(y) + 0.5) / f64::from(height);
        let value = 255.0 * 0.14 * (1.0 - t * t * (3.0 - 2.0 * t));
        for threshold in BAYER[y as usize % 4] {
            let alpha = (value + (f64::from(threshold) + 0.5) / 16.0) as u8;
            pixels.extend_from_slice(&[r, g, b, alpha]);
        }
    }
    gdk::MemoryTexture::new(
        4,
        height,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(pixels),
        16,
    )
}

fn collection_text_slot(label: &gtk::Label) -> gtk::Box {
    let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    slot.set_valign(gtk::Align::Center);
    slot.set_layout_manager(Some(CollectionTextLayout::new(0)));
    slot.append(label);
    slot
}

pub(super) struct CollectionPendingRows {
    collection_id: String,
    album_number_width: Option<i32>,
    tracks: Vec<TrackListItem>,
    base_index: usize,
    next_index: usize,
}

impl HesperWindow {
    fn set_collection_header(&self, col: &CollectionViewModel) {
        let imp = self.imp();
        let show_subtitle = !self.set_collection_artist_links(col);
        let mut metadata: Vec<String> = Vec::new();
        if show_subtitle {
            let localized_sub =
                am_core::translate_ui_text(&col.subtitle, am_core::active_language())
                    .unwrap_or(&col.subtitle);
            if !localized_sub.trim().is_empty() {
                metadata.push(localized_sub.to_owned());
            }
        }
        if let Some(album) = col.album.as_ref() {
            if let Some(genre) = album.genre.as_deref()
                && !genre.trim().is_empty()
            {
                metadata.push(genre.trim().to_owned());
            }
            if let Some(year) = album.year.as_deref()
                && !year.trim().is_empty()
            {
                metadata.push(year.trim().to_owned());
            }
        } else {
            let track_count = col.tracks.len();
            if track_count > 0 {
                metadata.push(am_core::format_song_count(track_count));
            }
            let total_duration_ms = col.tracks.iter().try_fold(0_u64, |total, track| {
                (track.duration_ms > 0).then(|| total.saturating_add(track.duration_ms))
            });
            if let Some(duration_ms) = total_duration_ms.filter(|&d| d > 0) {
                metadata.push(format_collection_duration_ms(duration_ms));
            }
        }
        imp.collection_subtitle_label
            .set_label(&metadata.join(" · "));
        imp.collection_subtitle_label.set_visible(false);

        let traits = collect_collection_audio_traits(col);
        *imp.current_collection_meta_items.borrow_mut() = (metadata.clone(), traits.clone());
        self.render_collection_metadata_flow(&metadata, &traits);
        imp.collection_info_scroll.vadjustment().set_value(0.0);
        imp.collection_info_scroll.set_visible(
            imp.collection_metadata_flow.get_visible() || imp.collection_artist_links.get_visible(),
        );

        let description = col
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        self.update_collection_description(description);

        if let Some(album) = &col.album {
            imp.collection_library_btn.set_visible(true);
            imp.collection_library_btn.set_sensitive(true);
            Self::sync_album_library_button(&imp.collection_library_btn, album.in_library);
        } else {
            let in_library = imp.current_collection_in_library.get();
            let is_fav_playlist = imp.current_collection_is_favorite_songs.get();
            let can_remove = col.can_delete == Some(true) && !is_fav_playlist;
            imp.collection_library_btn.set_visible(!is_fav_playlist);
            imp.collection_library_btn
                .set_sensitive(!in_library || can_remove);
            Self::sync_playlist_library_button(&imp.collection_library_btn, in_library, can_remove);
        }

        imp.collection_artwork_color
            .set(col.album.as_ref().and_then(|album| {
                let color = album.artwork_color.as_deref()?;
                if color.len() != 6 {
                    return None;
                }
                let rgb = u32::from_str_radix(color, 16).ok()?;
                Some((
                    f64::from(rgb >> 16) / 255.0,
                    f64::from((rgb >> 8) & 255) / 255.0,
                    f64::from(rgb & 255) / 255.0,
                ))
            }));
        imp.collection_tint.queue_draw();
    }

    pub(super) fn render_collection_metadata_flow(&self, text_items: &[String], traits: &[String]) {
        let flow = &self.imp().collection_metadata_flow;
        clear_flow_box(flow);
        let lang = am_core::active_language();
        let badges = resolve_collection_audio_badges(traits);
        let total_items = text_items.len() + badges.len();
        let mut item_idx = 0usize;

        let append_entry = |widget: &gtk::Widget, idx: usize| {
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            cell.append(widget);
            if idx + 1 < total_items {
                let sep = gtk::Label::builder()
                    .label(" · ")
                    .single_line_mode(true)
                    .valign(gtk::Align::Center)
                    .build();
                sep.add_css_class("hesper-collection-meta-sep");
                let dot = collection_text_slot(&sep);
                dot.set_valign(gtk::Align::Fill);
                cell.append(&dot);
            }
            flow.insert(&cell, -1);
            if let Some(child) = cell.parent().and_downcast::<gtk::FlowBoxChild>() {
                child.set_focusable(false);
            }
        };

        for text in text_items {
            let lbl = gtk::Label::builder()
                .label(text)
                .single_line_mode(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .valign(gtk::Align::Center)
                .build();
            lbl.add_css_class("hesper-collection-meta-item");
            let slot = collection_text_slot(&lbl);
            slot.set_valign(gtk::Align::Fill);
            append_entry(slot.upcast_ref(), item_idx);
            item_idx += 1;
        }

        for kind in &badges {
            let item = gtk::Box::new(
                gtk::Orientation::Horizontal,
                crate::quality_badge_layout::GAP,
            );
            item.add_css_class("hesper-collection-audio-badge");

            let (name, width, height) = kind.icon();
            let icon = SymbolicAspectIcon::new(name, width, height);
            icon.set_valign(gtk::Align::Fill);
            item.append(&icon);

            let label = gtk::Label::builder()
                .label(kind.label_for(lang))
                .single_line_mode(true)
                .valign(gtk::Align::Center)
                .build();
            item.append(&label);
            item.set_layout_manager(Some(CollectionTextLayout::new(item.spacing())));

            append_entry(item.upcast_ref(), item_idx);
            item_idx += 1;
        }

        flow.set_visible(total_items > 0);
    }

    pub(super) fn update_collection_description(&self, description: Option<&str>) {
        let imp = self.imp();
        let trimmed = description.map(str::trim).filter(|s| !s.is_empty());
        let Some(full_text) = trimmed else {
            imp.collection_description_expandable.set(false);
            imp.collection_description_label.set_label("");
            imp.collection_description_label.set_visible(false);
            imp.collection_description_more_label.set_visible(false);
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            imp.collection_description_row.set_tooltip_text(None);
            imp.collection_description_row.set_visible(false);
            self.sync_collection_description_truncation();
            return;
        };

        let preview: String = full_text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        imp.collection_description_label.set_label(&preview);
        imp.collection_description_label.set_visible(true);
        imp.collection_description_more_label
            .set_label(am_core::tr("More"));
        imp.collection_description_row.set_visible(true);
        self.sync_collection_description_truncation();

        let win_weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(win) = win_weak.upgrade() {
                win.sync_collection_description_truncation();
            }
        });
    }

    // Re-evaluate the full text on viewport or content changes so a wider window
    // restores the preview. Keep the artists and audio badges reachable even
    // when a long list cannot fit between a single-line title and the actions.
    fn fit_collection_header(&self, width: i32) {
        let imp = self.imp();
        let info = &imp.collection_info_scroll;
        let column = &imp.collection_meta_column;
        // An automatic scrollbar reserves its own minimum height even when
        // there is nothing to scroll. Reset it before measuring a new page.
        info.set_max_content_height(-1);
        info.set_vscrollbar_policy(gtk::PolicyType::External);
        if width <= 0 {
            return;
        }
        // GTK coalesces equal height requests across a range of widths.
        // Ink height can increase inside that range when a wrap moves a
        // descender to the next line. Remeasure at the actual viewport width.
        imp.collection_title_slot.queue_resize();
        imp.collection_description_row.queue_resize();
        let height = imp.collection_artwork.height_request();
        for (title_lines, desc_lines) in [(2, 2), (2, 1), (1, 2), (1, 1)] {
            imp.collection_title_label.set_lines(title_lines);
            imp.collection_description_label.set_lines(desc_lines);
            if column.measure(gtk::Orientation::Vertical, width).1 <= height {
                return;
            }
        }
        let overflow = column.measure(gtk::Orientation::Vertical, width).1 - height;
        let rows = info.measure(gtk::Orientation::Vertical, width).1;
        // The viewport includes the same hover insets removed by its CSS margins.
        info.set_max_content_height((rows - overflow).max(1) + info.min_content_height());
        info.set_vscrollbar_policy(gtk::PolicyType::Automatic);
    }

    pub(crate) fn sync_collection_description_truncation(&self) {
        let imp = self.imp();
        self.fit_collection_header(imp.collection_meta_column.width());
        if !imp.collection_description_row.get_visible() {
            imp.collection_description_expandable.set(false);
            imp.collection_description_more_label.set_visible(false);
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            return;
        }
        let preview = imp.collection_description_label.label();
        if preview.is_empty() {
            imp.collection_description_expandable.set(false);
            imp.collection_description_more_label.set_visible(false);
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            return;
        }

        let avail_w = imp
            .collection_meta_column
            .width()
            .max(imp.collection_description_label.width());
        let preview_truncated = if avail_w > 24 {
            let layout = imp
                .collection_description_label
                .create_pango_layout(Some(preview.as_str()));
            layout.set_width(avail_w * gtk::pango::SCALE);
            layout.set_wrap(gtk::pango::WrapMode::WordChar);
            layout.line_count() > imp.collection_description_label.lines()
        } else {
            preview.chars().count() > 110
                || imp
                    .current_collection_description
                    .borrow()
                    .as_deref()
                    .is_some_and(|s| s.contains('\n'))
        };

        imp.collection_description_expandable.set(preview_truncated);
        imp.collection_description_more_label
            .set_visible(preview_truncated);
        if preview_truncated {
            imp.collection_description_row
                .add_css_class("is-expandable");
            imp.collection_description_row
                .set_cursor_from_name(Some("pointer"));
            imp.collection_description_row
                .set_tooltip_text(Some(am_core::tr("More")));
        } else {
            imp.collection_description_row
                .remove_css_class("is-expandable");
            imp.collection_description_row.set_cursor(None);
            imp.collection_description_row.set_tooltip_text(None);
        }
    }

    pub(crate) fn build_long_text_dialog(
        &self,
        title: &str,
        subtitle: Option<&str>,
        full_text: &str,
    ) -> adw::Dialog {
        let win_h = self.height().max(520);
        let target_w = (self.width() - 48).clamp(320, 540);
        let max_dialog_h = ((f64::from(win_h) * 0.70).round() as i32).clamp(260, 560);

        let dialog = adw::Dialog::builder().content_width(target_w).build();
        dialog.add_css_class("hesper-description-dialog");
        dialog.add_css_class("hesper-m3-dialog");

        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.add_css_class("hesper-dialog-sheet-content");

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let title_col = gtk::Box::new(gtk::Orientation::Vertical, 3);
        title_col.set_hexpand(true);
        let title_lbl = gtk::Label::builder()
            .label(title)
            .tooltip_text(title)
            .width_chars(1)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .lines(2)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .build();
        title_lbl.add_css_class("hesper-dialog-title");
        title_col.append(&title_lbl);
        if let Some(sub) = subtitle.map(str::trim).filter(|s| !s.is_empty()) {
            let sub_lbl = gtk::Label::builder()
                .label(sub)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            sub_lbl.add_css_class("hesper-dialog-subtitle");
            title_col.append(&sub_lbl);
        }
        header.append(&title_col);

        let close_btn = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(am_core::tr("Close"))
            .valign(gtk::Align::Start)
            .focus_on_click(false)
            .build();
        close_btn.add_css_class("flat");
        close_btn.add_css_class("circular");
        close_btn.add_css_class("hesper-dialog-close-btn");
        let dialog_weak = dialog.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(d) = dialog_weak.upgrade() {
                d.close();
            }
        });
        header.append(&close_btn);
        root.append(&header);

        let body_lbl = gtk::Label::builder()
            .label(full_text)
            .xalign(0.0)
            .yalign(0.0)
            .valign(gtk::Align::Start)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .margin_end(12)
            .margin_top(2)
            .margin_bottom(2)
            .selectable(true)
            .build();
        body_lbl.add_css_class("hesper-dialog-body");

        // Album dialogs add a subtitle and can wrap their title. Reserve the
        // measured header, 24px sheet padding and 12px gap before capping the body.
        let content_width = target_w - 48;
        let header_h = header.measure(gtk::Orientation::Vertical, content_width).0;
        let viewport = gtk::Viewport::builder()
            .scroll_to_focus(false)
            .child(&body_lbl)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height((max_dialog_h - 48 - 12 - header_h).max(120))
            .overlay_scrolling(true)
            .hexpand(true)
            .child(&viewport)
            .build();
        root.append(&scroll);

        dialog.set_child(Some(&root));
        dialog.set_focus(Some(&close_btn));
        dialog
    }

    pub(crate) fn build_collection_description_dialog(&self) -> Option<adw::Dialog> {
        let imp = self.imp();
        let full_text = imp
            .current_collection_description
            .borrow()
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let title = imp.collection_title_label.label().to_string();
        let subtitle = imp.collection_subtitle_label.label().to_string();
        Some(self.build_long_text_dialog(&title, Some(&subtitle), &full_text))
    }

    pub(super) fn present_collection_description_dialog(&self) {
        if let Some(dialog) = self.build_collection_description_dialog() {
            dialog.present(Some(self));
        }
    }

    fn set_collection_artist_links(&self, col: &CollectionViewModel) -> bool {
        let links = &self.imp().collection_artist_links;
        clear_flow_box(links);
        if let Some(album) = &col.album {
            for (index, artist) in album.artists.iter().enumerate() {
                let separator = match album.artists.len() - index {
                    1 => "",
                    2 => " & ",
                    _ => ", ",
                };
                let fallback = if album.artists.len() == 1 {
                    &col.subtitle
                } else {
                    &artist.id
                };
                self.append_collection_artist_link(
                    artist.label(fallback),
                    separator,
                    artist.open(fallback),
                );
            }
            if album.artists.is_empty()
                && let Some(track) = col.tracks.first()
            {
                self.append_collection_artist_link(
                    &col.subtitle,
                    "",
                    UiAction::OpenTrackRelated {
                        track_id: track.track_id.clone(),
                        kind: SearchResultKind::Artist,
                        title: col.subtitle.clone(),
                        artist: col.subtitle.clone(),
                    },
                );
            }
        }
        let has_links = links.first_child().is_some();
        links.set_visible(has_links);
        has_links
    }

    fn append_collection_artist_link(&self, title: &str, separator: &str, action: UiAction) {
        let label = gtk::Label::builder()
            .label(title)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let button = gtk::Button::builder()
            .child(&collection_text_slot(&label))
            .focus_on_click(false)
            .css_classes(["flat", "hesper-album-artist"])
            .tooltip_text(title)
            .build();
        let weak = self.downgrade();
        button.connect_clicked(move |_| {
            if let Some(win) = weak.upgrade() {
                win.emit_action(action.clone());
            }
        });
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.append(&button);
        if !separator.is_empty() {
            row.append(&collection_text_slot(&gtk::Label::new(Some(separator))));
        }
        let links = &self.imp().collection_artist_links;
        links.insert(&row, -1);
        if let Some(child) = row.parent().and_downcast::<gtk::FlowBoxChild>() {
            child.set_focusable(false);
        }
    }

    fn set_collection_footer(&self, col: &CollectionViewModel) {
        let imp = self.imp();
        let album = col.album.as_ref();
        let release_date = album.and_then(|album| album.release_date.as_deref());
        let copyright = album.and_then(|album| album.copyright.as_deref());
        let track_count = album
            .and_then(|album| album.track_count)
            .map_or(col.tracks.len(), |count| count as usize);
        let duration_ms = col.tracks.iter().try_fold(0_u64, |total, track| {
            (track.duration_ms > 0).then(|| total.saturating_add(track.duration_ms))
        });
        let mut summary = am_core::format_song_count(track_count);
        if track_count == col.tracks.len()
            && let Some(duration_ms) = duration_ms.filter(|&duration| duration > 0)
        {
            summary.push_str(" · ");
            summary.push_str(&format_duration_ms(duration_ms));
        }
        let metadata = [
            release_date,
            (track_count != 0).then_some(summary.as_str()),
            copyright,
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
        imp.collection_footer_meta.set_label(&metadata);
        imp.collection_footer_meta.set_visible(!metadata.is_empty());
        let complete = album.and_then(|album| album.complete_album_id.clone());
        imp.collection_complete_btn.set_visible(complete.is_some());
        *imp.collection_complete_album.borrow_mut() = complete;
    }

    /// 补齐渐进加载的封面，不重新绑定已有静态图或重建曲目列表。
    pub fn backfill_album_artwork(
        &self,
        album_id: &str,
        poster: Option<&str>,
        motion: Option<&str>,
    ) {
        let imp = self.imp();
        if imp.current_collection_is_playlist.get()
            || imp.current_collection_id.borrow().as_deref() != Some(album_id)
        {
            return;
        }
        if imp.collection_artwork_url.borrow().is_none() && poster.is_some() {
            self.bind_static_artwork_url(&imp.collection_artwork, poster);
        }
        if motion.is_some() {
            self.bind_album_motion(motion);
        }
    }

    pub fn set_album_in_library(&self, album_id: &str, in_library: bool) {
        self.sync_search_add(SearchResultKind::Album, album_id, in_library);
        let imp = self.imp();
        if imp.current_collection_id.borrow().as_deref() == Some(album_id) {
            Self::sync_album_library_button(&imp.collection_library_btn, in_library);
        }
        if imp
            .current_artist_latest_album
            .borrow()
            .as_ref()
            .is_some_and(|album| album.id == album_id)
        {
            Self::sync_album_library_button(&imp.artist_latest_library_btn, in_library);
        }
    }

    pub(super) fn sync_album_library_button(button: &gtk::Button, in_library: bool) {
        button.set_icon_name(if in_library {
            "object-select-symbolic"
        } else {
            "list-add-symbolic"
        });
        button.set_tooltip_text(Some(if in_library {
            "Remove Album from Library"
        } else {
            "Add Album to Library"
        }));
        if in_library {
            button.add_css_class("is-in-library");
        } else {
            button.remove_css_class("is-in-library");
        }
    }

    fn sync_playlist_library_button(button: &gtk::Button, in_library: bool, can_remove: bool) {
        button.set_icon_name(if in_library {
            "object-select-symbolic"
        } else {
            "list-add-symbolic"
        });
        button.set_tooltip_text(Some(if in_library {
            "Remove Playlist from Library"
        } else {
            "Add Playlist to Library"
        }));
        if in_library {
            button.add_css_class("is-in-library");
            button.set_sensitive(can_remove);
        } else {
            button.remove_css_class("is-in-library");
        }
    }

    pub(super) fn emit_album_library_action(&self, button: &gtk::Button, album_id: String) {
        self.emit_action(if button.has_css_class("is-in-library") {
            UiAction::RemoveAlbumFromLibrary { album_id }
        } else {
            UiAction::AddAlbumToLibrary { album_id }
        });
    }

    /// 更新专辑/歌单详情视图（点播列表内任一曲目自动将该合集余曲加入队列）。
    ///
    /// 对大歌单采用小批量首屏挂载和滚动按需增量挂载，避免冷进入时阻塞主线程。
    pub fn set_collection(&self, collection: Option<&CollectionViewModel>) {
        let imp = self.imp();
        self.bind_album_motion(
            collection
                .and_then(|c| c.album.as_ref())
                .and_then(|a| a.motion_artwork_url.as_deref()),
        );
        let render_gen = imp.collection_render_gen.get().wrapping_add(1);
        imp.collection_render_gen.set(render_gen);
        *imp.collection_pending_rows.borrow_mut() = None;
        imp.collection_library_btn.set_sensitive(true);
        imp.collection_tracks_list.remove_all();
        self.prune_dead_thumb_slots();
        self.prune_track_table_widgets();
        self.prune_dead_track_row_refs();

        let Some(col) = collection else {
            imp.collection_empty_playlist.set_visible(false);
            *imp.current_collection_id.borrow_mut() = None;
            imp.current_collection_is_playlist.set(false);
            imp.current_collection_in_library.set(false);
            imp.current_collection_can_edit.set(None);
            imp.current_collection_can_delete.set(None);
            *imp.current_collection_catalog_id.borrow_mut() = None;
            *imp.current_collection_description.borrow_mut() = None;
            imp.current_collection_is_favorite_songs.set(false);
            imp.collection_library_btn.set_visible(false);
            imp.collection_more_btn.set_visible(false);
            self.update_collection_description(None);
            imp.collection_subtitle_label.set_visible(false);
            *imp.current_collection_meta_items.borrow_mut() = (Vec::new(), Vec::new());
            clear_flow_box(&imp.collection_metadata_flow);
            imp.collection_metadata_flow.set_visible(false);
            self.bind_static_artwork_url(&imp.collection_artwork, None);
            imp.collection_play_all_btn.set_sensitive(false);
            imp.collection_shuffle_btn.set_sensitive(false);
            imp.collection_queue_all_btn.set_sensitive(false);
            switch_stack_page(&imp.collection_stack, "empty", 0);
            return;
        };

        if imp.current_collection_id.borrow().as_deref() != Some(col.id.as_str()) {
            imp.collection_scroll.vadjustment().set_value(0.0);
        }
        *imp.current_collection_id.borrow_mut() = Some(col.id.clone());
        imp.current_collection_is_playlist.set(col.album.is_none());
        imp.current_collection_in_library.set(
            col.id.starts_with("l.")
                || col.id.starts_with("p.")
                || col.album.as_ref().is_some_and(|a| a.in_library),
        );
        imp.current_collection_can_edit.set(col.can_edit);
        imp.current_collection_can_delete.set(col.can_delete);
        *imp.current_collection_catalog_id.borrow_mut() = col.catalog_id.clone();
        *imp.current_collection_description.borrow_mut() = col.description.clone();
        if col.album.is_none() {
            let mut updated = false;
            if let Some(entry) = imp
                .sidebar_playlists
                .borrow_mut()
                .iter_mut()
                .find(|item| item.id == col.id)
            {
                if col.can_edit.is_some() && entry.can_edit != col.can_edit {
                    entry.can_edit = col.can_edit;
                    updated = true;
                }
                if col.can_delete.is_some() && entry.can_delete != col.can_delete {
                    entry.can_delete = col.can_delete;
                    updated = true;
                }
                if col.catalog_id.is_some() && entry.catalog_id != col.catalog_id {
                    entry.catalog_id.clone_from(&col.catalog_id);
                    updated = true;
                }
            }
            if updated {
                self.refresh_track_menu_playlists();
            }
        }
        let is_fav_playlist = col.is_favorite_songs
            || imp.favorite_playlist_id.borrow().as_deref() == Some(col.id.as_str())
            || matches!(
                col.title.trim().to_ascii_lowercase().as_str(),
                "favorite songs" | "favourite songs" | "喜爱歌曲" | "喜爱的歌曲" | "喜愛的歌曲"
            );
        imp.current_collection_is_favorite_songs
            .set(is_fav_playlist);
        imp.collection_more_btn.set_visible(false);
        self.bind_static_artwork_url(&imp.collection_artwork, col.artwork_url.as_deref());
        let display_title = if is_fav_playlist {
            am_core::tr("Favorite Songs")
        } else {
            col.title.as_str()
        };
        imp.collection_title_label.set_label(display_title);
        imp.collection_title_label
            .set_tooltip_text(Some(display_title));
        self.set_collection_header(col);
        self.set_collection_footer(col);

        let has_tracks = !col.tracks.is_empty();
        imp.collection_empty_playlist
            .set_visible(!has_tracks && col.album.is_none() && !is_fav_playlist);
        if imp.collection_empty_playlist.get_visible() {
            imp.collection_empty_playlist.set_description(
                (col.can_edit != Some(false)).then(|| {
                    am_core::tr("Right-click a song or album and choose “Add to Playlist”.")
                }),
            );
        }
        imp.collection_play_all_btn.set_sensitive(has_tracks);
        imp.collection_shuffle_btn.set_sensitive(has_tracks);
        imp.collection_queue_all_btn.set_sensitive(has_tracks);

        let album_number_width = col.album.as_ref().map(|_| {
            let max_number = col
                .tracks
                .iter()
                .enumerate()
                .map(|(idx, track)| album_track_number(track, idx))
                .max()
                .unwrap_or_default();
            self.album_number_width(max_number)
        });
        if has_tracks {
            if let Some(width) = album_number_width {
                self.append_album_track_table_header(&imp.collection_tracks_list, width);
            } else {
                self.append_track_table_header(&imp.collection_tracks_list);
            }
        }
        let initial_end = col.tracks.len().min(COLLECTION_INITIAL_BATCH);
        for (idx, track) in col.tracks[..initial_end].iter().enumerate() {
            let row = self.build_track_table_row(
                track.into(),
                album_number_width.map_or(TrackTableLayout::Songs, |width| {
                    TrackTableLayout::Album {
                        number: album_track_number(track, idx),
                        width,
                    }
                }),
                UiAction::PlayCollectionTrack {
                    collection_id: col.id.clone(),
                    track_index: idx,
                },
            );
            imp.collection_tracks_list.append(&row);
        }
        if col.tracks.len() > initial_end {
            *imp.collection_pending_rows.borrow_mut() = Some(CollectionPendingRows {
                collection_id: col.id.clone(),
                album_number_width,
                tracks: col.tracks[initial_end..].to_vec(),
                base_index: initial_end,
                next_index: 0,
            });
        }
        switch_stack_page(&imp.collection_stack, "loaded", 140);
        if imp.collection_scroll.is_mapped() {
            self.schedule_collection_rows_append();
        }
    }

    /// Append a fetched page without moving the scroll position.
    pub fn append_collection_tracks(
        &self,
        collection_id: &str,
        start_index: usize,
        tracks: &[TrackListItem],
    ) {
        let imp = self.imp();
        if imp.current_collection_id.borrow().as_deref() != Some(collection_id) {
            return;
        }
        if tracks.is_empty() {
            return;
        }
        let mapped_start = imp
            .collection_pending_rows
            .borrow()
            .as_ref()
            .filter(|pending| pending.collection_id == collection_id)
            .map_or(start_index, |pending| {
                pending.base_index + pending.tracks.len()
            });
        if mapped_start != start_index {
            return;
        }
        imp.collection_empty_playlist.set_visible(false);
        let album_number_width = if imp.current_collection_is_playlist.get() {
            None
        } else {
            let max_number = tracks
                .iter()
                .enumerate()
                .map(|(offset, track)| album_track_number(track, start_index + offset))
                .max()
                .unwrap_or_default();
            Some(self.album_number_width(max_number))
        };
        {
            let mut pending = imp.collection_pending_rows.borrow_mut();
            if let Some(pending) = pending.as_mut()
                && pending.collection_id == collection_id
                && pending.base_index + pending.tracks.len() == start_index
            {
                pending.tracks.extend_from_slice(tracks);
            } else {
                if imp.collection_tracks_list.first_child().is_none() {
                    if let Some(width) = album_number_width {
                        self.append_album_track_table_header(&imp.collection_tracks_list, width);
                    } else {
                        self.append_track_table_header(&imp.collection_tracks_list);
                    }
                }
                *pending = Some(CollectionPendingRows {
                    collection_id: collection_id.to_owned(),
                    album_number_width,
                    tracks: tracks.to_vec(),
                    base_index: start_index,
                    next_index: 0,
                });
            }
        }
        self.schedule_collection_rows_append();
    }

    pub(super) fn schedule_collection_rows_append(&self) {
        let imp = self.imp();
        if imp.collection_pending_rows.borrow().is_none()
            || imp.collection_append_queued.replace(true)
        {
            return;
        }
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(win) = weak.upgrade() {
                win.imp().collection_append_queued.set(false);
                win.maybe_append_collection_rows();
            }
        });
    }

    fn maybe_append_collection_rows(&self) -> usize {
        let imp = self.imp();
        if imp.collection_pending_rows.borrow().is_none() {
            return 0;
        }
        let adj = imp.collection_scroll.vadjustment();
        if adj.page_size() <= 0.0
            || adj.upper() - (adj.value() + adj.page_size()) > TRACK_SCROLL_PREFETCH_PX
        {
            return 0;
        }
        self.append_next_collection_rows_batch()
    }

    fn append_next_collection_rows_batch(&self) -> usize {
        let imp = self.imp();
        let (collection_id, album_number_width, base_index, start_idx, batch) = {
            let mut slot = imp.collection_pending_rows.borrow_mut();
            let Some(pending) = slot.as_mut() else {
                return 0;
            };
            let start = pending.next_index;
            let end = (start + COLLECTION_SCROLL_BATCH).min(pending.tracks.len());
            let batch = pending.tracks[start..end].to_vec();
            pending.next_index = end;
            let cid = pending.collection_id.clone();
            let width = pending.album_number_width;
            let base_index = pending.base_index;
            if pending.next_index >= pending.tracks.len() {
                *slot = None;
            }
            (cid, width, base_index, start, batch)
        };
        let list = &imp.collection_tracks_list;
        for (offset, track) in batch.iter().enumerate() {
            let global_idx = base_index + start_idx + offset;
            let row = self.build_track_table_row(
                track.into(),
                album_number_width.map_or(TrackTableLayout::Songs, |width| {
                    TrackTableLayout::Album {
                        number: album_track_number(track, global_idx),
                        width,
                    }
                }),
                UiAction::PlayCollectionTrack {
                    collection_id: collection_id.clone(),
                    track_index: global_idx,
                },
            );
            list.append(&row);
        }
        batch.len()
    }

    /// 设置集合详情空状态文案（用于「喜爱歌曲」缺省等优雅占位，严禁复用全局无选中文案）。
    pub fn set_collection_empty_state(&self, icon_name: &str, title: &str, description: &str) {
        let imp = self.imp();
        self.bind_album_motion(None);
        imp.collection_empty_playlist.set_visible(false);
        *imp.current_collection_id.borrow_mut() = None;
        self.bind_static_artwork_url(&imp.collection_artwork, None);
        imp.collection_empty_status.set_icon_name(Some(icon_name));
        imp.collection_empty_status.set_title(title);
        imp.collection_empty_status
            .set_description(Some(description));
        imp.collection_stack.set_visible_child_name("empty");
    }

    /// 绑定并展示已加载的专辑/歌单详情页，按 `target_page` 维护导航返回栈与侧边栏选中态。
    pub fn present_loaded_collection(&self, col: &CollectionViewModel, target_page: SidebarPage) {
        let imp = self.imp();
        self.set_collection(Some(col));
        if target_page == SidebarPage::PlaylistsFavorites {
            imp.collection_empty_playlist.set_visible(false);
        }
        imp.browse_drilldown_scroll.vadjustment().set_value(0.0);
        let prev = imp.current_page.borrow().clone();
        match &target_page {
            SidebarPage::Collection => {
                if prev != SidebarPage::Collection {
                    self.push_nav_history(prev);
                }
            }
            SidebarPage::PlaylistsFavorites | SidebarPage::UserPlaylist(_) => {
                *imp.last_browse_page.borrow_mut() = target_page.clone();
            }
            _ => {}
        }
        *imp.current_page.borrow_mut() = target_page.clone();
        imp.content_stack.set_visible_child_name("collection");
        imp.content_nav_page.set_title(&col.title);
        imp.header_title.set_subtitle(&col.subtitle);
        self.sync_sidebar_selection(&target_page);
        self.close_navigation_drawer();
        self.sync_content_header();
        if !imp.suppress_page_persist.get()
            && let Some(key) = target_page.persist_key()
        {
            self.emit_action(UiAction::PersistLastPage(key.to_string()));
        }
    }

    /// 详情页成功拉取到专辑/歌单封面后，同步回填资料库内存缓存并刷新对应网格卡片封面。
    pub fn backfill_collection_artwork(&self, collection_id: &str, artwork_url: &str) {
        let cid = collection_id.trim();
        let url = artwork_url.trim();
        if cid.is_empty() || url.is_empty() {
            return;
        }
        let imp = self.imp();
        {
            let mut caches = imp.library_tab_caches.borrow_mut();
            for slot in caches.iter_mut() {
                for item in &mut slot.items {
                    if item.id == cid && item.artwork_url.as_deref() != Some(url) {
                        item.artwork_url = Some(url.to_owned());
                    }
                }
            }
        }
        let live_frames: Vec<HesperArtworkFrame> = {
            let mut map = imp.collection_thumb_slots.borrow_mut();
            if let Some(slots) = map.get_mut(cid) {
                let mut frames = Vec::new();
                slots.retain(|weak| {
                    if let Some(frame) = weak.upgrade() {
                        frames.push(frame);
                        true
                    } else {
                        false
                    }
                });
                frames
            } else {
                Vec::new()
            }
        };
        for frame in live_frames {
            self.unbind_thumbnail(&frame);
            self.bind_frame_to_url(
                &frame,
                url,
                thumbnail_bucket_px(COVER_CARD_PX, COVER_CARD_PX),
            );
        }
    }

    pub(super) fn current_collection_catalog_id(&self) -> Option<String> {
        self.imp().current_collection_catalog_id.borrow().clone()
    }

    pub(super) fn current_collection_context_target(&self) -> Option<EntityContextTarget> {
        let imp = self.imp();
        let id = imp.current_collection_id.borrow().clone()?;
        let title = imp.collection_title_label.label().to_string();
        let subtitle = imp.collection_subtitle_label.label().to_string();
        if imp.current_collection_is_playlist.get() {
            let is_favorite_songs = imp.current_collection_is_favorite_songs.get()
                || imp.favorite_playlist_id.borrow().as_deref() == Some(id.as_str());
            Some(EntityContextTarget::Playlist {
                is_library_playlist: id.starts_with("p."),
                is_favorite_songs,
                show_open_playlist: false,
                id,
                title,
            })
        } else {
            Some(EntityContextTarget::Album {
                in_library: imp.current_collection_in_library.get() || id.starts_with("l."),
                show_go_to_album: false,
                id,
                title,
                subtitle,
            })
        }
    }
}

pub(super) fn build_track_list_row(
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: gtk::Overlay,
    activate_action: UiAction,
) -> adw::ActionRow {
    let rate_khz = if track.sample_rate_hz == 0 {
        String::new()
    } else if track.sample_rate_hz.is_multiple_of(1000) {
        format!(
            " · {} {}bit/{} kHz",
            track.codec,
            track.bit_depth,
            track.sample_rate_hz / 1000
        )
    } else {
        format!(
            " · {} {}bit/{:.1} kHz",
            track.codec,
            track.bit_depth,
            track.sample_rate_hz as f64 / 1000.0
        )
    };
    let subtitle = format!("{} — {}{}", track.artist, track.album, rate_khz);

    // 必须先关闭 use_markup 再设置 title/subtitle，防止 `&` 被当作 Pango 实体解析
    let row = adw::ActionRow::new();
    row.add_css_class("hesper-song-action-row");
    row.set_use_markup(false);
    row.set_title(&track.title);
    row.set_subtitle(&subtitle);
    row.set_activatable(true);

    row.add_prefix(&win.build_track_star_lead(&track.track_id, &thumb));

    let dur_label = gtk::Label::new(Some(&format_duration_ms(track.duration_ms)));
    dur_label.add_css_class("caption");
    dur_label.add_css_class("dim-label");
    row.add_suffix(&dur_label);

    let queue_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(am_core::tr("Add to Queue"))
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .build();
    queue_btn.add_css_class("flat");
    queue_btn.add_css_class("circular");
    queue_btn.add_css_class("hesper-utility-btn");
    let tx_q = win.imp().action_tx.clone();
    let id_q = track.track_id.clone();
    queue_btn.connect_clicked(move |_| {
        let _ = tx_q.try_send(UiAction::EnqueueTrack {
            track_id: id_q.clone(),
        });
    });
    row.add_suffix(&queue_btn);

    win.register_track_row_widget(&track.track_id, row.upcast_ref());
    let menu_target = win.track_menu_target(&track.into());
    let more_btn = win.build_track_menu(menu_target.clone(), None);
    row.add_suffix(&more_btn);
    let row_weak = row.downgrade();
    win.attach_right_click_menu(&row, move |win, rect| {
        let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
        win.open_track_menu_at(anchor.as_ref(), rect, &menu_target);
    });
    let tx = win.imp().action_tx.clone();
    let win_weak = win.downgrade();
    let clicked_track_id = track.track_id.clone();
    row.connect_activated(move |_| {
        if let Some(win) = win_weak.upgrade() {
            win.mark_track_loading(&clicked_track_id);
        }
        let _ = tx.try_send(activate_action.clone());
    });

    row
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CollectionAudioBadgeKind {
    DolbyAtmos,
    HiResLossless,
    Lossless,
}

impl CollectionAudioBadgeKind {
    fn icon(self) -> (&'static str, i32, i32) {
        match self {
            Self::DolbyAtmos => crate::quality_badge_layout::ATMOS,
            Self::HiResLossless | Self::Lossless => crate::quality_badge_layout::LOSSLESS,
        }
    }

    pub(super) fn label_for(self, lang: am_core::ResolvedLanguage) -> &'static str {
        match self {
            Self::DolbyAtmos => "Dolby Atmos",
            Self::HiResLossless => match lang {
                am_core::ResolvedLanguage::ZhCn => "高解析度无损",
                am_core::ResolvedLanguage::En => "Hi-Res Lossless",
            },
            Self::Lossless => match lang {
                am_core::ResolvedLanguage::ZhCn => "无损",
                am_core::ResolvedLanguage::En => "Lossless",
            },
        }
    }
}

fn collect_collection_audio_traits(col: &CollectionViewModel) -> Vec<String> {
    let Some(album) = col.album.as_ref() else {
        return Vec::new();
    };
    let mut traits = Vec::new();
    let mut push_unique = |trait_name: &str| {
        let trimmed = trait_name.trim();
        if !trimmed.is_empty() && !traits.iter().any(|existing: &String| existing == trimmed) {
            traits.push(trimmed.to_owned());
        }
    };
    for trait_name in &album.audio_traits {
        push_unique(trait_name);
    }
    for track in &col.tracks {
        for trait_name in &track.row_metadata.audio_traits {
            push_unique(trait_name);
        }
    }
    traits
}

pub(super) fn resolve_collection_audio_badges(traits: &[String]) -> Vec<CollectionAudioBadgeKind> {
    let mut has_atmos = false;
    let mut has_hi_res = false;
    let mut has_lossless = false;
    for trait_name in traits {
        match trait_name.as_str() {
            "atmos" => has_atmos = true,
            "hi-res-lossless" => has_hi_res = true,
            "lossless" => has_lossless = true,
            _ => {}
        }
    }
    let mut badges = Vec::new();
    if has_atmos {
        badges.push(CollectionAudioBadgeKind::DolbyAtmos);
    }
    if has_hi_res {
        badges.push(CollectionAudioBadgeKind::HiResLossless);
    } else if has_lossless {
        badges.push(CollectionAudioBadgeKind::Lossless);
    }
    badges
}

fn format_collection_duration_ms(ms: u64) -> String {
    let total_mins = (ms + 30_000) / 60_000;
    if total_mins == 0 {
        return format_duration_ms(ms);
    }
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
        if hours > 0 && mins > 0 {
            format!("{hours} 小时 {mins} 分钟")
        } else if hours > 0 {
            format!("{hours} 小时")
        } else {
            format!("{mins} 分钟")
        }
    } else if hours > 0 && mins > 0 {
        format!("{hours} hr {mins} min")
    } else if hours > 0 {
        format!("{hours} hr")
    } else {
        format!("{mins} min")
    }
}
