use std::cell::Cell;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk};
use gtk4 as gtk;

use super::{COVER_CARD_PX, COVER_CARD_SPACING};

/// 统一卡片网格与横向货架的单卡目标宽度（`COVER_CARD_PX` + `.hesper-cover-card` 左右各 `8px` 内边距）。
/// 以常量而非子项文本自然宽度决定列数，消除主页、新发现、广播与资料库网格之间的列宽偏移。
pub(super) const COVER_GRID_TARGET_CARD_WIDTH: i32 = COVER_CARD_PX + 16;
pub(super) const COVER_CARD_COLUMN_SPACING: i32 = 12;
const COVER_CARD_MAX_COLUMNS: i32 = 6;

pub(super) fn cover_column_geometry(width: i32, gap: i32, max_columns: i32) -> (usize, i32, i32) {
    let columns =
        ((width + gap) / (COVER_GRID_TARGET_CARD_WIDTH + gap)).clamp(1, max_columns.max(1));
    let available = (width - (columns - 1) * gap).max(columns);
    let base_width = available / columns;
    let extra = available % columns;
    (columns as usize, base_width, extra)
}

mod imp {
    use super::*;

    #[derive(glib::Properties)]
    #[properties(wrapper_type = super::CoverGrid)]
    pub struct CoverGrid {
        #[property(get, set = Self::set_column_spacing, minimum = 0, default = COVER_CARD_COLUMN_SPACING)]
        column_spacing: Cell<i32>,
        #[property(get, set = Self::set_max_columns, minimum = 1, default = COVER_CARD_MAX_COLUMNS)]
        max_columns: Cell<i32>,
    }

    impl Default for CoverGrid {
        fn default() -> Self {
            Self {
                column_spacing: Cell::new(COVER_CARD_COLUMN_SPACING),
                max_columns: Cell::new(COVER_CARD_MAX_COLUMNS),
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

mod rail_imp {
    use super::*;

    #[derive(glib::Properties)]
    #[properties(wrapper_type = super::CoverRail)]
    pub struct CoverRail {
        #[property(get, set = Self::set_column_spacing, minimum = 0, default = COVER_CARD_COLUMN_SPACING)]
        column_spacing: Cell<i32>,
        #[property(get, set = Self::set_max_columns, minimum = 1, default = COVER_CARD_MAX_COLUMNS)]
        max_columns: Cell<i32>,
        #[property(get, set = Self::set_viewport_width, minimum = 0, default = 0)]
        viewport_width: Cell<i32>,
    }

    impl Default for CoverRail {
        fn default() -> Self {
            Self {
                column_spacing: Cell::new(COVER_CARD_COLUMN_SPACING),
                max_columns: Cell::new(COVER_CARD_MAX_COLUMNS),
                viewport_width: Cell::new(0),
            }
        }
    }

    impl CoverRail {
        fn set_column_spacing(&self, spacing: i32) {
            if self.column_spacing.replace(spacing) != spacing {
                self.obj().queue_resize();
            }
        }

        fn set_max_columns(&self, columns: i32) {
            if self.max_columns.replace(columns) != columns {
                self.obj().queue_resize();
            }
        }

        fn set_viewport_width(&self, width: i32) {
            if self.viewport_width.replace(width) != width {
                self.obj().queue_resize();
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CoverRail {
        const NAME: &'static str = "HesperCoverRail";
        type Type = super::CoverRail;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<super::CoverRailLayout>();
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for CoverRail {}
    impl WidgetImpl for CoverRail {}
    impl BoxImpl for CoverRail {}

    #[derive(Default)]
    pub struct CoverRailLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for CoverRailLayout {
        const NAME: &'static str = "HesperCoverRailLayout";
        type Type = super::CoverRailLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for CoverRailLayout {}

    impl LayoutManagerImpl for CoverRailLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            _for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let rail = widget.downcast_ref::<super::CoverRail>().unwrap();
            let children = rail.layout_children();
            if children.is_empty() {
                return (0, 0, -1, -1);
            }
            let (columns, base_width, extra) = rail.column_geometry();
            let gap = rail.column_spacing();
            if orientation == gtk::Orientation::Horizontal {
                let mut total = 0i32;
                for index in 0..children.len() {
                    if index > 0 {
                        total += gap;
                    }
                    total += base_width + i32::from(((index % columns) as i32) < extra);
                }
                let min_card = card_widths(&children)
                    .0
                    .min(base_width.min(COVER_GRID_TARGET_CARD_WIDTH));
                return (min_card, total.max(min_card), -1, -1);
            }
            let max_col_width = base_width + i32::from(extra > 0);
            let (min_h, nat_h) = row_heights(&children, max_col_width);
            (min_h, nat_h, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let rail = widget.downcast_ref::<super::CoverRail>().unwrap();
            let children = rail.layout_children();
            if children.is_empty() {
                return;
            }
            let (columns, base_width, extra) = rail.column_geometry();
            let gap = rail.column_spacing();
            let rtl = rail.direction() == gtk::TextDirection::Rtl;
            let mut row_height = height;
            for (index, child) in children.iter().enumerate() {
                let col_w = base_width + i32::from(((index % columns) as i32) < extra);
                let (min_h, _, _, _) = child.measure(gtk::Orientation::Vertical, col_w);
                row_height = row_height.max(min_h);
            }
            let mut cursor_x = 0;
            for (index, child) in children.iter().enumerate() {
                let col_w = base_width + i32::from(((index % columns) as i32) < extra);
                let x = if rtl {
                    width - cursor_x - col_w
                } else {
                    cursor_x
                };
                let offset = gsk::Transform::new().translate(&graphene::Point::new(x as f32, 0.0));
                child.allocate(col_w, row_height, -1, Some(offset));
                cursor_x += col_w + gap;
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

glib::wrapper! {
    /// 与 `CoverGrid` 共用同一列宽与间距算法的横向滚动方形卡片货架，
    /// 使主页、新发现、广播与资料库网格页的方形封面卡片保持完全一致的视觉尺寸。
    pub struct CoverRail(ObjectSubclass<rail_imp::CoverRail>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

glib::wrapper! {
    pub struct CoverRailLayout(ObjectSubclass<rail_imp::CoverRailLayout>) @extends gtk::LayoutManager;
}

impl CoverGrid {
    fn layout_children(&self) -> Vec<gtk::Widget> {
        std::iter::successors(self.first_child(), WidgetExt::next_sibling)
            .filter(WidgetExt::should_layout)
            .collect()
    }

    fn column_geometry(&self, width: i32) -> (usize, i32, i32) {
        cover_column_geometry(width, self.column_spacing(), self.max_columns())
    }
}

impl CoverRail {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn bind_scrolled_window(&self, scroll: &gtk::ScrolledWindow) {
        let hadj = scroll.hadjustment();
        let sync = {
            let rail_weak = self.downgrade();
            move |adj: &gtk::Adjustment| {
                let page_size = adj.page_size().round() as i32;
                if page_size >= 100
                    && let Some(rail) = rail_weak.upgrade()
                    && rail.viewport_width() != page_size
                {
                    let rail_idle = rail.downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(rail) = rail_idle.upgrade() {
                            rail.set_viewport_width(page_size);
                        }
                    });
                }
            }
        };
        if let page_size = hadj.page_size().round() as i32
            && page_size >= 100
        {
            self.set_viewport_width(page_size);
        }
        hadj.connect_page_size_notify(sync);
    }

    fn layout_children(&self) -> Vec<gtk::Widget> {
        std::iter::successors(self.first_child(), WidgetExt::next_sibling)
            .filter(WidgetExt::should_layout)
            .collect()
    }

    fn column_geometry(&self) -> (usize, i32, i32) {
        let parent_w = self.parent().map_or(0, |parent| parent.width());
        let viewport_w = if parent_w >= 100 {
            parent_w
        } else {
            self.viewport_width()
        };
        if viewport_w >= 100 {
            cover_column_geometry(viewport_w, self.column_spacing(), self.max_columns())
        } else {
            (1, COVER_GRID_TARGET_CARD_WIDTH, 0)
        }
    }
}

impl Default for CoverRail {
    fn default() -> Self {
        Self::new()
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
