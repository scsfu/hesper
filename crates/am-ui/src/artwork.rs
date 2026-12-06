//! 严格锁定正方形测量尺寸与圆角裁剪的专辑封面控件 (`$HesperArtworkFrame`)。
//!
//! 根治 `600×600` 高清 `gdk::Texture` 注入 `GtkPicture` 时因自然尺寸传递撑爆底栏的问题：
//! 通过自管 `measure()` 强制上报 `[min_size_px, target_size_px]`，底栏锁定 `52×52`，
//! 同时允许全屏沉浸歌词页传入同一张原始 `600×600` 高清纹理并以响应式大尺寸展示。

use std::cell::{Cell, OnceCell};

use gtk4 as gtk;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, prelude::*};

mod imp {
    use super::*;

    pub struct HesperArtworkFrame {
        pub stack: OnceCell<gtk::Stack>,
        pub fallback_image: OnceCell<gtk::Image>,
        pub picture: OnceCell<gtk::Picture>,
        pub min_width_px: Cell<i32>,
        pub target_width_px: Cell<i32>,
        pub min_height_px: Cell<i32>,
        pub target_height_px: Cell<i32>,
        pub fill_allocation: Cell<bool>,
        pub aspect_ratio_wh: Cell<Option<f64>>,
        pub vertical_offset_px: Cell<f32>,
        pub vertical_overscan_px: Cell<i32>,
    }

    impl Default for HesperArtworkFrame {
        fn default() -> Self {
            Self {
                stack: OnceCell::new(),
                fallback_image: OnceCell::new(),
                picture: OnceCell::new(),
                min_width_px: Cell::new(52),
                target_width_px: Cell::new(52),
                min_height_px: Cell::new(52),
                target_height_px: Cell::new(52),
                fill_allocation: Cell::new(false),
                aspect_ratio_wh: Cell::new(None),
                vertical_offset_px: Cell::new(0.0),
                vertical_overscan_px: Cell::new(0),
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
                        let max_h = f64::from(self.target_height_px.get().max(360));
                        let h = ((for_size as f64) / ratio).round().clamp(min_h, max_h) as i32;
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
            if let Some(stack) = self.stack.get() {
                if self.fill_allocation.get() {
                    let overscan = self.vertical_overscan_px.get().min(height - 1);
                    stack.allocate(width, height.saturating_add(overscan), baseline, None);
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
                stack.size_allocate(&gtk::Allocation::new(x, y, alloc_w, alloc_h), baseline);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let overscan = self
                .vertical_overscan_px
                .get()
                .min((widget.height() - 1).max(0)) as f32;
            if overscan == 0.0 {
                self.parent_snapshot(snapshot);
                return;
            }
            if let Some(stack) = self.stack.get() {
                // Move the artwork within its existing clip without reallocating
                // the child when the scroll adjustment changes.
                let offset = self.vertical_offset_px.get().min(overscan) - overscan;
                snapshot.save();
                snapshot.translate(&gtk::graphene::Point::new(0.0, offset));
                widget.snapshot_child(stack, snapshot);
                snapshot.restore();
            }
        }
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

    /// 严格锁定正方固定边长（底栏缩略图与窄屏紧凑封面专用）。
    pub fn set_fixed_size(&self, px: i32) {
        self.set_fixed_dimensions(px, px);
    }

    /// 严格锁定自定义矩形固定尺寸（`1:1` 方卡使用 `Contain` 零裁切，竖版/宽版使用 `Cover`）。
    pub fn set_fixed_dimensions(&self, width_px: i32, height_px: i32) {
        let clamped_w = width_px.max(16);
        let clamped_h = height_px.max(16);
        let imp = self.imp();
        imp.fill_allocation.set(false);
        imp.aspect_ratio_wh.set(None);
        imp.min_width_px.set(clamped_w);
        imp.target_width_px.set(clamped_w);
        imp.min_height_px.set(clamped_h);
        imp.target_height_px.set(clamped_h);
        if let Some(pic) = imp.picture.get() {
            pic.set_content_fit(if clamped_w == clamped_h {
                gtk::ContentFit::Contain
            } else {
                gtk::ContentFit::Cover
            });
        }
        if let Some(img) = imp.fallback_image.get() {
            img.set_pixel_size((clamped_w.min(clamped_h) * 42 / 100).clamp(16, 72));
        }
        self.set_size_request(clamped_w, clamped_h);
        self.queue_resize();
    }

    /// 设定可随容器均匀伸展且保持指定宽高比（如 `1.75:1`）的弹性矩形尺寸（用于 Search 空态 5 列类别浏览彩色网格）。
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

    /// 设定弹性正方形尺寸区间（供全屏沉浸歌词页大封面使用）。
    pub fn set_responsive_size(&self, min_px: i32, target_px: i32) {
        let min = min_px.max(32);
        let nat = target_px.max(min);
        let imp = self.imp();
        imp.fill_allocation.set(false);
        imp.aspect_ratio_wh.set(None);
        if let Some(pic) = imp.picture.get() {
            pic.set_content_fit(gtk::ContentFit::Contain);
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

    /// 注入高分辨率或缩略封面纹理（传入 `None` 回落至占位图标）。
    pub fn set_texture(&self, texture: Option<&gdk::Texture>) {
        let imp = self.imp();
        if let (Some(pic), Some(stack)) = (imp.picture.get(), imp.stack.get()) {
            if let Some(tex) = texture {
                pic.set_paintable(Some(tex));
                stack.set_visible_child_name("image");
            } else {
                pic.set_paintable(gdk::Paintable::NONE);
                stack.set_visible_child_name("fallback");
            }
        }
    }

    pub fn picture(&self) -> Option<&gtk::Picture> {
        self.imp().picture.get()
    }
}
