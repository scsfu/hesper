//! Position the two visible ink boxes as one centered value, independently
//! aligning the shorter lowercase unit with the center of the tabular digits.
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
                let ink = label.layout().extents().0;
                (label, ink)
            });
            let scale = pango::SCALE as f32;
            let span = (labels[0].1.width() + labels[1].1.width()) as f32 / scale + GAP as f32;
            let mut x = (width as f32 - span) * 0.5;
            for (label, ink) in labels {
                let origin = graphene::Point::new(
                    x - ink.x() as f32 / scale,
                    (height as f32 - ink.height() as f32 / scale) * 0.5 - ink.y() as f32 / scale,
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
