//! Fractional vertical alignment for single-line labels. Keep GtkLabel's
//! shaping, ellipsis and horizontal positioning, including side bearings.

use gtk4::{self as gtk, graphene, gsk, prelude::*};

pub(crate) fn paint_centered_label(
    snapshot: &gtk::Snapshot,
    label: &gtk::Label,
    x: f32,
    center_y: f32,
) -> bool {
    let layout = label.layout();
    let color = label.color();
    let x = x + label.layout_offsets().0 as f32;
    // A monochrome outline can drop color emoji from a mixed playlist name.
    // Keep the entire shaped line together for GTK's color glyph renderer.
    if !layout.text().is_ascii() && has_color_glyphs(&layout, &color) {
        let (ink, _) = layout.extents();
        let mid = (ink.y() as f32 + ink.height() as f32 * 0.5) / gtk::pango::SCALE as f32;
        snapshot.save();
        snapshot.translate(&graphene::Point::new(x, center_y - mid));
        snapshot.append_layout(&layout, &color);
        snapshot.restore();
        return true;
    }
    let builder = gsk::PathBuilder::new();
    builder.add_layout(&layout);
    let path = builder.to_path();
    let Some(bounds) = path.bounds() else {
        return false;
    };
    snapshot.save();
    snapshot.translate(&graphene::Point::new(x, center_y - bounds.center().y()));
    snapshot.append_fill(&path, gsk::FillRule::Winding, &color);
    snapshot.restore();
    true
}

fn has_color_glyphs(layout: &gtk::pango::Layout, color: &gtk::gdk::RGBA) -> bool {
    let Some(line) = layout.line_readonly(0) else {
        return false;
    };
    line.runs().iter().any(|run| {
        gsk::TextNode::new(
            &run.item().analysis().font(),
            &run.glyph_string(),
            color,
            &graphene::Point::zero(),
        )
        .is_some_and(|node| node.has_color_glyphs())
    })
}
