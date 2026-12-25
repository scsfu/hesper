//! Fullscreen rendering probe. Feed TTML on stdin and select GSK_RENDERER
//! explicitly to compare backends. See docs/research/fullscreen-timing.md.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use am_core::{
    AtomicClockStore, AudioClockSnapshot, DynamicPalette, PlaybackSnapshot, PlaybackState,
    TrackMetadata,
};
use am_lyrics::{CoverMesh, LyricsView, parse_ttml};
use am_ui::HesperLyricsPage;
use gtk4::{self as gtk, gdk, glib, prelude::*};

fn report(label: &str, mut times: Vec<i64>) {
    if times.is_empty() {
        println!("{label} unavailable");
        return;
    }
    times.sort_unstable();
    let n = times.len();
    let ms = |us: i64| us as f64 / 1000.;
    println!(
        "{label} n={n} mean={:.3}ms median={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms",
        ms(times.iter().sum()) / n as f64,
        ms(times[n / 2]),
        ms(times[n * 95 / 100]),
        ms(times[n * 99 / 100]),
        ms(times[n - 1])
    );
}

fn main() {
    let input = std::io::read_to_string(std::io::stdin()).expect("read TTML from stdin");
    let lyrics = parse_ttml(&input).expect("expected TTML on stdin");
    libadwaita::init().unwrap();
    am_ui::load_base_stylesheet();
    let page = HesperLyricsPage::new();
    let clock = Arc::new(AtomicClockStore::new());
    let view = LyricsView::new(clock.clone());
    page.mount_lyrics_view(&view);
    page.set_clock_reader(clock.clone());
    page.bind_snapshot(&PlaybackSnapshot {
        state: PlaybackState::Playing,
        current_track: Some(TrackMetadata {
            track_id: "bench".into(),
            title: "Frame timing".into(),
            artist: "Test".into(),
            album: "Album".into(),
            codec: "ALAC".into(),
            sample_rate_hz: 44100,
            bit_depth: 16,
            channels: 2,
            duration_ms: 180_000,
        }),
        ..Default::default()
    });
    view.set_lyrics(Some(Arc::new(lyrics)));
    view.set_playing(true);
    view.set_blend_plus_lighter(true);
    page.set_palette(&DynamicPalette::default_dark());
    page.set_has_lyrics(true);
    let mut cover = [0u8; 4096];
    for (i, px) in cover.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *px = [(i * 7) as u8, 90, 220u8.wrapping_sub(i as u8), 255];
    }
    let texture = gdk::MemoryTexture::new(
        32,
        32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from(&cover),
        128,
    );
    page.set_artwork_texture(Some(texture.upcast_ref()));
    page.set_cover_mesh(Some(CoverMesh::from_cover(&cover, 0)));
    let win = gtk::Window::builder()
        .title("Hesper frame timing")
        .child(&page)
        .build();
    win.add_css_class("hesper-window");
    win.add_css_class("hesper-dark");
    win.fullscreen();
    win.present();

    // Advance only the visual timeline. No audio device or network is needed.
    let fc = win.frame_clock().unwrap();
    let before = Rc::new(Cell::new(0));
    let frame_start = before.clone();
    let start = glib::monotonic_time();
    fc.connect_before_paint(move |_| {
        let now = glib::monotonic_time();
        frame_start.set(now);
        clock.publish(AudioClockSnapshot {
            generation: 1,
            logical_base_pts_ns: 0,
            pw_base_ticks: 0,
            pw_now_ns: now * 1000,
            pw_delay_ns: 0,
            pw_ticks: ((now - start) * 48 / 1000) as u64,
            pw_rate_num: 1,
            pw_rate_denom: 48000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48000,
            is_playing: true,
        });
    });
    let frames = Rc::new(RefCell::new(Vec::new()));
    let samples = frames.clone();
    // Keep the timing handles until presentation feedback arrives. Counting
    // after-paint signals alone hides a stale scene behind a healthy clock.
    fc.connect_after_paint(move |fc| {
        let now = glib::monotonic_time();
        if (1_500_000..7_500_000).contains(&(now - start)) {
            samples
                .borrow_mut()
                .push((now - before.get(), fc.timings(fc.frame_counter())));
        }
    });
    let main_loop = glib::MainLoop::new(None, false);
    let quit = main_loop.clone();
    glib::timeout_add_local_once(Duration::from_millis(7650), move || quit.quit());
    main_loop.run();
    println!(
        "renderer={} fullscreen={} size={}x{} scale={} lyrics={} blend={}",
        win.renderer().unwrap().type_().name(),
        win.is_fullscreen(),
        page.width(),
        page.height(),
        win.surface().unwrap().scale(),
        page.effective_lyrics_visible(),
        view.blend_plus_lighter()
    );
    let samples = frames.borrow();
    report(
        "paint",
        samples.iter().map(|(elapsed, _)| *elapsed).collect(),
    );
    let times: Vec<_> = samples
        .iter()
        .filter_map(|(_, timing)| timing.as_ref().map(|t| t.presentation_time()))
        .filter(|t| *t > 0)
        .collect();
    report(
        "presentation",
        times.windows(2).map(|p| p[1] - p[0]).collect(),
    );
    win.close();
}
