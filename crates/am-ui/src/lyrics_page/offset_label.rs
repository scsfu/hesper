//! Align the number and unit on a common baseline, then center their ink as a pair.
use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{glib, graphene, gsk, pango, prelude::*};

const GAP: i32 = 2;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct OffsetLabelLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for OffsetLabelLayout {
        const NAME: &'static str = "HesperOffsetLabelLayout";
        type Type = super::OffsetLabelLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for OffsetLabelLayout {}

    impl LayoutManagerImpl for OffsetLabelLayout {
        fn measure(
            &self,
            widget: &gtk::Widget,
            axis: gtk::Orientation,
            _: i32,
        ) -> (i32, i32, i32, i32) {
            let value = widget.first_child().unwrap().measure(axis, -1).1;
            let unit = widget.last_child().unwrap().measure(axis, -1).1;
            let size = if axis == gtk::Orientation::Horizontal {
                value + GAP + unit
            } else {
                value.max(unit)
            };
            (size, size, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _: i32) {
            let labels = [widget.first_child(), widget.last_child()].map(|child| {
                let label = child.and_downcast::<gtk::Label>().unwrap();
                let layout = label.layout();
                (label, layout.extents().0, layout.baseline())
            });
            let scale = pango::SCALE as f32;
            let span = (labels[0].1.width() + labels[1].1.width()) as f32 / scale + GAP as f32;
            let top = labels
                .iter()
                .map(|(_, ink, base)| ink.y() - base)
                .min()
                .unwrap();
            let bottom = labels
                .iter()
                .map(|(_, ink, base)| ink.y() + ink.height() - base)
                .max()
                .unwrap();
            let baseline = (height as f32 - (top + bottom) as f32 / scale) * 0.5;
            let mut x = (width as f32 - span) * 0.5;
            for (label, ink, base) in labels {
                let origin = graphene::Point::new(
                    x - ink.x() as f32 / scale,
                    baseline - base as f32 / scale,
                );
                let w = label.measure(gtk::Orientation::Horizontal, -1).1;
                label.allocate(
                    w,
                    height,
                    -1,
                    Some(gsk::Transform::new().translate(&origin)),
                );
                x += ink.width() as f32 / scale + GAP as f32;
            }
        }
    }
}

glib::wrapper! {
    pub struct OffsetLabelLayout(ObjectSubclass<imp::OffsetLabelLayout>)
        @extends gtk::LayoutManager;
}
