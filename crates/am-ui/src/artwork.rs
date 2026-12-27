//! 严格锁定正方形测量尺寸与圆角裁剪的专辑封面控件 (`$HesperArtworkFrame`)。
//!
//! 根治 `600×600` 高清 `gdk::Texture` 注入 `GtkPicture` 时因自然尺寸传递撑爆底栏的问题：
//! 通过自管 `measure()` 强制上报 `[min_size_px, target_size_px]`，底栏锁定 `56×56`，
//! 同时允许全屏沉浸歌词页传入同一张原始 `600×600` 高清纹理并以响应式大尺寸展示。

use std::cell::{Cell, OnceCell};

use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, prelude::*};

/// Keep playback text and the cover/placeholder crossfade on the same timeline.
pub(crate) const ARTWORK_CROSSFADE_MS: u32 = 200;

mod imp {
    use super::*;

    pub struct HesperArtworkFrame {
        pub stack: OnceCell<gtk::Stack>,
        pub fallback_image: OnceCell<gtk::Image>,
        pub motion: OnceCell<gtk::Picture>,
        pub on_allocate: OnceCell<Box<dyn Fn()>>,
        pub picture: OnceCell<gtk::Picture>,
        pub min_width_px: Cell<i32>,
        pub target_width_px: Cell<i32>,
        pub min_height_px: Cell<i32>,
        pub target_height_px: Cell<i32>,
        pub fill_allocation: Cell<bool>,
        pub aspect_ratio_wh: Cell<Option<f64>>,
        pub max_height_px: Cell<Option<i32>>,
        pub vertical_offset_px: Cell<f32>,
        pub vertical_overscan_px: Cell<i32>,
        pub vertical_focal_point: Cell<f32>,
        pub motion_focal_point: Cell<f32>,
        pub video_inset: Cell<Option<f32>>,
        pub video_blur: Cell<Option<f32>>,
        pub bottom_scrim_color: Cell<Option<gdk::RGBA>>,
    }

    impl Default for HesperArtworkFrame {
        fn default() -> Self {
            Self {
                stack: OnceCell::new(),
                fallback_image: OnceCell::new(),
                motion: OnceCell::new(),
                on_allocate: OnceCell::new(),
                picture: OnceCell::new(),
                min_width_px: Cell::new(52),
                target_width_px: Cell::new(52),
                min_height_px: Cell::new(52),
                target_height_px: Cell::new(52),
                fill_allocation: Cell::new(false),
                aspect_ratio_wh: Cell::new(None),
                max_height_px: Cell::new(None),
                vertical_offset_px: Cell::new(0.0),
                vertical_overscan_px: Cell::new(0),
                vertical_focal_point: Cell::new(0.5),
                motion_focal_point: Cell::new(0.5),
                video_inset: Cell::new(None),
                video_blur: Cell::new(None),
                bottom_scrim_color: Cell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperArtworkFrame {
        const NAME: &'static str = "HesperArtworkFrame";
        type Type = super::HesperArtworkFrame;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for HesperArtworkFrame {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_overflow(gtk::Overflow::Hidden);
            obj.set_halign(gtk::Align::Center);
            obj.set_valign(gtk::Align::Center);
            obj.set_hexpand(false);
            obj.set_vexpand(false);

            let stack = gtk::Stack::new();
            stack.set_transition_type(gtk::StackTransitionType::Crossfade);
            stack.set_transition_duration(ARTWORK_CROSSFADE_MS);
            stack.set_hexpand(true);
            stack.set_vexpand(true);

            let fallback = gtk::Image::from_icon_name("audio-x-generic-symbolic");
            fallback.set_pixel_size(22);
            fallback.set_halign(gtk::Align::Center);
            fallback.set_valign(gtk::Align::Center);
            fallback.add_css_class("dim-label");

            let picture = gtk::Picture::new();
            picture.set_content_fit(gtk::ContentFit::Cover);
            picture.set_can_shrink(true);
            picture.set_hexpand(true);
            picture.set_vexpand(true);

            stack.add_named(&fallback, Some("fallback"));
            stack.add_named(&picture, Some("image"));
            stack.set_visible_child_name("fallback");
            stack.set_parent(&*obj);

            let _ = self.stack.set(stack);
            let _ = self.fallback_image.set(fallback);
            let _ = self.picture.set(picture);
        }

        fn dispose(&self) {
            if let Some(stack) = self.stack.get() {
                stack.unparent();
            }
            if let Some(video) = self.motion.get() {
                video.unparent();
            }
        }
    }

    impl WidgetImpl for HesperArtworkFrame {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            if self.aspect_ratio_wh.get().is_some() {
                gtk::SizeRequestMode::HeightForWidth
            } else {
                gtk::SizeRequestMode::ConstantSize
            }
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => {
                    let min = self.min_width_px.get().max(1);
                    let nat = self.target_width_px.get().max(min);
                    (min, nat, -1, -1)
                }
                _ => {
                    if for_size > 0
                        && let Some(ratio) = self.aspect_ratio_wh.get()
                    {
                        let min_h = self.min_height_px.get().max(1) as f64;
                        if ratio == 1.0 {
                            let h = for_size.max(self.min_height_px.get());
                            return (h, h, -1, -1);
                        }
                        let h = ((for_size as f64) / ratio).round().max(min_h) as i32;
                        let h = self.max_height_px.get().map_or(h, |limit| h.min(limit));
                        return (h, h, -1, -1);
                    }
                    let min = self.min_height_px.get().max(1);
                    let nat = self.target_height_px.get().max(min);
                    (min, nat, -1, -1)
                }
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            if let Some(notify) = self.on_allocate.get() {
                notify();
            }
            let allocate = |child: &gtk::Widget, motion| {
                if self.fill_allocation.get() {
                    if self.aspect_ratio_wh.get() == Some(1.0) {
                        child.allocate(width, width, baseline, None);
                    } else {
                        // 各层独立等比覆盖。向四周溢出 1px，避免分数缩放下的边缘亮缝。
                        let (alloc_h, _) = self.cover_layout(width, height, motion);
                        let bleed = 2 * i32::from(self.bottom_scrim_color.get().is_some());
                        child.allocate(width + bleed, alloc_h + bleed, baseline, None);
                    }
                    return;
                }
                let is_square = self.min_width_px.get() == self.min_height_px.get()
                    && self.target_width_px.get() == self.target_height_px.get();
                let (alloc_w, alloc_h) = if is_square {
                    let side = width.min(height);
                    (side, side)
                } else {
                    (
                        width.min(self.target_width_px.get()),
                        height.min(self.target_height_px.get()),
                    )
                };
                let x = (width - alloc_w) / 2;
                let y = (height - alloc_h) / 2;
                child.size_allocate(&gtk::Allocation::new(x, y, alloc_w, alloc_h), baseline);
            };
            if let Some(stack) = self.stack.get() {
                allocate(stack.upcast_ref(), false);
            }
            if let Some(video) = self.motion.get().filter(|v| v.get_visible()) {
                allocate(video.upcast_ref(), true);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let scrim = self.bottom_scrim_color.get();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            let draw_artwork = |snapshot: &gtk::Snapshot| {
                if !self.fill_allocation.get() || self.aspect_ratio_wh.get() == Some(1.0) {
                    self.parent_snapshot(snapshot);
                    return;
                }
                let draw = |child: &gtk::Widget, motion| {
                    let (_, offset) = self.cover_layout(widget.width(), widget.height(), motion);
                    let bleed = if scrim.is_some() { 1.0 } else { 0.0 };
                    snapshot.save();
                    snapshot.translate(&gtk::graphene::Point::new(-bleed, offset - bleed));
                    widget.snapshot_child(child, snapshot);
                    snapshot.restore();
                };
                if let Some(stack) = self.stack.get() {
                    draw(stack.upcast_ref(), false);
                }
                if let Some(video) = self.motion.get().filter(|v| v.get_visible()) {
                    draw(video.upcast_ref(), true);
                }
            };
            // 使用 `push_mask(Alpha)` 将 Hero 底图自身 alpha 平滑渐隐至 0（并在底边提前 2px 归零），
            // 彻底根除 GskVulkanRenderer 在 1.5x 分数缩放下对重叠 TextureNode + LinearGradientNode
            // 施加半像素裁剪时产生的 Porter-Duff 混色 1px 灰框（左/右/底 90° 直角细线）。
            if scrim.is_some() && w > 0.0 && h > 0.0 {
                let bleed_rect = gtk::graphene::Rect::new(-1.0, -1.0, w + 2.0, h + 2.0);
                let fade_end = (h - 2.0).max(1.0);
                let white_a = |a: f32| gdk::RGBA::new(1.0, 1.0, 1.0, a);
                let mask_stops = [
                    gtk::gsk::ColorStop::new(0.00, white_a(1.0)),
                    gtk::gsk::ColorStop::new(0.45, white_a(1.0)),
                    gtk::gsk::ColorStop::new(0.51, white_a(0.96)),
                    gtk::gsk::ColorStop::new(0.60, white_a(0.85)),
                    gtk::gsk::ColorStop::new(0.70, white_a(0.64)),
                    gtk::gsk::ColorStop::new(0.81, white_a(0.36)),
                    gtk::gsk::ColorStop::new(0.91, white_a(0.13)),
                    gtk::gsk::ColorStop::new(0.965, white_a(0.03)),
                    gtk::gsk::ColorStop::new(1.00, white_a(0.0)),
                ];
                // GTK4 `push_mask(Alpha)` 约定：第 1 段（push_mask → 首次 pop）为 Mask，
                // 第 2 段（首次 pop → 二次 pop）为 Source（真实歌手照片子控件）。
                snapshot.push_mask(gtk::gsk::MaskMode::Alpha);
                if self.video_inset.get().is_some() {
                    // Project Apple's oversized masks onto the clipped media.
                    // The existing low-resolution blur texture supplies the soft
                    // edges, so this needs no live compositor or snapshot blur.
                    let mobile = w <= 483.0;
                    let cy = if mobile {
                        -0.03 * 2.2 * h
                    } else {
                        -0.13 * 3.0 * h
                    };
                    let center = gtk::graphene::Point::new(w * 0.5, cy);
                    let gradient = |rx, ry, alpha: [f32; 4]| {
                        let stops = [0.0, 0.53, 0.61, 0.74];
                        let colors: [_; 4] = std::array::from_fn(|i| {
                            gtk::gsk::ColorStop::new(stops[i], white_a(alpha[i]))
                        });
                        snapshot.append_radial_gradient(
                            &bleed_rect,
                            &center,
                            rx,
                            ry,
                            0.0,
                            1.0,
                            &colors,
                        );
                    };
                    if let Some(blur) = self.video_blur.get() {
                        let (rx, ry) = if mobile {
                            (1.12 * w, 0.56 * 2.2 * h)
                        } else {
                            (0.8 * w, 0.6 * 3.0 * h)
                        };
                        gradient(rx, ry, [blur, blur, 0.1 + 0.9 * blur, 0.92 + 0.08 * blur]);
                        snapshot.pop();
                        snapshot.push_mask(gtk::gsk::MaskMode::Alpha);
                    }
                    let (rx, ry) = if mobile {
                        (1.12 * w, 0.56 * 2.2 * h)
                    } else {
                        (1.6 * w, 0.65 * 3.0 * h)
                    };
                    // Fade fully into the M3 base by the last two rows. The
                    // website extends its mask into the shelf below the image.
                    gradient(rx, ry.min((fade_end - cy) / 0.74), [1.0, 1.0, 0.905, 0.0]);
                } else {
                    snapshot.append_linear_gradient(
                        &bleed_rect,
                        &gtk::graphene::Point::new(0.0, 0.0),
                        &gtk::graphene::Point::new(0.0, fade_end),
                        &mask_stops,
                    );
                }
                snapshot.pop();
                draw_artwork(snapshot);
                snapshot.pop();
                if self.video_inset.get().is_some() && self.video_blur.get().is_some() {
                    snapshot.pop();
                }
            } else {
                draw_artwork(snapshot);
            }
        }
    }

    impl HesperArtworkFrame {
        fn cover_layout(&self, width: i32, height: i32, motion: bool) -> (i32, f32) {
            let (picture, focal_y) = if motion {
                (self.motion.get(), self.motion_focal_point.get())
            } else {
                (self.picture.get(), self.vertical_focal_point.get())
            };
            let size = picture
                .and_then(|p| p.paintable())
                .map(|p| (p.intrinsic_width(), p.intrinsic_height()));
            if let Some(inset) = self.video_inset.get().filter(|v| *v > 0.0) {
                // GtkPicture covers this taller box proportionally. Center the
                // active picture in the clip, trimming encoded bars on both sides.
                let full = (height as f32 / (1.0 - 2.0 * inset)).ceil() as i32;
                return (full, (height - full) as f32 * 0.5);
            }
            let overscan = self.vertical_overscan_px.get();
            super::compute_vertical_cover_layout(
                width,
                height,
                overscan,
                self.vertical_offset_px.get(),
                focal_y,
                size,
            )
        }
    }
}

/// 让海报和视频各自按源图比例覆盖视口，并以各自焦点作为静止态裁剪锚点。
pub(crate) fn compute_vertical_cover_layout(
    width: i32,
    height: i32,
    overscan: i32,
    vertical_offset_px: f32,
    focal_y: f32,
    paintable_size: Option<(i32, i32)>,
) -> (i32, f32) {
    let height = height.max(1);
    let overscan = overscan.max(0).min(height - 1);
    let base_h = height.saturating_add(overscan);
    let focal = focal_y.clamp(0.0, 1.0);
    if overscan == 0 && focal == 0.5 {
        // 普通卡片由 GtkPicture 的 Cover 直接居中，避免分配过大的子控件。
        return (height, 0.0);
    }
    let alloc_h = if let Some((iw, ih)) = paintable_size
        && width > 0
        && iw > 0
        && ih > 0
    {
        let cover_h = ((width as f32) * (ih as f32) / (iw as f32)).ceil() as i32;
        cover_h.max(base_h)
    } else {
        base_h
    };
    let top = vertical_cover_top(
        (alloc_h - height) as f32,
        focal,
        overscan as f32,
        vertical_offset_px,
    );
    (alloc_h, -top)
}

pub(crate) fn vertical_cover_top(extra_height: f32, focal: f32, overscan: f32, offset: f32) -> f32 {
    let top = extra_height * focal;
    if overscan > 0.0 {
        top - top.min(overscan) * (offset / overscan).clamp(0.0, 1.0)
    } else {
        top
    }
}

glib::wrapper! {
    /// 锁死或响应式正方/竖版裁剪封面框（支持任意高分辨率 `gdk::Texture` 零撑爆缩放）。
    pub struct HesperArtworkFrame(ObjectSubclass<imp::HesperArtworkFrame>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for HesperArtworkFrame {
    fn default() -> Self {
        Self::new()
    }
}

impl HesperArtworkFrame {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// None for non-video art, otherwise the fraction occupied by each black bar.
    pub(crate) fn set_video_inset(&self, inset: Option<f32>) {
        if self.imp().video_inset.replace(inset) != inset {
            self.queue_allocate();
            self.queue_draw();
        }
    }

    pub(crate) fn video_inset(&self) -> Option<f32> {
        self.imp().video_inset.get()
    }

    pub(crate) fn set_video_blur(&self, alpha: Option<f32>) {
        if self.imp().video_blur.replace(alpha) != alpha {
            self.queue_draw();
        }
    }

    pub(crate) fn video_blur(&self) -> Option<f32> {
        self.imp().video_blur.get()
    }

    pub(crate) fn set_vertical_parallax(&self, offset: f32, overscan: i32) {
        let overscan = overscan.max(0);
        let offset = offset.clamp(0.0, overscan as f32);
        let imp = self.imp();
        if imp.vertical_overscan_px.replace(overscan) != overscan {
            self.queue_allocate();
        }
        if imp.vertical_offset_px.replace(offset) != offset {
            self.queue_draw();
        }
    }

    /// 设置竖向 `Cover` 裁剪焦点（`0.0` 顶对齐，`0.5` 默认居中，`1.0` 底对齐）。
    pub fn set_vertical_focal_point(&self, focal_y: f32) {
        let clamped = if focal_y.is_finite() {
            focal_y.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let prev = self.imp().vertical_focal_point.replace(clamped);
        if (prev - clamped).abs() > 1e-4 {
            self.queue_allocate();
            self.queue_draw();
        }
    }

    pub(crate) fn set_motion_focal_point(&self, focal_y: f32) {
        if self.imp().motion_focal_point.replace(focal_y) != focal_y {
            self.queue_allocate();
            self.queue_draw();
        }
    }

    pub fn vertical_focal_point(&self) -> f32 {
        if self.showing_motion() {
            self.imp().motion_focal_point.get()
        } else {
            self.imp().vertical_focal_point.get()
        }
    }

    /// 设置合并到同一 `GtkSnapshot` 绘制层的底部渐变遮罩底色（用于艺人页 Hero，彻底免疫分数缩放亚像素缝隙）。
    pub fn set_bottom_scrim_color(&self, color: Option<gdk::RGBA>) {
        let prev = self.imp().bottom_scrim_color.replace(color);
        if prev != color {
            if prev.is_some() != color.is_some() {
                self.queue_allocate();
            }
            self.queue_draw();
        }
    }

    pub fn bottom_scrim_color(&self) -> Option<gdk::RGBA> {
        self.imp().bottom_scrim_color.get()
    }

    /// 严格锁定正方固定边长（底栏缩略图与窄屏紧凑封面专用）。
    pub fn set_fixed_size(&self, px: i32) {
        self.set_fixed_dimensions(px, px);
    }

    /// 严格锁定自定义矩形固定尺寸（统一使用 `Cover` 填满裁切，消除黑边）。
    pub fn set_fixed_dimensions(&self, width_px: i32, height_px: i32) {
        let clamped_w = width_px.max(16);
        let clamped_h = height_px.max(16);
        let imp = self.imp();
        imp.fill_allocation.set(false);
        imp.aspect_ratio_wh.set(None);
        imp.max_height_px.set(None);
        imp.min_width_px.set(clamped_w);
        imp.target_width_px.set(clamped_w);
        imp.min_height_px.set(clamped_h);
        imp.target_height_px.set(clamped_h);
        if let Some(pic) = imp.picture.get() {
            pic.set_content_fit(gtk::ContentFit::Cover);
        }
        if let Some(img) = imp.fallback_image.get() {
            img.set_pixel_size((clamped_w.min(clamped_h) * 42 / 100).clamp(16, 72));
        }
        self.set_size_request(clamped_w, clamped_h);
        self.queue_resize();
    }

    /// 设定可随容器均匀伸展且保持指定宽高比（如 `1.5:1`）的弹性矩形尺寸（用于搜索页分类浏览网格）。
    pub fn set_responsive_dimensions(
        &self,
        min_w: i32,
        nat_w: i32,
        min_h: i32,
        nat_h: i32,
        aspect_ratio_wh: Option<f64>,
    ) {
        let mw = min_w.max(32);
        let nw = nat_w.max(mw);
        let mh = min_h.max(24);
        let nh = nat_h.max(mh);
        let imp = self.imp();
        imp.fill_allocation.set(true);
        imp.max_height_px.set(None);
        imp.aspect_ratio_wh
            .set(aspect_ratio_wh.filter(|r| r.is_finite() && *r > 0.1));
        imp.min_width_px.set(mw);
        imp.target_width_px.set(nw);
        imp.min_height_px.set(mh);
        imp.target_height_px.set(nh);
        if let Some(pic) = imp.picture.get() {
            pic.set_content_fit(gtk::ContentFit::Cover);
        }
        if let Some(img) = imp.fallback_image.get() {
            img.set_pixel_size((mh * 34 / 100).clamp(18, 56));
        }
        self.set_size_request(mw, mh);
        self.queue_resize();
    }

    /// Keep the full row width even when the image reaches its height limit.
    pub(crate) fn set_banner_dimensions(&self, aspect: f64, max_height: i32) {
        self.set_responsive_dimensions(160, 1200, 40, max_height, Some(aspect));
        self.imp().max_height_px.set(Some(max_height));
        self.set_halign(gtk::Align::Fill);
        self.set_hexpand(true);
        self.set_valign(gtk::Align::Start);
    }

    /// Set after sizing when a logo or text-bearing cover must remain uncropped.
    pub(crate) fn set_picture_fit(&self, fit: gtk::ContentFit) {
        if let Some(picture) = self.imp().picture.get() {
            picture.set_content_fit(fit);
        }
    }

    /// 设定弹性正方形尺寸区间（供全屏沉浸歌词页大封面使用）。
    pub fn set_responsive_size(&self, min_px: i32, target_px: i32) {
        let min = min_px.max(32);
        let nat = target_px.max(min);
        let imp = self.imp();
        imp.fill_allocation.set(false);
        imp.aspect_ratio_wh.set(None);
        imp.max_height_px.set(None);
        if let Some(pic) = imp.picture.get() {
            pic.set_content_fit(gtk::ContentFit::Cover);
        }
        imp.min_width_px.set(min);
        imp.target_width_px.set(nat);
        imp.min_height_px.set(min);
        imp.target_height_px.set(nat);
        if let Some(img) = imp.fallback_image.get() {
            img.set_pixel_size((nat * 30 / 100).clamp(24, 96));
        }
        self.set_size_request(min, min);
        self.queue_resize();
    }

    /// 开关封面切换时的淡入过渡（小缩略图关闭过渡以避免批量到图触发大量并发动画掉帧）。
    pub fn set_transition_enabled(&self, enabled: bool) {
        if let Some(stack) = self.imp().stack.get() {
            stack.set_transition_type(if enabled {
                gtk::StackTransitionType::Crossfade
            } else {
                gtk::StackTransitionType::None
            });
        }
    }

    /// The blur overlay must be transparent until its own poster is ready.
    pub(crate) fn hide_placeholder_icon(&self) {
        if let Some(icon) = self.imp().fallback_image.get() {
            icon.clear();
        }
    }

    pub(crate) fn on_allocate(&self, notify: impl Fn() + 'static) {
        let _ = self.imp().on_allocate.set(Box::new(notify));
    }

    /// 视频播放期间仍将迟到的静态封面装入独立的底图，退出时可直接恢复。
    pub fn set_texture(&self, texture: Option<&gdk::Texture>) {
        let imp = self.imp();
        if let (Some(pic), Some(stack)) = (imp.picture.get(), imp.stack.get()) {
            pic.set_paintable(texture);
            stack.set_visible_child_name(if texture.is_some() {
                "image"
            } else {
                "fallback"
            });
            if imp.vertical_overscan_px.get() > 0 || imp.vertical_focal_point.get() != 0.5 {
                self.queue_allocate();
            }
        }
    }

    fn showing_motion(&self) -> bool {
        self.imp()
            .motion
            .get()
            .is_some_and(|pic| pic.paintable().is_some())
    }

    pub(crate) fn set_motion(&self, paintable: Option<&gdk::Paintable>) {
        let imp = self.imp();
        let (Some(stack), Some(poster)) = (imp.stack.get(), imp.picture.get()) else {
            return;
        };
        if let Some(video) = paintable {
            // 共用卡片组件，仅三个播放位置按需创建视频层。后续帧只更新 Paintable。
            let picture = imp.motion.get_or_init(|| {
                let pic = gtk::Picture::builder()
                    .content_fit(gtk::ContentFit::Cover)
                    .can_shrink(true)
                    .hexpand(true)
                    .vexpand(true)
                    .can_target(false)
                    .build();
                pic.set_parent(self);
                pic
            });
            // 首帧才挂入视频。跨帧淡入期间保持海报的尺寸、焦点和不透明度不变。
            picture.set_content_fit(poster.content_fit());
            picture.set_opacity(0.0);
            picture.set_paintable(Some(video));
            picture.set_visible(true);
        } else if let Some(picture) = imp.motion.get()
            && let Some(video) = picture.paintable()
        {
            // Hero 视频早于海报时保留最后一帧，直到海报到达或艺人解绑。
            if poster.paintable().is_none() && self.bottom_scrim_color().is_some() {
                poster.set_paintable(Some(&video.current_image()));
            }
            let name = if poster.paintable().is_some() {
                "image"
            } else {
                "fallback"
            };
            stack.set_visible_child_full(name, gtk::StackTransitionType::None);
            picture.set_visible(false);
            picture.set_paintable(gdk::Paintable::NONE);
        }
        self.queue_allocate();
    }

    pub(crate) fn set_motion_opacity(&self, opacity: f64) {
        if let Some(video) = self.imp().motion.get() {
            video.set_opacity(opacity);
        }
    }

    pub fn picture(&self) -> Option<&gtk::Picture> {
        if self.showing_motion() {
            self.imp().motion.get()
        } else {
            self.imp().picture.get()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hero_video_covers_and_fades_over_an_independently_cropped_poster() {
        crate::run_gtk_test(|| {
            let window = gtk::Window::new();
            let frame = HesperArtworkFrame::new();
            frame.set_responsive_dimensions(32, 320, 24, 108, None);
            frame.set_halign(gtk::Align::Fill);
            frame.set_valign(gtk::Align::Fill);
            frame.set_transition_enabled(false);
            frame.set_vertical_focal_point(0.21);
            frame.set_vertical_parallax(0.0, 38);
            let poster = gdk::MemoryTexture::new(
                1,
                1,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned([0, 0, 0, 255]),
                4,
            );
            frame.set_texture(Some(poster.upcast_ref()));
            window.set_child(Some(&frame));
            window.present();
            let stack = frame.imp().stack.get().unwrap();
            let video = gdk::MemoryTexture::new(
                16,
                9,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(vec![255; 16 * 9 * 4]),
                64,
            );
            frame.set_motion(Some(video.upcast_ref()));
            let motion = frame.picture().unwrap();
            assert_eq!(frame.vertical_focal_point(), 0.5);
            assert_eq!(motion.content_fit(), gtk::ContentFit::Cover);
            assert_eq!(motion.opacity(), 0.0);
            assert_eq!(stack.visible_child_name().as_deref(), Some("image"));
            frame.allocate(320, 108, -1, None);
            assert_eq!(stack.height(), 320);
            assert_eq!(motion.height(), 180);
            // A 16:9 video must fill both narrower and wider viewports, even during the fade.
            for (width, height) in [(320, 108), (160, 240)] {
                frame.allocate(width, height, -1, None);
                for opacity in [0.0, 0.5, 1.0] {
                    frame.set_motion_opacity(opacity);
                    let snapshot = gtk::Snapshot::new();
                    window.snapshot_child(&frame, &snapshot);
                    let mut surface =
                        gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, width, height)
                            .unwrap();
                    let cr = gtk::cairo::Context::new(&surface).unwrap();
                    snapshot.to_node().unwrap().draw(&cr);
                    drop(cr);
                    let stride = surface.stride() as usize;
                    let data = surface.data().unwrap();
                    for y in [4, height - 5] {
                        for x in [4, width - 5] {
                            let i = y as usize * stride + x as usize * 4;
                            let pixel = u32::from_ne_bytes(data[i..i + 4].try_into().unwrap());
                            assert_eq!(pixel >> 24, 255, "poster must stay opaque");
                            let expected = (opacity * 255.0).round() as u8;
                            assert!(
                                (pixel as u8).abs_diff(expected) <= 3,
                                "unexpected edge at {x},{y} opacity={opacity}: {pixel:08x}"
                            );
                        }
                    }
                }
            }
            frame.set_motion(None);
            assert_eq!(frame.vertical_focal_point(), 0.21);
            assert_eq!(frame.picture().unwrap().paintable(), Some(poster.upcast()));
            window.close();
        });
    }

    #[test]
    fn artist_hero_focal_point_keeps_portrait_head_in_frame() {
        // 1:1 艺人肖像（720x720）渲染在 1000x420 Hero 容器内，overscan = 64
        let (alloc_h, rest_y) =
            compute_vertical_cover_layout(1000, 420, 64, 0.0, 0.21, Some((720, 720)));
        assert_eq!(alloc_h, 1000);
        // 静止态顶部裁切 = (1000 - 420) * 0.21 = 121.8px（远小于居中 290px，确保人像头部完整露出）
        assert!((rest_y + 121.8).abs() < 0.1, "got rest_y={rest_y}");
        let (_, scrolled_y) =
            compute_vertical_cover_layout(1000, 420, 64, 64.0, 0.21, Some((720, 720)));
        assert!(
            scrolled_y <= 0.0 && scrolled_y > rest_y,
            "parallax scroll must move smoothly upward without exposing top edge: {scrolled_y}"
        );
        assert!(
            scrolled_y >= -((alloc_h - 420) as f32),
            "must never expose bottom edge"
        );
    }

    #[test]
    fn moderate_wide_hero_respects_focal_point_without_bottom_bias() {
        // 2:1 艺人 Hero（1440x720）渲染在 1000x420 容器内：alloc_h = 500, max_top = 80
        let (alloc_h, rest_y) =
            compute_vertical_cover_layout(1000, 420, 64, 0.0, 0.21, Some((1440, 720)));
        assert_eq!(alloc_h, 500);
        // 80 * 0.21 = 16.8px，不因 overscan=64 被迫推到底部
        assert!((rest_y + 16.8).abs() < 0.1, "got rest_y={rest_y}");
        let (_, scrolled_y) =
            compute_vertical_cover_layout(1000, 420, 64, 64.0, 0.21, Some((1440, 720)));
        assert!(
            scrolled_y.abs() < 0.1,
            "full scroll should land at y=0, got {scrolled_y}"
        );
    }

    #[test]
    fn center_focal_includes_parallax_in_the_resting_crop() {
        for (width, height) in [(1000, 420), (480, 600)] {
            let layout = |offset| {
                compute_vertical_cover_layout(width, height, 38, offset, 0.5, Some((16, 9)))
            };
            let (alloc_h, rest_y) = layout(0.0);
            assert_eq!(rest_y, -((alloc_h - height) as f32) / 2.0);
            let (_, end_y) = layout(38.0);
            assert!(rest_y < end_y && end_y <= 0.0);
        }
    }

    #[test]
    fn bottom_scrim_paints_linear_gradient_in_same_snapshot_pass() {
        crate::run_gtk_test(|| {
            let win = gtk::Window::new();
            let frame = HesperArtworkFrame::new();
            frame.set_responsive_dimensions(100, 600, 100, 320, None);
            let scrim = gdk::RGBA::new(0.08, 0.11, 0.18, 1.0);
            frame.set_bottom_scrim_color(Some(scrim));
            assert_eq!(frame.bottom_scrim_color(), Some(scrim));
            win.set_child(Some(&frame));
            win.set_default_size(600, 320);
            win.present();
            let ctx = glib::MainContext::default();
            for _ in 0..10 {
                ctx.iteration(false);
            }
            frame.allocate(600, 320, -1, None);
            let paintable = gtk::WidgetPaintable::new(Some(&frame));
            let snap = gtk::Snapshot::new();
            paintable.snapshot(&snap, 600.0, 320.0);
            fn find_gradient_bounds(node: &gtk::gsk::RenderNode) -> Option<gtk::graphene::Rect> {
                if let Some(grad) = node.downcast_ref::<gtk::gsk::LinearGradientNode>() {
                    return Some(grad.bounds());
                }
                if let Some(cn) = node.downcast_ref::<gtk::gsk::ContainerNode>() {
                    for i in 0..cn.n_children() {
                        if let Some(b) = find_gradient_bounds(&cn.child(i)) {
                            return Some(b);
                        }
                    }
                } else if let Some(tn) = node.downcast_ref::<gtk::gsk::TransformNode>() {
                    return find_gradient_bounds(&tn.child());
                } else if let Some(cl) = node.downcast_ref::<gtk::gsk::ClipNode>() {
                    return find_gradient_bounds(&cl.child());
                } else if let Some(rc) = node.downcast_ref::<gtk::gsk::RoundedClipNode>() {
                    return find_gradient_bounds(&rc.child());
                } else if let Some(dbg) = node.downcast_ref::<gtk::gsk::DebugNode>() {
                    return find_gradient_bounds(&dbg.child());
                } else if let Some(mask) = node.downcast_ref::<gtk::gsk::MaskNode>() {
                    return find_gradient_bounds(&mask.mask())
                        .or_else(|| find_gradient_bounds(&mask.source()));
                }
                None
            }
            let root = snap.to_node().expect("artwork snapshot root");
            let grad_bounds =
                find_gradient_bounds(&root).expect("linear gradient node in same snapshot");
            assert!(
                (grad_bounds.x() + 1.0).abs() <= 0.1
                    && (grad_bounds.y() + 1.0).abs() <= 0.1
                    && (grad_bounds.width() - 602.0).abs() <= 0.5
                    && (grad_bounds.height() - 322.0).abs() <= 0.5,
                "in-pass gradient must bleed 1px beyond artwork rect (-1,-1,602x322), got {grad_bounds:?}"
            );
            win.close();
        });
    }
}
