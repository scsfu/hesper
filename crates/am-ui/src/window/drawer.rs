use super::*;
use crate::artwork::ARTWORK_CROSSFADE_MS;
use crate::player_bar::TrackText;

// Only the current live row receives changing stream metadata. Ordinary
// queues can contain thousands of rows and need no extra animation widgets.
pub(super) struct LiveRow {
    track_id: String,
    title: LiveText,
    artist: LiveText,
    slide: gtk::Revealer,
    fade: gtk::Revealer,
}

struct LiveText {
    stack: gtk::Stack,
    labels: [gtk::Label; 2],
}

impl LiveText {
    fn new(style: &str) -> Self {
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(ARTWORK_CROSSFADE_MS)
            .hhomogeneous(false)
            .build();
        let labels = std::array::from_fn(|_| {
            let label = gtk::Label::builder()
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .single_line_mode(true)
                .build();
            label.add_css_class(style);
            stack.add_child(&label);
            label
        });
        Self { stack, labels }
    }

    fn update(&self, value: &str) {
        TrackText::new(&self.stack, &self.labels[0], &self.labels[1]).update(value);
    }
}

impl LiveRow {
    fn mount(meta: &gtk::Box, track: &TrackListItem) -> Self {
        let title = LiveText::new("heading");
        let artist = LiveText::new("caption");
        artist.stack.add_css_class("dim-label");
        artist.stack.set_margin_top(2);
        let fade = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::Crossfade)
            .transition_duration(ARTWORK_CROSSFADE_MS)
            .child(&artist.stack)
            .build();
        let slide = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .transition_duration(ARTWORK_CROSSFADE_MS)
            .child(&fade)
            .build();
        meta.set_spacing(0);
        meta.append(&title.stack);
        meta.append(&slide);
        let row = Self {
            track_id: track.track_id.clone(),
            title,
            artist,
            slide,
            fade,
        };
        row.update(&track.title, &track.artist);
        row
    }

    fn update(&self, title: &str, artist: &str) {
        self.title.update(title);
        self.title.stack.set_tooltip_text(Some(title));
        let show = !artist.trim().is_empty();
        if show {
            self.artist.update(artist);
        }
        self.fade.set_reveal_child(show);
        self.slide.set_reveal_child(show);
    }
}

impl HesperWindow {
    pub(super) fn sync_live_row(&self, track: Option<&am_core::TrackMetadata>) {
        let imp = self.imp();
        if imp.live_metadata.borrow().as_ref() == track {
            return;
        }
        imp.live_metadata.replace(track.cloned());
        if let Some(row) = imp.live_row.borrow().as_ref()
            && let Some(track) = track.filter(|t| t.track_id == row.track_id)
        {
            row.update(&track.title, &track.artist);
        }
    }

    /// 同步待播队列至右侧柔和抽屉 Up Next 视图（含来源标题与 `∞` 自动推荐分割行）。
    pub fn set_queue(&self, tracks: &[TrackListItem], source_header: Option<&str>) {
        let imp = self.imp();
        let has_manual = tracks.iter().any(|track| !track.is_autoplay);
        let has_autoplay = tracks.iter().any(|track| track.is_autoplay);
        if tracks.is_empty() {
            self.bind_lyrics_motion(None);
        }
        imp.queue_count.set(tracks.len());
        imp.queue_has_manual.set(has_manual);
        imp.queue_has_autoplay.set(has_autoplay);
        *imp.queue_source_header.borrow_mut() = if has_manual {
            source_header
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        } else {
            None
        };
        // A successful reorder is already visible. Acknowledge it without
        // unparenting rows, rebinding thumbnails or resetting the scroll position.
        let can_drag = !imp.playback_controls.get().shuffle;
        if can_drag
            && imp
                .active_queue_drag_group
                .borrow()
                .as_ref()
                .is_some_and(|group| group.matches_tracks(tracks))
        {
            self.sync_drawer_subtitle();
            return;
        }
        if let Some(scroller) = imp.queue_drag_scroller.get() {
            scroller.stop();
        }
        if let Some(group) = imp.active_queue_drag_group.take() {
            group.finish_drag();
        }
        imp.live_row.take();
        clear_list_box(&imp.drawer_up_next_list);
        self.prune_dead_thumb_slots();

        if tracks.is_empty() {
            imp.drawer_up_next_stack.set_visible_child_name("empty");
        } else {
            let scroll_stop: Option<Rc<dyn Fn()>> = imp.queue_drag_scroller.get().map(|scroller| {
                let scroller = Rc::clone(scroller);
                Rc::new(move || scroller.stop()) as Rc<dyn Fn()>
            });
            let drag_group = Rc::new(QueueDragGroup::new(
                tracks.to_vec(),
                scroll_stop,
                &imp.drawer_up_next_list,
            ));
            let mut autoplay_divider_inserted = false;
            for track in tracks {
                // A manual “Play Next” can follow an autoplay current track.
                // In that case the divider belongs to the upcoming recommendations.
                if track.is_autoplay
                    && !(track.is_current && has_manual)
                    && !autoplay_divider_inserted
                {
                    autoplay_divider_inserted = true;
                    let divider = build_drawer_autoplay_divider_row();
                    drag_group.register(
                        &divider,
                        Rc::new(Cell::new(QueueDropRowKind::AutoplayDivider {
                            first_autoplay_index: track.queue_index,
                        })),
                    );
                    imp.drawer_up_next_list.append(&divider);
                }
                let thumb = self.create_bound_thumb(
                    track.artwork_url.as_deref(),
                    44,
                    "hesper-drawer-thumb",
                );
                let kind = Rc::new(Cell::new(if track.is_current {
                    QueueDropRowKind::Current {
                        queue_index: track.queue_index,
                    }
                } else {
                    QueueDropRowKind::Track {
                        queue_index: track.queue_index,
                        is_autoplay: track.is_autoplay,
                    }
                }));
                let drawer_row = build_drawer_queue_row(track, self, thumb, &drag_group, &kind);
                drag_group.register(&drawer_row, kind);
                imp.drawer_up_next_list.append(&drawer_row);
            }
            if can_drag {
                *imp.active_queue_drag_group.borrow_mut() = Some(drag_group);
            }
            imp.drawer_up_next_stack.set_visible_child_name("list");
        }
        self.sync_drawer_subtitle();
    }

    /// 同步播放历史列表到右侧轻量抽屉 History 视图（支持一键重播、入队与移除）。
    pub fn set_history(&self, tracks: &[TrackListItem]) {
        let imp = self.imp();
        imp.history_count.set(tracks.len());
        clear_list_box(&imp.drawer_history_list);
        self.prune_dead_thumb_slots();

        if tracks.is_empty() {
            imp.drawer_history_stack.set_visible_child_name("empty");
        } else {
            for (idx, track) in tracks.iter().enumerate() {
                let thumb = self.create_bound_thumb(
                    track.artwork_url.as_deref(),
                    44,
                    "hesper-drawer-thumb",
                );
                let row = build_drawer_history_row(idx, track, self, thumb);
                imp.drawer_history_list.append(&row);
            }
            imp.drawer_history_stack.set_visible_child_name("list");
        }
        self.sync_drawer_subtitle();
    }

    pub(super) fn sync_drawer_subtitle(&self) {
        let imp = self.imp();
        let src_header = imp.queue_source_header.borrow().clone();
        let q_n = imp.queue_count.get();
        let h_n = imp.history_count.get();
        let autoplay_only = q_n > 0 && !imp.queue_has_manual.get() && imp.queue_has_autoplay.get();

        // 同步「待播清单」ScrolledWindow 内的来源/计数行
        if autoplay_only {
            imp.drawer_meta_box.set_visible(false);
            imp.drawer_source_label.set_visible(false);
        } else {
            imp.drawer_meta_box.set_visible(true);
            let count_label = if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
                format!("{q_n} 首歌曲")
            } else {
                let noun = if q_n == 1 { "track" } else { "tracks" };
                format!("{q_n} {noun}")
            };
            if let Some(src) = src_header {
                imp.drawer_source_label.set_label(&src);
                imp.drawer_source_label.set_visible(true);
                imp.drawer_subtitle_label
                    .set_label(&format!(" · {count_label}"));
            } else {
                imp.drawer_source_label.set_visible(false);
                imp.drawer_subtitle_label.set_label(&count_label);
            }
        }

        // 同步「播放历史」ScrolledWindow 内的计数行（与待播清单完全对称）
        let history_label = if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
            format!("{h_n} 条播放历史")
        } else {
            let noun = if h_n == 1 { "track" } else { "tracks" };
            format!("{h_n} {noun} in History")
        };
        imp.drawer_history_subtitle_label.set_label(&history_label);
        imp.drawer_history_meta_box.set_visible(h_n > 0);

        match imp.active_drawer_tab.get() {
            DrawerTab::UpNext => {
                imp.drawer_clear_btn.set_sensitive(q_n > 0);
                imp.drawer_clear_btn
                    .set_tooltip_text(Some(am_core::tr("Clear Up Next")));
            }
            DrawerTab::History => {
                imp.drawer_clear_btn.set_sensitive(h_n > 0);
                imp.drawer_clear_btn
                    .set_tooltip_text(Some(am_core::tr("Clear History")));
            }
        }
    }

    /// 展开或收起主窗口右侧 `AdwOverlaySplitView` 播放列表/历史抽屉。
    pub fn set_queue_drawer_open(&self, open: bool) {
        let imp = self.imp();
        let prev = imp.suppress_drawer_sync.replace(true);
        imp.queue_drawer_split.set_show_sidebar(open);
        imp.player_bar.set_queue_drawer_open(open);
        imp.lyrics_page.set_queue_drawer_open(open);
        imp.suppress_drawer_sync.set(prev);
    }

    pub fn is_queue_drawer_open(&self) -> bool {
        self.imp().queue_drawer_split.shows_sidebar()
    }
}

fn build_drawer_autoplay_divider_row() -> gtk::ListBoxRow {
    let row = QueueRow::create();
    row.set_activatable(false);
    row.set_selectable(false);
    row.add_css_class("hesper-drawer-divider");

    let box_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    box_row.set_valign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name("hesper-autoplay-symbolic");
    icon.set_pixel_size(14);
    icon.set_valign(gtk::Align::Center);
    icon.add_css_class("hesper-drawer-autoplay-icon");
    let label = gtk::Label::new(Some(am_core::tr("Continue Playing Similar Music")));
    label.set_xalign(0.0);
    label.set_yalign(0.5);
    label.set_valign(gtk::Align::Center);
    label.set_single_line_mode(true);
    label.add_css_class("caption-heading");
    label.add_css_class("dim-label");
    label.add_css_class("hesper-drawer-divider-label");
    let label_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    label_slot.append(&label);
    label_slot.set_layout_manager(Some(glib::Object::new::<OpticalCenterLayout>()));
    let rule = gtk::Separator::new(gtk::Orientation::Horizontal);
    rule.set_hexpand(true);
    rule.set_valign(gtk::Align::Center);
    rule.add_css_class("hesper-drawer-divider-rule");
    box_row.append(&icon);
    box_row.append(&label_slot);
    box_row.append(&rule);
    row.set_child(Some(&box_row));
    row
}

fn build_drawer_track_row(
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: HesperArtworkFrame,
    drag_group: Option<&Rc<QueueDragGroup>>,
    actions_widget: &impl IsA<gtk::Widget>,
    on_activate: impl Fn() + 'static,
) -> gtk::ListBoxRow {
    let row = if drag_group.is_some() {
        QueueRow::create()
    } else {
        gtk::ListBoxRow::new()
    };
    row.set_activatable(true);
    row.set_selectable(false);
    row.add_css_class("hesper-drawer-row");
    if track.is_current {
        row.add_css_class("hesper-drawer-row-current");
    }

    let outer = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    outer.add_css_class("hesper-drawer-row-content");
    outer.set_valign(gtk::Align::Center);
    thumb.set_valign(gtk::Align::Center);
    outer.append(&thumb);

    let meta_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    meta_box.add_css_class("hesper-drawer-meta");
    meta_box.set_hexpand(true);
    meta_box.set_valign(gtk::Align::Center);

    if track.is_current && drag_group.is_some() && am_core::is_live_track_id(&track.track_id) {
        let row = LiveRow::mount(&meta_box, track);
        if let Some(live) = win.imp().live_metadata.borrow().as_ref()
            && live.track_id == track.track_id
        {
            row.update(&live.title, &live.artist);
        }
        win.imp().live_row.replace(Some(row));
    } else {
        let title = track_table::track_title_cell(
            &track.title,
            track.row_metadata.explicit,
            Some("heading"),
        );

        let artist_lbl = gtk::Label::new(Some(&track.artist));
        artist_lbl.set_xalign(0.0);
        artist_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        artist_lbl.set_single_line_mode(true);
        artist_lbl.add_css_class("caption");
        artist_lbl.add_css_class("dim-label");

        meta_box.append(&title);
        artist_lbl.set_visible(!track.artist.trim().is_empty());
        meta_box.append(&artist_lbl);
    }
    outer.append(&meta_box);

    let trail_stack = gtk::Stack::new();
    let is_queue_row = drag_group.is_some();
    trail_stack.set_hhomogeneous(is_queue_row);
    trail_stack.set_vhomogeneous(true);
    if is_queue_row {
        trail_stack.set_width_request(38);
    }
    trail_stack.set_halign(gtk::Align::End);
    trail_stack.set_valign(gtk::Align::Center);
    trail_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    trail_stack.set_transition_duration(110);

    let live = am_core::is_live_track_id(&track.track_id);
    let duration = if live {
        "LIVE".to_owned()
    } else {
        format_duration_ms(track.duration_ms)
    };
    let dur_label = gtk::Label::new(Some(&duration));
    dur_label.set_width_request(38);
    dur_label.set_halign(gtk::Align::End);
    dur_label.set_valign(gtk::Align::Center);
    dur_label.set_xalign(1.0);
    dur_label.add_css_class("caption");
    dur_label.add_css_class("numeric");
    dur_label.add_css_class("dim-label");
    dur_label.add_css_class("hesper-drawer-duration");
    trail_stack.add_named(&dur_label, Some("duration"));

    actions_widget.as_ref().set_halign(gtk::Align::End);
    actions_widget.as_ref().set_valign(gtk::Align::Center);
    trail_stack.add_named(actions_widget, Some("actions"));
    trail_stack.set_visible_child_name("duration");
    outer.append(&trail_stack);

    let motion = gtk::EventControllerMotion::new();
    let menu_open = Rc::new(Cell::new(false));
    let pointer_inside = Rc::new(Cell::new(false));
    let drag_group_hover = drag_group.cloned();
    let sync_hover: Rc<dyn Fn()> = Rc::new({
        let row_weak = row.downgrade();
        let stack_weak = trail_stack.downgrade();
        let menu_open = Rc::clone(&menu_open);
        let pointer_inside = Rc::clone(&pointer_inside);
        move || {
            let dragging = drag_group_hover
                .as_ref()
                .is_some_and(|g| g.is_dragging.get());
            let held = menu_open.get() && !dragging;
            let hovered = pointer_inside.get() && !dragging;
            let active = held || hovered;
            if let Some(row) = row_weak.upgrade() {
                if hovered {
                    row.add_css_class("is-hovered");
                } else {
                    row.remove_css_class("is-hovered");
                }
                if held {
                    row.add_css_class("is-menu-open");
                } else {
                    row.remove_css_class("is-menu-open");
                }
            }
            if let Some(s) = stack_weak.upgrade() {
                s.set_visible_child_name(if active { "actions" } else { "duration" });
            }
        }
    });
    motion.connect_enter({
        let pointer_inside = Rc::clone(&pointer_inside);
        let sync = Rc::clone(&sync_hover);
        move |_, _, _| {
            pointer_inside.set(true);
            sync();
        }
    });
    motion.connect_leave({
        let pointer_inside = Rc::clone(&pointer_inside);
        let sync = Rc::clone(&sync_hover);
        move |_| {
            pointer_inside.set(false);
            sync();
        }
    });
    let motion_weak = motion.downgrade();
    row.add_controller(motion);

    row.set_child(Some(&outer));
    let hover_hold = track_table::RowHoverHold {
        menu_open,
        pointer_inside,
        motion: motion_weak,
        sync: sync_hover,
    };
    // Live station identifiers cannot be used in song actions.
    if !live {
        let menu_target = win.track_menu_target(&track.into());
        let row_weak = row.downgrade();
        win.attach_right_click_menu(&row, move |win, rect| {
            let anchor = row_weak.upgrade().map(|r| r.upcast::<gtk::Widget>());
            win.open_track_menu_at_with_hold(
                anchor.as_ref(),
                rect,
                &menu_target,
                Some(hover_hold.clone()),
            );
        });
    }

    let activate_cb = std::rc::Rc::new(on_activate);
    let dbl_click = gtk::GestureClick::builder().button(1).build();
    let trail_for_click = trail_stack.downgrade();
    let row_for_click = row.downgrade();
    let dbl_cb = std::rc::Rc::clone(&activate_cb);
    dbl_click.connect_pressed(move |gesture, n_press, x, y| {
        if n_press != 2 {
            return;
        }
        if let (Some(row_w), Some(trail_w)) = (row_for_click.upgrade(), trail_for_click.upgrade())
            && let Some(picked) = row_w.pick(x, y, gtk::PickFlags::DEFAULT)
            && (picked == *trail_w.upcast_ref::<gtk::Widget>() || picked.is_ancestor(&trail_w))
        {
            return;
        }
        gesture.set_state(gtk::EventSequenceState::Claimed);
        dbl_cb();
    });
    row.add_controller(dbl_click);

    row.connect_activate(move |_| {
        activate_cb();
    });
    row
}

fn build_drawer_queue_row(
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: HesperArtworkFrame,
    drag_group: &Rc<QueueDragGroup>,
    kind: &Rc<Cell<QueueDropRowKind>>,
) -> gtk::ListBoxRow {
    let remove_btn = gtk::Button::builder()
        .icon_name("list-remove-symbolic")
        .tooltip_text(am_core::tr("Remove from Up Next"))
        .valign(gtk::Align::Center)
        .halign(gtk::Align::End)
        .focus_on_click(false)
        .width_request(28)
        .height_request(28)
        .build();
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");
    remove_btn.add_css_class("hesper-drawer-action-btn");
    remove_btn.set_cursor_from_name(Some("default"));
    let remove = Rc::clone(kind);
    let tx_rm = win.imp().action_tx.clone();
    remove_btn.connect_clicked(move |_| {
        let _ = tx_rm.try_send(UiAction::RemoveQueueIndex(remove.get().queue_index()));
    });
    let activate_tx = win.imp().action_tx.clone();
    let activate = Rc::clone(kind);
    let row = build_drawer_track_row(
        track,
        win,
        thumb,
        Some(drag_group),
        &remove_btn,
        move || {
            let _ = activate_tx.try_send(UiAction::PlayQueueIndex(activate.get().queue_index()));
        },
    );
    if !win.imp().playback_controls.get().shuffle && !track.is_current {
        let surface = row.child().unwrap();
        surface.set_cursor_from_name(Some("grab"));
        attach_queue_drag_source(&row, &surface, kind, drag_group);
    }
    row
}

fn build_drawer_history_row(
    index: usize,
    track: &TrackListItem,
    win: &HesperWindow,
    thumb: HesperArtworkFrame,
) -> gtk::ListBoxRow {
    let tx = win.imp().action_tx.clone();
    let actions_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    actions_box.set_halign(gtk::Align::End);
    let enqueue_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(am_core::tr("Add to Up Next"))
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .width_request(28)
        .height_request(28)
        .build();
    enqueue_btn.add_css_class("flat");
    enqueue_btn.add_css_class("circular");
    enqueue_btn.add_css_class("hesper-drawer-action-btn");
    let tx_enq = tx.clone();
    let tid_enq = track.track_id.clone();
    enqueue_btn.connect_clicked(move |_| {
        let _ = tx_enq.try_send(UiAction::EnqueueTrack {
            track_id: tid_enq.clone(),
        });
    });
    actions_box.append(&enqueue_btn);

    let remove_btn = gtk::Button::builder()
        .icon_name("list-remove-symbolic")
        .tooltip_text(am_core::tr("Remove from History"))
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .width_request(28)
        .height_request(28)
        .build();
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");
    remove_btn.add_css_class("hesper-drawer-action-btn");
    remove_btn.set_cursor_from_name(Some("default"));
    let tx_rm = tx.clone();
    remove_btn.connect_clicked(move |_| {
        let _ = tx_rm.try_send(UiAction::RemoveHistoryIndex(index));
    });
    actions_box.append(&remove_btn);

    let tid_row = track.track_id.clone();
    build_drawer_track_row(track, win, thumb, None, &actions_box, move || {
        let _ = tx.try_send(UiAction::ReplayHistoryTrack {
            track_id: tid_row.clone(),
        });
    })
}
