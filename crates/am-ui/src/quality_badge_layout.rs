//! Center the painted icon and label together inside either quality button.

use std::cell::Cell;

use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{glib, graphene, gsk, prelude::*};

use crate::window::SymbolicAspectIcon;

pub(crate) const GAP: i32 = 4;
pub(crate) const ATMOS: (&str, i32, i32) = ("hesper-dolby-atmos-symbolic", 14, 10);
pub(crate) const LOSSLESS: (&str, i32, i32) = ("hesper-lossless-symbolic", 16, 10);

pub(crate) struct BadgePage {
    row: gtk::Box,
    symbol: Cell<Option<(&'static str, i32, i32)>>,
    pub icon: SymbolicAspectIcon,
    pub label: gtk::Label,
}

impl BadgePage {
    fn new(stack: &gtk::Stack, name: &str) -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, GAP);
        row.set_layout_manager(Some(glib::Object::new::<QualityBadgeLayout>()));
        let icon = glib::Object::new::<SymbolicAspectIcon>();
        icon.set_visible(false);
        row.append(&icon);

        let slot = glib::Object::new::<HesperBadgeLabelSlot>();
        let label = gtk::Label::builder()
            .label("Audio")
            .single_line_mode(true)
            .build();
        label.add_css_class("hesper-quality-badge-label");
        slot.append(&label);
        row.append(&slot);
        stack.add_named(&row, Some(name));
        Self {
            row,
            icon,
            label,
            symbol: Cell::default(),
        }
    }
}

pub(crate) struct QualityBadge {
    stack: gtk::Stack,
    scale: Cell<f64>,
    pub pages: [BadgePage; 2],
}

impl QualityBadge {
    pub fn new(stack: &gtk::Stack) -> Self {
        Self {
            stack: stack.clone(),
            scale: Cell::new(1.0),
            pages: [BadgePage::new(stack, "a"), BadgePage::new(stack, "b")],
        }
    }

    fn current_index(&self) -> usize {
        usize::from(self.stack.visible_child().as_ref() == Some(self.pages[1].row.upcast_ref()))
    }

    pub fn current(&self) -> &BadgePage {
        &self.pages[self.current_index()]
    }

    // Both sides of a running crossfade share the label's scale.
    pub fn set_font_px(&self, px: f64) {
        let scale = px / 12.0;
        if self.scale.replace(scale) != scale {
            for page in &self.pages {
                if let Some(symbol) = page.symbol.get() {
                    self.size_icon(page, symbol);
                }
            }
        }
    }

    fn size_icon(&self, page: &BadgePage, (name, width, height): (&str, i32, i32)) {
        let scaled = |value| (f64::from(value) * self.scale.get()).round() as i32;
        page.icon.set_icon(name, scaled(width), scaled(height));
    }

    pub fn update(&self, text: &str, symbol: Option<(&'static str, i32, i32)>) {
        let index = self.current_index();
        let current = &self.pages[index];
        if current.label.label() == text && current.symbol.get() == symbol {
            return;
        }
        // Keep both outgoing widgets intact while GtkStack fades their row.
        let next = &self.pages[1 - index];
        next.symbol.set(symbol);
        self.size_icon(next, symbol.unwrap_or(("", 1, 1)));
        next.icon.set_visible(symbol.is_some());
        next.label.set_label(text);
        self.stack.set_visible_child(&next.row);
    }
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
            let icon = widget.first_child().filter(WidgetExt::should_layout);
            let icon_width = icon
                .as_ref()
                .map_or(0, |i| i.measure(gtk::Orientation::Horizontal, -1).1);
            let prefix = if icon.is_some() { icon_width + GAP } else { 0 };
            let text_width = (width - prefix).max(0);
            let rtl = widget.direction() == gtk::TextDirection::Rtl;
            let dx = text
                .first_child()
                .and_downcast::<gtk::Label>()
                .map_or(0.0, |label| {
                    let (ink, _) = label.layout().extents();
                    let scale = gtk::pango::SCALE as f32;
                    let mut left = ink.x() as f32 / scale;
                    let mut right = text_width as f32 - (ink.x() + ink.width()) as f32 / scale;
                    if icon.is_some() {
                        // Both marks reach the horizontal edge to within 0.01px.
                        if rtl { right = 0.0 } else { left = 0.0 }
                    }
                    (right - left) * 0.5
                });
            let translate = |x: i32, y: f32| {
                Some(gsk::Transform::new().translate(&graphene::Point::new(x as f32 + dx, y)))
            };
            if let Some(icon) = icon {
                // GtkBox rounds away half a pixel on odd-height rows.
                let icon_height = icon.measure(gtk::Orientation::Vertical, icon_width).1;
                let x = if rtl { width - icon_width } else { 0 };
                icon.allocate(
                    icon_width,
                    icon_height,
                    -1,
                    translate(x, (height - icon_height) as f32 * 0.5),
                );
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
            if !label.text().is_ascii()
                || !crate::ink::paint_centered_label(
                    snapshot,
                    &label,
                    0.0,
                    slot.height() as f32 * 0.5,
                )
            {
                self.parent_snapshot(snapshot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_switches_whole_rows_and_preserves_outgoing_content() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let bar = crate::HesperPlayerBar::new();
            let page = crate::HesperLyricsPage::new();
            for (badge, duration) in [(bar.quality(), 200), (page.quality(), 220)] {
                assert_eq!(badge.stack.transition_duration(), duration);
                assert_eq!(
                    badge.stack.transition_type(),
                    gtk::StackTransitionType::Crossfade
                );
                badge.update("Atmos", Some(ATMOS));
                let outgoing = badge.current();
                badge.update("Lossless", Some(LOSSLESS));
                let current = badge.current();
                assert_ne!(current.row, outgoing.row);
                assert_eq!(outgoing.label.text(), "Atmos");
                assert_eq!(outgoing.icon.icon_name(), ATMOS.0);
                assert_eq!(current.icon.icon_name(), LOSSLESS.0);
                for slot in [outgoing, current] {
                    assert_eq!(slot.icon.parent().as_ref(), Some(slot.row.upcast_ref()));
                    assert!(slot.label.is_ancestor(&slot.row));
                }
                badge.update("Lossless", Some(LOSSLESS));
                assert_eq!(current.row, badge.current().row);
                badge.update("AAC", None);
                assert!(!badge.current().icon.get_visible());
                assert_eq!(current.label.text(), "Lossless");
                assert!(current.icon.get_visible());
            }
        });
    }
}
