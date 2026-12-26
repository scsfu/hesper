//! A stable list row. Odd ranks are committed positions, even ranks are
//! insertion points. Only the dragged row needs a GTK sort notification.
use gtk4::{self as gtk, glib, prelude::*, subclass::prelude::*};
use std::cell::Cell;

const SLIDE_US: i64 = 150_000;

#[derive(Clone, Copy)]
struct Slide {
    start_us: i64,
    from_y: f32,
    painted_y: f32,
}

impl Slide {
    fn offset(self, target_y: f32, now_us: i64) -> f32 {
        let t = ((now_us - self.start_us) as f32 / SLIDE_US as f32).clamp(0.0, 1.0);
        (self.from_y - target_y) * (1.0 - t).powi(3)
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct QueueRow {
        pub rank: Cell<usize>,
        pub(super) slide: Cell<Option<Slide>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for QueueRow {
        const NAME: &'static str = "HesperQueueRow";
        type Type = super::QueueRow;
        type ParentType = gtk::ListBoxRow;
    }

    impl ObjectImpl for QueueRow {}
    impl ListBoxRowImpl for QueueRow {}
    impl WidgetImpl for QueueRow {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let row = self.obj();
            if let Some(mut slide) = self.slide.get()
                && let Some(clock) = row.frame_clock()
                && let Some(bounds) = row.parent().and_then(|list| row.compute_bounds(&list))
            {
                // Invert GTK's new allocation only in the snapshot. Hit testing
                // and drop resolution remain in stable, unanimated list space.
                let offset = slide.offset(bounds.y(), clock.frame_time());
                slide.painted_y = bounds.y() + offset;
                self.slide.set(Some(slide));
                snapshot.save();
                snapshot.translate(&gtk::graphene::Point::new(0.0, offset));
                self.parent_snapshot(snapshot);
                snapshot.restore();
            } else {
                self.parent_snapshot(snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct QueueRow(ObjectSubclass<imp::QueueRow>)
        @extends gtk::ListBoxRow, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Actionable;
}

impl QueueRow {
    pub(super) fn create() -> gtk::ListBoxRow {
        glib::Object::new::<Self>().upcast()
    }

    pub(super) fn compare(a: &gtk::ListBoxRow, b: &gtk::ListBoxRow) -> gtk::Ordering {
        let rank = |row: &gtk::ListBoxRow| row.downcast_ref::<Self>().unwrap().imp().rank.get();
        rank(a).cmp(&rank(b)).into()
    }

    pub(super) fn commit_slot(&self, slot: usize) {
        self.imp().rank.set(slot * 2 + 1);
    }

    pub(super) fn preview_slot(&self, source: usize, insertion: usize) {
        let rank = insertion * 2;
        if self.imp().rank.replace(rank) == rank {
            return;
        }
        let from = self.index();
        let to = (insertion - usize::from(source < insertion)) as i32;
        if from != to
            && self.is_mapped()
            && self.settings().is_gtk_enable_animations()
            && let Some(clock) = self.frame_clock()
            && let Some(list) = self.parent().and_downcast::<gtk::ListBox>()
        {
            // Restrict a large jump to the viewport, plus one row on each side.
            let mut first = from.min(to);
            let mut last = from.max(to);
            if let Some(view) = list.ancestor(gtk::Viewport::static_type())
                && let Some(rect) = view.compute_bounds(&list)
            {
                if let Some(row) = list.row_at_y(rect.y() as i32) {
                    first = first.max(row.index() - 1);
                }
                if let Some(row) = list.row_at_y(rect.bottom_left().y() as i32) {
                    last = last.min(row.index() + 1);
                }
            }
            let now = clock.frame_time();
            self.start_slide(&list, now);
            for i in first..=last {
                if i != from
                    && let Some(row) = list.row_at_index(i).and_downcast::<Self>()
                {
                    row.start_slide(&list, now);
                }
            }
        }
        self.changed();
    }

    fn start_slide(&self, list: &gtk::ListBox, start_us: i64) {
        let imp = self.imp();
        let previous = imp.slide.get();
        // Reversing direction midway through a slide starts from the last
        // drawn position, even when several motions arrive before allocation.
        let Some(y) = previous
            .map(|s| s.painted_y)
            .or_else(|| self.compute_bounds(list).map(|r| r.y()))
        else {
            return;
        };
        imp.slide.set(Some(Slide {
            start_us,
            from_y: y,
            painted_y: y,
        }));
        self.queue_draw();
        if previous.is_none() {
            self.add_tick_callback(|row, clock| {
                let slide = &row.imp().slide;
                row.queue_draw();
                if slide
                    .get()
                    .is_some_and(|s| clock.frame_time() - s.start_us < SLIDE_US)
                {
                    glib::ControlFlow::Continue
                } else {
                    slide.set(None);
                    glib::ControlFlow::Break
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_flip_preserves_painted_positions_when_direction_changes() {
        crate::run_gtk_test(|| {
            let list = gtk::ListBox::new();
            list.set_sort_func(QueueRow::compare);
            list.set_selection_mode(gtk::SelectionMode::None);
            let settings = list.settings();
            let animations = settings.is_gtk_enable_animations();
            settings.set_gtk_enable_animations(true);
            let rows = [0, 1, 2].map(|slot| {
                let row = QueueRow::create().downcast::<QueueRow>().unwrap();
                row.set_child(Some(&gtk::Label::new(Some("Queue"))));
                row.set_height_request(56);
                row.set_selectable(false);
                row.set_activatable(false);
                row.set_focusable(false);
                row.commit_slot(slot);
                list.append(&row);
                row
            });
            let host = gtk::Window::builder().child(&list).build();
            host.present();
            let paint = || {
                list.allocate(240, 220, -1, None);
                rows.each_ref().map(|row| {
                    let snapshot = gtk::Snapshot::new();
                    list.snapshot_child(row, &snapshot);
                    snapshot.to_node().unwrap().bounds().center().y()
                })
            };
            let before = paint();
            rows[0].preview_slot(0, 2);
            assert_eq!(rows[0].index(), 1);
            let paint_at = |us: i64| {
                for row in &rows[..2] {
                    let mut slide = row.imp().slide.get().unwrap();
                    slide.start_us = row.frame_clock().unwrap().frame_time() - us;
                    row.imp().slide.set(Some(slide));
                    row.queue_draw();
                }
                paint()
            };
            // Pin the animation just before its start to inspect the exact
            // first frame without relying on the test host's refresh rate.
            assert_eq!(paint_at(-SLIDE_US), before);
            let mid = paint_at(SLIDE_US / 2);
            assert!(mid[0] > before[0] && mid[0] < before[1]);
            assert!(mid[1] < before[1] && mid[1] > before[0]);
            assert!(rows[2].imp().slide.get().is_none());
            rows[0].preview_slot(0, 0);
            assert_eq!(paint_at(-SLIDE_US), mid);
            assert_eq!(paint_at(SLIDE_US), before);
            host.close();
            settings.set_gtk_enable_animations(animations);
        });
    }

    #[test]
    fn queue_flip_eases_out_then_stops_exactly_at_the_target() {
        let slide = Slide {
            start_us: 10,
            from_y: 112.0,
            painted_y: 112.0,
        };
        assert_eq!(slide.offset(56.0, 10), 56.0);
        assert_eq!(slide.offset(56.0, 75_010), 7.0);
        assert_eq!(slide.offset(56.0, 150_010), 0.0);
        assert_eq!(slide.offset(168.0, 160_010), 0.0);
    }
}
