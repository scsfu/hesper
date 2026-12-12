use std::cell::Cell;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk};
use gtk4 as gtk;

use super::{COVER_CARD_PX, COVER_CARD_SPACING};

/// 统一卡片网格的单卡目标宽度（`COVER_CARD_PX (168)` + `.hesper-cover-card` 左右各 `8px` 内边距）。
/// 以常量而非子项文本自然宽度决定列数，消除多页（如 728 项专辑页 vs 5 项为你推荐页）之间的列宽偏移。
const COVER_GRID_TARGET_CARD_WIDTH: i32 = COVER_CARD_PX + 16;

mod imp {
    use super::*;

    #[derive(glib::Properties)]
    #[properties(wrapper_type = super::CoverGrid)]
    pub struct CoverGrid {
        #[property(get, set = Self::set_column_spacing, minimum = 0, default = 12)]
        column_spacing: Cell<i32>,
        #[property(get, set = Self::set_max_columns, minimum = 1, default = 6)]
        max_columns: Cell<i32>,
    }

    impl Default for CoverGrid {
        fn default() -> Self {
            Self {
                column_spacing: Cell::new(12),
                max_columns: Cell::new(6),
            }
        }
    }

    impl CoverGrid {
        fn set_column_spacing(&self, spacing: i32) {
            self.column_spacing.set(spacing);
            self.obj().queue_resize();
        }

        fn set_max_columns(&self, columns: i32) {
            self.max_columns.set(columns);
            self.obj().queue_resize();
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CoverGrid {
        const NAME: &'static str = "HesperCoverGrid";
        type Type = super::CoverGrid;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<super::CoverGridLayout>();
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for CoverGrid {}
    impl WidgetImpl for CoverGrid {}
    impl BoxImpl for CoverGrid {}

    #[derive(Default)]
    pub struct CoverGridLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for CoverGridLayout {
        const NAME: &'static str = "HesperCoverGridLayout";
        type Type = super::CoverGridLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for CoverGridLayout {}

    impl LayoutManagerImpl for CoverGridLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let grid = widget.downcast_ref::<super::CoverGrid>().unwrap();
            let children = grid.layout_children();
            let (min_width, _) = card_widths(&children);
            if orientation == gtk::Orientation::Horizontal {
                let min = min_width.min(COVER_GRID_TARGET_CARD_WIDTH);
                return (min, COVER_GRID_TARGET_CARD_WIDTH.max(min), -1, -1);
            }
            let width = if for_size < 0 {
                COVER_GRID_TARGET_CARD_WIDTH.max(min_width)
            } else {
                for_size.max(min_width)
            };
            let (columns, base_width, extra) = grid.column_geometry(width);
            let max_col_width = base_width + i32::from(extra > 0);
            let (mut min_height, mut natural_height) = (0, 0);
            for (index, row) in children.chunks(columns).enumerate() {
                if index > 0 {
                    min_height += COVER_CARD_SPACING;
                    natural_height += COVER_CARD_SPACING;
                }
                let (min, natural) = row_heights(row, max_col_width);
                min_height += min;
                natural_height += natural;
            }
            (min_height, natural_height, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _height: i32, _baseline: i32) {
            let grid = widget.downcast_ref::<super::CoverGrid>().unwrap();
            let children = grid.layout_children();
            let (columns, base_width, extra) = grid.column_geometry(width);
            let gap = grid.column_spacing();
            let rtl = grid.direction() == gtk::TextDirection::Rtl;
            let mut y = 0;
            for row in children.chunks(columns) {
                let mut row_height = 0;
                for (index, child) in row.iter().enumerate() {
                    let col_w = base_width + i32::from((index as i32) < extra);
                    let (min_h, _, _, _) = child.measure(gtk::Orientation::Vertical, col_w);
                    row_height = row_height.max(min_h);
                }
                let mut cursor_x = 0;
                for (index, child) in row.iter().enumerate() {
                    let col_w = base_width + i32::from((index as i32) < extra);
                    let x = if rtl {
                        width - cursor_x - col_w
                    } else {
                        cursor_x
                    };
                    let offset =
                        gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
                    child.allocate(col_w, row_height, -1, Some(offset));
                    cursor_x += col_w + gap;
                }
                y += row_height + COVER_CARD_SPACING;
            }
        }
    }
}

glib::wrapper! {
    pub struct CoverGrid(ObjectSubclass<imp::CoverGrid>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

glib::wrapper! {
    pub struct CoverGridLayout(ObjectSubclass<imp::CoverGridLayout>) @extends gtk::LayoutManager;
}

impl CoverGrid {
    fn layout_children(&self) -> Vec<gtk::Widget> {
        std::iter::successors(self.first_child(), WidgetExt::next_sibling)
            .filter(WidgetExt::should_layout)
            .collect()
    }

    fn column_geometry(&self, width: i32) -> (usize, i32, i32) {
        let gap = self.column_spacing();
        let columns =
            ((width + gap) / (COVER_GRID_TARGET_CARD_WIDTH + gap)).clamp(1, self.max_columns());
        let available = (width - (columns - 1) * gap).max(columns);
        let base_width = available / columns;
        let extra = available % columns;
        (columns as usize, base_width, extra)
    }
}

fn card_widths(children: &[gtk::Widget]) -> (i32, i32) {
    children.iter().fold((0, 0), |(min, natural), child| {
        let (child_min, child_natural, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
        (min.max(child_min), natural.max(child_natural))
    })
}

fn row_heights(row: &[gtk::Widget], width: i32) -> (i32, i32) {
    row.iter().fold((0, 0), |(min, natural), child| {
        let (child_min, child_natural, _, _) = child.measure(gtk::Orientation::Vertical, width);
        (min.max(child_min), natural.max(child_natural))
    })
}
