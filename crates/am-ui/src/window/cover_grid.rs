use std::cell::Cell;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk};
use gtk4 as gtk;

use super::{COVER_CARD_PX, COVER_CARD_SPACING, SIDEBAR_WIDTH_PX, WIDE_ARTWORK_HEIGHT};

/// 统一卡片网格与横向货架的单卡目标宽度（`COVER_CARD_PX` + `.hesper-cover-card` 左右各 `8px` 内边距）。
/// 以常量而非子项文本自然宽度决定列数，消除主页、新发现、广播与资料库网格之间的列宽偏移。
pub(super) const COVER_GRID_TARGET_CARD_WIDTH: i32 = COVER_CARD_PX + 16;
pub(super) const COVER_CARD_COLUMN_SPACING: i32 = 12;
const COVER_CARD_MIN_WIDTH: i32 = super::COVER_MIN_SIDE + 16;
const COVER_CARD_MAX_COLUMNS: i32 = 16;
/// Only split the artist pane once two covers of at least 128px fit.
const TWO_ARTIST_CARDS_MIN_WIDTH: i32 = 2 * (128 + 16);
/// The artist pane consumes one navigation column and its 1px separator.
/// Both layouts already reserve the same two 36px gutters outside the grid.
const ARTIST_PANE_WIDTH: i32 = SIDEBAR_WIDTH_PX + 1;

#[derive(Clone, Copy, Debug)]
struct Columns {
    count: usize,
    card: i32,
    gap_space: i32,
}

impl Columns {
    // Round positions rather than widths. Grid and rail then have identical
    // covers, with at most one pixel of rounding between adjacent gaps.
    fn x(self, index: usize) -> i32 {
        let intervals = self.count.saturating_sub(1).max(1) as i64;
        let index = index as i64;
        (index * i64::from(self.card)
            + (index * i64::from(self.gap_space) + intervals / 2) / intervals) as i32
    }
}

fn cover_column_geometry(width: i32, gap: i32, max_columns: i32, artist: bool) -> Columns {
    // Reconstruct the same full row on either page without consulting a
    // sibling widget's allocation (which can be stale during page changes).
    let full = if artist {
        width + ARTIST_PANE_WIDTH
    } else {
        width
    };
    let detail = full - ARTIST_PANE_WIDTH;
    let pitch = COVER_GRID_TARGET_CARD_WIDTH + gap;
    let min_gap = gap / 2;
    if max_columns == 2 && width >= 2 * COVER_CARD_MIN_WIDTH + gap {
        let card = (width - gap) / 2;
        return Columns {
            count: 2,
            card,
            gap_space: width - 2 * card,
        };
    }
    if detail < COVER_CARD_MIN_WIDTH || max_columns < 3 {
        return Columns {
            count: 1,
            card: width.max(1),
            gap_space: gap,
        };
    }

    // Change columns together, including the switch from one artist album
    // to two. Both pages can compute the same ideal side independently.
    let regular_count = if detail < TWO_ARTIST_CARDS_MIN_WIDTH + gap {
        2
    } else {
        ((full + gap + pitch / 2) / pitch).clamp(3, max_columns)
    };
    let detail_count = regular_count - 1;
    let total = regular_count + detail_count;
    let target = (full + detail - (total - 2) * gap + total / 2) / total;

    // Clamp that side to each row's feasible range. With 8px of padding
    // per card edge the default 6..18px button gaps give 22..34px of visible
    // space. A one-card row takes its full width without inventing a gap.
    let max_gap = gap + gap / 2;
    let fit = |width: i32, count: i32, side: i32| {
        let smallest = (width - (count - 1) * max_gap + count - 1) / count;
        let largest = (width - (count - 1) * min_gap) / count;
        side.clamp(smallest.min(largest), largest)
    };
    // Project onto the sibling's interval first. Overlapping intervals then
    // yield identical sides, disjoint ones yield the closest possible pair.
    let (count, sibling_side) = if artist {
        (detail_count, fit(full, regular_count, target))
    } else {
        (regular_count, fit(detail, detail_count, target))
    };
    let card = fit(width, count, sibling_side);
    Columns {
        count: count as usize,
        card,
        gap_space: width - count * card,
    }
}

/// Computes wide hero card columns aligned to the square grid below.
/// When the square grid has an even column count, each wide card spans
/// exactly two square columns; otherwise `(count + 1) / 2` equal cards
/// span the full viewport width with flush edges and matching gap rhythm.
fn wide_column_geometry(width: i32, gap: i32, max_columns: i32) -> Columns {
    let square = cover_column_geometry(width, gap, max_columns, false);
    if square.count <= 2 {
        return Columns {
            count: 1,
            card: width.max(1),
            gap_space: gap,
        };
    }
    let count = square.count.div_ceil(2);
    if square.count.is_multiple_of(2) {
        let card = square.x(1) + square.card;
        return Columns {
            count,
            card,
            gap_space: width - count as i32 * card,
        };
    }
    let sq_gap = square.x(1) - square.card;
    let card = ((width - (count as i32 - 1) * sq_gap) / count as i32).max(1);
    Columns {
        count,
        card,
        gap_space: width - count as i32 * card,
    }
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
        #[property(get, construct_only)]
        min_column_width: Cell<i32>,
        #[property(get, construct_only, minimum = 1.0, default = 1.0)]
        artwork_aspect: Cell<f64>,
        #[property(get, construct_only)]
        artist_pane: Cell<bool>,
    }

    impl Default for CoverGrid {
        fn default() -> Self {
            Self {
                column_spacing: Cell::new(COVER_CARD_COLUMN_SPACING),
                max_columns: Cell::new(COVER_CARD_MAX_COLUMNS),
                min_column_width: Cell::new(0),
                artwork_aspect: Cell::new(1.0),
                artist_pane: Cell::new(false),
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
            let columns = grid.column_geometry(width);
            let (mut min_height, mut natural_height) = (0, 0);
            for (index, row) in children.chunks(columns.count).enumerate() {
                if index > 0 {
                    min_height += COVER_CARD_SPACING;
                    natural_height += COVER_CARD_SPACING;
                }
                let (min, natural) = row_heights(row, columns.card);
                min_height += min;
                natural_height += natural;
            }
            (min_height, natural_height, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _height: i32, _baseline: i32) {
            let grid = widget.downcast_ref::<super::CoverGrid>().unwrap();
            let children = grid.layout_children();
            let columns = grid.column_geometry(width);
            let rtl = grid.direction() == gtk::TextDirection::Rtl;
            let mut y = 0;
            for row in children.chunks(columns.count) {
                let (row_height, _) = row_heights(row, columns.card);
                for (index, child) in row.iter().enumerate() {
                    allocate_card(child, columns, index, width, rtl, y, row_height);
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
        #[property(get, set = Self::set_wide, default = false)]
        wide: Cell<bool>,
    }

    impl Default for CoverRail {
        fn default() -> Self {
            Self {
                column_spacing: Cell::new(COVER_CARD_COLUMN_SPACING),
                max_columns: Cell::new(COVER_CARD_MAX_COLUMNS),
                viewport_width: Cell::new(0),
                wide: Cell::new(false),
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

        fn set_wide(&self, wide: bool) {
            if self.wide.replace(wide) != wide {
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
            let columns = rail.column_geometry();
            if orientation == gtk::Orientation::Horizontal {
                let total = columns.x(children.len() - 1) + columns.card;
                let min_card = card_widths(&children)
                    .0
                    .min(columns.card.min(COVER_GRID_TARGET_CARD_WIDTH));
                return (min_card, total.max(min_card), -1, -1);
            }
            let (min_h, nat_h) = row_heights(&children, columns.card);
            (min_h, nat_h, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let rail = widget.downcast_ref::<super::CoverRail>().unwrap();
            let children = rail.layout_children();
            if children.is_empty() {
                return;
            }
            let columns = rail.column_geometry();
            let rtl = rail.direction() == gtk::TextDirection::Rtl;
            let row_height = height.max(row_heights(&children, columns.card).0);
            for (index, child) in children.iter().enumerate() {
                allocate_card(child, columns, index, width, rtl, 0, row_height);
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
    pub(super) fn artwork_width(&self) -> i32 {
        (f64::from(WIDE_ARTWORK_HEIGHT) * self.artwork_aspect()).round() as i32
    }

    fn layout_children(&self) -> Vec<gtk::Widget> {
        std::iter::successors(self.first_child(), WidgetExt::next_sibling)
            .filter(WidgetExt::should_layout)
            .collect()
    }

    fn column_geometry(&self, width: i32) -> Columns {
        if self.min_column_width() > 0 || self.artwork_aspect() > 1.0 {
            let gap = self.column_spacing();
            let count = if self.min_column_width() > 0 {
                // Horizontal search cards and grouped song lists have a hard minimum.
                (width + gap) / (self.min_column_width() + gap)
            } else {
                // Round to the wide hero's target height. Keep button padding
                // unscaled and prefer larger artwork between breakpoints.
                let pitch = self.artwork_width() + 16 + gap;
                (width + pitch / 2) / pitch
            }
            .clamp(1, self.max_columns());
            let card = ((width - (count - 1) * gap) / count).max(1);
            return Columns {
                count: count as usize,
                card,
                gap_space: width - count * card,
            };
        }
        cover_column_geometry(
            width,
            self.column_spacing(),
            self.max_columns(),
            self.artist_pane(),
        )
    }
}

impl CoverRail {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn bind_scrolled_window(&self, scroll: &gtk::ScrolledWindow) {
        // A rail's minimum only fits one card. Scroll the full natural row,
        // while keeping the containing page free to shrink to a narrow tile.
        if let Some(viewport) = scroll.child().and_downcast::<gtk::Viewport>() {
            viewport.set_hscroll_policy(gtk::ScrollablePolicy::Natural);
        }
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

    fn column_geometry(&self) -> Columns {
        let parent_w = self.parent().map_or(0, |parent| parent.width());
        let viewport_w = if parent_w >= 100 {
            parent_w
        } else {
            self.viewport_width()
        };
        if viewport_w >= 100 {
            if self.wide() {
                wide_column_geometry(viewport_w, self.column_spacing(), self.max_columns())
            } else {
                cover_column_geometry(viewport_w, self.column_spacing(), self.max_columns(), false)
            }
        } else if self.wide() {
            Columns {
                count: 1,
                card: 356,
                gap_space: self.column_spacing(),
            }
        } else {
            Columns {
                count: 1,
                card: COVER_GRID_TARGET_CARD_WIDTH,
                gap_space: self.column_spacing(),
            }
        }
    }
}

impl Default for CoverRail {
    fn default() -> Self {
        Self::new()
    }
}

/// Height-for-width container keeping wide composite banners locked to `ratio_wh`
/// so mixed `WideHero` and `WideSquareComposite` rails share identical height.
mod wide_banner_layout_imp {
    use super::*;

    #[derive(Default)]
    pub struct WideBannerLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for WideBannerLayout {
        const NAME: &'static str = "HesperWideBannerLayout";
        type Type = super::WideBannerLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for WideBannerLayout {}

    impl LayoutManagerImpl for WideBannerLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            _widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                (160, 340, -1, -1)
            } else {
                let w = if for_size > 0 { for_size } else { 340 };
                let h = (f64::from(w) / (340.0 / f64::from(WIDE_ARTWORK_HEIGHT)))
                    .round()
                    .max(1.0) as i32;
                (h, h, -1, -1)
            }
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            if let Some(child) = widget.first_child().filter(WidgetExt::should_layout) {
                child.allocate(width, height, -1, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct WideBannerLayout(ObjectSubclass<wide_banner_layout_imp::WideBannerLayout>)
        @extends gtk::LayoutManager;
}

fn allocate_card(
    child: &gtk::Widget,
    columns: Columns,
    index: usize,
    width: i32,
    rtl: bool,
    y: i32,
    height: i32,
) {
    let x = columns.x(index);
    let x = if rtl { width - x - columns.card } else { x };
    let offset = gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
    child.allocate(columns.card, height, -1, Some(offset));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_cover_width_respects_bounded_gaps_at_every_breakpoint() {
        // Both pages inset the buttons by 36px less their own 8px padding.
        for content in 500..=4096 {
            let full = content - 2 * (36 - 8);
            let detail = full - ARTIST_PANE_WIDTH;
            let geometry = |width, artist| {
                cover_column_geometry(
                    width,
                    COVER_CARD_COLUMN_SPACING,
                    COVER_CARD_MAX_COLUMNS,
                    artist,
                )
            };
            let albums = geometry(full, false);
            let artists = geometry(detail, true);
            // Exact parity whenever a common integer width can span both rows.
            let fits = |side: i32, count: usize, width: i32| {
                let n = count as i32;
                (6 * (n - 1)..=18 * (n - 1)).contains(&(width - n * side))
            };
            if albums.card != artists.card {
                assert!(!fits(albums.card, artists.count, detail));
                assert!(!fits(artists.card, albums.count, full));
                assert!(albums.card.abs_diff(artists.card) <= 28);
            }
            assert_eq!(albums.count, artists.count + 1);
            assert!(albums.card >= COVER_CARD_MIN_WIDTH);
            for (row, width) in [(albums, full), (artists, detail)] {
                assert_eq!(row.x(0), 0);
                assert_eq!(row.x(row.count - 1) + row.card, width);
                for i in 1..row.count {
                    let gap = row.x(i) - row.x(i - 1) - row.card;
                    assert!(
                        (6..=18).contains(&gap),
                        "content={content}, visual gap={}",
                        gap + 16
                    );
                    assert!((gap - (row.x(1) - row.card)).abs() <= 1);
                }
            }
        }
    }

    #[test]
    fn wide_column_geometry_aligns_flush_and_matches_even_square_pairs() {
        for content in 500..=2560 {
            let full = content - 2 * (36 - 8);
            let sq = cover_column_geometry(
                full,
                COVER_CARD_COLUMN_SPACING,
                COVER_CARD_MAX_COLUMNS,
                false,
            );
            let wide =
                wide_column_geometry(full, COVER_CARD_COLUMN_SPACING, COVER_CARD_MAX_COLUMNS);
            assert_eq!(wide.x(0), 0, "content={content}");
            assert_eq!(
                wide.x(wide.count - 1) + wide.card,
                full,
                "content={content}: wide row must end flush with viewport right edge"
            );
            if sq.count.is_multiple_of(2) && sq.count >= 4 {
                assert_eq!(wide.count, sq.count / 2, "content={content}");
                for i in 0..wide.count {
                    let sq_left = sq.x(i * 2);
                    let sq_right = sq.x(i * 2 + 1) + sq.card;
                    let w_left = wide.x(i);
                    let w_right = w_left + wide.card;
                    assert!(
                        (w_left - sq_left).abs() <= 1 && (w_right - sq_right).abs() <= 1,
                        "content={content}, i={i}: wide=[{w_left},{w_right}] vs sq=[{sq_left},{sq_right}]"
                    );
                }
            }
            if wide.count > 1 {
                let next_x = wide.x(wide.count);
                assert!(
                    next_x > full,
                    "content={content}: trailing card must start past viewport ({next_x} <= {full})"
                );
            }
        }
    }
}
