//! The cache owns decoded thumbnails. Cards hold a strong reference near
//! the viewport. The current detail keeps its poster under the lyrics page.

use super::*;

pub(super) const THUMBNAIL_CACHE_BYTES: usize = 64 * 1024 * 1024;
pub const COLLECTION_ARTWORK_PX: u32 = 600;
// Includes worker tasks, UI channel and paced installs. Keep waiting work
// here as keys only, so scrolling can discard it before a download starts.
const THUMBNAIL_MAX_IN_FLIGHT: usize = 6;

// Keep the artist blur's dedicated 96px bucket and the two tint sources
// distinct from cards, even for a large poster or a wide 68:39 banner.
pub(super) fn thumbnail_bucket_px(width: i32, height: i32) -> u32 {
    match width.max(height) {
        ..=40 => 80,
        41..=64 => 128,
        65..=96 => 192,
        97..=192 => 384,
        193..=224 => 448,
        225..=300 => 512,
        _ => 704,
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct ThumbKey {
    url: String,
    target_px: u32,
}

impl ThumbKey {
    pub(super) fn new(url: &str, target_px: u32) -> Self {
        Self {
            url: url.to_owned(),
            target_px,
        }
    }
}

struct Entry<T> {
    value: T,
    bytes: usize,
    used: u64,
}

pub(super) struct ThumbnailCache<T> {
    entries: HashMap<ThumbKey, Entry<T>>,
    bytes: usize,
    clock: u64,
}

impl<T> Default for ThumbnailCache<T> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            clock: 0,
        }
    }
}

impl<T> ThumbnailCache<T> {
    pub(super) fn get(&mut self, key: &ThumbKey) -> Option<&T> {
        let entry = self.entries.get_mut(key)?;
        self.clock += 1;
        entry.used = self.clock;
        Some(&entry.value)
    }

    fn insert(&mut self, key: ThumbKey, value: T, bytes: usize) {
        if let Some(previous) = self.entries.remove(&key) {
            self.bytes -= previous.bytes;
        }
        if bytes > THUMBNAIL_CACHE_BYTES {
            return;
        }
        while self.bytes + bytes > THUMBNAIL_CACHE_BYTES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .unwrap()
                .0
                .clone();
            self.bytes -= self.entries.remove(&oldest).unwrap().bytes;
        }
        self.clock += 1;
        self.entries.insert(
            key,
            Entry {
                value,
                bytes,
                used: self.clock,
            },
        );
        self.bytes += bytes;
    }
}

pub(super) struct Thumbnail {
    pub(super) texture: gdk::Texture,
    pub(super) luminance: Option<ArtworkLuminance>,
}

struct Slot {
    frame: glib::WeakRef<HesperArtworkFrame>,
    active: bool,
}

#[derive(Default)]
pub(super) struct Thumbnails {
    pub(super) cache: RefCell<ThumbnailCache<Thumbnail>>,
    slots: RefCell<HashMap<ThumbKey, Vec<Slot>>>,
    pending: RefCell<HashSet<ThumbKey>>,
    waiting: RefCell<VecDeque<ThumbKey>>,
    observed: RefCell<Vec<glib::WeakRef<gtk::Adjustment>>>,
    clock: glib::WeakRef<gdk::FrameClock>,
    queued: Cell<bool>,
}

impl Thumbnails {
    pub(super) fn prune_dead_slots(&self) {
        self.slots.borrow_mut().retain(|_, slots| {
            slots.retain(|slot| slot.frame.upgrade().is_some());
            !slots.is_empty()
        });
    }
}

fn scroll_parents(frame: &HesperArtworkFrame) -> impl Iterator<Item = gtk::ScrolledWindow> {
    let parent = |widget: &gtk::Widget| {
        widget
            .parent()?
            .ancestor(gtk::ScrolledWindow::static_type())?
            .downcast()
            .ok()
    };
    std::iter::successors(
        parent(frame.upcast_ref()),
        move |scroll: &gtk::ScrolledWindow| parent(scroll.upcast_ref()),
    )
}

pub(super) fn in_viewport(frame: &HesperArtworkFrame, margin: f32) -> bool {
    if !frame.is_mapped() || frame.width() <= 0 || frame.height() <= 0 {
        return false;
    }
    // A horizontal rail can itself be far below the vertical page viewport.
    for scroll in scroll_parents(frame) {
        let Some(bounds) = frame.compute_bounds(&scroll) else {
            return false;
        };
        if bounds.x() > scroll.width() as f32 + margin
            || bounds.y() > scroll.height() as f32 + margin
            || bounds.x() + bounds.width() < -margin
            || bounds.y() + bounds.height() < -margin
        {
            return false;
        }
    }
    true
}

impl HesperWindow {
    fn needs_thumbnail(&self, frame: &HesperArtworkFrame) -> bool {
        let imp = self.imp();
        // Viewport checks run after paint. Dropping either Hero poster on
        // scroll would expose a placeholder on the first frame back.
        if frame == &*imp.artist_artwork
            || frame == &*imp.artist_blurred_artwork
            || frame == &*imp.artist_avatar
            || frame == &*imp.artist_logo
        {
            return frame.is_mapped() || self.detail_under_lyrics("artist");
        }
        if frame == &*imp.collection_artwork && self.detail_under_lyrics("collection") {
            return true;
        }
        in_viewport(frame, 128.0)
    }

    // The main stack unmaps once the lyrics slide finishes. Its first frame
    // on return is drawn before the next thumbnail refresh.
    fn detail_under_lyrics(&self, page: &str) -> bool {
        self.is_mapped()
            && self.is_lyrics_open()
            && self.imp().content_stack.visible_child_name().as_deref() == Some(page)
    }

    pub(super) fn watch_thumbnail(&self, frame: &HesperArtworkFrame) {
        let weak = self.downgrade();
        frame.connect_map(move |frame| {
            let Some(win) = weak.upgrade() else { return };
            if let Some(clock) = frame.frame_clock()
                && win.imp().thumbnails.clock != clock
            {
                win.imp().thumbnails.clock.set(Some(&clock));
                win.imp().thumbnails.queued.set(false);
                let weak = win.downgrade();
                clock.connect_after_paint(move |clock| {
                    if let Some(win) = weak.upgrade()
                        && win.imp().thumbnails.queued.get()
                        && win.imp().thumbnails.clock == *clock
                    {
                        win.imp().thumbnails.queued.set(false);
                        win.refresh_thumbnails();
                    }
                });
            }
            for scroll in scroll_parents(frame) {
                win.observe_adjustment(&scroll.hadjustment());
                win.observe_adjustment(&scroll.vadjustment());
            }
            win.queue_thumbnail_refresh();
        });
        let weak = self.downgrade();
        frame.connect_unmap(move |_| {
            if let Some(win) = weak.upgrade() {
                win.queue_thumbnail_refresh();
            }
        });
    }

    fn observe_adjustment(&self, adjustment: &gtk::Adjustment) {
        let mut observed = self.imp().thumbnails.observed.borrow_mut();
        if observed.iter().any(|a| a == adjustment) {
            return;
        }
        observed.retain(|a| a.upgrade().is_some());
        observed.push(adjustment.downgrade());
        let weak = self.downgrade();
        let refresh = move |_: &gtk::Adjustment| {
            if let Some(win) = weak.upgrade() {
                win.queue_thumbnail_refresh();
            }
        };
        adjustment.connect_value_changed(refresh.clone());
        adjustment.connect_changed(refresh);
    }

    // Coalesce map, layout and scroll notifications. Wait for GTK to apply
    // both scroll transforms before checking the nested viewport bounds.
    pub(super) fn queue_thumbnail_refresh(&self) {
        let thumbs = &self.imp().thumbnails;
        if let Some(clock) = thumbs.clock.upgrade()
            && !thumbs.queued.replace(true)
        {
            clock.request_phase(gdk::FrameClockPhase::AFTER_PAINT);
        }
    }

    pub(super) fn refresh_thumbnails(&self) {
        self.sync_motion_artwork();
        self.imp()
            .thumbnails
            .slots
            .borrow_mut()
            .retain(|key, slots| {
                slots.retain_mut(|slot| {
                    let Some(frame) = slot.frame.upgrade() else {
                        return false;
                    };
                    let needed = self.needs_thumbnail(&frame);
                    if needed != slot.active {
                        slot.active = needed;
                        if needed {
                            self.load_thumbnail(&frame, key);
                        } else {
                            frame.set_texture(None);
                        }
                    }
                    true
                });
                !slots.is_empty()
            });
        self.dispatch_thumbnails();
    }

    pub(super) fn unbind_thumbnail(&self, frame: &HesperArtworkFrame) {
        frame.set_texture(None);
        self.imp().thumbnails.slots.borrow_mut().retain(|_, slots| {
            slots.retain(|slot| slot.frame != *frame);
            !slots.is_empty()
        });
    }

    pub(super) fn bind_frame_to_url(&self, frame: &HesperArtworkFrame, url: &str, target_px: u32) {
        let key = ThumbKey::new(url, target_px);
        let active = self.needs_thumbnail(frame);
        if active {
            self.load_thumbnail(frame, &key);
        }
        self.imp()
            .thumbnails
            .slots
            .borrow_mut()
            .entry(key)
            .or_default()
            .push(Slot {
                frame: frame.downgrade(),
                active,
            });
        if active {
            self.dispatch_thumbnails();
        }
    }

    fn load_thumbnail(&self, frame: &HesperArtworkFrame, key: &ThumbKey) {
        let thumbs = &self.imp().thumbnails;
        let mut cache = thumbs.cache.borrow_mut();
        if let Some(hit) = cache.get(key) {
            if frame == &*self.imp().artist_artwork
                && let Some(profile) = &hit.luminance
            {
                self.apply_artist_framing(profile);
            }
            frame.set_texture(Some(&hit.texture));
            return;
        }
        // A newly resolved collection can already have a full cover. Show
        // that immediately until the grid-sized image replaces it.
        if key.target_px == thumbnail_bucket_px(COVER_CARD_PX, COVER_CARD_PX)
            && let Some(hit) = cache.get(&ThumbKey::new(&key.url, COLLECTION_ARTWORK_PX))
        {
            frame.set_texture(Some(&hit.texture));
        }
        let mut waiting = thumbs.waiting.borrow_mut();
        if thumbs.pending.borrow().contains(key) || waiting.contains(key) {
            return;
        }
        if matches!(
            key.target_px,
            COLLECTION_ARTWORK_PX | ARTIST_HERO_THUMBNAIL_PX | ARTIST_BLUR_THUMBNAIL_PX
        ) {
            waiting.push_front(key.clone());
        } else {
            waiting.push_back(key.clone());
        }
    }

    fn dispatch_thumbnails(&self) {
        let thumbs = &self.imp().thumbnails;
        let mut pending = thumbs.pending.borrow_mut();
        let mut waiting = thumbs.waiting.borrow_mut();
        let slots = thumbs.slots.borrow();
        waiting.retain(|key| {
            slots
                .get(key)
                .is_some_and(|frames| frames.iter().any(|slot| slot.active))
        });
        while pending.len() < THUMBNAIL_MAX_IN_FLIGHT
            && let Some(key) = waiting.pop_front()
        {
            pending.insert(key.clone());
            self.emit_action(UiAction::RequestArtworkThumbnail {
                url: key.url.clone(),
                target_px: key.target_px,
            });
        }
    }

    pub fn set_artwork_thumbnail(&self, url: &str, target_px: u32, texture: &gdk::Texture) {
        self.set_artwork_thumbnail_with_luminance(url, target_px, texture, None);
    }

    pub fn set_artwork_thumbnail_with_luminance(
        &self,
        url: &str,
        target_px: u32,
        texture: &gdk::Texture,
        luminance: Option<ArtworkLuminance>,
    ) {
        let imp = self.imp();
        let thumbs = &imp.thumbnails;
        let key = ThumbKey::new(url, target_px);
        thumbs.pending.borrow_mut().remove(&key);
        if target_px == ARTIST_HERO_THUMBNAIL_PX
            && imp.artist_artwork_url.borrow().as_deref() == Some(url)
            && let Some(profile) = &luminance
        {
            self.apply_artist_framing(profile);
        }
        let bytes = texture.width() as usize * texture.height() as usize * 4;
        thumbs.cache.borrow_mut().insert(
            key.clone(),
            Thumbnail {
                texture: texture.clone(),
                luminance,
            },
            bytes,
        );
        if let Some(slots) = thumbs.slots.borrow().get(&key) {
            for slot in slots {
                if slot.active
                    && let Some(frame) = slot.frame.upgrade()
                {
                    frame.set_texture(Some(texture));
                }
            }
        }
        self.dispatch_thumbnails();
        if imp.artist_artwork_url.borrow().as_deref() == Some(url) {
            self.sync_content_header_foreground();
        }
    }

    pub fn mark_artwork_thumbnail_failed(&self, url: &str, target_px: u32) {
        self.imp()
            .thumbnails
            .pending
            .borrow_mut()
            .remove(&ThumbKey::new(url.trim(), target_px));
        self.dispatch_thumbnails();
    }

    pub fn clear_thumbnail_cache(&self) {
        let imp = self.imp();
        *imp.thumbnails.cache.borrow_mut() = ThumbnailCache::default();
        imp.detail_artwork_palettes.borrow_mut().clear();
        self.refresh_palettes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_budget_evicts_least_recently_used_and_accounts_for_replacements() {
        let mut cache = ThumbnailCache::default();
        let key = |i| ThumbKey::new(&format!("cover-{i}"), 384);
        let mib = 1024 * 1024;
        cache.insert(key(1), 1, 20 * mib);
        cache.insert(key(2), 2, 24 * mib);
        cache.insert(key(3), 3, 20 * mib);
        assert_eq!(cache.get(&key(1)), Some(&1));
        cache.insert(key(4), 4, 8 * mib);
        assert!(cache.get(&key(2)).is_none());
        assert_eq!(cache.bytes, 48 * mib);
        cache.insert(key(4), 5, 32 * mib);
        assert_eq!(cache.bytes, 52 * mib);
        assert!(cache.get(&key(3)).is_none());
        assert_eq!(cache.get(&key(4)), Some(&5));
        cache.insert(key(5), 6, THUMBNAIL_CACHE_BYTES + 1);
        assert_eq!(cache.bytes, 52 * mib);
        assert!(cache.get(&key(5)).is_none());
    }

    #[test]
    fn buckets_keep_fractional_scale_sharp_and_exclude_special_images() {
        for (w, h, cap) in [
            (40, 40, 80),
            (44, 44, 128),
            (60, 60, 128),
            (92, 92, 192),
            (192, 192, 384),
            (224, 224, 448),
            (224, 298, 512),
            (WIDE_ARTWORK_WIDTH, WIDE_ARTWORK_HEIGHT, 704),
        ] {
            let px = thumbnail_bucket_px(w, h);
            assert_eq!(px, cap);
            assert!(px >= (w.max(h) * 3 / 2) as u32);
            assert!(
                ![
                    ARTIST_BLUR_THUMBNAIL_PX,
                    COLLECTION_ARTWORK_PX,
                    ARTIST_HERO_THUMBNAIL_PX
                ]
                .contains(&px)
            );
        }
    }

    #[test]
    fn artist_posters_survive_scrolling_out_and_back_after_cache_eviction() {
        crate::run_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperHeroScrollTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(am_core::AtomicClockStore::new()));
            let imp = win.imp();
            let detail = ArtistDetailViewModel {
                id: "1".into(),
                name: "Artist".into(),
                artwork_url: Some("hero.jpg".into()),
                ..Default::default()
            };
            win.present_artist_detail(&detail);
            // Make the page tall enough to scroll past the prefetch margin.
            let page = imp.artist_hero.parent().and_downcast::<gtk::Box>().unwrap();
            page.append(&gtk::Box::builder().height_request(3000).build());
            let wait_for_viewport = |visible| {
                glib::MainContext::default().block_on(async {
                    for _ in 0..200 {
                        if !imp.thumbnails.queued.get()
                            && imp.artist_artwork.is_mapped()
                            && in_viewport(&imp.artist_artwork, 128.0) == visible
                        {
                            return;
                        }
                        glib::timeout_future(Duration::from_millis(5)).await;
                    }
                    panic!("artist viewport did not settle");
                });
            };
            win.present();
            wait_for_viewport(true);
            let pixels = glib::Bytes::from_owned(vec![255; 32]);
            let poster = gdk::MemoryTexture::new(4, 2, gdk::MemoryFormat::R8g8b8a8, &pixels, 16);
            let blur = &imp.artist_blurred_artwork;
            let early_frame =
                gdk::MemoryTexture::new(4, 2, gdk::MemoryFormat::R8g8b8a8, &pixels, 16);
            blur.set_motion(Some(early_frame.upcast_ref()));
            blur.set_motion(None);
            assert_eq!(
                blur.picture().unwrap().paintable().as_ref(),
                Some(early_frame.upcast_ref())
            );
            for size in [ARTIST_HERO_THUMBNAIL_PX, ARTIST_BLUR_THUMBNAIL_PX] {
                win.set_artwork_thumbnail("hero.jpg", size, poster.upcast_ref());
            }
            win.clear_thumbnail_cache();
            win.set_artist_detail(Some(&detail));
            let scroll = imp.artist_scroll.vadjustment();
            for visible in [false, true] {
                scroll.set_value(if visible { 0.0 } else { scroll.upper() });
                wait_for_viewport(visible);
                for layer in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
                    assert_eq!(
                        layer.picture().unwrap().paintable().as_ref(),
                        Some(poster.upcast_ref())
                    );
                }
            }
            win.set_artist_detail(None);
            for layer in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
                assert!(layer.picture().unwrap().paintable().is_none());
            }
            win.close();
        });
    }

    #[test]
    fn nested_scroll_releases_departing_pictures_and_reuses_cached_textures() {
        crate::run_gtk_test(|| {
            use am_core::AtomicClockStore;

            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperViewportTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let rx = win.action_receiver();
            let rail = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            let cards: Vec<_> = (0..12)
                .map(|i| {
                    let frame = win.create_bound_thumb(
                        Some(&format!("art-{i}")),
                        192,
                        "hesper-cover-card-art",
                    );
                    rail.append(&frame);
                    frame
                })
                .collect();
            let shelf = gtk::ScrolledWindow::builder()
                .child(&rail)
                .vscrollbar_policy(gtk::PolicyType::Never)
                .build();
            let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
            page.append(&gtk::Box::builder().height_request(1200).build());
            page.append(&shelf);
            let view = gtk::ScrolledWindow::builder().child(&page).build();
            let host = gtk::Window::builder()
                .child(&view)
                .default_width(320)
                .default_height(260)
                .resizable(false)
                .build();
            let flush = || {
                glib::MainContext::default().block_on(async {
                    for _ in 0..100 {
                        if !win.imp().thumbnails.queued.get() {
                            return;
                        }
                        glib::timeout_future(Duration::from_millis(5)).await;
                    }
                    panic!("thumbnail viewport was never checked");
                });
            };
            let scroll = |adj: gtk::Adjustment, end: bool| {
                adj.set_value(if end {
                    adj.upper() - adj.page_size()
                } else {
                    0.
                });
                flush();
            };
            let requests = || {
                std::iter::from_fn(|| rx.try_recv().ok())
                    .filter_map(|a| match a {
                        UiAction::RequestArtworkThumbnail {
                            url,
                            target_px: 384,
                        } => Some(url),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            host.present();
            host.allocate(320, 260, -1, None);
            flush();
            assert!(requests().is_empty());
            scroll(view.vadjustment(), true);
            let first = requests();
            assert!(
                first.iter().any(|u| u == "art-0") && first.len() <= 3,
                "{first:?}"
            );
            let bytes = glib::Bytes::from_owned(vec![255u8; 64]);
            let tex = gdk::MemoryTexture::new(4, 4, gdk::MemoryFormat::R8g8b8a8, &bytes, 16);
            win.set_artwork_thumbnail("art-0", 384, tex.upcast_ref());
            let cover = cards[0].picture().unwrap();
            assert!(cover.paintable().is_some());
            scroll(shelf.hadjustment(), true);
            assert!(cover.paintable().is_none());
            assert!(requests().iter().any(|u| u == "art-11"));
            scroll(shelf.hadjustment(), false);
            assert!(requests().is_empty());
            assert_eq!(cover.paintable().as_ref(), Some(tex.upcast_ref()));
            scroll(view.vadjustment(), false);
            assert!(cover.paintable().is_none());
            win.clear_thumbnail_cache();
            scroll(view.vadjustment(), true);
            assert!(requests().iter().any(|u| u == "art-0"));
            // With downloads stalled, changing pages must drop queued keys.
            let thumbs = &win.imp().thumbnails;
            scroll(view.vadjustment(), false);
            let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
            for i in 0..20 {
                list.append(&win.create_bound_thumb(
                    Some(&format!("list-{i}")),
                    40,
                    "hesper-drawer-thumb",
                ));
            }
            view.set_child(Some(&list));
            flush();
            assert_eq!(thumbs.pending.borrow().len(), THUMBNAIL_MAX_IN_FLIGHT);
            assert!(!thumbs.waiting.borrow().is_empty());
            view.set_child(gtk::Widget::NONE);
            flush();
            assert!(thumbs.waiting.borrow().is_empty());
            host.close();
            win.close();
        });
    }
}
