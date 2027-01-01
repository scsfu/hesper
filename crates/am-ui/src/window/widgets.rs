use super::*;

pub(super) const COLLECTION_INK_GAP: i32 = 14;

// Titles and description previews are capped at two lines. A single
// GtkLabel keeps the original wrapping, ellipsis and accessible text.
fn wrapped_ink(layout: &gtk::pango::Layout) -> Option<(i32, i32)> {
    if layout.line_count() != 2 {
        return None;
    }
    let mut iter = layout.iter();
    let mut first = iter.line_extents().0;
    iter.next_line();
    let mut last = iter.line_extents().0;
    gtk::pango::extents_to_pixels(Some(&mut first), None);
    gtk::pango::extents_to_pixels(Some(&mut last), None);
    Some((first.height(), last.height()))
}

mod wrapped_row_imp {
    use super::*;

    #[derive(Default)]
    pub struct WrappedRow;

    #[glib::object_subclass]
    impl ObjectSubclass for WrappedRow {
        const NAME: &'static str = "HesperCollectionWrappedRow";
        type Type = super::WrappedRow;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for WrappedRow {}
    impl BoxImpl for WrappedRow {}

    impl WidgetImpl for WrappedRow {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let row = self.obj();
            let Some(label) = row.first_child().and_downcast::<gtk::Label>() else {
                return self.parent_snapshot(snapshot);
            };
            let layout = label.layout();
            if label.has_css_class("hesper-collection-description") {
                return self.parent_snapshot(snapshot);
            }
            let Some((first, last)) = wrapped_ink(&layout) else {
                return self.parent_snapshot(snapshot);
            };
            // GtkLabel owns its Pango layout. Keep the first line in place
            // and shift only the second part of the same styled render node.
            let ink = layout.pixel_extents().0.height();
            let offset = row.height() - ink;
            let split = (first + ink - last) as f32 / 2.;
            let painted = gtk::Snapshot::new();
            row.snapshot_child(&label, &painted);
            if let Some(node) = painted.to_node() {
                let bounds = node.bounds();
                for (top, bottom, dy) in [
                    (bounds.y(), split, 0.),
                    (split, bounds.bottom_left().y(), offset as f32),
                ] {
                    snapshot.save();
                    snapshot.translate(&gtk::graphene::Point::new(0., dy));
                    snapshot.push_clip(&gtk::graphene::Rect::new(
                        bounds.x(),
                        top,
                        bounds.width(),
                        bottom - top,
                    ));
                    snapshot.append_node(&node);
                    snapshot.pop();
                    snapshot.restore();
                }
            }
            if let Some(more) = label.next_sibling().filter(WidgetExt::should_layout) {
                row.snapshot_child(&more, snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct WrappedRow(ObjectSubclass<wrapped_row_imp::WrappedRow>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

// The title, artist links, metadata and description all participate in the
// same vertical rhythm. Allocate GtkLabel its untrimmed logical line box, but
// reserve only the painted pixels in the parent. Include the final descender
// on wrapped labels and never center the title inside a taller single line.
struct LabelInk {
    top: i32,
    height: i32,
    logical_height: i32,
    last_height: i32,
}

impl LabelInk {
    fn measure(label: &gtk::Label, width: i32) -> Self {
        let layout = label.layout().copy();
        layout.set_width(if width > 0 {
            width.saturating_mul(gtk::pango::SCALE)
        } else {
            -1
        });
        if label.lines() > 0 {
            layout.set_height(-label.lines());
        }
        let (ink, logical) = layout.pixel_extents();
        let (height, last_height) =
            wrapped_ink(&layout).map_or((ink.height(), ink.height()), |(first, last)| {
                // Description leading comes from Pango's CSS line height.
                // Only wrapped titles use the larger inter-row gap.
                let height = if label.has_css_class("hesper-collection-description") {
                    ink.height()
                } else {
                    first + COLLECTION_INK_GAP + last
                };
                (height, last)
            });
        Self {
            top: ink.y() - logical.y(),
            height: height.max(1),
            last_height,
            logical_height: logical.height().max(1),
        }
    }

    fn allocate(&self, label: &gtk::Label, x: i32, y: i32, width: i32) {
        let shift = gtk::graphene::Point::new(x as f32, (y - self.top) as f32);
        label.allocate(
            width,
            self.logical_height,
            -1,
            Some(gtk::gsk::Transform::new().translate(&shift)),
        );
    }
}

mod collection_text_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct CollectionTextLayout(pub Cell<i32>);

    #[glib::object_subclass]
    impl ObjectSubclass for CollectionTextLayout {
        const NAME: &'static str = "HesperCollectionTextLayout";
        type Type = super::CollectionTextLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for CollectionTextLayout {}

    // Most rows are a single label. A badge adds one leading icon and the
    // description may add a trailing "More" label.
    struct Row {
        text: gtk::Label,
        extra: Option<gtk::Widget>,
        gap: i32,
    }

    impl Row {
        fn from_widget(widget: &gtk::Widget, gap: i32) -> Option<Self> {
            let first = widget.first_child().filter(WidgetExt::should_layout)?;
            let next = first.next_sibling().filter(WidgetExt::should_layout);
            let (text, extra) = if first.is::<gtk::Label>() {
                (first, next)
            } else {
                (next?, Some(first))
            };
            Some(Self {
                text: text.downcast().ok()?,
                extra,
                gap,
            })
        }

        fn text_width(&self, width: i32) -> i32 {
            if width <= 0 {
                return -1;
            }
            self.extra.as_ref().map_or(width, |extra| {
                let w = extra.measure(gtk::Orientation::Horizontal, -1).1;
                (width - w.min(width / 2) - self.gap).max(1)
            })
        }
    }

    impl LayoutManagerImpl for CollectionTextLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(row) = Row::from_widget(widget, self.0.get()) else {
                return (0, 0, -1, -1);
            };
            if orientation == gtk::Orientation::Horizontal {
                let (mut min, mut nat, _, _) = row.text.measure(orientation, -1);
                if let Some(extra) = row.extra {
                    let (extra_min, extra_nat, _, _) = extra.measure(orientation, -1);
                    min += row.gap + extra_min;
                    nat += row.gap + extra_nat;
                }
                return (min, nat, -1, -1);
            }
            let text = LabelInk::measure(&row.text, row.text_width(for_size));
            let mut height = text.height;
            if let Some(link) = row.extra.and_downcast::<gtk::Label>() {
                height += (LabelInk::measure(&link, -1).height - text.last_height).max(0);
            }
            // A narrow inline label can lose its ascenders or descenders at
            // the ellipsis. Its unbounded ink is not a valid minimum height.
            let min =
                if !row.text.wraps() && row.text.ellipsize() != gtk::pango::EllipsizeMode::None {
                    LabelInk::measure(&row.text, 1).height.min(height)
                } else {
                    height
                };
            (min, height, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            let Some(row) = Row::from_widget(widget, self.0.get()) else {
                return;
            };
            let text_w = row.text_width(width);
            let mut text_x = 0;
            if let Some(extra) = row.extra {
                let extra_w = (width - text_w - row.gap).max(1);
                if let Some(link) = extra.downcast_ref::<gtk::Label>() {
                    let ink = LabelInk::measure(link, -1);
                    ink.allocate(link, text_w + row.gap, height - ink.height, extra_w);
                } else {
                    // Keep the icon's native aspect without letting its box
                    // push the next line down when the glyphs are shorter.
                    let h = extra.measure(gtk::Orientation::Vertical, extra_w).1;
                    let shift = gtk::graphene::Point::new(0., (height - h) as f32 * 0.5);
                    extra.allocate(
                        extra_w,
                        h,
                        -1,
                        Some(gtk::gsk::Transform::new().translate(&shift)),
                    );
                    text_x = extra_w + row.gap;
                }
            }
            LabelInk::measure(&row.text, text_w).allocate(&row.text, text_x, 0, text_w);
        }
    }
}

glib::wrapper! {
    pub struct CollectionTextLayout(ObjectSubclass<collection_text_layout_imp::CollectionTextLayout>)
        @extends gtk::LayoutManager;
}

impl CollectionTextLayout {
    pub(super) fn new(spacing: i32) -> Self {
        let layout: Self = glib::Object::new();
        layout.imp().0.set(spacing);
        layout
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
