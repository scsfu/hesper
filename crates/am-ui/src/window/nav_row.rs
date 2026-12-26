//! Keep GtkBox in charge of all measurement and allocation, including the
//! optional playlist pin. Only the label's painted baseline moves.

use gtk4::{self as gtk, cairo, glib, gsk, prelude::*, subclass::prelude::*};
use std::cell::RefCell;

glib::wrapper! {
    pub struct NavRowBox(ObjectSubclass<imp::NavRowBox>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

// A symbolic icon's transparent margins can be asymmetric. Sample just its
// small render node at half coverage, in the same coordinates as the label.
fn icon_center(node: &gsk::RenderNode, alpha: f32) -> Option<f32> {
    const SCALE: i32 = 4;
    let bounds = node.bounds();
    if bounds.width() <= 0.0 || bounds.height() <= 0.0 || alpha <= 0.0 {
        return None;
    }
    let mut mask = cairo::ImageSurface::create(
        cairo::Format::A8,
        bounds.width().ceil() as i32 * SCALE,
        bounds.height().ceil() as i32 * SCALE,
    )
    .ok()?;
    {
        let cr = cairo::Context::new(&mask).ok()?;
        cr.scale(SCALE.into(), SCALE.into());
        cr.translate(-f64::from(bounds.x()), -f64::from(bounds.y()));
        node.draw(&cr);
    }
    let stride = mask.stride() as usize;
    let data = mask.data().ok()?;
    let painted = |line: &[u8]| line.iter().any(|&a| f32::from(a) >= alpha * 127.5);
    let top = data.chunks_exact(stride).position(painted)?;
    let end = data.chunks_exact(stride).rposition(painted)? + 1;
    Some(bounds.y() + (top + end) as f32 / (2 * SCALE) as f32)
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct NavRowBox {
        icon: RefCell<Option<(gsk::RenderNode, f32)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for NavRowBox {
        const NAME: &'static str = "HesperNavRowBox";
        type Type = super::NavRowBox;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for NavRowBox {}
    impl BoxImpl for NavRowBox {}
    impl WidgetImpl for NavRowBox {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let row = self.obj();
            let Some(icon) = row.first_child() else {
                return;
            };
            let Some(label) = icon.next_sibling().and_downcast::<gtk::Label>() else {
                return self.parent_snapshot(snapshot);
            };
            let image = gtk::Snapshot::new();
            row.snapshot_child(&icon, &image);
            let Some(node) = image.to_node() else {
                return self.parent_snapshot(snapshot);
            };
            let Some(bounds) = label.compute_bounds(&*row) else {
                return self.parent_snapshot(snapshot);
            };
            // GTK can reuse an immutable image node while the label changes.
            let mut cache = self.icon.borrow_mut();
            let center = match cache.as_ref() {
                Some((prev, y)) if prev.as_ptr() == node.as_ptr() => *y,
                _ => {
                    let y = icon_center(&node, icon.color().alpha())
                        .unwrap_or_else(|| node.bounds().center().y());
                    *cache = Some((node.clone(), y));
                    y
                }
            };
            drop(cache);
            snapshot.append_node(&node);
            if !crate::ink::paint_centered_label(snapshot, &label, bounds.x(), center) {
                row.snapshot_child(&label, snapshot);
            }
            if let Some(pin) = label.next_sibling() {
                row.snapshot_child(&pin, snapshot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::{HesperWindow, SidebarPlaylistItem};
    use am_core::AtomicClockStore;
    use gtk::gio;
    use libadwaita as adw;
    use std::sync::Arc;

    fn check_row_ink(row: &gtk::ListBoxRow) {
        let line = row.child().and_downcast::<gtk::Box>().unwrap();
        let icon = line.first_child().and_downcast::<gtk::Image>().unwrap();
        let label = icon.next_sibling().and_downcast::<gtk::Label>().unwrap();
        let icon_b = icon.compute_bounds(row).unwrap();
        let label_b = label.compute_bounds(row).unwrap();
        assert_eq!(line.spacing(), 10);
        assert_eq!(
            (icon_b.width(), icon_b.height(), icon.pixel_size()),
            (20.0, 20.0, 16)
        );
        assert_eq!(label_b.x() - icon_b.bottom_right().x(), 10.0);
        // Capture the custom paint pass without the selection background.
        // Limit each scan to its column to exclude the optional pin.
        let snapshot = gtk::Snapshot::new();
        row.snapshot_child(&line, &snapshot);
        let node = snapshot.to_node().unwrap();
        const SCALE: i32 = 8;
        let mut mask = cairo::ImageSurface::create(
            cairo::Format::A8,
            row.width() * SCALE,
            row.height() * SCALE,
        )
        .unwrap();
        {
            let cr = cairo::Context::new(&mask).unwrap();
            cr.scale(SCALE.into(), SCALE.into());
            node.draw(&cr);
        }
        let stride = mask.stride() as usize;
        let data = mask.data().unwrap();
        let center = |bounds: gtk::graphene::Rect, alpha: f32| {
            let left = (bounds.x() * SCALE as f32) as usize;
            let right = (bounds.bottom_right().x() * SCALE as f32) as usize;
            let painted = |scan: &[u8]| {
                scan[left..right]
                    .iter()
                    .any(|&a| f32::from(a) >= alpha * 127.5)
            };
            let top = data.chunks_exact(stride).position(painted).unwrap();
            let end = data.chunks_exact(stride).rposition(painted).unwrap() + 1;
            (top + end) as f32 / (2 * SCALE) as f32
        };
        let icon_y = center(icon_b, icon.color().alpha());
        let text_y = center(label_b, label.color().alpha());
        assert!(
            (icon_y - text_y).abs() <= 0.5,
            "{:?} icon at {icon_y}, text at {text_y}",
            label.text()
        );
        if row.widget_name() == "radio" {
            assert_eq!(icon.icon_name().as_deref(), Some("hesper-radio-symbolic"));
            // The center scanline crosses two waves on each side of a solid dot.
            let start =
                (icon_y * SCALE as f32) as usize * stride + (icon_b.x() * SCALE as f32) as usize;
            let scan = &data[start..start + (icon_b.width() * SCALE as f32) as usize];
            let threshold = icon.color().alpha() * 127.5;
            let spans = scan
                .split(|&a| f32::from(a) < threshold)
                .filter(|span| !span.is_empty())
                .count();
            assert_eq!(spans, 5);
            assert!(f32::from(scan[scan.len() / 2]) >= threshold);
        }
    }

    #[test]
    fn sidebar_icon_and_label_ink_centers_match() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperSidebarInkTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let imp = win.imp();
            win.set_pinned_playlists(&["C.J.C.".into()]);
            win.set_sidebar_playlists(
                &[
                    "C.J.C.",
                    "2026",
                    "歌单 123 – Jazz",
                    "Jazz 🎷",
                    "Long playlist name with enough letters to trigger ellipsis 2026",
                ]
                .map(|name| SidebarPlaylistItem {
                    id: name.into(),
                    name: name.into(),
                    description: None,
                    is_favorite_songs: false,
                    can_edit: None,
                    can_delete: None,
                    catalog_id: None,
                }),
            );
            win.present();
            imp.split_view.set_collapsed(false);
            assert!(imp.nav_playlists_user_list.row_at_index(4).is_some());
            let sidebar = imp.split_view.sidebar().unwrap();
            for lang in [
                am_core::ResolvedLanguage::En,
                am_core::ResolvedLanguage::ZhCn,
            ] {
                crate::sync_window_language_class(&win, lang);
                crate::apply_widget_tree_translations(&sidebar, lang);
                win.allocate(1120, 960, -1, None);
                for list in [
                    &*imp.nav_discovery_list,
                    &imp.nav_library_list,
                    &imp.nav_playlists_static_list,
                    &imp.nav_footer_list,
                    &imp.nav_playlists_user_list,
                ] {
                    for row in (0..).map_while(|i| list.row_at_index(i)) {
                        check_row_ink(&row);
                    }
                }
            }
            win.close();
        });
    }
}
