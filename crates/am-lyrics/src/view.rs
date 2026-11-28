//! `LyricsView` 自定义 GTK4 控件及冻结的 `am-ui ↔ am-lyrics` 挂载契约。

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use am_core::{AudioClockReader, DynamicPalette, RgbaColor};
use gtk4 as gtk;
use gtk4::gdk;
use gtk4::glib;
use gtk4::graphene;
use gtk4::gsk;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::ttml::ParsedLyrics;

fn to_gdk_rgba(c: RgbaColor) -> gdk::RGBA {
    gdk::RGBA::new(c.r, c.g, c.b, c.a)
}

mod imp {
    use super::*;

    type SeekCallback = Box<dyn Fn(u64) + 'static>;

    pub struct LyricsView {
        pub(super) clock_reader: RefCell<Option<Arc<dyn AudioClockReader>>>,
        pub(super) lyrics: RefCell<Option<Arc<ParsedLyrics>>>,
        pub(super) palette: RefCell<DynamicPalette>,
        pub(super) offset_ms: Cell<i32>,
        pub(super) is_playing: Cell<bool>,
        pub(super) seek_callbacks: RefCell<Vec<SeekCallback>>,
    }

    impl Default for LyricsView {
        fn default() -> Self {
            Self {
                clock_reader: RefCell::new(None),
                lyrics: RefCell::new(None),
                palette: RefCell::new(DynamicPalette::default_dark()),
                offset_ms: Cell::new(0),
                is_playing: Cell::new(false),
                seek_callbacks: RefCell::new(Vec::new()),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LyricsView {
        const NAME: &'static str = "HesperLyricsView";
        type Type = super::LyricsView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for LyricsView {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            // 冻结契约：LyricsView 自管滚动与布局扩展，严禁外部覆写或外套 GtkScrolledWindow。
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_overflow(gtk::Overflow::Hidden);
        }
    }

    impl WidgetImpl for LyricsView {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (160, 320, -1, -1),
                gtk::Orientation::Vertical => (120, 240, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            // 240Hz 渲染热路径约束：零 CSS 查找/解析，仅读取显式推送的 DynamicPalette。
            let widget = self.obj();
            let width = widget.width() as f32;
            let height = widget.height() as f32;
            if width <= 0.0 || height <= 0.0 {
                return;
            }

            let palette = self.palette.borrow();
            let bounds = graphene::Rect::new(0.0, 0.0, width, height);
            let stops = [
                gsk::ColorStop::new(0.0, to_gdk_rgba(palette.fluid_stops[0])),
                gsk::ColorStop::new(1.0, to_gdk_rgba(palette.fluid_stops[3])),
            ];
            snapshot.append_linear_gradient(
                &bounds,
                &graphene::Point::new(0.0, 0.0),
                &graphene::Point::new(width, height),
                &stops,
            );
        }
    }
}

glib::wrapper! {
    /// 240Hz 原生歌词视图控件（`PLAN.md` §3.6 冻结挂载契约）。
    ///
    /// # 挂载与渲染契约（严禁违反）
    /// - **自管滚动，禁止外套 `GtkScrolledWindow`**：`LyricsView` 内部直接管理行坐标、物理弹簧阻尼滚动与点击 Seek 热区。
    /// - **默认布局属性**：构造时自动设置 `hexpand = true`、`vexpand = true` 与 `gtk::Overflow::Hidden`。
    /// - **主题与零 CSS 热路径**：`am-ui` 在顶层窗口维护 `.hesper-dark` / `.hesper-light` 并通过 [`LyricsView::set_palette`] 显式推送色板；`snapshot()` 热路径严禁查询 `StyleContext` 或解析 CSS。
    pub struct LyricsView(ObjectSubclass<imp::LyricsView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl LyricsView {
    /// 使用只读原子音频时钟构造 [`LyricsView`]。
    ///
    /// 构造后默认启用 `hexpand = true`、`vexpand = true` 与 `Overflow::Hidden`，
    /// 应直接挂载至容器并**禁止外套 `GtkScrolledWindow`**。
    pub fn new(clock_reader: Arc<dyn AudioClockReader>) -> Self {
        let view: Self = glib::Object::new();
        *view.imp().clock_reader.borrow_mut() = Some(clock_reader);
        view
    }

    /// 设置当前曲目解析后的歌词（传入 `None` 渲染无歌词/纯音乐占位状态）。
    pub fn set_lyrics(&self, lyrics: Option<Arc<ParsedLyrics>>) {
        *self.imp().lyrics.borrow_mut() = lyrics;
        self.queue_draw();
    }

    /// 显式推送从封面/主题同步来的 [`DynamicPalette`]（替代 240Hz 热路径 CSS 查询）。
    pub fn set_palette(&self, palette: &DynamicPalette) {
        *self.imp().palette.borrow_mut() = palette.clone();
        self.queue_draw();
    }

    /// 更新当前输出设备/路由模式对应的歌词时间偏移（毫秒，正数提前歌词，负数延后）。
    pub fn set_offset_ms(&self, offset_ms: i32) {
        self.imp().offset_ms.set(offset_ms);
        self.queue_draw();
    }

    /// 通知歌词视图当前播放态（仅在播放中或弹簧滚动未收敛时挂载 `GdkFrameClock` Tick）。
    pub fn set_playing(&self, playing: bool) {
        self.imp().is_playing.set(playing);
        self.queue_draw();
    }

    /// 注册点击歌词行触发 Seek 的回调（参数为目标曲目毫秒位置）。
    pub fn connect_seek_requested<F: Fn(u64) + 'static>(&self, f: F) {
        self.imp().seek_callbacks.borrow_mut().push(Box::new(f));
    }

    /// 读取当前生效的歌词偏移（毫秒）。
    pub fn offset_ms(&self) -> i32 {
        self.imp().offset_ms.get()
    }

    /// 读取当前播放标记。
    pub fn is_playing(&self) -> bool {
        self.imp().is_playing.get()
    }

    /// 读取最近一次通过 [`LyricsView::set_palette`] 注入的色板副本。
    pub fn palette(&self) -> DynamicPalette {
        self.imp().palette.borrow().clone()
    }

    /// 当前是否已挂载歌词树。
    pub fn has_lyrics(&self) -> bool {
        self.imp().lyrics.borrow().is_some()
    }

    /// 是否已绑定只读时钟引用。
    pub fn has_clock_reader(&self) -> bool {
        self.imp().clock_reader.borrow().is_some()
    }

    /// 向已注册的监听器派发 Seek 请求（供点击交互与契约测试使用）。
    pub fn emit_seek_requested(&self, target_ms: u64) {
        let callbacks = self.imp().seek_callbacks.borrow();
        for cb in callbacks.iter() {
            cb(target_ms);
        }
    }
}
