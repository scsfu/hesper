//! A stable list row. Odd ranks are committed positions, even ranks are
//! insertion points. Only the dragged row needs a GTK sort notification.
use gtk4::{self as gtk, glib, prelude::*, subclass::prelude::*};
use std::cell::Cell;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct QueueRow {
        pub rank: Cell<usize>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for QueueRow {
        const NAME: &'static str = "HesperQueueRow";
        type Type = super::QueueRow;
        type ParentType = gtk::ListBoxRow;
    }

    impl ObjectImpl for QueueRow {}
    impl ListBoxRowImpl for QueueRow {}
    impl WidgetImpl for QueueRow {}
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

    pub(super) fn preview_slot(&self, insertion: usize) {
        let rank = insertion * 2;
        if self.imp().rank.replace(rank) != rank {
            self.changed();
        }
    }
}
