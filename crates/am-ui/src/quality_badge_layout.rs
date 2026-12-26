//! Center the painted icon and label together inside either quality button.

use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{glib, graphene, gsk, prelude::*};

const GAP: i32 = 4;

pub(crate) fn install(button: &gtk::MenuButton) {
    button
        .child()
        .expect("quality badge row")
        .set_layout_manager(Some(glib::Object::new::<QualityBadgeLayout>()));
}

glib::wrapper! {
    pub struct QualityBadgeLayout(ObjectSubclass<imp::QualityBadgeLayout>)
        @extends gtk::LayoutManager;
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct QualityBadgeLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for QualityBadgeLayout {
        const NAME: &'static str = "HesperQualityBadgeLayout";
        type Type = super::QualityBadgeLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for QualityBadgeLayout {}

    // The dock uses one label slot. Fullscreen crossfades between two slots.
    fn visible_label(text: &gtk::Widget) -> Option<gtk::Label> {
        let slot = match text.downcast_ref::<gtk::Stack>() {
            Some(stack) => stack.visible_child()?,
            None => text.clone(),
        };
        slot.first_child().and_downcast()
    }

    impl LayoutManagerImpl for QualityBadgeLayout {
        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(text) = widget.last_child() else {
                return (0, 0, -1, -1);
            };
            let (min, nat, _, _) = text.measure(orientation, for_size);
            let Some(icon) = widget.first_child().filter(WidgetExt::should_layout) else {
                return (min, nat, -1, -1);
            };
            let (size, _, _, _) = icon.measure(orientation, -1);
            if orientation == gtk::Orientation::Horizontal {
                (min + size + GAP, nat + size + GAP, -1, -1)
            } else {
                (min.max(size), nat.max(size), -1, -1)
            }
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let Some(text) = widget.last_child() else {
                return;
            };
            let icon = widget
                .first_child()
                .and_downcast::<gtk::Image>()
                .filter(WidgetExt::should_layout);
            let size = icon.as_ref().map_or(0, |i| i.pixel_size());
            let prefix = if icon.is_some() { size + GAP } else { 0 };
            let text_width = (width - prefix).max(0);
            let rtl = widget.direction() == gtk::TextDirection::Rtl;
            let dx = visible_label(&text).map_or(0.0, |label| {
                let (ink, _) = label.layout().extents();
                let scale = gtk::pango::SCALE as f32;
                let mut left = ink.x() as f32 / scale;
                let mut right = text_width as f32 - (ink.x() + ink.width()) as f32 / scale;
                if let Some(icon) = &icon {
                    // Double D starts at x=.818 in a 17-unit viewBox. The
                    // lossless waveform extends to both edges of its viewBox.
                    let inset =
                        if icon.icon_name().as_deref() == Some("hesper-dolby-atmos-symbolic") {
                            size as f32 * 0.818 / 17.0
                        } else {
                            0.0
                        };
                    if rtl { right = inset } else { left = inset }
                }
                (right - left) * 0.5
            });
            let translate = |x: i32, y: f32| {
                Some(gsk::Transform::new().translate(&graphene::Point::new(x as f32 + dx, y)))
            };
            if let Some(icon) = icon {
                // GtkBox rounds away half a pixel on odd-height rows.
                let x = if rtl { width - size } else { 0 };
                icon.allocate(size, size, -1, translate(x, (height - size) as f32 * 0.5));
            }
            text.allocate(
                text_width,
                height,
                -1,
                translate(if rtl { 0 } else { prefix }, 0.0),
            );
        }
    }
}

// GSK text nodes snap baselines to device pixels. Keep the GtkLabel for
// shaping, measurement and accessibility, but paint its outline at the
// fractional center of the slot. GtkStack can still crossfade both slots.
glib::wrapper! {
    pub struct HesperBadgeLabelSlot(ObjectSubclass<slot::BadgeLabelSlot>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

mod slot {
    use super::*;

    #[derive(Default)]
    pub struct BadgeLabelSlot;

    #[glib::object_subclass]
    impl ObjectSubclass for BadgeLabelSlot {
        const NAME: &'static str = "HesperBadgeLabelSlot";
        type Type = super::HesperBadgeLabelSlot;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for BadgeLabelSlot {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_layout_manager(Some(glib::Object::new::<
                crate::player_bar::OpticalCenterLayout,
            >()));
        }
    }
    impl BoxImpl for BadgeLabelSlot {}
    impl WidgetImpl for BadgeLabelSlot {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let slot = self.obj();
            let Some(label) = slot.first_child().and_downcast::<gtk::Label>() else {
                return;
            };
            // Let GTK render fallback fonts (e.g. localized statuses) normally.
            if !label.text().is_ascii() {
                return self.parent_snapshot(snapshot);
            }
            let builder = gsk::PathBuilder::new();
            builder.add_layout(&label.layout());
            let path = builder.to_path();
            let Some(bounds) = path.bounds() else {
                return self.parent_snapshot(snapshot);
            };
            let y = slot.height() as f32 * 0.5 - bounds.center().y();
            snapshot.save();
            snapshot.translate(&graphene::Point::new(label.layout_offsets().0 as f32, y));
            snapshot.append_fill(&path, gsk::FillRule::Winding, &label.color());
            snapshot.restore();
        }
    }
}
