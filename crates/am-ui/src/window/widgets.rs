use super::*;

// The ascender and fallback font depend on the actual first line. A mixed-script
// probe over-trims Latin titles and misses accents extending above cap height.
fn collection_title_trim(label: &gtk::Label, width: i32) -> (i32, i32) {
    let layout = label.layout().copy();
    if width > 0 {
        layout.set_width(width.saturating_mul(gtk::pango::SCALE));
    }
    let (ink, logical) = layout.iter().line_extents();
    if ink.height() <= 0 {
        return (0, 0);
    }
    // Trim only whole empty pixels. A fractional translation can rasterize
    // the first row of antialiased glyphs above the square cover.
    let top = (ink.y() - logical.y()).max(0) / gtk::pango::SCALE;
    // The following metadata row already has a two-pixel top margin.
    let bottom = if layout.line_count() == 1 {
        let trailing = logical.y() + logical.height() - ink.y() - ink.height();
        trailing.max(0) / gtk::pango::SCALE
    } else {
        0
    };
    (top, bottom)
}

mod optical_top_align_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct OpticalTopAlignLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for OpticalTopAlignLayout {
        const NAME: &'static str = "HesperOpticalTopAlignLayout";
        type Type = super::OpticalTopAlignLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for OpticalTopAlignLayout {}

    impl LayoutManagerImpl for OpticalTopAlignLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else {
                return (0, 0, -1, -1);
            };
            let (min, nat, _, _) = child.measure(orientation, for_size);
            if orientation == gtk::Orientation::Horizontal {
                return (min, nat, -1, -1);
            }
            let (top, bottom) = child
                .downcast_ref::<gtk::Label>()
                .map_or((0, 0), |label| collection_title_trim(label, for_size));
            let trim = if widget
                .parent()
                .is_some_and(|column| column.has_css_class("hesper-compact-metadata"))
            {
                top + bottom
            } else {
                top
            };
            ((min - trim).max(1), (nat - trim).max(1), -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else {
                return;
            };
            let (min_h, nat_h, _, _) = child.measure(gtk::Orientation::Vertical, width);
            let child_h = nat_h.max(min_h).max(1);
            let trim = child
                .downcast_ref::<gtk::Label>()
                .map_or(0.0, |label| collection_title_trim(label, width).0 as f32);
            if trim > 1e-3 {
                let transform =
                    gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(0.0, -trim));
                child.allocate(width, child_h, -1, Some(transform));
            } else {
                child.allocate(width, child_h, -1, None);
            }
        }
    }
}

glib::wrapper! {
    /// Aligns a display title label's visible Pango cap-height top edge flush with
    /// adjacent artwork so playlist and album detail headers share an identical top axis.
    pub struct OpticalTopAlignLayout(ObjectSubclass<optical_top_align_layout_imp::OpticalTopAlignLayout>)
        @extends gtk::LayoutManager;
}

impl OpticalTopAlignLayout {
    pub(super) fn new() -> Self {
        glib::Object::new()
    }
}

/// Horizontal row layout for `[ellipsized_label, optional_more_label]` that caps
/// vertical natural height to minimum height so GTK4's `GtkLabel(wrap + lines: 2)`
/// never inflates the collection header with un-ellipsized paragraph height.
mod description_row_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct DescriptionRowLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for DescriptionRowLayout {
        const NAME: &'static str = "HesperDescriptionRowLayout";
        type Type = super::DescriptionRowLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for DescriptionRowLayout {}

    impl LayoutManagerImpl for DescriptionRowLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(label) = widget.first_child().filter(WidgetExt::should_layout) else {
                return (0, 0, -1, -1);
            };
            let more = label.next_sibling().filter(WidgetExt::should_layout);
            const GAP: i32 = 8;

            if orientation == gtk::Orientation::Horizontal {
                let (l_min, l_nat, _, _) = label.measure(gtk::Orientation::Horizontal, -1);
                if let Some(m) = more {
                    let (m_min, m_nat, _, _) = m.measure(gtk::Orientation::Horizontal, -1);
                    return (l_min + GAP + m_min, l_nat + GAP + m_nat, -1, -1);
                }
                return (l_min, l_nat, -1, -1);
            }

            let (more_w, more_h) = if let Some(ref m) = more {
                let (mw, mnw, _, _) = m.measure(gtk::Orientation::Horizontal, -1);
                let w = mnw.max(mw);
                let (mh, mnh, _, _) = m.measure(gtk::Orientation::Vertical, w);
                (w + GAP, mnh.max(mh))
            } else {
                (0, 0)
            };
            let label_for_w = if for_size > 0 {
                (for_size - more_w).max(1)
            } else {
                -1
            };
            let (l_min_h, _l_nat_h, _, _) = label.measure(gtk::Orientation::Vertical, label_for_w);
            let capped_h = l_min_h.max(more_h);
            (capped_h, capped_h, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            let Some(label) = widget.first_child().filter(WidgetExt::should_layout) else {
                return;
            };
            let more = label.next_sibling().filter(WidgetExt::should_layout);
            const GAP: i32 = 8;

            if let Some(m) = more {
                let (mw, mnw, _, _) = m.measure(gtk::Orientation::Horizontal, -1);
                let more_w = mnw.max(mw).min((width / 2).max(1));
                let (mh, mnh, _, _) = m.measure(gtk::Orientation::Vertical, more_w);
                let more_h = mnh.max(mh).min(height);
                let label_w = (width - more_w - GAP).max(1);
                label.allocate(label_w, height, -1, None);
                let transform = gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(
                    (label_w + GAP) as f32,
                    (height - more_h).max(0) as f32,
                ));
                m.allocate(more_w, more_h, -1, Some(transform));
            } else {
                label.allocate(width, height, -1, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct DescriptionRowLayout(ObjectSubclass<description_row_layout_imp::DescriptionRowLayout>)
        @extends gtk::LayoutManager;
}

impl DescriptionRowLayout {
    pub(super) fn new() -> Self {
        glib::Object::new()
    }
}

mod symbolic_aspect_icon_imp {
    use std::cell::{Cell, RefCell};

    use gtk4 as gtk;
    use gtk4::glib;
    use gtk4::prelude::*;
    use gtk4::subclass::prelude::*;

    #[derive(Default)]
    pub struct SymbolicAspectIcon {
        pub icon_name: RefCell<String>,
        pub icon_width: Cell<i32>,
        pub icon_height: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SymbolicAspectIcon {
        const NAME: &'static str = "HesperSymbolicAspectIcon";
        type Type = super::SymbolicAspectIcon;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for SymbolicAspectIcon {}

    impl WidgetImpl for SymbolicAspectIcon {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let size = match orientation {
                gtk::Orientation::Horizontal => self.icon_width.get().max(1),
                gtk::Orientation::Vertical => self.icon_height.get().max(1),
                _ => self.icon_height.get().max(1),
            };
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let w = widget.width();
            let h = widget.height();
            if w <= 0 || h <= 0 {
                return;
            }
            let name = self.icon_name.borrow();
            if name.is_empty() {
                return;
            }
            let theme = gtk::IconTheme::for_display(&widget.display());
            let paintable = theme.lookup_icon(
                name.as_str(),
                &[],
                w.max(h),
                widget.scale_factor().max(1),
                gtk::TextDirection::None,
                gtk::IconLookupFlags::FORCE_SYMBOLIC,
            );
            let fg = widget.color();
            paintable.snapshot_symbolic(snapshot, f64::from(w), f64::from(h), &[fg]);
        }
    }
}

glib::wrapper! {
    /// Renders a symbolic SVG icon at its true non-square aspect ratio using `currentColor`.
    pub struct SymbolicAspectIcon(ObjectSubclass<symbolic_aspect_icon_imp::SymbolicAspectIcon>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl SymbolicAspectIcon {
    pub fn new(icon_name: &str, width: i32, height: i32) -> Self {
        let obj: Self = glib::Object::new();
        *obj.imp().icon_name.borrow_mut() = icon_name.to_owned();
        obj.imp().icon_width.set(width.max(1));
        obj.imp().icon_height.set(height.max(1));
        obj.set_valign(gtk::Align::Center);
        obj.set_halign(gtk::Align::Center);
        obj
    }

    pub fn icon_name(&self) -> String {
        self.imp().icon_name.borrow().clone()
    }
}
