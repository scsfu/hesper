//! 全屏沉浸歌词页底层共享的 Mesh / Isolation 流体背景控件。
//!
//! - 仅在 `mapped` 且处于播放或色板缓动阶段时挂载 `GdkFrameClock` Tick 回调；
//! - 切出工作区或隐藏时自动卸载 Tick 并重置时间戳，恢复时严密钳位 `dt <= 33ms`。

use std::cell::{Cell, RefCell};

use am_core::DynamicPalette;
use gtk4 as gtk;
use gtk4::gdk;
use gtk4::graphene;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gio, glib};

use crate::fluid::FluidBackground;
use crate::metrics::MAX_FRAME_DT_SECS;

mod imp {
    use super::*;

    pub struct FluidBackgroundView {
        pub(super) blend_target: glib::WeakRef<gtk::Widget>,
        power_handler: Cell<Option<glib::SignalHandlerId>>,
        pub(super) power_profile: gio::PowerProfileMonitor,
        pub(super) fluid_bg: RefCell<FluidBackground>,
        pub(super) is_playing: Cell<bool>,
        pub(super) tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) last_frame_time_us: Cell<Option<i64>>,
    }

    impl Default for FluidBackgroundView {
        fn default() -> Self {
            Self {
                blend_target: glib::WeakRef::new(),
                power_handler: Cell::default(),
                power_profile: gio::PowerProfileMonitor::get_default(),
                fluid_bg: RefCell::new(FluidBackground::default()),
                is_playing: Cell::new(false),
                tick_id: RefCell::new(None),
                last_frame_time_us: Cell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FluidBackgroundView {
        const NAME: &'static str = "HesperFluidBackgroundView";
        type Type = super::FluidBackgroundView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for FluidBackgroundView {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_overflow(gtk::Overflow::Hidden);
            obj.set_can_target(false);
            obj.sync_power_profile();
            let weak = obj.downgrade();
            let handler = self
                .power_profile
                .connect_power_saver_enabled_notify(move |_| {
                    if let Some(obj) = weak.upgrade() {
                        obj.sync_power_profile();
                    }
                });
            self.power_handler.set(Some(handler));
        }

        fn dispose(&self) {
            if let Some(id) = self.power_handler.take() {
                self.power_profile.disconnect(id);
            }
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
        }
    }

    impl WidgetImpl for FluidBackgroundView {
        fn map(&self) {
            self.parent_map();
            self.last_frame_time_us.set(None);
            self.obj().sync_tick_state();
        }

        fn unmap(&self) {
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
            self.last_frame_time_us.set(None);
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let mut fluid = self.fluid_bg.borrow_mut();
            let tex = fluid.ensure_texture();
            let bounds = graphene::Rect::new(0.0, 0.0, w, h);
            snapshot.append_texture(tex, &bounds);
        }
    }
}

glib::wrapper! {
    /// 全屏歌词页底层 流体渐变背景控件（严禁使用 `GskGLShader` 或热路径 CSS 查询）。
    pub struct FluidBackgroundView(ObjectSubclass<imp::FluidBackgroundView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for FluidBackgroundView {
    fn default() -> Self {
        Self::new()
    }
}

impl FluidBackgroundView {
    #[must_use]
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub(crate) fn set_blend_target(&self, target: &gtk::Widget) {
        self.imp().blend_target.set(Some(target));
    }

    fn redraw_background(&self) {
        self.queue_draw();
        // Paused lyrics can retain a blend node without a running frame callback.
        if !self.imp().is_playing.get()
            && let Some(target) = self.imp().blend_target.upgrade()
        {
            target.queue_draw();
        }
    }

    fn sync_power_profile(&self) {
        let imp = self.imp();
        imp.fluid_bg
            .borrow_mut()
            .set_low_power(imp.power_profile.is_power_saver_enabled());
        self.redraw_background();
    }

    pub fn set_mesh(&self, mesh: Option<crate::CoverMesh>) {
        self.imp().fluid_bg.borrow_mut().set_mesh(mesh);
        self.sync_tick_state();
        self.redraw_background();
    }

    /// 推送封面提取或主题切换生成的 [`DynamicPalette`]。
    pub fn set_palette(&self, palette: &DynamicPalette) {
        self.imp().fluid_bg.borrow_mut().set_palette(palette);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 更新播放状态以驱动或暂停流体相位漂移。
    pub fn set_playing(&self, playing: bool) {
        self.imp().is_playing.set(playing);
        self.sync_tick_state();
        self.queue_draw();
    }

    /// 零拷贝克隆当前 `GdkMemoryTexture` 引用（供内层 `LyricsView` 在 Vulkan `Screen`/`Multiply` 混合通道对齐叠加）。
    #[must_use]
    pub fn ensure_texture_clone(&self) -> gdk::MemoryTexture {
        self.imp().fluid_bg.borrow_mut().ensure_texture().clone()
    }

    /// 返回当前纹理递增代号，用于同步 `LyricsView` 重绘。
    #[must_use]
    pub fn texture_generation(&self) -> u64 {
        self.imp().fluid_bg.borrow().generation()
    }

    /// 色板四停靠点是否已完成向目标曲目颜色的 1000ms OkLab 收敛。
    #[must_use]
    pub fn is_palette_settled(&self) -> bool {
        self.imp().fluid_bg.borrow().is_palette_settled()
    }

    fn sync_tick_state(&self) {
        let imp = self.imp();
        let palette_animating = !imp.fluid_bg.borrow().is_palette_settled();
        let needs_tick = self.is_mapped() && (imp.is_playing.get() || palette_animating);

        if needs_tick && imp.tick_id.borrow().is_none() {
            imp.last_frame_time_us.set(None);
            let tick_id =
                self.add_tick_callback(|widget, frame_clock| widget.on_frame_tick(frame_clock));
            *imp.tick_id.borrow_mut() = Some(tick_id);
        } else if !needs_tick && let Some(id) = imp.tick_id.borrow_mut().take() {
            id.remove();
            imp.last_frame_time_us.set(None);
        }
    }

    fn on_frame_tick(&self, frame_clock: &gdk::FrameClock) -> glib::ControlFlow {
        if !self.is_mapped() {
            *self.imp().tick_id.borrow_mut() = None;
            self.imp().last_frame_time_us.set(None);
            return glib::ControlFlow::Break;
        }

        let imp = self.imp();
        let frame_time_us = frame_clock.frame_time();
        let raw_dt = match imp.last_frame_time_us.replace(Some(frame_time_us)) {
            Some(prev) => ((frame_time_us - prev).max(0) as f64) / 1_000_000.0,
            None => 1.0 / 240.0,
        };
        let dt_secs = raw_dt.clamp(0.0, MAX_FRAME_DT_SECS);

        let updated = imp
            .fluid_bg
            .borrow_mut()
            .step(dt_secs, frame_time_us, imp.is_playing.get());
        let settled = imp.fluid_bg.borrow().is_palette_settled();

        if updated {
            self.redraw_background();
        }

        if imp.is_playing.get() || !settled {
            glib::ControlFlow::Continue
        } else {
            *imp.tick_id.borrow_mut() = None;
            imp.last_frame_time_us.set(None);
            glib::ControlFlow::Break
        }
    }
}
