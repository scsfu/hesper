//! 全屏沉浸歌词页底层共享的 Mesh (`GtkGLArea`) / Isolation 流体背景控件。
//!
//! Mesh 在支持 OpenGL 3.3 Core / GLES 3.0 的环境下走原生 `gtk4::GLArea` + `glow`
//! （经由 GTK4 链接的 `libepoxy` 加载），运行 AMLL 原始 `mesh.vert.glsl` / `mesh.frag.glsl`
//! 与未松弛 `BHPMesh`（零 `GskGLShader`、零 CPU 像素回读）。无 GL 上下文（如 headless CI）
//! 或 `Isolation` 模式下自动平滑回退到软件纹理路径。

use std::cell::{Cell, RefCell};

use am_core::{DynamicPalette, FluidEngine};
use gtk4 as gtk;
use gtk4::gdk;
use gtk4::glib;
use gtk4::graphene;
use gtk4::gsk;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::fluid::FluidBackground;
use crate::fluid_gl::{self, MeshGlRenderer};

/// 在公共父容器的 `snapshot()` 中将 `fluid_bg` 与前景歌词以 GSK `plus-lighter` 混合合成（零 CPU 读回）。
///
/// 当 `fluid_bg` 处于 GPU `GtkGLArea` 模式时，`parent.snapshot_child(fluid_bg, &bg_snap)`
/// 直接输出 GPU `GdkGLTexture` 节点，全程零 CPU 回读。
pub fn composite_lyrics<P, F>(
    snapshot: &gtk::Snapshot,
    bounds: &graphene::Rect,
    parent: &P,
    fluid_bg: &FluidBackgroundView,
    plus_lighter: bool,
    draw_foreground: F,
) where
    P: IsA<gtk::Widget>,
    F: FnOnce(&gtk::Snapshot),
{
    let bg_snap = gtk::Snapshot::new();
    parent.snapshot_child(fluid_bg, &bg_snap);
    let bg_node = bg_snap.to_node();
    composite_lyrics_node(
        snapshot,
        bounds,
        bg_node.as_ref(),
        plus_lighter,
        draw_foreground,
    );
}

/// 复用已捕获的背景 [`gsk::RenderNode`]，在 `bounds` 内以 GSK `plus-lighter` 混合叠加前景歌词。
pub fn composite_lyrics_node<F>(
    snapshot: &gtk::Snapshot,
    bounds: &graphene::Rect,
    bg_node: Option<&gsk::RenderNode>,
    plus_lighter: bool,
    draw_foreground: F,
) where
    F: FnOnce(&gtk::Snapshot),
{
    if let Some(node) = bg_node {
        snapshot.append_node(node);
    }
    if plus_lighter && let Some(node) = bg_node {
        composite_additive(snapshot, bounds, |s| s.append_node(node), draw_foreground);
    } else {
        draw_foreground(snapshot);
    }
}

// GTK 4.16 lacks an additive BlendMode. With the foreground over black,
// both inputs are opaque and a 50% cross-fade averages B and alpha * F.
// Doubling RGB yields min(1, B + alpha * F) without any CPU readback.
pub(crate) fn composite_additive(
    snapshot: &gtk::Snapshot,
    bounds: &graphene::Rect,
    background: impl FnOnce(&gtk::Snapshot),
    foreground: impl FnOnce(&gtk::Snapshot),
) {
    // Apply fractional pixel coverage only after doubling RGB. An outer
    // clip can propagate into both inputs on Cairo. Give the black matte
    // a sampling gutter so even the last GL texel is fully opaque.
    snapshot.push_mask(gsk::MaskMode::Alpha);
    snapshot.append_color(&gdk::RGBA::WHITE, bounds);
    snapshot.pop();
    snapshot.push_color_matrix(
        &graphene::Matrix::new_scale(2.0, 2.0, 2.0),
        &graphene::Vec4::zero(),
    );
    snapshot.push_cross_fade(0.5);
    background(snapshot);
    snapshot.pop();
    snapshot.append_color(&gdk::RGBA::BLACK, &bounds.inset_r(-1.0, -1.0));
    foreground(snapshot);
    snapshot.pop();
    snapshot.pop();
    snapshot.pop();
}

mod imp {
    use super::*;

    pub struct FluidBackgroundView {
        pub(super) blend_target: glib::WeakRef<crate::LyricsView>,
        pub(super) fluid_bg: RefCell<FluidBackground>,
        pub(super) gl_area: RefCell<Option<gtk::GLArea>>,
        pub(super) gl_renderer: RefCell<Option<MeshGlRenderer>>,
        pub(super) gl_available: Cell<bool>,
        pub(super) warmup_queued: Cell<bool>,
        pub(super) gl_not_before_us: Cell<Option<i64>>,
        pub(super) viewport: Cell<(i32, i32)>,
        pub(super) gl_pending_clear_fade: Cell<bool>,
        pub(super) gl_force_snap_mesh: Cell<bool>,
        pub(super) is_playing: Cell<bool>,
        pub(super) tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) last_frame_time_us: Cell<Option<i64>>,
        #[cfg(test)]
        pub(super) texture_clone_count: Cell<usize>,
    }

    impl Default for FluidBackgroundView {
        fn default() -> Self {
            Self {
                blend_target: glib::WeakRef::new(),
                fluid_bg: RefCell::new(FluidBackground::default()),
                gl_area: RefCell::new(None),
                gl_renderer: RefCell::new(None),
                gl_available: Cell::new(true),
                warmup_queued: Cell::default(),
                gl_not_before_us: Cell::default(),
                viewport: Cell::default(),
                gl_pending_clear_fade: Cell::new(false),
                gl_force_snap_mesh: Cell::new(false),
                is_playing: Cell::new(false),
                tick_id: RefCell::new(None),
                last_frame_time_us: Cell::new(None),
                #[cfg(test)]
                texture_clone_count: Cell::new(0),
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

            let gl_area = gtk::GLArea::new();
            gl_area.set_auto_render(false);
            gl_area.set_has_depth_buffer(false);
            gl_area.set_has_stencil_buffer(false);
            gl_area.set_allowed_apis(gdk::GLAPI::GL | gdk::GLAPI::GLES);
            gl_area.set_required_version(3, 0);
            gl_area.set_can_target(false);
            gl_area.set_hexpand(true);
            gl_area.set_vexpand(true);
            gl_area.set_visible(false);
            gl_area.set_parent(&*obj);

            let weak_realize = obj.downgrade();
            gl_area.connect_realize(move |area| {
                if let Some(view) = weak_realize.upgrade() {
                    view.on_gl_realize(area);
                }
            });
            let weak_unrealize = obj.downgrade();
            gl_area.connect_unrealize(move |area| {
                if let Some(view) = weak_unrealize.upgrade() {
                    view.on_gl_unrealize(area);
                }
            });
            // GTK supplies physical framebuffer dimensions, including
            // fractional surface scaling. Never multiply by scale_factor again.
            let weak_resize = obj.downgrade();
            gl_area.connect_resize(move |_, width, height| {
                if let Some(view) = weak_resize.upgrade() {
                    view.imp().viewport.set((width, height));
                    tracing::debug!(width, height, "Fluid mesh viewport");
                }
            });
            let weak_render = obj.downgrade();
            gl_area.connect_render(move |area, _ctx| {
                if let Some(view) = weak_render.upgrade() {
                    view.on_gl_render(area)
                } else {
                    glib::Propagation::Stop
                }
            });

            *self.gl_area.borrow_mut() = Some(gl_area);
        }

        fn dispose(&self) {
            self.gl_not_before_us.set(None);
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
            if let Some(area) = self.gl_area.borrow_mut().take() {
                area.unparent();
            }
        }
    }

    impl WidgetImpl for FluidBackgroundView {
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if let Some(area) = self.gl_area.borrow().as_ref()
                && area.is_visible()
            {
                // Shrink the actual GLArea attachment (and crossfade FBO),
                // then let GSK sample it at the original page size.
                let scale = self.fluid_bg.borrow().render_scale().factor();
                let scaled = |n: i32| ((n as f32 * scale).round() as i32).max(1);
                area.allocate(scaled(width), scaled(height), -1, None);
            }
        }

        fn map(&self) {
            self.parent_map();
            self.last_frame_time_us.set(None);
            let obj = self.obj();
            obj.sync_gl_visibility();
            // GLArea caches the last texture with auto-render disabled. Publish
            // any changes received offscreen even if playback is now paused.
            obj.redraw_background();
            obj.sync_tick_state();
        }

        fn unmap(&self) {
            self.gl_not_before_us.set(None);
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
            self.last_frame_time_us.set(None);
            self.parent_unmap();
            if let Some(area) = self.gl_area.borrow().as_ref() {
                area.set_visible(false);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let bounds = graphene::Rect::new(0.0, 0.0, w, h);
            if widget.should_use_gl_mesh()
                && let Some(area) = self.gl_area.borrow().as_ref()
            {
                if area.is_mapped()
                    && area.error().is_none()
                    && area.width() > 0
                    && area.height() > 0
                {
                    snapshot.save();
                    snapshot.scale(w / area.width() as f32, h / area.height() as f32);
                    widget.snapshot_child(area, snapshot);
                    snapshot.restore();
                    return;
                }
                // The artwork worker already blurred the cover. Reuse it while
                // waiting instead of rasterizing a full CPU mesh in snapshot.
                if let Some(mesh) = self.fluid_bg.borrow().active_mesh() {
                    let side = crate::mesh::SIDE;
                    let preview = gdk::MemoryTexture::new(
                        side as i32,
                        side as i32,
                        gdk::MemoryFormat::R8g8b8a8,
                        &glib::Bytes::from(mesh.prepared_rgba8().as_slice()),
                        side * 4,
                    );
                    snapshot.append_texture(&preview, &bounds);
                    return;
                }
            }
            let mut fluid = self.fluid_bg.borrow_mut();
            let tex = fluid.ensure_texture();
            snapshot.append_texture(tex, &bounds);
        }
    }
}

glib::wrapper! {
    /// 全屏歌词页底层流体渐变背景控件（Mesh 原生 `GtkGLArea`，严禁 `GskGLShader` 或热路径 CSS 查询）。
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

    pub(crate) fn set_blend_target(&self, target: &crate::LyricsView) {
        self.imp().blend_target.set(Some(target));
    }

    /// 当前是否正在使用原生 `GtkGLArea` GPU 路径渲染 AMLL Mesh。
    #[must_use]
    pub fn is_using_gl_mesh(&self) -> bool {
        self.should_use_gl_mesh()
            && self.imp().gl_renderer.borrow().is_some()
            && self
                .imp()
                .gl_area
                .borrow()
                .as_ref()
                .is_some_and(WidgetExt::is_mapped)
    }

    /// 供 headless 回退与单元测试观察当前 `GtkGLArea` 是否仍可用。
    #[must_use]
    pub fn is_gl_available(&self) -> bool {
        self.imp().gl_available.get()
    }

    fn should_use_gl_mesh(&self) -> bool {
        let imp = self.imp();
        if !imp.gl_available.get() || imp.gl_area.borrow().is_none() {
            return false;
        }
        let fluid = imp.fluid_bg.borrow();
        fluid.engine() == FluidEngine::Mesh && fluid.active_mesh().is_some()
    }

    // The first artwork normally arrives while the library is visible.
    // Realize only the hidden area during idle, so loading GL entry points
    // and linking both programs stay out of the lyrics transition.
    fn schedule_gl_warmup(&self) {
        let imp = self.imp();
        if self.is_mapped()
            || !self.should_use_gl_mesh()
            || imp.gl_renderer.borrow().is_some()
            || imp.warmup_queued.replace(true)
        {
            return;
        }
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            let Some(view) = weak.upgrade() else { return };
            view.imp().warmup_queued.set(false);
            if view.is_mapped()
                || !view.should_use_gl_mesh()
                || !view.root().is_some_and(|root| root.is_mapped())
                || view
                    .ancestor(gtk::Stack::static_type())
                    .and_downcast::<gtk::Stack>()
                    .is_some_and(|stack| stack.is_transition_running())
            {
                return;
            }
            let Some(area) = view.imp().gl_area.borrow().clone() else {
                return;
            };
            if !area.is_realized() {
                let previous = gdk::GLContext::current();
                area.realize();
                if let Some(ctx) = previous {
                    ctx.make_current();
                } else {
                    gdk::GLContext::clear_current();
                }
            }
        });
    }

    fn sync_gl_visibility(&self) {
        let imp = self.imp();
        let Some(area) = imp.gl_area.borrow().clone() else {
            return;
        };
        if !self.is_mapped() || !self.should_use_gl_mesh() {
            imp.gl_not_before_us.set(None);
            area.set_visible(false);
        } else if area.is_realized()
            && (area.is_mapped() || self.ancestor(gtk::Stack::static_type()).is_none())
        {
            area.set_visible(true);
            if area.error().is_some() {
                self.disable_gl_fallback("GLArea reported error");
            }
        } else if imp.gl_not_before_us.get().is_none() {
            // Even a warm mesh competes with the stack animation. Mapping
            // happens before GtkStack sets transition-running, so recheck
            // from the frame clock, including after a reversal.
            imp.gl_not_before_us
                .set(Some(glib::monotonic_time() + 300_000));
        }
    }

    fn try_activate_gl(&self, frame_time_us: i64) {
        let imp = self.imp();
        let Some(deadline) = imp.gl_not_before_us.get() else {
            return;
        };
        if frame_time_us < deadline {
            return;
        }
        if let Some(stack) = self
            .ancestor(gtk::Stack::static_type())
            .and_downcast::<gtk::Stack>()
            && (stack.is_transition_running()
                || !stack
                    .visible_child()
                    .is_some_and(|page| page == *self || self.is_ancestor(&page)))
        {
            return;
        }
        imp.gl_not_before_us.set(None);
        if self.should_use_gl_mesh()
            && let Some(area) = imp.gl_area.borrow().clone()
        {
            area.set_visible(true);
            self.queue_resize();
            self.redraw_background();
        }
    }

    fn disable_gl_fallback(&self, reason: &str) {
        let imp = self.imp();
        if !imp.gl_available.replace(false) {
            return;
        }
        tracing::warn!(
            reason,
            "FluidBackgroundView falling back to CPU Mesh renderer"
        );
        // Failure may occur inside GLArea::render while GTK is building the
        // current snapshot. Invalidate once it is cached, even when paused.
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(view) = weak.upgrade() {
                view.sync_gl_visibility();
                view.redraw_background();
            }
        });
    }

    fn on_gl_realize(&self, area: &gtk::GLArea) {
        area.make_current();
        if let Some(err) = area.error() {
            self.disable_gl_fallback(&format!("GL context realize failed: {err}"));
            return;
        }
        let Some(ctx) = area.context() else {
            self.disable_gl_fallback("GLArea has no GdkGLContext");
            return;
        };
        if let Some(renderer) = self.native().and_then(|native| native.renderer()) {
            tracing::info!(gsk = renderer.type_().name(), "Fluid mesh compositor");
        }
        let is_gles = ctx.api().contains(gdk::GLAPI::GLES) && !ctx.api().contains(gdk::GLAPI::GL);
        let (major, minor) = ctx.version();
        let profile = match fluid_gl::select_shader_profile(is_gles, major, minor) {
            Ok(p) => p,
            Err(err) => {
                self.disable_gl_fallback(&err);
                return;
            }
        };
        let gl = match unsafe { fluid_gl::load_gl_context() } {
            Ok(gl) => gl,
            Err(err) => {
                self.disable_gl_fallback(&err);
                return;
            }
        };
        match unsafe { MeshGlRenderer::new(gl, profile) } {
            Ok(renderer) => {
                *self.imp().gl_renderer.borrow_mut() = Some(renderer);
            }
            Err(err) => {
                self.disable_gl_fallback(&err);
            }
        }
    }

    fn on_gl_unrealize(&self, area: &gtk::GLArea) {
        if let Some(mut renderer) = self.imp().gl_renderer.borrow_mut().take() {
            area.make_current();
            if area.error().is_none() {
                unsafe { renderer.dispose() };
            }
        }
    }

    fn on_gl_render(&self, area: &gtk::GLArea) -> glib::Propagation {
        if !area.is_mapped() || !self.should_use_gl_mesh() {
            return glib::Propagation::Stop;
        }
        if let Some(err) = area.error() {
            self.disable_gl_fallback(&format!("GLArea error during render: {err}"));
            return glib::Propagation::Stop;
        }
        let imp = self.imp();
        let mut renderer_opt = imp.gl_renderer.borrow_mut();
        let Some(renderer) = renderer_opt.as_mut() else {
            return glib::Propagation::Stop;
        };

        let (frame_time_ms, fade_weight, clear_fade, snap_mesh) = {
            let fluid = imp.fluid_bg.borrow();
            let Some(mesh) = fluid.active_mesh() else {
                return glib::Propagation::Stop;
            };
            let snap = imp.gl_force_snap_mesh.replace(false);
            let fade = if snap { None } else { fluid.mesh_fade_weight() };
            if let Err(err) = unsafe { renderer.sync_mesh(mesh, fade.is_some() && !snap) } {
                drop(renderer_opt);
                self.disable_gl_fallback(&err);
                return glib::Propagation::Stop;
            }
            let clear = imp.gl_pending_clear_fade.replace(false) || fade.is_none();
            (fluid.mesh_time_ms(), fade, clear, snap)
        };
        if clear_fade || snap_mesh {
            unsafe { renderer.clear_previous() };
        }

        let (width, height) = imp.viewport.get();
        if let Err(err) = unsafe { renderer.render(width, height, frame_time_ms, fade_weight) } {
            drop(renderer_opt);
            self.disable_gl_fallback(&err);
        }
        glib::Propagation::Stop
    }

    fn redraw_background(&self) {
        if !self.is_mapped() {
            return;
        }
        if self.should_use_gl_mesh()
            && let Some(area) = self.imp().gl_area.borrow().as_ref()
            && area.is_visible()
        {
            // queue_render already invalidates the GLArea and its ancestors.
            area.queue_render();
        } else {
            self.queue_draw();
        }
        // When external (common-parent) blend mode is enabled, LyricsView keeps
        // its cached foreground node and the parent re-composites with plus-lighter.
        if let Some(target) = self.imp().blend_target.upgrade()
            && target.is_mapped()
            && target.blend_plus_lighter()
            && !target.external_blend_mode()
        {
            target.queue_draw();
        }
    }

    pub fn set_settings(&self, settings: am_core::FluidSettings) {
        let mut fluid = self.imp().fluid_bg.borrow_mut();
        let prev_engine = fluid.engine();
        let scale_changed = fluid.render_scale() != settings.render_scale;
        fluid.set_settings(settings);
        drop(fluid);
        if scale_changed {
            self.queue_allocate();
        }
        if prev_engine != settings.engine && settings.engine == FluidEngine::Mesh {
            self.imp().gl_force_snap_mesh.set(true);
            self.imp().gl_pending_clear_fade.set(true);
        }
        self.sync_gl_visibility();
        self.schedule_gl_warmup();
        self.sync_tick_state();
        self.redraw_background();
    }

    pub fn set_mesh(&self, mesh: Option<crate::CoverMesh>) {
        let animate = self.is_mapped() && self.imp().fluid_bg.borrow().active_mesh().is_some();
        self.imp().fluid_bg.borrow_mut().set_mesh(mesh, animate);
        if !animate {
            self.imp().gl_force_snap_mesh.set(true);
        }
        self.sync_gl_visibility();
        self.schedule_gl_warmup();
        self.sync_tick_state();
        self.redraw_background();
    }

    /// 推送封面提取或主题切换生成的 [`DynamicPalette`]。
    pub fn set_palette(&self, palette: &DynamicPalette) {
        self.imp().fluid_bg.borrow_mut().set_palette(palette);
        self.sync_tick_state();
        self.redraw_background();
    }

    /// 根据手动冻结偏好与播放状态调整目标流速。
    pub fn set_playing(&self, playing: bool) {
        if self.imp().is_playing.replace(playing) != playing {
            self.sync_tick_state();
        }
    }

    /// 零拷贝克隆当前 `GdkMemoryTexture` 引用（仅用于旧版自混合或 headless 回退路径）。
    #[must_use]
    pub fn ensure_texture_clone(&self) -> gdk::MemoryTexture {
        #[cfg(test)]
        {
            let count = self.imp().texture_clone_count.get();
            self.imp().texture_clone_count.set(count.saturating_add(1));
        }
        self.imp().fluid_bg.borrow_mut().ensure_texture().clone()
    }

    #[cfg(test)]
    pub(crate) fn texture_clone_count(&self) -> usize {
        self.imp().texture_clone_count.get()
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
        let needs_tick = self.is_mapped()
            && (imp.gl_not_before_us.get().is_some()
                || imp.fluid_bg.borrow().needs_tick(imp.is_playing.get()));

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
        self.try_activate_gl(frame_time_us);
        if imp.gl_not_before_us.get().is_some() {
            // Leave GTK's cached preview in place until the slide has finished.
            return glib::ControlFlow::Continue;
        }
        let dt_secs = match imp.last_frame_time_us.replace(Some(frame_time_us)) {
            Some(prev) => ((frame_time_us - prev).max(0) as f64) / 1_000_000.0,
            None => 0.0,
        };

        let use_gl_mesh = self.should_use_gl_mesh();
        let updated = if use_gl_mesh {
            imp.fluid_bg
                .borrow_mut()
                .step_no_cpu_mesh(dt_secs, frame_time_us, imp.is_playing.get())
        } else {
            imp.fluid_bg
                .borrow_mut()
                .step(dt_secs, frame_time_us, imp.is_playing.get())
        };
        let needs_tick = imp.fluid_bg.borrow().needs_tick(imp.is_playing.get());

        if updated {
            self.redraw_background();
        }

        if needs_tick {
            glib::ControlFlow::Continue
        } else {
            *imp.tick_id.borrow_mut() = None;
            imp.last_frame_time_us.set(None);
            glib::ControlFlow::Break
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_lyrics_edges_preserve_the_background() {
        crate::run_gtk_test(|| {
            let display = gdk::Display::default().unwrap();
            let bounds = graphene::Rect::new(0.0, 0.0, 100.0, 80.0);
            let viewport = graphene::Rect::new(21.0, 13.0, 63.0, 57.0);
            let bg = gdk::RGBA::new(0.18, 0.29, 0.4, 1.0);
            let node = gsk::ColorNode::new(&bg, &bounds).upcast();
            let snapshot = gtk::Snapshot::new();
            snapshot.scale(1.6, 1.6);
            composite_lyrics_node(&snapshot, &viewport, Some(&node), true, |s| {
                s.append_color(
                    &gdk::RGBA::WHITE,
                    &graphene::Rect::new(45.0, 35.0, 10.0, 10.0),
                );
            });
            let scene = snapshot.to_node().unwrap();
            let cairo = gsk::CairoRenderer::new();
            cairo.realize_for_display(&display).unwrap();
            let gl = gsk::GLRenderer::new();
            let mut renderers = vec![cairo.upcast::<gsk::Renderer>()];
            if gl.realize_for_display(&display).is_ok() {
                renderers.push(gl.upcast());
            }
            for renderer in renderers {
                let texture = renderer.render_texture(&scene, None);
                let stride = texture.width() as usize * 4;
                let mut pixels = vec![0; stride * texture.height() as usize];
                texture.download(&mut pixels, stride);
                renderer.unrealize();
                // Check both sides of all four edges, excluding the white ink.
                let pixel = |x: usize, y: usize| &pixels[y * stride + x * 4..][..4];
                let bg = pixel(10, 10);
                assert_ne!(pixel(80, 64), bg);
                for y in 10..120 {
                    for x in 10..150 {
                        if (70..90).contains(&x) && (54..74).contains(&y) {
                            continue;
                        }
                        let actual = pixel(x, y);
                        assert!(
                            bg.iter().zip(actual).all(|(a, b)| a.abs_diff(*b) <= 1),
                            "{} seam at ({x}, {y}): {actual:?} vs {bg:?}",
                            renderer.type_().name()
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn lyric_blend_adds_premultiplied_ink_only_inside_the_viewport() {
        crate::run_gtk_test(|| {
            let bounds = graphene::Rect::new(0.0, 0.0, 3.0, 1.0);
            let bg = gdk::RGBA::new(0.25, 0.4, 0.6, 1.0);
            let node = gsk::ColorNode::new(&bg, &bounds).upcast();
            for alpha in [0.0, 0.20, 0.34, 0.85] {
                let snapshot = gtk::Snapshot::new();
                let ink = gdk::RGBA::new(0.95, 0.8, 0.7, alpha);
                let viewport = graphene::Rect::new(1.0, 0.0, 2.0, 1.0);
                composite_lyrics_node(&snapshot, &viewport, Some(&node), true, |s| {
                    s.append_color(&ink, &graphene::Rect::new(0.0, 0.0, 2.0, 1.0));
                });
                let mut surface =
                    gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 3, 1).unwrap();
                snapshot
                    .to_node()
                    .unwrap()
                    .draw(&gtk::cairo::Context::new(&surface).unwrap());
                let pixels = surface.data().unwrap();
                for (x, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                    let [a, r, g, b] = u32::from_ne_bytes(*pixel).to_be_bytes();
                    assert_eq!(a, 255);
                    for (byte, base, channel) in [
                        (r, bg.red(), ink.red()),
                        (g, bg.green(), ink.green()),
                        (b, bg.blue(), ink.blue()),
                    ] {
                        let contribution = if x == 1 { channel * alpha } else { 0.0 };
                        let expected = (base + contribution).min(1.0) * 255.0;
                        assert!(
                            (f32::from(byte) - expected).abs() <= 3.0,
                            "x={x} alpha={alpha} expected {expected}, got {byte}"
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn headless_gl_fallback_does_not_panic_and_switches_engines() {
        crate::run_gtk_test(|| {
            let bg = FluidBackgroundView::new();
            bg.set_palette(&DynamicPalette::default_dark());
            bg.set_mesh(Some(crate::CoverMesh::from_cover(&[200; 4096], 1)));
            bg.set_settings(am_core::FluidSettings {
                engine: FluidEngine::Mesh,
                frame_rate: am_core::FluidFrameRate::Fps60,
                render_scale: am_core::FluidRenderScale::Full,
                freeze_on_pause: true,
            });
            bg.allocate(320, 200, -1, None);
            // Force software fallback explicitly to verify zero panic without GL context.
            bg.disable_gl_fallback("headless test");
            assert!(!bg.is_gl_available());
            assert!(!bg.is_using_gl_mesh());
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
            assert!(!bg.imp().gl_area.borrow().as_ref().unwrap().get_visible());

            let snap = gtk::Snapshot::new();
            bg.imp().snapshot(&snap);
            assert!(snap.to_node().is_some());

            // Switching to Isolation also snapshots cleanly.
            bg.set_settings(am_core::FluidSettings {
                engine: FluidEngine::Isolation,
                frame_rate: am_core::FluidFrameRate::Native,
                render_scale: am_core::FluidRenderScale::Full,
                freeze_on_pause: false,
            });
            let iso_snap = gtk::Snapshot::new();
            bg.imp().snapshot(&iso_snap);
            assert!(iso_snap.to_node().is_some());
        });
    }

    fn wait_for_gl(bg: &FluidBackgroundView) {
        let ctx = glib::MainContext::default();
        let deadline = glib::monotonic_time() + 2_000_000;
        while !bg.is_using_gl_mesh() && glib::monotonic_time() < deadline {
            ctx.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(bg.is_using_gl_mesh(), "GL mesh failed to activate");
    }

    #[test]
    fn artwork_warms_the_hidden_gl_context_without_starting_animation() {
        crate::run_gtk_test(|| {
            let bg = FluidBackgroundView::new();
            let stack = gtk::Stack::new();
            stack.add_named(&gtk::Label::new(None), Some("main"));
            stack.add_named(&bg, Some("lyrics"));
            let win = gtk::Window::builder().child(&stack).build();
            win.present();
            bg.set_mesh(Some(crate::CoverMesh::from_cover(&[200; 4096], 1)));
            let area = bg.imp().gl_area.borrow().clone().unwrap();
            assert!(!area.is_realized());
            let ctx = glib::MainContext::default();
            while bg.imp().warmup_queued.get() {
                ctx.iteration(true);
            }
            assert!(bg.imp().gl_renderer.borrow().is_some());
            assert!(!area.is_mapped() && bg.imp().tick_id.borrow().is_none());
            let context = area.context().unwrap();
            stack.set_visible_child_name("lyrics");
            assert!(!area.is_mapped());
            wait_for_gl(&bg);
            assert_eq!(area.context(), Some(context));
            win.close();
        });
    }

    #[test]
    fn cold_mesh_waits_for_the_visible_page_and_cancels_on_hide() {
        crate::run_gtk_test(|| {
            let bg = FluidBackgroundView::new();
            bg.set_mesh(Some(crate::CoverMesh::from_cover(&[200; 4096], 1)));
            let area = bg.imp().gl_area.borrow().clone().unwrap();
            let stack = gtk::Stack::new();
            stack.add_named(&gtk::Label::new(None), Some("main"));
            stack.add_named(&bg, Some("lyrics"));
            let win = gtk::Window::builder()
                .child(&stack)
                .default_width(320)
                .default_height(200)
                .build();
            win.present();
            stack.set_visible_child_name("lyrics");
            let deadline = bg.imp().gl_not_before_us.get().unwrap();
            bg.try_activate_gl(deadline - 1);
            assert!(!area.is_realized());
            stack.set_visible_child_name("main");
            assert!(bg.imp().tick_id.borrow().is_none());
            assert!(bg.imp().gl_not_before_us.get().is_none());

            stack.set_transition_type(gtk::StackTransitionType::SlideUpDown);
            stack.set_transition_duration(360);
            stack.set_visible_child_name("lyrics");
            if stack.is_transition_running() {
                bg.try_activate_gl(i64::MAX);
                assert!(!area.is_realized());
            }
            bg.set_settings(am_core::FluidSettings {
                engine: FluidEngine::Isolation,
                ..Default::default()
            });
            assert!(bg.imp().gl_not_before_us.get().is_none());
            bg.set_settings(am_core::FluidSettings::default());
            stack.set_visible_child_name("main");
            bg.try_activate_gl(i64::MAX);
            assert!(!area.is_realized());
            stack.set_visible_child_name("lyrics");
            wait_for_gl(&bg);
            assert!(!stack.is_transition_running());
            assert!(bg.imp().gl_not_before_us.get().is_none());
            win.close();
        });
    }

    #[test]
    fn render_scale_changes_gl_allocation_only() {
        use am_core::FluidRenderScale::{Full, Half, ThreeQuarters};
        crate::run_gtk_test(|| {
            let bg = FluidBackgroundView::new();
            bg.set_mesh(Some(crate::CoverMesh::from_cover(&[200; 4096], 1)));
            let area = bg.imp().gl_area.borrow().clone().unwrap();
            let win = gtk::Window::builder().child(&bg).build();
            win.present();
            wait_for_gl(&bg);
            for (render_scale, width, height) in [
                (Full, 321, 202),
                (Half, 161, 101),
                (ThreeQuarters, 241, 152),
                (Full, 321, 202),
            ] {
                bg.set_settings(am_core::FluidSettings {
                    render_scale,
                    ..Default::default()
                });
                bg.allocate(321, 202, -1, None);
                assert_eq!((area.width(), area.height()), (width, height));
                assert_eq!((bg.width(), bg.height()), (321, 202));
            }
            win.close();
        });
    }

    #[test]
    fn hidden_mesh_stops_ticking_and_reopens_on_the_latest_cover() {
        crate::run_gtk_test(|| {
            let bg = FluidBackgroundView::new();
            let area = bg.imp().gl_area.borrow().clone().unwrap();
            bg.set_mesh(Some(crate::CoverMesh::from_cover(&[200; 4096], 1)));
            bg.set_playing(true);
            let stack = gtk::Stack::new();
            stack.add_named(&bg, Some("lyrics"));
            stack.add_named(&gtk::Label::new(None), Some("main"));
            let win = gtk::Window::builder()
                .child(&stack)
                .default_width(320)
                .default_height(200)
                .build();
            win.present();
            let ctx = glib::MainContext::default();
            let wait_for_frame = || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while bg.imp().gl_force_snap_mesh.get() && std::time::Instant::now() < deadline {
                    ctx.iteration(false);
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                assert!(area.is_mapped());
                assert!(!bg.imp().gl_force_snap_mesh.get());
            };
            wait_for_frame();
            assert!(bg.imp().tick_id.borrow().is_some());
            stack.set_visible_child_name("main");
            assert!(!bg.is_mapped() && !area.is_mapped());
            let generation = bg.texture_generation();
            bg.set_playing(false);
            bg.set_palette(&DynamicPalette::default_dark());
            bg.set_mesh(Some(crate::CoverMesh::from_cover(&[100; 4096], 2)));
            bg.set_settings(am_core::FluidSettings {
                render_scale: am_core::FluidRenderScale::Half,
                ..Default::default()
            });
            assert!(bg.imp().tick_id.borrow().is_none());
            assert!(bg.imp().last_frame_time_us.get().is_none());
            assert_eq!(bg.texture_generation(), generation);
            assert!(bg.imp().fluid_bg.borrow().mesh_fade_weight().is_none());
            assert!(bg.imp().gl_force_snap_mesh.get());
            stack.set_visible_child_name("lyrics");
            wait_for_frame();
            assert_eq!(area.width(), (bg.width() + 1) / 2);
            win.close();
        });
    }

    #[test]
    fn gl_area_realizes_and_renders_amll_mesh_without_fallback() {
        crate::run_gtk_test(|| {
            let bg = FluidBackgroundView::new();
            bg.set_palette(&DynamicPalette::default_dark());
            let mut cover = [0u8; 32 * 32 * 4];
            for (i, px) in cover.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *px = [(i * 5) as u8, 120, 255u8.wrapping_sub(i as u8), 255];
            }
            bg.set_mesh(Some(crate::CoverMesh::from_cover(&cover, 0)));
            bg.set_settings(am_core::FluidSettings {
                engine: FluidEngine::Mesh,
                frame_rate: am_core::FluidFrameRate::Fps60,
                render_scale: am_core::FluidRenderScale::Full,
                freeze_on_pause: true,
            });
            let win = gtk::Window::builder()
                .default_width(320)
                .default_height(200)
                .child(&bg)
                .build();
            win.present();
            let ctx = glib::MainContext::default();
            wait_for_gl(&bg);

            // Drive a second cover mesh to verify crossfade upload + render cleanly.
            bg.set_mesh(Some(crate::CoverMesh::from_cover(&[180; 4096], 1)));
            for _ in 0..6 {
                ctx.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            assert!(bg.is_gl_available(), "GL crossfade render failed");

            // Snapshot via parent window emits GPU render node without CPU readback.
            let snap = gtk::Snapshot::new();
            win.snapshot_child(&bg, &snap);
            assert!(snap.to_node().is_some());
            assert_eq!(bg.texture_clone_count(), 0);
            win.close();
            for _ in 0..4 {
                ctx.iteration(false);
            }
        });
    }
}
