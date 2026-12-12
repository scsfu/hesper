//! 轻量级 4 柱动态均衡器指示器控件（播放中以 ~30fps 错峰平滑起伏，暂停或不可见时零 CPU 定格）。

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gtk4 as gtk;
use gtk4::glib;
use gtk4::graphene;
use gtk4::gsk;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

pub const TRACK_PLAYING_EQ_ICON: &str = "hesper-track-playing-symbolic";
const EQ_FRAME_INTERVAL_MS: u64 = 33;
const EQ_DEFAULT_PHASE: f64 = 0.85;

mod imp {
    use super::*;

    pub struct HesperEqIndicator {
        pub fallback_image: gtk::Image,
        pub icon_name: RefCell<Option<String>>,
        pub playing: Cell<bool>,
        pub phase: Cell<f64>,
        pub timer_id: RefCell<Option<glib::SourceId>>,
    }

    impl Default for HesperEqIndicator {
        fn default() -> Self {
            let fallback_image = gtk::Image::builder()
                .pixel_size(16)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .can_target(false)
                .visible(false)
                .accessible_role(gtk::AccessibleRole::Presentation)
                .build();
            Self {
                fallback_image,
                icon_name: RefCell::new(None),
                playing: Cell::new(false),
                phase: Cell::new(EQ_DEFAULT_PHASE),
                timer_id: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperEqIndicator {
        const NAME: &'static str = "HesperEqIndicator";
        type Type = super::HesperEqIndicator;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for HesperEqIndicator {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_accessible_role(gtk::AccessibleRole::Presentation);
            self.fallback_image.set_parent(&*obj);
            obj.connect_visible_notify(|w| w.sync_timer());
        }

        fn dispose(&self) {
            self.obj().stop_timer();
            self.fallback_image.unparent();
        }
    }

    impl WidgetImpl for HesperEqIndicator {
        fn map(&self) {
            self.parent_map();
            self.obj().sync_timer();
        }

        fn unmap(&self) {
            self.obj().stop_timer();
            self.parent_unmap();
        }

        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (16, 16, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if self.fallback_image.get_visible() {
                self.fallback_image.allocate(width, height, baseline, None);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if self.fallback_image.get_visible() {
                self.obj().snapshot_child(&self.fallback_image, snapshot);
                return;
            }
            if !self.obj().uses_equalizer() {
                return;
            }

            let width = self.obj().width() as f32;
            let height = self.obj().height() as f32;
            if width <= 0.0 || height <= 0.0 {
                return;
            }

            let color = self.obj().color();
            let ox = (width - 16.0) * 0.5;
            let oy = (height - 16.0) * 0.5;
            let bar_w = 2.2_f32;
            let bar_xs = [ox + 2.0, ox + 5.2, ox + 8.4, ox + 11.6];
            let y_bottom = oy + 14.0;
            let max_h = 12.0_f32;
            let min_h = 3.0_f32;
            let heights = compute_bar_heights(self.phase.get());

            for (x, ratio) in bar_xs.into_iter().zip(heights) {
                let h = min_h + (max_h - min_h) * ratio;
                let rect = graphene::Rect::new(x, y_bottom - h, bar_w, h);
                let rounded = gsk::RoundedRect::from_rect(rect, 1.0);
                snapshot.push_rounded_clip(&rounded);
                snapshot.append_color(&color, &rect);
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    /// 曲目行与封面上的轻量级播放状态指示器：播放中绘制 4 柱错峰跳动均衡器，暂停时定格不耗 CPU。
    pub struct HesperEqIndicator(ObjectSubclass<imp::HesperEqIndicator>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for HesperEqIndicator {
    fn default() -> Self {
        Self::new()
    }
}

impl HesperEqIndicator {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_icon_name(&self, icon: Option<&str>) {
        let imp = self.imp();
        let next = icon.map(str::to_owned);
        if *imp.icon_name.borrow() == next {
            return;
        }
        *imp.icon_name.borrow_mut() = next;
        let use_eq = self.uses_equalizer();
        if use_eq {
            imp.fallback_image.set_visible(false);
            imp.fallback_image.set_icon_name(None);
        } else {
            imp.fallback_image.set_icon_name(icon);
            imp.fallback_image.set_visible(icon.is_some());
        }
        self.sync_timer();
        self.queue_draw();
    }

    pub fn icon_name(&self) -> Option<glib::GString> {
        self.imp()
            .icon_name
            .borrow()
            .as_deref()
            .map(glib::GString::from)
    }

    pub fn set_playing(&self, playing: bool) {
        let imp = self.imp();
        if imp.playing.replace(playing) == playing {
            return;
        }
        self.sync_timer();
        self.queue_draw();
    }

    pub fn is_playing(&self) -> bool {
        self.imp().playing.get()
    }

    pub fn is_animating(&self) -> bool {
        self.imp().timer_id.borrow().is_some()
    }

    fn uses_equalizer(&self) -> bool {
        self.imp().icon_name.borrow().as_deref() == Some(TRACK_PLAYING_EQ_ICON)
    }

    fn stop_timer(&self) {
        if let Some(id) = self.imp().timer_id.borrow_mut().take() {
            id.remove();
        }
    }

    fn sync_timer(&self) {
        let should_animate = self.uses_equalizer()
            && self.imp().playing.get()
            && self.is_mapped()
            && self.get_visible();
        if should_animate {
            if self.imp().timer_id.borrow().is_some() {
                return;
            }
            let weak = self.downgrade();
            let id =
                glib::timeout_add_local(Duration::from_millis(EQ_FRAME_INTERVAL_MS), move || {
                    let Some(widget) = weak.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    if !widget.uses_equalizer()
                        || !widget.imp().playing.get()
                        || !widget.is_mapped()
                        || !widget.get_visible()
                    {
                        let _ = widget.imp().timer_id.borrow_mut().take();
                        return glib::ControlFlow::Break;
                    }
                    let next_phase =
                        widget.imp().phase.get() + (EQ_FRAME_INTERVAL_MS as f64) / 1000.0;
                    widget.imp().phase.set(next_phase);
                    widget.queue_draw();
                    glib::ControlFlow::Continue
                });
            *self.imp().timer_id.borrow_mut() = Some(id);
        } else {
            self.stop_timer();
        }
    }
}

/// 计算 4 根柱子在时刻 `t` 的归一化高度（`0.0..=1.0`），四柱错峰异频平滑起伏。
pub fn compute_bar_heights(t: f64) -> [f32; 4] {
    let wave = |freq: f64, offset: f64, min: f64, span: f64| -> f32 {
        let s = 0.5 + 0.5 * (t * freq + offset).sin();
        let shaped = s * s * (3.0 - 2.0 * s);
        (min + span * shaped).clamp(0.0, 1.0) as f32
    };
    [
        wave(5.4, 0.0, 0.14, 0.72),
        wave(6.9, 1.35, 0.20, 0.80),
        wave(4.7, 2.65, 0.18, 0.82),
        wave(6.1, 4.05, 0.12, 0.68),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_heights_stay_bounded_and_staggered() {
        let h0 = compute_bar_heights(0.0);
        let h1 = compute_bar_heights(0.25);
        for h in h0.into_iter().chain(h1) {
            assert!((0.0..=1.0).contains(&h), "bar ratio out of bounds: {h}");
        }
        assert_ne!(h0, h1);
    }

    #[test]
    fn eq_indicator_does_not_animate_when_unmapped_or_paused() {
        crate::run_gtk_test(|| {
            let eq = HesperEqIndicator::new();
            eq.set_icon_name(Some(TRACK_PLAYING_EQ_ICON));
            eq.set_visible(true);
            eq.set_playing(true);
            assert!(
                !eq.is_animating(),
                "unmapped equalizer must not start a timer"
            );
            eq.set_playing(false);
            assert!(!eq.is_animating());
            assert_eq!(eq.icon_name().as_deref(), Some(TRACK_PLAYING_EQ_ICON));
        });
    }
}
