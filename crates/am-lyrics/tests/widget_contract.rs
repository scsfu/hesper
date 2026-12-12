use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use am_core::{AtomicClockStore, DynamicPalette};
use am_lyrics::{FluidBackgroundView, LyricsTimingMode, LyricsView, ParsedLyrics};
use gtk4 as gtk;
use gtk4::prelude::*;

#[test]
fn lyrics_view_preserves_frozen_mount_contract() {
    let has_display = ["WAYLAND_DISPLAY", "DISPLAY", "GDK_BACKEND"]
        .into_iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()));
    if !has_display || gtk::init().is_err() {
        eprintln!("跳过 widget_contract 测试：当前环境无可用图形显示会话");
        return;
    }

    let clock = Arc::new(AtomicClockStore::new());
    let view = LyricsView::new(clock);

    // PLAN.md §3.6 冻结默认挂载属性与亚像素字形定位
    assert!(view.hexpands());
    assert!(view.vexpands());
    assert_eq!(view.overflow(), gtk::Overflow::Hidden);
    assert!(!view.pango_context().is_round_glyph_positions());
    assert!(view.has_clock_reader());
    assert!(!view.has_lyrics());
    assert!(!view.is_playing());
    assert_eq!(view.offset_ms(), 0);

    // 显式推送色板与状态
    let light = DynamicPalette::default_light();
    view.set_palette(&light);
    assert_eq!(view.palette(), light);

    view.set_offset_ms(-35);
    assert_eq!(view.offset_ms(), -35);

    view.set_playing(true);
    assert!(view.is_playing());

    let parsed = Arc::new(ParsedLyrics {
        timing_mode: LyricsTimingMode::Word,
        language: Some("en".to_string()),
        lines: Vec::new(),
    });
    view.set_lyrics(Some(parsed));
    assert!(view.has_lyrics());

    view.set_lyrics(None);
    assert!(!view.has_lyrics());

    let seeked = Rc::new(Cell::new(None));
    let seeked_clone = Rc::clone(&seeked);
    view.connect_seek_requested(move |ms| {
        seeked_clone.set(Some(ms));
    });
    view.emit_seek_requested(42_500);
    assert_eq!(seeked.get(), Some(42_500));

    view.set_render_background(false);
    view.set_immersive_style(true);
    assert!(view.blend_plus_lighter());
    assert!(view.show_translations());
    view.set_blend_plus_lighter(false);
    assert!(!view.blend_plus_lighter());
    view.set_blend_plus_lighter(true);
    view.set_show_translations(false);
    assert!(!view.show_translations());

    let bg = FluidBackgroundView::new();
    bg.set_palette(&light);
    bg.set_playing(true);
    assert!(bg.hexpands());
    assert!(bg.vexpands());
    assert_eq!(bg.overflow(), gtk::Overflow::Hidden);
    view.bind_shared_background(&bg);
}
