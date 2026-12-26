//! 详情页共用一个视频槽位。每次绑定独立的有界通道，旧任务不能覆盖新页面。
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

mod paintable {
    use super::*;

    #[derive(Default)]
    pub struct MotionPaintable(pub RefCell<Option<gdk::Texture>>);

    #[glib::object_subclass]
    impl ObjectSubclass for MotionPaintable {
        const NAME: &'static str = "HesperMotionPaintable";
        type Type = super::MotionPaintable;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for MotionPaintable {}

    impl gdk::subclass::prelude::PaintableImpl for MotionPaintable {
        fn intrinsic_width(&self) -> i32 {
            self.0.borrow().as_ref().map_or(0, |t| t.width())
        }

        fn intrinsic_height(&self) -> i32 {
            self.0.borrow().as_ref().map_or(0, |t| t.height())
        }

        fn intrinsic_aspect_ratio(&self) -> f64 {
            self.0
                .borrow()
                .as_ref()
                .map_or(0.0, |t| f64::from(t.width()) / f64::from(t.height()))
        }

        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            if let Some(texture) = self.0.borrow().as_ref() {
                texture.snapshot(snapshot, width, height);
            }
        }
    }
}

glib::wrapper! {
    pub struct MotionPaintable(ObjectSubclass<paintable::MotionPaintable>)
        @implements gdk::Paintable;
}

impl MotionPaintable {
    fn present(&self, target: &HesperArtworkFrame, texture: gdk::Texture) {
        if self.imp().0.replace(Some(texture)).is_none() {
            target.set_motion(Some(self.upcast_ref()));
        } else {
            self.invalidate_contents();
        }
    }
}

pub struct MotionRequest {
    pub url: String,
    pub artist: bool,
    pub cancel: Arc<AtomicBool>,
    pub frames: async_channel::Sender<MotionVideoFrame>,
}

pub struct MotionVideoFrame {
    pts: Duration,
    texture: gdk::Texture,
    hero: Option<(gdk::Texture, ArtworkLuminance, ArtworkLuminance)>,
}

impl MotionVideoFrame {
    /// 在解码线程生成小尺寸 Hero 模糊层和亮度带，GTK 只交换不可变纹理。
    pub fn new(
        pts: Duration,
        width: i32,
        height: i32,
        stride: usize,
        rgba: Vec<u8>,
        artist: bool,
    ) -> Self {
        let hero = artist.then(|| {
            // 先稀疏采样，再在与静态图相同的 96px 桶内模糊，避免全分辨率卷积。
            let scale = ARTIST_BLUR_THUMBNAIL_PX as f64 / f64::from(width.max(height));
            let w = (f64::from(width) * scale).round().max(1.0) as u32;
            let h = (f64::from(height) * scale).round().max(1.0) as u32;
            let small = image::RgbaImage::from_fn(w, h, |x, y| {
                let offset =
                    (y * height as u32 / h) as usize * stride + (x * width as u32 / w) as usize * 4;
                image::Rgba(rgba[offset..offset + 4].try_into().unwrap())
            });
            let blur = image::imageops::blur(&small, 1.8);
            let sharp_profile = ArtworkLuminance::from_rgba(&small);
            let blurred_profile = ArtworkLuminance::from_rgba(&blur);
            let texture = memory_texture(w as i32, h as i32, w as usize * 4, blur.into_raw());
            (texture, sharp_profile, blurred_profile)
        });
        Self {
            pts,
            texture: memory_texture(width, height, stride, rgba),
            hero,
        }
    }
}

fn memory_texture(width: i32, height: i32, stride: usize, rgba: Vec<u8>) -> gdk::Texture {
    gdk::MemoryTexture::new(
        width,
        height,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(rgba),
        stride,
    )
    .upcast()
}

#[derive(Default)]
pub(super) struct MotionArtwork {
    album: RefCell<Option<String>>,
    artist: RefCell<Option<String>>,
    loader: OnceCell<Box<dyn Fn(MotionRequest)>>,
    enabled: Cell<bool>,
    power: OnceCell<gio::PowerProfileMonitor>,
    active: RefCell<Option<Playback>>,
    pub(super) luminance: RefCell<Option<(ArtworkLuminance, ArtworkLuminance)>>,
}

struct Playback {
    artist: bool,
    url: String,
    cancel: Arc<AtomicBool>,
    frames: async_channel::Receiver<MotionVideoFrame>,
    tick: Option<gtk::TickCallbackId>,
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.frames.close();
        if let Some(tick) = self.tick.take() {
            tick.remove();
        }
    }
}

impl HesperWindow {
    pub fn set_motion_loader(&self, loader: impl Fn(MotionRequest) + 'static) {
        let imp = self.imp();
        if imp.motion.loader.set(Box::new(loader)).is_err() {
            return;
        }
        let weak = self.downgrade();
        let sync = move || {
            if let Some(win) = weak.upgrade() {
                win.sync_motion_artwork();
            }
        };
        for stack in [
            &*imp.root_view_stack,
            &*imp.content_stack,
            &*imp.collection_stack,
            &*imp.artist_stack,
        ] {
            let sync = sync.clone();
            stack.connect_visible_child_notify(move |_| sync());
        }
        for frame in [&*imp.collection_artwork, &*imp.artist_artwork] {
            let sync = sync.clone();
            frame.connect_unmap(move |_| sync());
        }
        let power = gio::PowerProfileMonitor::get_default();
        let on_power = sync.clone();
        power.connect_power_saver_enabled_notify(move |_| on_power());
        let _ = imp.motion.power.set(power);
        let on_settings = sync.clone();
        self.settings()
            .connect_gtk_enable_animations_notify(move |_| on_settings());
        self.connect_realize(move |window| {
            if let Some(surface) = window.surface().and_downcast::<gdk::Toplevel>() {
                let sync = sync.clone();
                surface.connect_state_notify(move |_| sync());
            }
        });
    }

    pub fn set_motion_artwork(&self, enabled: bool) {
        let imp = self.imp();
        imp.settings_page.set_motion_artwork(enabled);
        imp.motion.enabled.set(enabled);
        self.sync_motion_artwork();
    }

    pub(super) fn bind_artist_motion(&self, url: Option<&str>) {
        self.imp().motion.artist.replace(url.map(str::to_owned));
        self.sync_motion_artwork();
    }

    pub(super) fn bind_album_motion(&self, url: Option<&str>) {
        self.imp().motion.album.replace(url.map(str::to_owned));
        self.sync_motion_artwork();
    }

    fn motion_target(&self) -> Option<(bool, String)> {
        let imp = self.imp();
        let motion = &imp.motion;
        if !motion.enabled.get()
            || !self.is_mapped()
            || imp.root_view_stack.visible_child_name().as_deref() != Some("main")
            || !self.settings().is_gtk_enable_animations()
            || motion.power.get()?.is_power_saver_enabled()
            || self
                .surface()
                .and_downcast::<gdk::Toplevel>()?
                .state()
                .intersects(gdk::ToplevelState::MINIMIZED | gdk::ToplevelState::SUSPENDED)
        {
            return None;
        }
        let (artist, stack, frame, url) = match imp.content_stack.visible_child_name()?.as_str() {
            "artist" => (true, &imp.artist_stack, &imp.artist_artwork, &motion.artist),
            "collection" => (
                false,
                &imp.collection_stack,
                &imp.collection_artwork,
                &motion.album,
            ),
            _ => return None,
        };
        if stack.visible_child_name().as_deref() != Some("loaded")
            || !thumbnails::in_viewport(frame, 0.0)
        {
            return None;
        }
        Some((artist, url.borrow().clone()?))
    }

    pub(super) fn sync_motion_artwork(&self) {
        let motion = &self.imp().motion;
        let Some(loader) = motion.loader.get() else {
            return;
        };
        let target = self.motion_target();
        if motion.active.borrow().as_ref().map(|p| (p.artist, &p.url))
            == target.as_ref().map(|(artist, url)| (*artist, url))
        {
            return;
        }
        if let Some(old) = motion.active.take() {
            let artist = old.artist;
            drop(old);
            self.restore_poster(artist);
        }
        let Some((artist, url)) = target else { return };
        let (tx, frames) = async_channel::bounded(2);
        let cancel = Arc::new(AtomicBool::new(false));
        motion.active.replace(Some(Playback {
            artist,
            url: url.clone(),
            cancel: cancel.clone(),
            frames: frames.clone(),
            tick: None,
        }));
        loader(MotionRequest {
            url,
            artist,
            cancel: cancel.clone(),
            frames: tx,
        });

        // 网络等待期间不占用帧时钟。取消时 close 同时唤醒等首帧的 UI 和阻塞发送的解码器。
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(first) = frames.recv().await else {
                return;
            };
            if cancel.load(Ordering::Acquire) {
                return;
            }
            if let Some(win) = weak.upgrade() {
                win.start_motion_ticks(artist, frames, first);
            }
        });
    }

    fn restore_poster(&self, artist: bool) {
        let imp = self.imp();
        if artist {
            imp.artist_artwork.set_motion(None);
            imp.artist_blurred_artwork.set_motion(None);
            imp.motion.luminance.take();
            self.sync_content_header_foreground();
        } else {
            imp.collection_artwork.set_motion(None);
        }
    }

    fn start_motion_ticks(
        &self,
        artist: bool,
        frames: async_channel::Receiver<MotionVideoFrame>,
        first: MotionVideoFrame,
    ) {
        let origin = OnceCell::new();
        let next = RefCell::new(Some(first));
        let sharp = glib::Object::new::<MotionPaintable>();
        let blur = glib::Object::new::<MotionPaintable>();
        let tick = self.add_tick_callback(move |win, clock| {
            let now = clock.frame_time();
            let elapsed = Duration::from_micros(
                now.saturating_sub(*origin.get_or_init(|| now)).max(0) as u64,
            );
            let mut due = None;
            loop {
                let frame = match next.take().map(Ok).unwrap_or_else(|| frames.try_recv()) {
                    Ok(frame) => frame,
                    Err(async_channel::TryRecvError::Empty) => break,
                    Err(async_channel::TryRecvError::Closed) => {
                        if let Some(session) = win.imp().motion.active.borrow_mut().as_mut() {
                            session.tick.take();
                        }
                        win.restore_poster(artist);
                        return glib::ControlFlow::Break;
                    }
                };
                if frame.pts > elapsed {
                    next.replace(Some(frame));
                    break;
                }
                due = Some(frame);
            }
            if let Some(frame) = due {
                let imp = win.imp();
                if let Some((texture, a, b)) = frame.hero {
                    sharp.present(&imp.artist_artwork, frame.texture);
                    blur.present(&imp.artist_blurred_artwork, texture);
                    imp.motion.luminance.replace(Some((a, b)));
                    win.sync_content_header_foreground();
                } else {
                    sharp.present(&imp.collection_artwork, frame.texture);
                }
            }
            glib::ControlFlow::Continue
        });
        if let Some(session) = self.imp().motion.active.borrow_mut().as_mut() {
            session.tick = Some(tick);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_until(condition: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let ctx = glib::MainContext::default();
        while !condition() {
            assert!(
                std::time::Instant::now() < deadline,
                "motion frame timed out"
            );
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn motion_tracks_visible_detail_and_restores_late_poster() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperMotionTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(am_core::AtomicClockStore::new()));
            let imp = win.imp();
            let settings = win.settings();
            let animations = settings.is_gtk_enable_animations();
            settings.set_gtk_enable_animations(true);
            let (tx, rx) = async_channel::unbounded();
            win.set_motion_loader(move |req| tx.try_send(req).unwrap());
            win.set_motion_artwork(true);
            win.present_artist_detail(&ArtistDetailViewModel {
                id: "1".into(),
                name: "Artist".into(),
                motion_artwork_url: Some("artist.m3u8".into()),
                ..Default::default()
            });
            win.present();
            wait_until(|| imp.artist_artwork.is_mapped() && imp.artist_artwork.width() > 0);
            if imp.motion.power.get().unwrap().is_power_saver_enabled() {
                assert!(rx.is_empty());
                settings.set_gtk_enable_animations(animations);
                win.close();
                return;
            }
            wait_until(|| !rx.is_empty());
            let artist = rx.try_recv().unwrap();
            assert!(artist.artist);
            let frame = |is_artist| {
                MotionVideoFrame::new(Duration::ZERO, 16, 9, 64, vec![255; 16 * 9 * 4], is_artist)
            };
            artist.frames.try_send(frame(true)).unwrap();
            let current = |art: &HesperArtworkFrame| art.picture().unwrap().paintable();
            wait_until(|| current(&imp.artist_artwork).is_some());
            assert!(
                current(&imp.artist_artwork)
                    .unwrap()
                    .is::<MotionPaintable>()
            );
            assert!(
                current(&imp.artist_blurred_artwork)
                    .unwrap()
                    .is::<MotionPaintable>()
            );
            assert!(imp.content_header.has_css_class("on-light"));
            let poster = memory_texture(1, 1, 4, vec![0, 0, 0, 255]);
            imp.artist_artwork.set_texture(Some(&poster));
            assert!(
                current(&imp.artist_artwork)
                    .unwrap()
                    .is::<MotionPaintable>()
            );
            win.set_motion_artwork(false);
            assert!(artist.cancel.load(Ordering::Acquire) && artist.frames.is_closed());
            assert_eq!(current(&imp.artist_artwork), Some(poster.clone().upcast()));
            win.set_motion_artwork(true);
            let restarted = rx.try_recv().unwrap();
            imp.current_collection_id.replace(Some("42".into()));
            imp.collection_stack.set_visible_child_name("loaded");
            imp.content_stack.set_visible_child_name("collection");
            assert!(restarted.frames.is_closed());
            wait_until(|| imp.collection_artwork.is_mapped() && imp.collection_artwork.width() > 0);
            win.backfill_album_artwork("41", Some("stale.jpg"), Some("stale.m3u8"));
            assert!(rx.is_empty() && imp.collection_artwork_url.borrow().is_none());
            win.backfill_album_artwork("42", Some("poster.jpg"), Some("album.m3u8"));
            assert_eq!(
                imp.collection_artwork_url.borrow().as_deref(),
                Some("poster.jpg")
            );
            wait_until(|| !rx.is_empty());
            let album = rx.try_recv().unwrap();
            assert!(!album.artist);
            imp.collection_artwork.set_texture(Some(&poster));
            album.frames.try_send(frame(false)).unwrap();
            wait_until(|| {
                current(&imp.collection_artwork).is_some_and(|p| p.is::<MotionPaintable>())
            });
            drop(album);
            wait_until(|| current(&imp.collection_artwork) == Some(poster.clone().upcast()));
            win.bind_album_motion(Some("other.m3u8"));
            let other = rx.try_recv().unwrap();
            imp.collection_artwork.set_visible(false);
            assert!(other.cancel.load(Ordering::Acquire) && other.frames.is_closed());
            imp.collection_artwork.set_visible(true);
            wait_until(|| !rx.is_empty());
            let remapped = rx.try_recv().unwrap();
            settings.set_gtk_enable_animations(false);
            assert!(remapped.frames.is_closed());
            settings.set_gtk_enable_animations(true);
            wait_until(|| !rx.is_empty());
            let resumed = rx.try_recv().unwrap();
            win.set_visible(false);
            assert!(resumed.cancel.load(Ordering::Acquire) && resumed.frames.is_closed());
            settings.set_gtk_enable_animations(animations);
            win.close();
        });
    }
}
