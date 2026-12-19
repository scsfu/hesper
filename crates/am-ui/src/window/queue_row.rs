//! Move the painted row only. GtkListBox keeps the original hit targets, scroll
//! extent and native drag source throughout a reorder, including over the divider.
use gtk4::{self as gtk, glib, prelude::*, subclass::prelude::*};
use libadwaita::{self as adw, prelude::*};
use std::cell::OnceCell;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct QueueRow {
        pub motion: OnceCell<adw::TimedAnimation>,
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
            let offset = self.motion.get().map_or(0.0, |animation| animation.value());
            snapshot.save();
            snapshot.translate(&gtk::graphene::Point::new(0.0, offset as f32));
            self.parent_snapshot(snapshot);
            snapshot.restore();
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
        let row: Self = glib::Object::new();
        row.set_overflow(gtk::Overflow::Visible);
        row.upcast()
    }

    pub(super) fn slide_to(&self, offset: f64) {
        if offset == 0.0 && self.imp().motion.get().is_none() {
            return;
        }
        let motion = self.imp().motion.get_or_init(|| {
            let weak = self.downgrade();
            let target = adw::CallbackAnimationTarget::new(move |_| {
                if let Some(row) = weak.upgrade() {
                    row.queue_draw();
                }
            });
            adw::TimedAnimation::new(
                self,
                0.0,
                0.0,
                super::QueueDropIndicator::TRANSITION_MS,
                target,
            )
        });
        if motion.value_to() != offset {
            motion.set_value_from(motion.value());
            motion.set_value_to(offset);
            motion.play();
        }
    }
}
