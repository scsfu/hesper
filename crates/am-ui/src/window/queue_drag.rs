use super::*;

#[cfg(test)]
fn queue_drop_destination(from: usize, target: usize, drop_below: bool) -> Option<usize> {
    let insertion = target.checked_add(usize::from(drop_below))?;
    let destination = if from < insertion {
        insertion.checked_sub(1)?
    } else {
        insertion
    };
    (destination != from).then_some(destination)
}

const QUEUE_DRAG_SCROLL_EDGE_PX: f64 = 52.0;
const QUEUE_DRAG_SCROLL_MAX_PX_S: f64 = 840.0;

fn queue_drag_scroll_velocity(y: f64, viewport_height: f64) -> f64 {
    if viewport_height <= 1.0 {
        return 0.0;
    }
    let edge = QUEUE_DRAG_SCROLL_EDGE_PX.min(viewport_height * 0.35);
    let distance = y.min(viewport_height - y);
    let depth = (1.0 - distance / edge).clamp(0.0, 1.0);
    let direction = if y < viewport_height * 0.5 { -1.0 } else { 1.0 };
    direction * QUEUE_DRAG_SCROLL_MAX_PX_S * depth * depth
}

pub(super) struct QueueDragAutoScroller {
    scroll: glib::WeakRef<gtk::ScrolledWindow>,
    velocity: Cell<f64>,
    pub(super) tick: RefCell<Option<gtk::TickCallbackId>>,
    pointer_y: Cell<f64>,
}

impl QueueDragAutoScroller {
    pub(super) fn attach(win: &HesperWindow) -> Rc<Self> {
        let scroller = Rc::new(Self {
            scroll: win.imp().drawer_up_next_scroll.downgrade(),
            velocity: Cell::new(0.0),
            tick: RefCell::new(None),
            pointer_y: Cell::default(),
        });
        // Capture over the whole window, including the drawer header and the
        // player bar. On leaving the surface keep the last edge velocity until
        // re-entry, cancellation or drag-end. Wayland supplies no global pointer.
        let motion = gtk::DropControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        let scroller_enter = Rc::clone(&scroller);
        motion.connect_enter(move |_, x, y| scroller_enter.update_pointer(x, y));
        let scroller_motion = Rc::clone(&scroller);
        motion.connect_motion(move |_, x, y| scroller_motion.update_pointer(x, y));
        win.add_controller(motion);
        scroller
    }

    fn update_pointer(self: &Rc<Self>, x: f64, y: f64) {
        let Some(scroll) = self.scroll.upgrade() else {
            self.stop();
            return;
        };
        let Some(win) = scroll.root().and_downcast::<HesperWindow>() else {
            return;
        };
        let Some(group) = win
            .imp()
            .active_queue_drag_group
            .borrow()
            .as_ref()
            .cloned()
            .filter(|group| group.is_dragging.get())
        else {
            return;
        };
        let Some(point) =
            win.compute_point(&scroll, &gtk::graphene::Point::new(x as f32, y as f32))
        else {
            return;
        };
        if point.x() < 0.0 || point.x() > scroll.width() as f32 {
            // Leaving sideways holds the existing preview in place.
            self.stop();
            return;
        }
        let height = f64::from(scroll.height());
        let y = f64::from(point.y()).clamp(0.0, height);
        self.pointer_y.set(y);
        self.update_slot(&scroll, &group);
        let vel = queue_drag_scroll_velocity(y, height);
        if vel == 0.0 {
            self.stop();
            return;
        }
        self.velocity.set(vel);
        if self.tick.borrow().is_some() {
            return;
        }
        let scroller_weak = Rc::downgrade(self);
        let group_weak = Rc::downgrade(&group);
        let last_frame = Cell::new(glib::monotonic_time());
        let id = scroll.add_tick_callback(move |scroll, clock| {
            let Some(scroller) = scroller_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let now = clock.frame_time();
            let dt = (now - last_frame.replace(now)).clamp(0, 50_000) as f64 / 1_000_000.0;
            if scroll.is_mapped()
                && let Some(group) = group_weak.upgrade()
                && group.is_dragging.get()
                && scroller.advance(scroll, &group, dt)
            {
                glib::ControlFlow::Continue
            } else {
                scroller.tick.take();
                glib::ControlFlow::Break
            }
        });
        *self.tick.borrow_mut() = Some(id);
    }

    fn update_slot(&self, scroll: &gtk::ScrolledWindow, group: &QueueDragGroup) {
        // The viewport's transform can still describe the previous frame after
        // set_value(). Add the live adjustment to the fixed content coordinates.
        if let Some(list) = group.list_weak.upgrade()
            && let Some(content) = list.parent()
            && let Some(origin) = list.compute_point(&content, &gtk::graphene::Point::zero())
        {
            let y = self.pointer_y.get() + scroll.vadjustment().value() - f64::from(origin.y());
            group.update_drop_from_y(y);
        }
    }

    pub(super) fn advance(
        &self,
        scroll: &gtk::ScrolledWindow,
        group: &QueueDragGroup,
        dt: f64,
    ) -> bool {
        let adj = scroll.vadjustment();
        let lower = adj.lower();
        let upper = (adj.upper() - adj.page_size()).max(lower);
        let delta = self.velocity.get() * dt;
        let next = (adj.value() + delta).clamp(lower, upper);
        if next != adj.value() {
            adj.set_value(next);
            self.update_slot(scroll, group);
        }
        (self.velocity.get() < 0.0 && next > lower) || (self.velocity.get() > 0.0 && next < upper)
    }

    pub(super) fn stop(&self) {
        self.velocity.set(0.0);
        if let Some(id) = self.tick.take() {
            id.remove();
        }
    }
}

const QUEUE_DROP_HYSTERESIS_PX: f64 = 6.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum QueueDropRowKind {
    Current {
        queue_index: usize,
    },
    Track {
        queue_index: usize,
        is_autoplay: bool,
    },
    AutoplayDivider {
        first_autoplay_index: usize,
    },
}

impl QueueDropRowKind {
    pub(super) fn queue_index(self) -> usize {
        match self {
            Self::Current { queue_index } | Self::Track { queue_index, .. } => queue_index,
            Self::AutoplayDivider {
                first_autoplay_index,
            } => first_autoplay_index,
        }
    }
}

pub(super) struct QueueDropRowEntry {
    row: glib::WeakRef<QueueRow>,
    pub(super) kind: Rc<Cell<QueueDropRowKind>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct QueueDropChoice {
    /// 规范插入位（`min_insert..=slots.len()`）：「上一行下半区 / 间隙 / 下一行上半区」统一映射到同一个 `insert_index`。
    insert_index: usize,
    /// 用于解析队列操作的目标行。
    target_slot: usize,
    below: bool,
}

#[derive(Clone, Copy, Debug)]
struct QueueSlotBounds {
    top_y: f64,
    height: f64,
    kind: QueueDropRowKind,
}

fn canonical_drop_choice(
    slots: &[QueueSlotBounds],
    insert_index: usize,
) -> Option<QueueDropChoice> {
    if slots.is_empty() {
        return None;
    }
    let min_insert = usize::from(matches!(slots[0].kind, QueueDropRowKind::Current { .. }));
    let clamped = insert_index.clamp(min_insert, slots.len());
    if clamped < slots.len() {
        Some(QueueDropChoice {
            insert_index: clamped,
            target_slot: clamped,
            below: false,
        })
    } else {
        Some(QueueDropChoice {
            insert_index: slots.len(),
            target_slot: slots.len() - 1,
            below: true,
        })
    }
}

fn queue_insert_index_interval(
    slots: &[QueueSlotBounds],
    insert_index: usize,
) -> Option<(f64, f64)> {
    if slots.is_empty() {
        return None;
    }
    let min_insert = usize::from(matches!(slots[0].kind, QueueDropRowKind::Current { .. }));
    if insert_index < min_insert || insert_index > slots.len() {
        return None;
    }
    let lo = if insert_index == min_insert {
        f64::NEG_INFINITY
    } else {
        let prev = slots[insert_index - 1];
        prev.top_y + prev.height * 0.5
    };
    let hi = if insert_index == slots.len() {
        f64::INFINITY
    } else {
        let cur = slots[insert_index];
        cur.top_y + cur.height * 0.5
    };
    Some((lo, hi))
}

fn resolve_queue_drop_slot(
    slots: &[QueueSlotBounds],
    pointer_y: f64,
    prev: Option<QueueDropChoice>,
    hysteresis_px: f64,
) -> Option<QueueDropChoice> {
    if slots.is_empty() {
        return None;
    }
    if let Some(prev_choice) = prev
        && let Some((lo, hi)) = queue_insert_index_interval(slots, prev_choice.insert_index)
        && pointer_y >= lo - hysteresis_px
        && pointer_y <= hi + hysteresis_px
    {
        return Some(prev_choice);
    }

    let min_insert = usize::from(matches!(slots[0].kind, QueueDropRowKind::Current { .. }));
    let index = slots.partition_point(|row| row.top_y + row.height * 0.5 <= pointer_y);
    canonical_drop_choice(slots, index.max(min_insert))
}

#[derive(Default)]
pub(super) struct QueueDragGroup {
    tracks: RefCell<Vec<TrackListItem>>,
    pub(super) rows: RefCell<Vec<QueueDropRowEntry>>,
    rest_bounds: RefCell<Vec<QueueSlotBounds>>,
    list_weak: glib::WeakRef<gtk::ListBox>,
    divider: Cell<Option<usize>>,
    active_drop_choice: Cell<Option<QueueDropChoice>>,
    source_slot: Cell<Option<usize>>,
    pub(super) is_dragging: Cell<bool>,
    scroll_stop: RefCell<Option<Rc<dyn Fn()>>>,
}

impl QueueDragGroup {
    pub(super) fn new(
        tracks: Vec<TrackListItem>,
        scroll_stop: Option<Rc<dyn Fn()>>,
        list: &gtk::ListBox,
    ) -> Self {
        Self {
            tracks: RefCell::new(tracks),
            rows: RefCell::new(Vec::new()),
            rest_bounds: RefCell::new(Vec::new()),
            list_weak: list.downgrade(),
            divider: Cell::new(None),
            active_drop_choice: Cell::new(None),
            source_slot: Cell::new(None),
            is_dragging: Cell::new(false),
            scroll_stop: RefCell::new(scroll_stop),
        }
    }

    pub(super) fn matches_tracks(&self, incoming: &[TrackListItem]) -> bool {
        let mut tracks = self.tracks.borrow_mut();
        // Only the current row carries playback state. Its queue presentation
        // does not change when playback pauses or resumes during a drag.
        if let (Some(current), Some(next)) = (tracks.first_mut(), incoming.first())
            && current.is_current
            && next.is_current
        {
            current.is_playing = next.is_playing;
        }
        tracks.as_slice() == incoming
    }

    pub(super) fn register(&self, row: &gtk::ListBoxRow, kind: Rc<Cell<QueueDropRowKind>>) {
        let row = row.downcast_ref::<QueueRow>().unwrap();
        let mut rows = self.rows.borrow_mut();
        if matches!(kind.get(), QueueDropRowKind::AutoplayDivider { .. }) {
            self.divider.set(Some(rows.len()));
        }
        row.commit_slot(rows.len());
        rows.push(QueueDropRowEntry {
            row: row.downgrade(),
            kind,
        });
    }

    fn snapshot_rest_bounds(&self) {
        let Some(list) = self.list_weak.upgrade() else {
            return;
        };
        let rows = self.rows.borrow();
        let mut bounds = Vec::with_capacity(rows.len());
        for entry in rows.iter() {
            if let Some(row) = entry.row.upgrade()
                && let Some(rect) = row.compute_bounds(&list)
            {
                bounds.push(QueueSlotBounds {
                    top_y: f64::from(rect.y()),
                    height: f64::from(rect.height()),
                    kind: entry.kind.get(),
                });
            }
        }
        if bounds.len() == rows.len() {
            *self.rest_bounds.borrow_mut() = bounds;
        }
    }

    pub(super) fn begin_drag(&self, row: &gtk::ListBoxRow) {
        let Ok(source) = usize::try_from(row.index()) else {
            return;
        };
        self.source_slot.set(Some(source));
        self.is_dragging.set(true);

        self.active_drop_choice.set(None);
        self.snapshot_rest_bounds();
        row.add_css_class("is-dragging");
    }

    pub(super) fn update_drop_from_y(&self, pointer_y: f64) -> Option<QueueDropChoice> {
        if !self.is_dragging.get() {
            return None;
        }
        let slots = self.rest_bounds.borrow();
        let source = self.source_slot.get()?;
        let mut choice = resolve_queue_drop_slot(
            &slots,
            pointer_y,
            self.active_drop_choice.get(),
            QUEUE_DROP_HYSTERESIS_PX,
        )?;
        // A manual entry cannot become a recommendation. If the current
        // track itself is autoplay, keep both it and its leading divider fixed.
        let first = if matches!(slots[0].kind, QueueDropRowKind::AutoplayDivider { .. })
            && slots
                .get(1)
                .is_some_and(|s| matches!(s.kind, QueueDropRowKind::Current { .. }))
        {
            2
        } else {
            0
        };
        let last = self
            .divider
            .get()
            .filter(|&divider| source < divider)
            .unwrap_or(slots.len());
        choice = canonical_drop_choice(&slots, choice.insert_index.clamp(first, last))?;
        if self.active_drop_choice.replace(Some(choice)) != Some(choice)
            && let Some(row) = self.rows.borrow()[source].row.upgrade()
        {
            row.preview_slot(source, choice.insert_index);
        }
        Some(choice)
    }

    fn clear_drop_target(&self) {
        self.active_drop_choice.set(None);
        if let Some(source) = self.source_slot.get()
            && let Some(row) = self.rows.borrow()[source].row.upgrade()
        {
            row.commit_slot(source);
            if row.index() != source as i32 {
                row.changed();
            }
        }
    }

    fn commit_drop(&self, from: usize, to: usize, promote: bool) {
        let Some(source) = self.source_slot.get() else {
            return;
        };
        let mut rows = self.rows.borrow_mut();
        let Some(row) = rows[source].row.upgrade() else {
            return;
        };
        let target = row.index() as usize;
        let mut tracks = self.tracks.borrow_mut();
        let base = tracks[0].queue_index;
        // Rotate only the crossed range. Removing and inserting at the head
        // would copy the entire tail twice even for a one-row movement.
        if source < target {
            rows[source..=target].rotate_left(1);
            tracks[from - base..=to - base].rotate_left(1);
        } else {
            rows[target..=source].rotate_right(1);
            tracks[to - base..=from - base].rotate_right(1);
        }
        self.source_slot.set(Some(target));
        if promote {
            tracks[to - base].is_autoplay = false;
        }
        for i in from.min(to)..=from.max(to) {
            tracks[i - base].queue_index = i;
        }
        if promote && let Some(divider) = self.divider.get() {
            let new_divider = divider + 1;
            if new_divider == tracks.len() {
                let old = rows.remove(new_divider);
                if let (Some(list), Some(divider)) = (self.list_weak.upgrade(), old.row.upgrade()) {
                    list.remove(&divider);
                }
                self.divider.set(None);
            } else {
                self.divider.set(Some(new_divider));
            }
        }
        // GTK already has the final order. Normalize ranks without asking it
        // to sort or lay out a second time. All row callbacks share these cells.
        for slot in source.min(target)..=source.max(target).min(rows.len() - 1) {
            let entry = &rows[slot];
            if let Some(row) = entry.row.upgrade() {
                row.commit_slot(slot);
            }
            let divider = self.divider.get();
            entry.kind.set(if divider == Some(slot) {
                QueueDropRowKind::AutoplayDivider {
                    first_autoplay_index: base + slot,
                }
            } else {
                let track = &tracks[slot - usize::from(divider.is_some_and(|d| d < slot))];
                QueueDropRowKind::Track {
                    queue_index: track.queue_index,
                    is_autoplay: track.is_autoplay,
                }
            });
        }
        // The source still owns the ghost until drag-end. Discard the old
        // insertion map so a late motion cannot move the committed rows.
        self.active_drop_choice.set(None);
        self.rest_bounds.borrow_mut().clear();
    }

    pub(super) fn finish_drag(&self) {
        if !self.is_dragging.replace(false) {
            return;
        }
        self.clear_drop_target();
        self.rest_bounds.borrow_mut().clear();
        if let Some(source) = self.source_slot.take()
            && let Some(row) = self.rows.borrow()[source].row.upgrade()
        {
            row.remove_css_class("is-dragging");
            row.remove_css_class("is-hovered");
        }
        if let Some(stop) = self.scroll_stop.borrow().as_ref() {
            stop();
        }
    }
}

pub(super) struct QueueDragPayload {
    group: Rc<QueueDragGroup>,
    index: usize,
    is_autoplay: bool,
    expected: Vec<(usize, String)>,
}

impl QueueDragPayload {
    pub(super) fn new(group: &Rc<QueueDragGroup>, kind: QueueDropRowKind) -> Option<Self> {
        let QueueDropRowKind::Track {
            queue_index,
            is_autoplay,
        } = kind
        else {
            return None;
        };
        // Dragging is only valid for the contiguous, unshuffled queue. Controls
        // and queue snapshots can arrive in separate messages during a shuffle.
        let tracks = group.tracks.borrow();
        let base = tracks.first()?.queue_index;
        if !tracks
            .iter()
            .enumerate()
            .all(|(i, t)| base.checked_add(i) == Some(t.queue_index))
        {
            return None;
        }
        // Build the stale-queue guard at drag preparation, never on release.
        let expected = tracks
            .iter()
            .map(|track| (track.queue_index, track.track_id.clone()))
            .collect();
        Some(Self {
            group: Rc::clone(group),
            index: queue_index,
            is_autoplay,
            expected,
        })
    }

    fn destination(
        &self,
        group: &Rc<QueueDragGroup>,
        target: usize,
        drop_below: bool,
        allow_same_index: bool,
    ) -> Option<usize> {
        if !Rc::ptr_eq(&self.group, group) {
            return None;
        }
        let insertion = target.checked_add(usize::from(drop_below))?;
        let destination = if self.index < insertion {
            insertion.checked_sub(1)?
        } else {
            insertion
        };
        if destination == self.index && !allow_same_index {
            None
        } else {
            Some(destination)
        }
    }
}

pub(super) fn build_queue_drag_preview(
    surface: &gtk::Widget,
) -> Option<(gdk::Paintable, gtk::graphene::Point)> {
    let win = surface.root().and_downcast::<HesperWindow>()?;
    let color = win
        .imp()
        .global_palette
        .borrow()
        .as_ref()?
        .surface_container;
    // Leave the trailing hover stack out even mid-crossfade, without changing the live row.
    let artwork = surface.first_child()?;
    let metadata = artwork.next_sibling()?;
    // Keep the original card padding and reserve room for the shadow on the drag surface.
    let bounds = surface.compute_bounds(surface)?;
    let pad = 12.0;
    let offset = gtk::graphene::Point::new(pad - bounds.x(), pad - bounds.y());
    let size = gtk::graphene::Size::new(bounds.width() + pad * 2.0, bounds.height() + pad * 2.0);
    let snapshot = gtk::Snapshot::new();
    snapshot.translate(&offset);
    let rounded = gtk::gsk::RoundedRect::from_rect(bounds, 12.0);
    snapshot.append_outset_shadow(
        &rounded,
        &gdk::RGBA::new(0.0, 0.0, 0.0, 0.22),
        0.0,
        3.0,
        0.0,
        10.0,
    );
    snapshot.push_rounded_clip(&rounded);
    snapshot.append_color(&gdk::RGBA::new(color.r, color.g, color.b, 0.96), &bounds);
    // Use the exact texture already bound to the row. A GtkPicture or its stack
    // may not have a paintable frame yet when drag-begin fires.
    if let Some(texture) = artwork
        .downcast_ref::<HesperArtworkFrame>()
        .and_then(HesperArtworkFrame::picture)
        .and_then(|pic| pic.paintable())
        .and_downcast::<gdk::Texture>()
        && let Some(rect) = artwork.compute_bounds(surface)
    {
        let scale =
            (rect.width() / texture.width() as f32).max(rect.height() / texture.height() as f32);
        let w = texture.width() as f32 * scale;
        let h = texture.height() as f32 * scale;
        snapshot.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(rect, 6.0));
        snapshot.append_texture(
            &texture,
            &gtk::graphene::Rect::new(
                rect.center().x() - w * 0.5,
                rect.center().y() - h * 0.5,
                w,
                h,
            ),
        );
        snapshot.pop();
    } else {
        surface.snapshot_child(&artwork, &snapshot);
    }
    surface.snapshot_child(&metadata, &snapshot);
    snapshot.pop();
    Some((snapshot.to_paintable(Some(&size))?, offset))
}

pub(super) fn attach_queue_drag_source(
    row: &gtk::ListBoxRow,
    drag_surface: &impl IsA<gtk::Widget>,
    kind: &Rc<Cell<QueueDropRowKind>>,
    group: &Rc<QueueDragGroup>,
) {
    let drag_source = gtk::DragSource::new();
    drag_source.set_actions(gdk::DragAction::MOVE);
    let grab_offset = Rc::new(Cell::new((48.0_f64, 24.0_f64)));
    let payload_group = Rc::clone(group);
    let grab_prepare = Rc::clone(&grab_offset);
    let kind = Rc::clone(kind);
    drag_source.connect_prepare(move |_, x, y| {
        grab_prepare.set((x, y));
        let payload = glib::BoxedAnyObject::new(QueueDragPayload::new(&payload_group, kind.get())?);
        let value = payload.to_value();
        Some(gdk::ContentProvider::for_value(&value))
    });
    let row_begin = row.downgrade();
    let surface_begin = drag_surface.as_ref().downgrade();
    let group_begin = Rc::clone(group);
    let grab_begin = Rc::clone(&grab_offset);
    drag_source.connect_drag_begin(move |source, _| {
        if let Some(row) = row_begin.upgrade() {
            row.remove_css_class("is-hovered");
            if let Some(surface) = surface_begin.upgrade() {
                surface.set_cursor_from_name(Some("grabbing"));
                if let Some((preview, offset)) = build_queue_drag_preview(&surface) {
                    let (gx, gy) = grab_begin.get();
                    let max_x = (surface.width() - 8).max(8);
                    let max_y = (surface.height() - 8).max(8);
                    let hot_x = (gx.round() as i32).clamp(8, max_x) + offset.x().round() as i32;
                    let hot_y = (gy.round() as i32).clamp(8, max_y) + offset.y().round() as i32;
                    source.set_icon(Some(&preview), hot_x, hot_y);
                }
            }
            group_begin.begin_drag(&row);
        }
    });
    let surface_cancel = drag_surface.as_ref().downgrade();
    let group_cancel = Rc::clone(group);
    drag_source.connect_drag_cancel(move |_, _, _| {
        if let Some(surface) = surface_cancel.upgrade() {
            surface.set_cursor_from_name(Some("grab"));
        }
        group_cancel.finish_drag();
        // Suppress GTK4's lingering fly-back drag surface overlay on cancel.
        true
    });
    let surface_end = drag_surface.as_ref().downgrade();
    let group_end = Rc::clone(group);
    drag_source.connect_drag_end(move |_, _, _| {
        if let Some(surface) = surface_end.upgrade() {
            surface.set_cursor_from_name(Some("grab"));
        }
        group_end.finish_drag();
    });
    drag_surface.as_ref().add_controller(drag_source);
}

impl HesperWindow {
    pub(super) fn setup_queue_list_drop_target(&self) {
        self.imp()
            .drawer_up_next_list
            .set_sort_func(QueueRow::compare);
        let drop_target =
            gtk::DropTarget::new(glib::BoxedAnyObject::static_type(), gdk::DragAction::MOVE);
        // Window capture tracks motion in and beyond the list. Leave can
        // precede a drop, so only drag-end / drag-cancel clear the ghost.
        let win_accept = self.downgrade();
        drop_target.connect_accept(move |_, drop| {
            drop.formats()
                .contains_type(glib::BoxedAnyObject::static_type())
                && win_accept.upgrade().is_some_and(|win| {
                    win.imp()
                        .active_queue_drag_group
                        .borrow()
                        .as_ref()
                        .is_some_and(|group| group.is_dragging.get())
                })
        });
        let win_drop = self.downgrade();
        drop_target.connect_drop(move |_, value, _, y| {
            let Some(win) = win_drop.upgrade() else {
                return false;
            };
            let Some(group) = win.imp().active_queue_drag_group.borrow().as_ref().cloned() else {
                return false;
            };
            let Ok(mut payload) = value.get::<glib::BoxedAnyObject>() else {
                return false;
            };
            let Ok(mut payload) = payload.try_borrow_mut::<QueueDragPayload>() else {
                return false;
            };
            win.drop_queue_row(&group, &mut payload, y)
        });
        self.imp().drawer_up_next_list.add_controller(drop_target);
    }

    pub(super) fn drop_queue_row(
        &self,
        group: &Rc<QueueDragGroup>,
        payload: &mut QueueDragPayload,
        y: f64,
    ) -> bool {
        if !Rc::ptr_eq(&payload.group, group) {
            return false;
        }
        // A drop received before the next viewport allocation may still
        // report the pre-scroll list coordinate. Commit the displayed slot.
        let Some(choice) = group
            .active_drop_choice
            .get()
            .or_else(|| group.update_drop_from_y(y))
        else {
            return false;
        };
        let target = group.rows.borrow()[choice.target_slot].kind.get();
        let promote_to_manual = payload.is_autoplay
            && !matches!(
                target,
                QueueDropRowKind::Track {
                    is_autoplay: true,
                    ..
                }
            );
        let below = choice.below || matches!(target, QueueDropRowKind::Current { .. });
        let Some(to) = payload.destination(group, target.queue_index(), below, promote_to_manual)
        else {
            // Consume no-op drops to avoid GTK's fly-back animation.
            return true;
        };
        let from = payload.index;
        let action = UiAction::MoveQueueIndex {
            from,
            to,
            promote_to_manual,
            expected: std::mem::take(&mut payload.expected),
        };
        if self.imp().action_tx.try_send(action).is_err() {
            return false;
        }
        group.commit_drop(from, to, promote_to_manual);
        true
    }
}

#[cfg(test)]
mod queue_drag_tests {
    use super::*;
    use am_core::AtomicClockStore;

    #[test]
    fn queue_drop_destination_accounts_for_row_half_and_removed_source() {
        assert_eq!(queue_drop_destination(4, 1, false), Some(1));
        assert_eq!(queue_drop_destination(4, 1, true), Some(2));
        assert_eq!(queue_drop_destination(1, 4, false), Some(3));
        assert_eq!(queue_drop_destination(1, 2, true), Some(2));
        assert_eq!(queue_drop_destination(2, 2, false), None);
        assert_eq!(queue_drop_destination(2, 2, true), None);
        assert_eq!(queue_drop_destination(1, usize::MAX, true), None);
    }

    #[test]
    fn queue_drop_destination_matches_before_and_after_insertion() {
        for count in 1..16 {
            for from in 0..count {
                for target in 0..count {
                    for below in [false, true] {
                        let mut expected = (0..count).collect::<Vec<_>>();
                        if from != target {
                            let source = expected.remove(from);
                            let insertion = expected.iter().position(|&i| i == target).unwrap()
                                + usize::from(below);
                            expected.insert(insertion, source);
                        }
                        let mut actual = (0..count).collect::<Vec<_>>();
                        if let Some(destination) = queue_drop_destination(from, target, below) {
                            let source = actual.remove(from);
                            actual.insert(destination, source);
                        }
                        assert_eq!(actual, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn queue_drag_scroll_velocity_and_badge_resolution_rules() {
        // Edge auto-scroll velocity: upward near top, stationary in middle, downward near bottom
        assert!(queue_drag_scroll_velocity(4.0, 400.0) < -600.0);
        assert!(queue_drag_scroll_velocity(40.0, 400.0) < 0.0);
        assert_eq!(queue_drag_scroll_velocity(200.0, 400.0), 0.0);
        assert!(queue_drag_scroll_velocity(360.0, 400.0) > 0.0);
        assert!(queue_drag_scroll_velocity(396.0, 400.0) > 600.0);

        // Dynamic audioTraits badge resolution rules
        assert_eq!(resolve_collection_audio_badges(&[]), Vec::new());
        assert_eq!(
            resolve_collection_audio_badges(&["lossless".into()]),
            vec![CollectionAudioBadgeKind::Lossless]
        );
        assert_eq!(
            resolve_collection_audio_badges(&["lossless".into(), "hi-res-lossless".into()]),
            vec![CollectionAudioBadgeKind::HiResLossless]
        );
        assert_eq!(
            resolve_collection_audio_badges(&[
                "atmos".into(),
                "lossless".into(),
                "hi-res-lossless".into()
            ]),
            vec![
                CollectionAudioBadgeKind::DolbyAtmos,
                CollectionAudioBadgeKind::HiResLossless,
            ]
        );
        assert_eq!(
            CollectionAudioBadgeKind::DolbyAtmos.label_for(am_core::ResolvedLanguage::ZhCn),
            "Dolby Atmos"
        );
        assert_eq!(
            CollectionAudioBadgeKind::HiResLossless.label_for(am_core::ResolvedLanguage::ZhCn),
            "高解析度无损"
        );
        assert_eq!(
            CollectionAudioBadgeKind::Lossless.label_for(am_core::ResolvedLanguage::ZhCn),
            "无损"
        );
    }

    #[test]
    fn resolve_queue_drop_slot_is_continuous_across_gaps_with_hysteresis() {
        let slots = vec![
            QueueSlotBounds {
                top_y: 0.0,
                height: 52.0,
                kind: QueueDropRowKind::Current { queue_index: 0 },
            },
            QueueSlotBounds {
                top_y: 56.0,
                height: 52.0,
                kind: QueueDropRowKind::Track {
                    queue_index: 1,
                    is_autoplay: false,
                },
            },
            QueueSlotBounds {
                top_y: 112.0,
                height: 52.0,
                kind: QueueDropRowKind::Track {
                    queue_index: 2,
                    is_autoplay: false,
                },
            },
            QueueSlotBounds {
                top_y: 168.0,
                height: 32.0,
                kind: QueueDropRowKind::AutoplayDivider {
                    first_autoplay_index: 3,
                },
            },
        ];

        // Current row (slot 0) and top half of slot 1 all map to canonical insert_index=1 (target_slot=1, below=false)
        let after_current = Some(QueueDropChoice {
            insert_index: 1,
            target_slot: 1,
            below: false,
        });
        assert_eq!(
            resolve_queue_drop_slot(&slots, 10.0, None, 6.0),
            after_current
        );
        assert_eq!(
            resolve_queue_drop_slot(&slots, 65.0, after_current, 6.0),
            after_current
        );

        // Row 1 bottom half (mid=82), inter-row gap (108..112), AND Row 2 top half (112..138)
        // MUST all map to the EXACT SAME canonical insert_index=2 (target_slot=2, below=false) with zero flicker!
        let between_1_and_2 = Some(QueueDropChoice {
            insert_index: 2,
            target_slot: 2,
            below: false,
        });
        for y in [96.0, 108.0, 110.0, 112.0, 120.0, 130.0] {
            assert_eq!(
                resolve_queue_drop_slot(&slots, y, between_1_and_2, 6.0),
                between_1_and_2,
                "A-bottom / gap / B-top y={y} must map to the exact same canonical insert_index=2"
            );
        }

        // Hysteresis around row 2 midpoint (138.0) prevents wobble when hovering near center
        assert_eq!(
            resolve_queue_drop_slot(&slots, 142.0, between_1_and_2, 6.0),
            between_1_and_2
        );

        // Moving cleanly below row 2 midpoint switches to insert_index=3 (above autoplay divider)
        let before_divider = Some(QueueDropChoice {
            insert_index: 3,
            target_slot: 3,
            below: false,
        });
        assert_eq!(
            resolve_queue_drop_slot(&slots, 150.0, between_1_and_2, 6.0),
            before_divider
        );

        // Past last slot midpoint maps to canonical tail insert_index=4 (target_slot=3, below=true)
        assert_eq!(
            resolve_queue_drop_slot(&slots, 200.0, None, 6.0),
            Some(QueueDropChoice {
                insert_index: 4,
                target_slot: 3,
                below: true,
            })
        );
    }

    #[test]
    fn collection_action_bar_centering_and_long_description_dialog() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperDetailPolishTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            let long_desc = "在这张充满张力的概念专辑中，制作团队将模拟合成器、温润弦乐与现代流行节拍层层交织，\
                以十二首首尾呼应的曲目描绘从黄昏到午夜的情绪流转，并在多声道空间混音中保留了细腻的人声呼吸与器乐层次。\n\n\
                第二段完整编辑评语继续深入拆解每一首关键单曲的编曲脉络与母带制作细节。";
            win.set_collection(Some(&CollectionViewModel {
                id: "l.album_polish".into(),
                catalog_id: Some("10001".into()),
                title: "Midnight Resonance".into(),
                subtitle: "Example Artist".into(),
                description: Some(long_desc.into()),
                artwork_url: None,
                album: Some(AlbumDetailViewModel {
                    artists: vec![ArtistLink {
                        id: "303".into(),
                        name: Some("Example Artist".into()),
                        is_library: false,
                    }],
                    release_date: Some("2025-10-18".into()),
                    track_count: Some(12),
                    copyright: Some("℗ 2025 Example Records".into()),
                    year: Some("2025".into()),
                    genre: Some("Pop".into()),
                    motion_artwork_url: None,
                    artwork_color: Some("204070".into()),
                    audio_traits: vec!["atmos".into(), "hi-res-lossless".into()],
                    in_library: true,
                    complete_album_id: Some("10001".into()),
                }),
                tracks: vec![],
                can_edit: Some(false),
                can_delete: Some(false),
                is_favorite_songs: false,
            }));
            win.set_track_columns_compact(false);
            let _ = imp
                .collection_header_content
                .measure(gtk::Orientation::Horizontal, -1);
            let _ = imp
                .collection_header_content
                .measure(gtk::Orientation::Vertical, 900);
            imp.collection_scroll.allocate(900, 760, -1, None);
            imp.collection_scroll.allocate(900, 760, -1, None);
            win.sync_collection_description_truncation();

            // Verify X/Y dual-axis centering of all 3 action bar controls
            for btn in [
                &*imp.collection_shuffle_btn,
                &*imp.collection_play_all_btn,
                &*imp.collection_library_btn,
            ] {
                let btn_b = btn.compute_bounds(&*imp.collection_scroll).unwrap();
                let child = btn.child().expect("action button child");
                let child_b = child.compute_bounds(&*imp.collection_scroll).unwrap();
                let dx = (child_b.center().x() - btn_b.center().x()).abs();
                let dy = (child_b.center().y() - btn_b.center().y()).abs();
                assert!(
                    dx <= 0.75 && dy <= 0.75,
                    "button child must center on both axes (dx={dx:.2}, dy={dy:.2}, btn={btn_b:?}, child={child_b:?})"
                );
            }

            // Long description shows expandable "More" trigger and builds full M3 dialog
            assert!(imp.collection_description_row.get_visible());
            assert!(imp.collection_description_expandable.get());
            assert!(imp.collection_description_more_label.get_visible());
            let dialog = win
                .build_collection_description_dialog()
                .expect("full description M3 dialog");
            assert!(dialog.has_css_class("hesper-description-dialog"));
            assert!(dialog.has_css_class("hesper-m3-dialog"));
            let sheet = dialog.child().and_downcast::<gtk::Box>().unwrap();
            assert_eq!(sheet.spacing(), 12);
            let body = sheet
                .last_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap();
            let viewport = body.child().and_downcast::<gtk::Viewport>().unwrap();
            let text = viewport.child().and_downcast::<gtk::Label>().unwrap();
            assert_eq!(text.margin_end(), 12);
            assert!(text.margin_top() > 0 && text.margin_bottom() > 0);

            // Unified DropTarget lives on parent ListBox (not per-row)
            let list_has_drop = (0..imp.drawer_up_next_list.observe_controllers().n_items())
                .filter_map(|i| imp.drawer_up_next_list.observe_controllers().item(i))
                .any(|obj| obj.is::<gtk::DropTarget>());
            assert!(
                list_has_drop,
                "parent ListBox must own the single unified DropTarget"
            );
            win.close();
        });
    }

    #[test]
    fn queue_drag_payload_rejects_replaced_queue_rows() {
        let group = Rc::new(QueueDragGroup::default());
        let payload = QueueDragPayload {
            group: Rc::clone(&group),
            index: 4,
            is_autoplay: false,
            expected: Vec::new(),
        };
        assert_eq!(payload.destination(&group, 1, false, false), Some(1));
        assert_eq!(
            payload.destination(&Rc::new(QueueDragGroup::default()), 1, false, false),
            None
        );
    }

    #[test]
    fn artist_favorite_menu_state_loads_once_and_tracks_catalog_aliases() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperArtistMenuFavoriteTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            win.set_signed_in(true);
            while win.action_receiver().try_recv().is_ok() {}
            win.ensure_artist_favorite_state("r.artist1", Some("12345"));
            assert_eq!(
                win.action_receiver().try_recv().ok(),
                Some(UiAction::LoadArtistFavorite {
                    artist_id: "r.artist1".into(),
                    catalog_id: Some("12345".into()),
                })
            );
            win.ensure_artist_favorite_state("r.artist1", Some("12345"));
            assert!(win.action_receiver().try_recv().is_err());

            win.set_artist_favorite_state("r.artist1", Some("12345"), Some(true));
            assert_eq!(
                win.artist_favorite_for_menu("r.artist1", Some("12345"), None),
                Some(true)
            );
            win.set_artist_favorite("12345", Some(false));
            assert_eq!(
                win.artist_favorite_for_menu("r.artist1", Some("12345"), None),
                Some(false)
            );
            win.clear_artist_menu_state();
            assert_eq!(
                win.artist_favorite_for_menu("r.artist1", Some("12345"), None),
                None
            );
            win.close();
        });
    }

    #[test]
    fn artist_favorite_from_library_lookup_is_kept_without_public_mapping() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperArtistPrivateFavoriteTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            win.set_signed_in(true);
            win.set_artist_favorite_state("r.private", None, Some(true));
            assert_eq!(
                win.artist_favorite_for_menu("r.private", None, None),
                Some(true)
            );
            assert!(win.artist_catalog_id_for_menu("r.private").is_none());
            win.close();
        });
    }

    #[test]
    fn navigation_drawer_stays_compact_and_closes_queue_only_when_collapsed() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperNarrowDrawerParity")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            for collapsed in [false, true] {
                imp.split_view.set_collapsed(collapsed);
                assert_eq!(
                    imp.split_view.min_sidebar_width(),
                    f64::from(SIDEBAR_WIDTH_PX)
                );
                assert_eq!(
                    imp.split_view.max_sidebar_width(),
                    f64::from(SIDEBAR_WIDTH_PX)
                );
                assert_eq!(imp.queue_drawer_split.min_sidebar_width(), 300.0);
                assert_eq!(imp.queue_drawer_split.max_sidebar_width(), 360.0);
            }
            imp.split_view.set_show_sidebar(true);
            assert!(!win.is_queue_drawer_open());
            win.set_queue_drawer_open(true);
            assert!(!imp.split_view.shows_sidebar());
            imp.split_view.set_show_sidebar(true);
            assert!(!win.is_queue_drawer_open());
            imp.split_view.set_collapsed(false);
            imp.split_view.set_show_sidebar(true);
            win.set_queue_drawer_open(true);
            assert!(imp.split_view.shows_sidebar());
            imp.split_view.set_collapsed(true);
            assert!(!imp.split_view.shows_sidebar());
            assert!(win.is_queue_drawer_open());
            win.close();
        });
    }
}
