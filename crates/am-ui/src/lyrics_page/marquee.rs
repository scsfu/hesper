//! Reuse one fully shaped GtkLabel for the two halves of the scrolling title.
use std::cell::{Cell, RefCell};

use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, graphene, gsk, prelude::*};

const DELAY_US: i64 = 2_000_000;
const SPEED: f64 = 30.0;
const GAP: f64 = 50.0;
const EDGE: f32 = 8.0;

fn scroll_distance(elapsed_us: i64, text_width: i32) -> f32 {
    // SMarquee's cycle duration uses the text width, with the gap in the travel distance.
    let width = f64::from(text_width.max(1));
    let travel_us = (width / SPEED * 1_000_000.0).round() as i64;
    let phase = elapsed_us.max(0) % (DELAY_US + travel_us);
    ((phase - DELAY_US).max(0) as f64 / travel_us as f64 * (width + GAP)) as f32
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct HesperTitleMarquee {
        pub(super) tick: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) start: Cell<Option<i64>>,
        pub(super) distance: Cell<f32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperTitleMarquee {
        const NAME: &'static str = "HesperTitleMarquee";
        type Type = super::HesperTitleMarquee;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for HesperTitleMarquee {
        fn dispose(&self) {
            self.stop();
            if let Some(label) = self.obj().first_child() {
                label.unparent();
            }
        }
    }

    impl HesperTitleMarquee {
        fn stop(&self) {
            if let Some(tick) = self.tick.take() {
                tick.remove();
            }
            self.start.set(None);
            self.distance.set(0.0);
        }

        fn sync_motion(&self) {
            let obj = self.obj();
            let Some(label) = obj.first_child() else {
                return;
            };
            if !obj.is_mapped()
                || label.width() <= obj.width()
                || !obj.settings().is_gtk_enable_animations()
            {
                self.stop();
            } else if self.tick.borrow().is_none() {
                self.tick
                    .replace(Some(obj.add_tick_callback(move |obj, clock| {
                        let imp = obj.imp();
                        let now = clock.frame_time();
                        let start = imp.start.get().unwrap_or(now);
                        imp.start.set(Some(start));
                        let x = scroll_distance(now - start, label.width());
                        if imp.distance.replace(x) != x {
                            obj.queue_draw();
                        }
                        glib::ControlFlow::Continue
                    })));
            }
        }
    }

    impl WidgetImpl for HesperTitleMarquee {
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Vertical
                && let Some(label) = self.obj().first_child()
            {
                return label.measure(orientation, -1);
            }
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if let Some(label) = self.obj().first_child() {
                let (_, natural, _, _) = label.measure(gtk::Orientation::Horizontal, -1);
                label.allocate(width.max(natural), height, baseline, None);
                self.sync_motion();
            }
        }

        fn map(&self) {
            self.parent_map();
            self.sync_motion();
        }

        fn unmap(&self) {
            self.stop();
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let Some(label) = obj.first_child() else {
                return;
            };
            if label.width() <= obj.width() {
                obj.snapshot_child(&label, snapshot);
                return;
            }
            let w = obj.width().max(1) as f32;
            let h = obj.height() as f32;
            let fade = (EDGE / w).min(0.5);
            let x = self.distance.get();
            let stop =
                |offset, alpha| gsk::ColorStop::new(offset, gdk::RGBA::new(1.0, 1.0, 1.0, alpha));
            let bounds = graphene::Rect::new(0.0, 0.0, w, h);
            snapshot.push_clip(&bounds);
            snapshot.push_mask(gsk::MaskMode::Alpha);
            snapshot.append_linear_gradient(
                &bounds,
                &graphene::Point::zero(),
                &graphene::Point::new(w, 0.0),
                &[
                    stop(0.0, if x > 0.0 { 0.0 } else { 1.0 }),
                    stop(fade, 1.0),
                    stop(1.0 - fade, 1.0),
                    stop(1.0, 0.0),
                ],
            );
            snapshot.pop();
            for dx in [-x, label.width() as f32 + GAP as f32 - x] {
                if dx < w {
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(dx, 0.0));
                    obj.snapshot_child(&label, snapshot);
                    snapshot.restore();
                }
            }
            snapshot.pop();
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct HesperTitleMarquee(ObjectSubclass<imp::HesperTitleMarquee>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl HesperTitleMarquee {
    #[cfg(test)]
    pub(super) fn is_scrolling(&self) -> bool {
        self.imp().tick.borrow().is_some()
    }

    pub(super) fn restart(&self) {
        self.imp().start.set(None);
        self.imp().distance.set(0.0);
        self.queue_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn title_waits_then_scrolls_one_copy_including_the_gap() {
        assert_eq!(scroll_distance(2_000_000, 300), 0.0);
        assert_eq!(scroll_distance(7_000_000, 300), 175.0);
        assert_eq!(scroll_distance(12_000_000, 300), 0.0);
        assert_eq!(scroll_distance(13_999_999, 300), 0.0);
        assert_eq!(scroll_distance(19_000_000, 300), 175.0);
        assert_eq!(scroll_distance(25_000_000, 300), 0.0);
    }
}
