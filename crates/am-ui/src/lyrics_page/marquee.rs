//! Reuse one fully shaped GtkLabel for the two halves of the scrolling title.
use std::cell::{Cell, RefCell};

use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, graphene, gsk, prelude::*};

const DELAY_US: i64 = 2_000_000;
const POST_WRAP_PAUSE_US: i64 = 2_000_000;
const SPEED: f64 = 30.0;
const GAP: f64 = 50.0;
const EDGE: f32 = 12.0;
const STATIC_RIGHT_FADE: f32 = 24.0;

fn scroll_distance(elapsed_us: i64, text_width: i32) -> f32 {
    let elapsed = elapsed_us.max(0);
    if elapsed < DELAY_US {
        return 0.0;
    }
    let width = f64::from(text_width.max(1));
    let total_travel = width + GAP;
    let travel_us = (total_travel / SPEED * 1_000_000.0).round() as i64;
    if travel_us <= 0 {
        return 0.0;
    }
    let cycle_pos = (elapsed - DELAY_US) % (travel_us + POST_WRAP_PAUSE_US);
    if cycle_pos >= travel_us {
        // Post-wrap pause: wrapped copy has landed cleanly at x = 0.
        0.0
    } else {
        (cycle_pos as f64 / travel_us as f64 * total_travel) as f32
    }
}

/// Strength of the left-edge fade in `[0.0, 1.0]`.
/// Strictly `0.0` at rest/pause so the first glyph is never clipped, ramping
/// smoothly to `1.0` as `distance` grows across `EDGE` and back to `0.0` as
/// the wrapped copy lands at `x = 0`.
pub(super) fn left_fade_strength(distance: f32, total_travel: f32) -> f32 {
    if total_travel <= 0.0 || distance <= 0.0 {
        return 0.0;
    }
    let remaining = (total_travel - distance).max(0.0);
    (distance.min(remaining) / EDGE).clamp(0.0, 1.0)
}

/// Left-edge stop alpha for `gsk::MaskMode::Alpha` (`1.0` = fully visible,
/// `0.0` = fully faded).
pub(super) fn left_edge_mask_alpha(distance: f32, total_travel: f32) -> f32 {
    1.0 - left_fade_strength(distance, total_travel)
}

mod imp {
    use super::*;

    pub struct HesperTitleMarquee {
        pub(super) tick: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) start: Cell<Option<i64>>,
        pub(super) distance: Cell<f32>,
        pub(super) scroll_enabled: Cell<bool>,
    }

    impl Default for HesperTitleMarquee {
        fn default() -> Self {
            Self {
                tick: RefCell::new(None),
                start: Cell::new(None),
                distance: Cell::new(0.0),
                scroll_enabled: Cell::new(true),
            }
        }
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
        pub(super) fn stop(&self) {
            if let Some(tick) = self.tick.take() {
                tick.remove();
            }
            self.start.set(None);
            self.distance.set(0.0);
        }

        pub(super) fn sync_motion(&self) {
            let obj = self.obj();
            let Some(label) = obj.first_child() else {
                return;
            };
            if !self.scroll_enabled.get()
                || !obj.is_mapped()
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
            let enabled = self.scroll_enabled.get();
            let x = if enabled { self.distance.get() } else { 0.0 };
            let total_travel = label.width() as f32 + GAP as f32;
            let left_alpha = left_edge_mask_alpha(x, total_travel);
            let left_fade = (EDGE / w).min(0.5);
            let right_fade = (if enabled { EDGE } else { STATIC_RIGHT_FADE } / w).min(0.5);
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
                    stop(0.0, left_alpha),
                    stop(left_fade, 1.0),
                    stop(1.0 - right_fade, 1.0),
                    stop(1.0, 0.0),
                ],
            );
            snapshot.pop();
            if enabled {
                for dx in [-x, total_travel - x] {
                    if dx < w {
                        snapshot.save();
                        snapshot.translate(&graphene::Point::new(dx, 0.0));
                        obj.snapshot_child(&label, snapshot);
                        snapshot.restore();
                    }
                }
            } else {
                obj.snapshot_child(&label, snapshot);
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
    pub fn set_scroll_enabled(&self, enabled: bool) {
        let imp = self.imp();
        if imp.scroll_enabled.replace(enabled) == enabled {
            return;
        }
        if !enabled {
            imp.stop();
        } else {
            imp.start.set(None);
            imp.distance.set(0.0);
            imp.sync_motion();
        }
        self.queue_draw();
    }

    #[must_use]
    pub fn is_scroll_enabled(&self) -> bool {
        self.imp().scroll_enabled.get()
    }

    #[cfg(test)]
    pub(super) fn is_scrolling(&self) -> bool {
        self.imp().tick.borrow().is_some()
    }

    #[cfg(test)]
    pub(super) fn distance(&self) -> f32 {
        self.imp().distance.get()
    }

    pub(super) fn restart(&self) {
        let imp = self.imp();
        imp.start.set(None);
        imp.distance.set(0.0);
        if imp.scroll_enabled.get() {
            imp.sync_motion();
        } else {
            imp.stop();
        }
        self.queue_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_waits_then_scrolls_one_copy_and_pauses_after_wrap() {
        let text_w = 300;
        let total_travel = f64::from(text_w) + GAP; // 350.0
        let travel_us = (total_travel / SPEED * 1_000_000.0).round() as i64; // 11_666_667

        // Initial pause holds strictly at 0.0
        assert_eq!(scroll_distance(0, text_w), 0.0);
        assert_eq!(scroll_distance(DELAY_US - 1, text_w), 0.0);
        assert_eq!(scroll_distance(DELAY_US, text_w), 0.0);

        // Mid-travel is linear at SPEED px/s
        let mid = scroll_distance(DELAY_US + travel_us / 2, text_w);
        assert!(
            (mid - (total_travel * 0.5) as f32).abs() < 0.01,
            "mid={mid}"
        );

        // Right before wrap lands cleanly near total_travel
        let end = scroll_distance(DELAY_US + travel_us - 1, text_w);
        assert!(
            (end - total_travel as f32).abs() < 0.01,
            "end={end}, total_travel={total_travel}"
        );

        // Clear pause after wrap-around for POST_WRAP_PAUSE_US
        assert_eq!(scroll_distance(DELAY_US + travel_us, text_w), 0.0);
        assert_eq!(
            scroll_distance(DELAY_US + travel_us + POST_WRAP_PAUSE_US / 2, text_w),
            0.0
        );
        assert_eq!(
            scroll_distance(DELAY_US + travel_us + POST_WRAP_PAUSE_US - 1, text_w),
            0.0
        );
        assert_eq!(
            scroll_distance(DELAY_US + travel_us + POST_WRAP_PAUSE_US, text_w),
            0.0
        );

        // Second cycle advances smoothly again
        let mid2 = scroll_distance(
            DELAY_US + travel_us + POST_WRAP_PAUSE_US + travel_us / 2,
            text_w,
        );
        assert!((mid2 - mid).abs() < 0.01);
    }

    #[test]
    fn left_fade_is_zero_at_rest_and_ramps_smoothly_on_start_and_wrap() {
        let total_travel = 350.0_f32;

        // Zero left fade at rest / pause (mask alpha == 1.0, never eating first glyph)
        assert_eq!(left_fade_strength(0.0, total_travel), 0.0);
        assert_eq!(left_edge_mask_alpha(0.0, total_travel), 1.0);

        // Smooth monotonic ramp from 0.0 -> 1.0 across [0, EDGE]
        let mut prev = 0.0_f32;
        for step in 1..=12 {
            let d = step as f32;
            let s = left_fade_strength(d, total_travel);
            assert!(
                (s - (d / EDGE).clamp(0.0, 1.0)).abs() < 1e-6,
                "step={step} s={s}"
            );
            assert!(s >= prev && s - prev <= 1.0 / EDGE + 1e-5);
            assert!((left_edge_mask_alpha(d, total_travel) - (1.0 - s)).abs() < 1e-6);
            prev = s;
        }
        assert_eq!(left_fade_strength(EDGE, total_travel), 1.0);
        assert_eq!(left_fade_strength(total_travel * 0.5, total_travel), 1.0);
        assert_eq!(left_edge_mask_alpha(total_travel * 0.5, total_travel), 0.0);

        // Smooth monotonic ramp out 1.0 -> 0.0 as wrapped copy lands at x = 0
        let mut prev_out = 1.0_f32;
        for step in 0..=12 {
            let d = total_travel - EDGE + step as f32;
            let s = left_fade_strength(d, total_travel);
            assert!(s <= prev_out && prev_out - s <= 1.0 / EDGE + 1e-5);
            prev_out = s;
        }
        // Exact landing at total_travel matches rest (0.0 fade / 1.0 mask alpha)
        assert_eq!(left_fade_strength(total_travel, total_travel), 0.0);
        assert_eq!(left_edge_mask_alpha(total_travel, total_travel), 1.0);
    }

    #[test]
    fn scroll_enabled_toggle_stops_motion_and_keeps_left_edge_unclipped() {
        crate::run_gtk_test(|| {
            let marquee: HesperTitleMarquee = glib::Object::new();
            assert!(marquee.is_scroll_enabled());
            let label = gtk::Label::new(Some(&"Very Long Symphony Title ".repeat(10)));
            label.set_single_line_mode(true);
            label.set_parent(&marquee);
            let host = gtk::Window::builder()
                .default_width(200)
                .default_height(40)
                .child(&marquee)
                .build();
            host.present();
            marquee.allocate(200, 32, -1, None);
            assert!(label.width() > marquee.width());

            // Simulate mid-scroll state before disabling
            marquee.imp().distance.set(42.0);
            marquee.set_scroll_enabled(false);
            assert!(!marquee.is_scroll_enabled());
            assert!(!marquee.is_scrolling());
            assert_eq!(marquee.distance(), 0.0);

            let snapshot = gtk::Snapshot::new();
            marquee.imp().snapshot(&snapshot);
            let node = snapshot.to_node().unwrap();
            let serialized = String::from_utf8_lossy(node.serialize().as_ref()).into_owned();
            // When disabled, mask node exists with right fade and full opacity at left edge
            let mask = find_mask_gradient(&node).expect("overflowing static title fades right");
            let stops = mask.color_stops();
            assert_eq!(stops.len(), 4, "tree={serialized}");
            assert!((stops[0].color().alpha() - 1.0).abs() < 1e-6);
            assert!((stops[3].color().alpha() - 0.0).abs() < 1e-6);
            assert!(
                stops[2].offset() < 1.0 - (EDGE / 200.0) + 1e-4,
                "static right fade should be at least EDGE wide: {stops:?}"
            );

            marquee.set_scroll_enabled(true);
            assert!(marquee.is_scroll_enabled());
            assert_eq!(marquee.distance(), 0.0);
            host.close();
        });
    }

    fn find_mask_gradient(node: &gsk::RenderNode) -> Option<gsk::LinearGradientNode> {
        if let Some(grad) = node.downcast_ref::<gsk::LinearGradientNode>() {
            return Some(grad.clone());
        }
        if let Some(mask) = node.downcast_ref::<gsk::MaskNode>() {
            return find_mask_gradient(&mask.mask());
        }
        if let Some(clip) = node.downcast_ref::<gsk::ClipNode>() {
            return find_mask_gradient(&clip.child());
        }
        if let Some(container) = node.downcast_ref::<gsk::ContainerNode>() {
            for i in 0..container.n_children() {
                if let Some(g) = find_mask_gradient(&container.child(i)) {
                    return Some(g);
                }
            }
        }
        None
    }
}
