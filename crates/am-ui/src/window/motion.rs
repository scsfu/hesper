//! 详情页和全屏歌词共用一个视频槽位。每次绑定独立的有界通道，旧任务不能覆盖新页面。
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
        fn current_image(&self) -> gdk::Paintable {
            self.0
                .borrow()
                .clone()
                .map_or_else(|| self.parent_current_image(), |t| t.upcast())
        }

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
        let size = (texture.width(), texture.height());
        if let Some(old) = self.imp().0.replace(Some(texture)) {
            if (old.width(), old.height()) != size {
                self.invalidate_size();
                target.queue_allocate();
            }
            self.invalidate_contents();
        } else {
            target.set_motion(Some(self.upcast_ref()));
        }
    }
}

/// 详情页已知视频地址，歌词页按当前曲目解析专辑。
#[derive(Clone, PartialEq, Eq)]
pub enum MotionSource {
    Artist(String),
    Album(String),
    Lyrics { track_id: String },
}

/// 用同一档位比较重绑和选择变体，避免每个像素的拖动都重启解码。
pub const fn motion_bucket(px: u32) -> u32 {
    match px {
        ..=480 => 480,
        481..=720 => 720,
        721..=1080 => 1080,
        _ => 1440,
    }
}

fn physical_long_edge(width: i32, height: i32, scale: f64) -> u32 {
    (f64::from(width.max(height)) * scale).ceil() as u32
}

const MOTION_FORMAT: gdk::MemoryFormat = gdk::MemoryFormat::R8g8b8a8;

fn output_hdr(surface: &gdk::Surface) -> Option<bool> {
    // GTK 4.16 的标准 Surface/Monitor 没有公开输出色彩状态。
    // 仅在后端明确提供 ColorState 且纹理有足够精度时才允许 HDR。
    let color_state = |obj: &glib::Object| {
        obj.has_property_with_type("color-state", gdk::ColorState::static_type())
            .then(|| {
                obj.property_value("color-state")
                    .get::<gdk::ColorState>()
                    .ok()
            })
            .flatten()
    };
    let state = color_state(surface.upcast_ref()).or_else(|| {
        let monitor = surface.display().monitor_at_surface(surface)?;
        color_state(monitor.upcast_ref())
    });
    state.map(|state| {
        state == gdk::ColorState::rec2100_pq()
            || state == gdk::ColorState::rec2100_linear()
            || state
                .create_cicp_params()
                .is_some_and(|p| matches!(p.transfer_function(), 16 | 18))
    })
}

/// Only the blocking video worker waits here. Closing a session wakes it
/// even when no further frames will be consumed by GTK.
#[derive(Default)]
pub struct MotionPause {
    paused: std::sync::Mutex<bool>,
    ready: std::sync::Condvar,
}

impl MotionPause {
    fn set(&self, paused: bool) {
        *self.paused.lock().unwrap() = paused;
        if !paused {
            self.ready.notify_one();
        }
    }

    pub fn wait_until_resumed(&self) {
        let guard = self.paused.lock().unwrap();
        drop(self.ready.wait_while(guard, |p| *p).unwrap());
    }
}

pub struct MotionRequest {
    /// 实际渲染物理长边，选档时通过 motion_bucket 量化。
    pub target_px: u32,
    pub output_hdr: Option<bool>,
    pub hdr_texture: bool,
    pub connector: Option<String>,
    pub source: MotionSource,
    pub cancel: Arc<AtomicBool>,
    pub pause: Arc<MotionPause>,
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
        let rgba = glib::Bytes::from_owned(rgba);
        // Keep the encoded framing, including any letterboxing. Both layers
        // and the preview frame use the same viewport and aspect ratio.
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
            texture: gdk::MemoryTexture::new(width, height, MOTION_FORMAT, &rgba, stride).upcast(),
            hero,
        }
    }
}

fn memory_texture(width: i32, height: i32, stride: usize, rgba: Vec<u8>) -> gdk::Texture {
    gdk::MemoryTexture::new(
        width,
        height,
        MOTION_FORMAT,
        &glib::Bytes::from_owned(rgba),
        stride,
    )
    .upcast()
}

type Preloader = Box<dyn Fn(String, u32)>;

#[derive(Default)]
pub(super) struct MotionArtwork {
    album: RefCell<Option<String>>,
    artist: RefCell<Option<String>>,
    // 只跟随 TrackSelected，切歌时先到的旧播放快照不能重启上一首视频。
    lyrics_track: RefCell<Option<String>>,
    loader: OnceCell<Box<dyn Fn(MotionRequest)>>,
    preloader: OnceCell<Preloader>,
    preloaded: Cell<bool>,
    enabled: Cell<bool>,
    power: OnceCell<gio::PowerProfileMonitor>,
    active: RefCell<Option<Playback>>,
    blocked: Cell<Option<&'static str>>,
    pub(super) luminance: RefCell<Option<(ArtworkLuminance, ArtworkLuminance)>>,
}

type PresentFrame = Rc<dyn Fn(&HesperWindow, Duration) -> glib::ControlFlow>;

struct Playback {
    source: MotionSource,
    bucket: u32,
    cancel: Arc<AtomicBool>,
    frames: async_channel::Receiver<MotionVideoFrame>,
    pause: Arc<MotionPause>,
    paused: bool,
    elapsed: Rc<Cell<Duration>>,
    present: Option<PresentFrame>,
    tick: Option<gtk::TickCallbackId>,
}

impl Playback {
    fn sync_ticks(&mut self, win: &HesperWindow, paused: bool) {
        if self.paused != paused {
            self.paused = paused;
            self.pause.set(paused);
        }
        if paused {
            if let Some(tick) = self.tick.take() {
                tick.remove();
            }
        } else if self.tick.is_none()
            && let Some(present) = self.present.clone()
        {
            // Each activation gets a fresh frame-clock origin. Time spent
            // unfocused must never make queued frames late on resume.
            let elapsed = self.elapsed.clone();
            let base = elapsed.get();
            let origin = OnceCell::new();
            self.tick = Some(win.add_tick_callback(move |win, clock| {
                let now = clock.frame_time();
                let delta = now.saturating_sub(*origin.get_or_init(|| now)).max(0);
                elapsed.set(base + Duration::from_micros(delta as u64));
                present(win, elapsed.get())
            }));
        }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.frames.close();
        self.pause.set(false);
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
        for frame in [
            &*imp.collection_artwork,
            &*imp.artist_artwork,
            imp.lyrics_page.cover_frame(),
        ] {
            let sync = sync.clone();
            frame.connect_unmap(move |_| sync());
            // 歌词布局也会在窗口尺寸不变时切换，分配后与滚动检查合并。
            let weak = self.downgrade();
            frame.on_allocate(move || {
                if let Some(win) = weak.upgrade() {
                    win.queue_thumbnail_refresh();
                }
            });
        }
        let power = gio::PowerProfileMonitor::get_default();
        let on_power = sync.clone();
        power.connect_power_saver_enabled_notify(move |_| on_power());
        let _ = imp.motion.power.set(power);
        let on_settings = sync.clone();
        self.settings()
            .connect_gtk_enable_animations_notify(move |_| on_settings());
        self.connect_is_active_notify(|window| window.sync_motion_artwork());
        self.connect_map(|window| window.sync_motion_artwork());
        self.connect_realize(move |window| {
            if let Some(surface) = window.surface() {
                let on_scale = sync.clone();
                surface.connect_scale_notify(move |_| on_scale());
                if let Ok(toplevel) = surface.downcast::<gdk::Toplevel>() {
                    let sync = sync.clone();
                    toplevel.connect_state_notify(move |_| sync());
                }
            }
        });
    }

    pub fn set_motion_preloader(&self, preloader: impl Fn(String, u32) + 'static) {
        let _ = self.imp().motion.preloader.set(Box::new(preloader));
        self.sync_motion_artwork();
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

    pub(super) fn bind_lyrics_motion(&self, track_id: Option<&str>) {
        let track_id = track_id.filter(|id| !am_core::is_live_track_id(id));
        let motion = &self.imp().motion;
        if motion.lyrics_track.borrow().as_deref() != track_id {
            motion.lyrics_track.replace(track_id.map(str::to_owned));
            motion.preloaded.set(false);
        }
        self.sync_motion_artwork();
    }

    fn motion_allowed(&self) -> Result<(), &'static str> {
        let imp = self.imp();
        let motion = &imp.motion;
        if !motion.enabled.get() {
            return Err("disabled");
        }
        if !self.is_mapped() {
            return Err("window unmapped");
        }
        if !self.settings().is_gtk_enable_animations() {
            return Err("animations disabled");
        }
        if motion
            .power
            .get()
            .ok_or("power monitor unavailable")?
            .is_power_saver_enabled()
        {
            return Err("power saver");
        }
        Ok(())
    }

    fn motion_target(&self) -> Result<MotionSource, &'static str> {
        let imp = self.imp();
        let motion = &imp.motion;
        self.motion_allowed()?;
        // 预热与视口、焦点无关。TrackSelected 也覆盖启动时恢复的暂停曲目。
        if !motion.preloaded.get()
            && let Some(preload) = motion.preloader.get()
            && let Some(track) = motion.lyrics_track.borrow().as_ref()
        {
            motion.preloaded.set(true);
            let (width, height) = if self.width() > 0 && self.height() > 0 {
                (self.width(), self.height())
            } else {
                self.default_size()
            };
            let side = crate::compute_lyrics_cover_side(width, height);
            preload(
                track.clone(),
                physical_long_edge(side, side, self.motion_scale()),
            );
        }
        match imp.root_view_stack.visible_child_name().as_deref() {
            Some("lyrics") => {
                if !thumbnails::in_viewport(imp.lyrics_page.cover_frame(), 0.0) {
                    return Err("lyrics cover hidden");
                }
                let track_id = motion
                    .lyrics_track
                    .borrow()
                    .clone()
                    .ok_or("no album track")?;
                return Ok(MotionSource::Lyrics { track_id });
            }
            Some("main") => {}
            _ => return Err("inactive page"),
        }
        let (stack, frame, source) = match imp.content_stack.visible_child_name().as_deref() {
            Some("artist") => (
                &imp.artist_stack,
                &imp.artist_artwork,
                motion.artist.borrow().clone().map(MotionSource::Artist),
            ),
            Some("collection") => (
                &imp.collection_stack,
                &imp.collection_artwork,
                motion.album.borrow().clone().map(MotionSource::Album),
            ),
            _ => return Err("no detail page"),
        };
        if stack.visible_child_name().as_deref() != Some("loaded") {
            return Err("detail not loaded");
        }
        if !thumbnails::in_viewport(frame, 0.0) {
            return Err("cover outside viewport");
        }
        source.ok_or("no editorialVideo")
    }

    fn motion_scale(&self) -> f64 {
        self.surface()
            .map_or_else(|| f64::from(self.scale_factor()), |s| s.scale())
    }

    pub(super) fn sync_motion_artwork(&self) {
        let imp = self.imp();
        let motion = &imp.motion;
        let Some(loader) = motion.loader.get() else {
            return;
        };
        let target = self.motion_target();
        // 缩略图会在滚动期间逐帧刷新，只记录门控变化。
        let blocked = target.as_ref().err().copied();
        if motion.blocked.replace(blocked) != blocked
            && let Some(reason) = blocked
        {
            tracing::debug!(reason, page = ?imp.root_view_stack.visible_child_name(),
                detail = ?imp.content_stack.visible_child_name(), "motion_target blocked");
        }
        let target = target.ok().map(|source| {
            let frame = self.motion_frame(&source);
            let px = physical_long_edge(frame.width(), frame.height(), self.motion_scale());
            (source, px)
        });
        // Some compositors only expose focus on the GDK toplevel. Loss of
        // focus freezes a visible source, but navigation still tears it down.
        let focused = self
            .surface()
            .and_downcast::<gdk::Toplevel>()
            .is_some_and(|surface| {
                let state = surface.state();
                !state.intersects(gdk::ToplevelState::MINIMIZED | gdk::ToplevelState::SUSPENDED)
                    && (self.is_active() || state.contains(gdk::ToplevelState::FOCUSED))
            });
        if let Some(session) = motion.active.borrow_mut().as_mut()
            && let Some((source, px)) = &target
            && *source == session.source
            && (!focused || motion_bucket(*px) == session.bucket)
        {
            session.sync_ticks(self, !focused);
            return;
        }
        if let Some(old) = motion.active.take() {
            self.restore_poster(&old.source);
            drop(old);
        }
        let Some((source, target_px)) = target.filter(|_| focused) else {
            return;
        };
        let (tx, frames) = async_channel::bounded(2);
        let cancel = Arc::new(AtomicBool::new(false));
        let pause = Arc::new(MotionPause::default());
        motion.active.replace(Some(Playback {
            source: source.clone(),
            bucket: motion_bucket(target_px),
            cancel: cancel.clone(),
            frames: frames.clone(),
            pause: pause.clone(),
            paused: false,
            elapsed: Rc::default(),
            present: None,
            tick: None,
        }));
        let surface = self.surface();
        let connector = surface
            .as_ref()
            .and_then(|s| s.display().monitor_at_surface(s))
            .and_then(|m| m.connector())
            .map(|name| name.to_string());
        loader(MotionRequest {
            output_hdr: surface.as_ref().and_then(output_hdr),
            connector,
            hdr_texture: matches!(
                MOTION_FORMAT,
                gdk::MemoryFormat::R16g16b16a16Float | gdk::MemoryFormat::R32g32b32a32Float
            ),
            source: source.clone(),
            target_px,
            cancel: cancel.clone(),
            pause,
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
                win.start_motion_ticks(source, frames, first);
            }
        });
    }

    fn motion_frame(&self, source: &MotionSource) -> &HesperArtworkFrame {
        let imp = self.imp();
        match source {
            MotionSource::Artist(_) => &imp.artist_artwork,
            MotionSource::Album(_) => &imp.collection_artwork,
            MotionSource::Lyrics { .. } => imp.lyrics_page.cover_frame(),
        }
    }

    fn restore_poster(&self, source: &MotionSource) {
        self.motion_frame(source).set_motion(None);
        if matches!(source, MotionSource::Artist(_)) {
            let imp = self.imp();
            imp.artist_blurred_artwork.set_motion(None);
            imp.motion.luminance.take();
            self.sync_content_header_foreground();
        }
    }

    fn start_motion_ticks(
        &self,
        source: MotionSource,
        frames: async_channel::Receiver<MotionVideoFrame>,
        first: MotionVideoFrame,
    ) {
        let fade_in = Cell::new(true);
        let next = RefCell::new(Some(first));
        let sharp = glib::Object::new::<MotionPaintable>();
        let blur = glib::Object::new::<MotionPaintable>();
        let present: PresentFrame = Rc::new(move |win, elapsed| {
            let mut due = None;
            loop {
                let frame = match next.take().map(Ok).unwrap_or_else(|| frames.try_recv()) {
                    Ok(frame) => frame,
                    Err(async_channel::TryRecvError::Empty) => break,
                    Err(async_channel::TryRecvError::Closed) => {
                        if let Some(session) = win.imp().motion.active.borrow_mut().as_mut() {
                            session.tick.take();
                            session.present.take();
                        }
                        win.restore_poster(&source);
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
                sharp.present(win.motion_frame(&source), frame.texture);
                if let Some((texture, a, b)) = frame.hero {
                    blur.present(&imp.artist_blurred_artwork, texture);
                    // Lock framing once, even if later scenes fade through black.
                    if imp.motion.luminance.borrow().is_none() {
                        for layer in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
                            layer.set_motion_inset(a.letterbox_inset);
                        }
                    }
                    imp.motion.luminance.replace(Some((a, b)));
                    win.sync_content_header_foreground();
                }
            }
            // 与首帧共用同一帧时钟。即使低帧率视频正在等下一帧，淡入也连续推进。
            if fade_in.get() {
                let t = (elapsed.as_secs_f64() / 0.24).min(1.0);
                let alpha = t * t * (3.0 - 2.0 * t);
                win.motion_frame(&source).set_motion_opacity(alpha);
                if matches!(source, MotionSource::Artist(_)) {
                    win.imp().artist_blurred_artwork.set_motion_opacity(alpha);
                }
                fade_in.set(t < 1.0);
            }
            glib::ControlFlow::Continue
        });
        if let Some(session) = self.imp().motion.active.borrow_mut().as_mut() {
            session.present = Some(present);
            session.sync_ticks(self, session.paused);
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
    fn artist_video_keeps_the_letterboxed_frame_and_blur_in_sync() {
        let stride = 640 * 4 + 16;
        let mut pixels = vec![0; stride * 360];
        for y in 94..266 {
            pixels[y * stride..y * stride + 640 * 4].fill(255);
        }
        let frame = MotionVideoFrame::new(Duration::ZERO, 640, 360, stride, pixels, true);
        assert_eq!((frame.texture.width(), frame.texture.height()), (640, 360));
        let (blur, _, _) = frame.hero.unwrap();
        assert_eq!((blur.width(), blur.height()), (96, 54));
        let mut output = vec![0; 640 * 360 * 4];
        frame.texture.download(&mut output, 640 * 4);
        assert_eq!(output[0], 0);
        assert_eq!(output[94 * 640 * 4], 255);
    }

    #[test]
    fn motion_buckets_use_the_physical_long_edge_including_fractional_scale() {
        for (width, height, scale, physical, bucket) in [
            (224, 224, 2.0, 448, 480),
            (320, 210, 1.5, 480, 480),
            (210, 321, 1.5, 482, 720),
            (576, 400, 1.25, 720, 720),
            (721, 400, 1.0, 721, 1080),
            (720, 720, 1.5, 1080, 1080),
            (721, 720, 1.5, 1082, 1440),
            (1920, 1080, 2.0, 3840, 1440),
        ] {
            let px = physical_long_edge(width, height, scale);
            assert_eq!(px, physical);
            assert_eq!(motion_bucket(px), bucket);
        }
    }

    #[test]
    fn motion_shares_one_slot_across_artist_album_and_lyrics_and_restores_posters() {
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
            let (preload, warm) = async_channel::unbounded();
            win.set_motion_preloader(move |track, px| preload.try_send((track, px)).unwrap());
            win.set_active_track_id(Some("restored"));
            assert!(warm.is_empty());
            win.set_motion_artwork(true);
            win.present_artist_detail(&ArtistDetailViewModel {
                id: "1".into(),
                name: "Artist".into(),
                motion_artwork_url: Some("artist.m3u8".into()),
                artwork_focal_y_permille: Some(210),
                motion_focal_y_permille: Some(360),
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
            wait_until(|| !warm.is_empty());
            let (track, target) = warm.try_recv().unwrap();
            assert_eq!(track, "restored");
            assert!(target > 0);
            wait_until(|| !rx.is_empty());
            let artist = rx.try_recv().unwrap();
            assert!(matches!(artist.source, MotionSource::Artist(_)));
            assert!(!artist.hdr_texture);
            assert_eq!(
                artist.target_px,
                physical_long_edge(
                    imp.artist_artwork.width(),
                    imp.artist_artwork.height(),
                    win.motion_scale()
                )
            );
            let frame =
                || MotionVideoFrame::new(Duration::ZERO, 16, 9, 64, vec![255; 16 * 9 * 4], false);
            assert_eq!(imp.artist_artwork.vertical_focal_point(), 0.0);
            let boxed = image::RgbaImage::from_fn(96, 54, |_, y| {
                let v = if (14..40).contains(&y) { 255 } else { 0 };
                image::Rgba([v, v, v, 255])
            });
            artist
                .frames
                .try_send(MotionVideoFrame::new(
                    Duration::ZERO,
                    96,
                    54,
                    96 * 4,
                    boxed.into_raw(),
                    true,
                ))
                .unwrap();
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
            for layer in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
                assert_eq!(layer.vertical_focal_point(), 0.0);
                assert_eq!(layer.picture().unwrap().opacity(), 0.0);
            }
            wait_until(|| imp.artist_artwork.picture().unwrap().opacity() == 1.0);
            assert_eq!(imp.artist_blurred_artwork.picture().unwrap().opacity(), 1.0);
            let poster = memory_texture(1, 1, 4, vec![0, 0, 0, 255]);
            // A late, unboxed fallback poster must not change the playing video's crop.
            assert_eq!(imp.artist_artwork.hero_inset(), Some(14.0 / 54.0));
            win.apply_artist_framing(&ArtworkLuminance::from_rgba(&image::RgbaImage::new(1, 1)));
            imp.artist_artwork.set_texture(Some(&poster));
            for layer in [&*imp.artist_artwork, &*imp.artist_blurred_artwork] {
                assert_eq!(layer.hero_inset(), Some(14.0 / 54.0));
            }
            assert!(
                current(&imp.artist_artwork)
                    .unwrap()
                    .is::<MotionPaintable>()
            );
            win.set_motion_artwork(false);
            assert!(artist.cancel.load(Ordering::Acquire) && artist.frames.is_closed());
            assert_eq!(imp.artist_artwork.vertical_focal_point(), 0.0);
            assert_eq!(current(&imp.artist_artwork), Some(poster.clone().upcast()));
            assert_eq!(imp.artist_artwork.hero_inset(), Some(0.0));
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
            assert!(matches!(album.source, MotionSource::Album(_)));
            win.set_artwork_thumbnail("poster.jpg", COLLECTION_ARTWORK_PX, &poster);
            album.frames.try_send(frame()).unwrap();
            wait_until(|| {
                current(&imp.collection_artwork).is_some_and(|p| p.is::<MotionPaintable>())
            });
            let foreground = gtk::Window::builder().transient_for(&win).build();
            foreground.present();
            wait_until(|| {
                foreground.is_active()
                    && !win.is_active()
                    && win
                        .surface()
                        .and_downcast::<gdk::Toplevel>()
                        .is_some_and(|s| !s.state().contains(gdk::ToplevelState::FOCUSED))
            });
            assert!(!album.frames.is_closed(), "focus loss dropped the video");
            assert!(current(&imp.collection_artwork).is_some_and(|p| p.is::<MotionPaintable>()));
            let paused_at = imp.motion.active.borrow().as_ref().unwrap().elapsed.get();
            assert!(imp.motion.active.borrow().as_ref().unwrap().tick.is_none());
            assert!(*album.pause.paused.lock().unwrap());
            foreground.close();
            win.present();
            wait_until(|| win.is_active());
            assert!(rx.is_empty(), "refocusing reopened the decoder");
            assert!(!*album.pause.paused.lock().unwrap());
            wait_until(|| imp.motion.active.borrow().as_ref().unwrap().elapsed.get() > paused_at);
            // 详情与歌词即使属于同一专辑也不能共享正在显示的画面。
            win.set_active_track_id(Some("100"));
            assert_eq!(warm.try_recv().unwrap().0, "100");
            win.set_artwork_texture(Some(&poster));
            let lyrics = imp.lyrics_page.cover_frame();
            let bar = imp.player_bar.artwork_frame();
            let static_poster = Some(poster.clone().upcast::<gdk::Paintable>());
            win.set_lyrics_open(true);
            assert!(album.cancel.load(Ordering::Acquire) && album.frames.is_closed());
            assert_eq!(current(&imp.collection_artwork), static_poster);
            wait_until(|| !rx.is_empty());
            let playing = rx.try_recv().unwrap();
            assert!(
                matches!(&playing.source, MotionSource::Lyrics { track_id } if track_id == "100")
            );
            assert_eq!(current(lyrics), static_poster);
            playing.frames.try_send(frame()).unwrap();
            wait_until(|| current(lyrics).is_some_and(|p| p.is::<MotionPaintable>()));
            assert_eq!(current(bar), static_poster);
            win.set_active_track_id(Some("100"));
            assert!(rx.is_empty() && warm.is_empty());
            win.set_active_track_id(Some("101"));
            assert_eq!(warm.try_recv().unwrap().0, "101");
            assert!(playing.cancel.load(Ordering::Acquire) && playing.frames.is_closed());
            assert_eq!(current(lyrics), static_poster);
            let missing = rx.try_recv().unwrap();
            assert!(
                matches!(&missing.source, MotionSource::Lyrics { track_id } if track_id == "101")
            );
            // 无视频时关闭发送端，不应在缩略图刷新时重复查找或移除静态图。
            drop(missing);
            win.refresh_thumbnails();
            assert!(rx.is_empty());
            assert_eq!(current(lyrics), static_poster);
            win.set_active_track_id(Some("live:station"));
            assert!(rx.is_empty());
            win.set_motion_artwork(false);
            win.set_active_track_id(Some("102"));
            assert!(rx.is_empty() && warm.is_empty());
            win.set_motion_artwork(true);
            let last = rx.try_recv().unwrap();
            last.frames.try_send(frame()).unwrap();
            wait_until(|| current(lyrics).is_some_and(|p| p.is::<MotionPaintable>()));
            // 等到整个主视图卸载，返回的第一帧也必须有封面。
            wait_until(|| !imp.collection_artwork.is_mapped());
            win.refresh_thumbnails();
            assert_eq!(current(&imp.collection_artwork), static_poster);
            win.set_lyrics_open(false);
            assert!(last.cancel.load(Ordering::Acquire) && last.frames.is_closed());
            assert_eq!(current(lyrics), static_poster);
            assert_eq!(current(bar), static_poster);
            wait_until(|| !rx.is_empty());
            let album = rx.try_recv().unwrap();
            assert!(matches!(album.source, MotionSource::Album(_)));
            assert_eq!(current(&imp.collection_artwork), static_poster);
            album.frames.try_send(frame()).unwrap();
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
