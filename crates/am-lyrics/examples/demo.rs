//! M2a 独立 240Hz 歌词渲染与 TTML 压测二进制。
//!
//! 用法：
//! `cargo run --locked -p am-lyrics --example demo -- [local.ttml] [cover.jpg]`

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use am_core::{AtomicClockStore, AudioClockSnapshot, DynamicPalette, RgbaColor};
use am_lyrics::{LyricsView, TARGET_FRAME_BUDGET_MS, TARGET_RENDER_MS, parse_ttml};
use anyhow::Context;
use clap::Parser;
use gtk4 as gtk;
use gtk4::{glib, prelude::*};

#[derive(Debug, Parser)]
#[command(
    name = "am-lyrics-demo",
    about = "Hesper 240Hz LyricsView standalone benchmark"
)]
struct Args {
    /// 可选本地 Apple Music TTML 歌词文件路径（缺省时使用内置多特性样本 TTML）
    ttml: Option<PathBuf>,
    /// 可选专辑封面图片路径（PNG/JPEG/WebP），用于提取动态背景与字体色板
    cover: Option<PathBuf>,
    /// 播放倍速（默认 1.0）
    #[arg(long, default_value_t = 1.0)]
    speed: f64,
    /// 初始起播毫秒位置
    #[arg(long, default_value_t = 0)]
    start_ms: u64,
}

const SAMPLE_TTML: &str = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    xml:lang="en"
    itunes:timing="Word">
  <head>
    <metadata>
      <ttm:agent type="person" xml:id="v1"/>
      <ttm:agent type="person" xml:id="v2"/>
      <iTunesMetadata xmlns="http://music.apple.com/lyric-ttml-internal">
        <translations>
          <translation xml:lang="zh-Hans">
            <text for="L1">霓虹映照在午夜玻璃窗上</text>
            <text for="L2">每一帧都在四毫秒内精确落笔</text>
            <text for="L3">跟着脉冲一起呼吸</text>
            <text for="L4">直到黎明染亮天际</text>
            <text for="L5">余音在风里轻轻回响</text>
          </translation>
        </translations>
        <transliterations>
          <transliteration xml:lang="en-Latn">
            <text for="L1">Ne-on lights across the midnight glass</text>
          </transliteration>
        </transliterations>
      </iTunesMetadata>
    </metadata>
  </head>
  <body>
    <div itunes:song-part="Verse">
      <p begin="00:00.200" end="00:03.400" itunes:key="L1" ttm:agent="v1">
        <span begin="00:00.200" end="00:00.800">Neon </span>
        <span begin="00:00.800" end="00:01.400">lights </span>
        <span begin="00:01.400" end="00:02.000">across </span>
        <span begin="00:02.000" end="00:02.400">the </span>
        <span begin="00:02.400" end="00:02.900">mid</span><span begin="00:02.900" end="00:03.400">night glass</span>
        <span ttm:role="x-bg"><span begin="00:02.700" end="00:03.300">(shining on)</span></span>
      </p>
      <p begin="00:03.500" end="00:07.000" itunes:key="L2" ttm:agent="v1">
        <span begin="00:03.500" end="00:04.200">Every </span>
        <span begin="00:04.200" end="00:04.900">frame </span>
        <span begin="00:04.900" end="00:05.700">lands </span>
        <span begin="00:05.700" end="00:06.400">right on </span>
        <span begin="00:06.400" end="00:07.000">time</span>
      </p>
    </div>
    <div itunes:song-part="Chorus">
      <p begin="00:07.200" end="00:10.400" itunes:key="L3" ttm:agent="v2">
        <span begin="00:07.200" end="00:08.000">Breathe </span>
        <span begin="00:08.000" end="00:08.900">into </span>
        <span begin="00:08.900" end="00:09.600">the </span>
        <span begin="00:09.600" end="00:10.400">pulse</span>
        <span ttm:role="x-bg"><span begin="00:09.400" end="00:10.300">(feel the beat)</span></span>
      </p>
      <p begin="00:10.600" end="00:14.200" itunes:key="L4" ttm:agent="v1">
        <span begin="00:10.600" end="00:11.500">Until </span>
        <span begin="00:11.500" end="00:12.400">the </span>
        <span begin="00:12.400" end="00:13.300">horizon </span>
        <span begin="00:13.300" end="00:14.200">glows</span>
      </p>
      <p begin="00:14.400" end="00:18.000" itunes:key="L5" ttm:agent="v2">
        <span begin="00:14.400" end="00:15.400">Echoes </span>
        <span begin="00:15.400" end="00:16.400">drifting </span>
        <span begin="00:16.400" end="00:17.200">in the </span>
        <span begin="00:17.200" end="00:18.000">wind</span>
      </p>
      <!-- 5.5s 长间奏空隙测试呼吸三点 -->
      <p begin="00:23.500" end="00:26.700" itunes:key="L6" ttm:agent="v1">
        <span begin="00:23.500" end="00:24.300">Waves </span>
        <span begin="00:24.300" end="00:25.100">of color </span>
        <span begin="00:25.100" end="00:25.900">fill </span>
        <span begin="00:25.900" end="00:26.700">the dark</span>
      </p>
      <p begin="00:26.900" end="00:30.300" itunes:key="L7" ttm:agent="v1">
        <span begin="00:26.900" end="00:27.700">Depth </span>
        <span begin="00:27.700" end="00:28.600">of focus </span>
        <span begin="00:28.600" end="00:29.500">softly </span>
        <span begin="00:29.500" end="00:30.300">fades</span>
      </p>
      <p begin="00:30.500" end="00:33.800" itunes:key="L8" ttm:agent="v2">
        <span begin="00:30.500" end="00:31.400">Clear </span>
        <span begin="00:31.400" end="00:32.300">and sharp </span>
        <span begin="00:32.300" end="00:33.100">at 240 </span>
        <span begin="00:33.100" end="00:33.800">hertz</span>
      </p>
    </div>
  </body>
</tt>
"#;

fn extract_palette_from_cover(path: &Path) -> anyhow::Result<DynamicPalette> {
    let img = image::open(path)
        .with_context(|| format!("failed to decode cover image {}", path.display()))?;
    let small = img
        .resize_exact(16, 16, image::imageops::FilterType::Triangle)
        .to_rgba8();

    let mut quadrant_sums = [(0.0f64, 0.0f64, 0.0f64, 0u32); 4];
    for (x, y, px) in small.enumerate_pixels() {
        let q = (if x >= 8 { 1 } else { 0 }) + (if y >= 8 { 2 } else { 0 });
        let entry = &mut quadrant_sums[q];
        entry.0 += (px[0] as f64) / 255.0;
        entry.1 += (px[1] as f64) / 255.0;
        entry.2 += (px[2] as f64) / 255.0;
        entry.3 += 1;
    }

    let mut stops = [RgbaColor::rgb(0.12, 0.12, 0.16); 4];
    for (idx, (r, g, b, count)) in quadrant_sums.into_iter().enumerate() {
        let n = count.max(1) as f64;
        // 压暗封面色阶作为高可读歌词背景底纹
        stops[idx] = RgbaColor::rgb(
            ((r / n) * 0.42) as f32,
            ((g / n) * 0.42) as f32,
            ((b / n) * 0.42) as f32,
        );
    }

    let mut palette = DynamicPalette::default_dark();
    palette.fluid_stops = stops;
    palette.accent = RgbaColor::rgb(
        (stops[0].r * 1.8).clamp(0.25, 1.0),
        (stops[1].g * 1.8).clamp(0.25, 1.0),
        (stops[2].b * 1.8).clamp(0.25, 1.0),
    );
    Ok(palette)
}

fn publish_clock_anchor(
    store: &AtomicClockStore,
    generation: u64,
    pts_ms: u64,
    now_ns: i64,
    is_playing: bool,
) {
    store.publish(AudioClockSnapshot {
        generation,
        logical_base_pts_ns: pts_ms.saturating_mul(1_000_000),
        pw_base_ticks: 0,
        pw_now_ns: now_ns,
        pw_delay_ns: 0,
        pw_ticks: 0,
        pw_rate_num: 1,
        pw_rate_denom: 48_000,
        pw_buffered_frames: 0,
        sample_rate_hz: 48_000,
        is_playing,
    });
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let ttml_source = match args.ttml.as_deref() {
        Some(path) => std::fs::read_to_string(path)
            .with_context(|| format!("failed to read TTML {}", path.display()))?,
        None => SAMPLE_TTML.to_string(),
    };
    let parsed = Arc::new(parse_ttml(&ttml_source).context("failed to parse TTML")?);
    let track_duration_ms = parsed.duration_ms().max(18_000);

    let palette = match args.cover.as_deref() {
        Some(path) => extract_palette_from_cover(path)?,
        None => DynamicPalette::default_dark(),
    };

    let app = gtk::Application::builder()
        .application_id("io.github.hesper.LyricsDemo")
        .build();

    let speed = args.speed.clamp(0.1, 8.0);
    let start_ms = args.start_ms.min(track_duration_ms);
    let final_stats = Rc::new(Cell::new(None));
    let final_stats_out = Rc::clone(&final_stats);
    let final_font_px = Rc::new(Cell::new(0.0f32));
    let final_font_out = Rc::clone(&final_font_px);

    app.connect_activate(move |app| {
        let clock = Arc::new(AtomicClockStore::new());
        let generation = Rc::new(Cell::new(1u64));
        let anchor_pts_ms = Rc::new(Cell::new(start_ms));
        let anchor_wall_us = Rc::new(Cell::new(glib::monotonic_time()));

        let now_ns = anchor_wall_us.get().saturating_mul(1_000);
        publish_clock_anchor(&clock, generation.get(), start_ms, now_ns, true);

        let lyrics_view = LyricsView::new(clock.clone());
        lyrics_view.set_palette(&palette);
        lyrics_view.set_immersive_style(true);
        lyrics_view.set_blend_plus_lighter(true);
        lyrics_view.set_lyrics(Some(Arc::clone(&parsed)));
        lyrics_view.set_playing(true);

        let clock_seek = Arc::clone(&clock);
        let gen_seek = Rc::clone(&generation);
        let pts_seek = Rc::clone(&anchor_pts_ms);
        let wall_seek = Rc::clone(&anchor_wall_us);
        lyrics_view.connect_seek_requested(move |target_ms| {
            let now_us = glib::monotonic_time();
            let next_gen = gen_seek.get() + 1;
            gen_seek.set(next_gen);
            pts_seek.set(target_ms);
            wall_seek.set(now_us);
            publish_clock_anchor(&clock_seek, next_gen, target_ms, now_us * 1_000, true);
            println!("[demo] seek requested -> {target_ms} ms (gen={next_gen})");
        });

        // 驱动虚拟时钟样本持续前进，模拟 PipeWire RT 快照更新
        let clock_tick = Arc::clone(&clock);
        let gen_tick = Rc::clone(&generation);
        let pts_tick = Rc::clone(&anchor_pts_ms);
        let wall_tick = Rc::clone(&anchor_wall_us);
        glib::timeout_add_local(Duration::from_millis(20), move || {
            let now_us = glib::monotonic_time();
            let elapsed_ms = (((now_us - wall_tick.get()).max(0) as f64) / 1000.0 * speed) as u64;
            let current_ms = pts_tick.get() + elapsed_ms;
            if current_ms >= track_duration_ms {
                let next_gen = gen_tick.get() + 1;
                gen_tick.set(next_gen);
                pts_tick.set(0);
                wall_tick.set(now_us);
                publish_clock_anchor(&clock_tick, next_gen, 0, now_us * 1_000, true);
            } else {
                let frames = (current_ms * 48) as u64;
                let base_frames = (pts_tick.get() * 48) as u64;
                clock_tick.publish(AudioClockSnapshot {
                    generation: gen_tick.get(),
                    logical_base_pts_ns: pts_tick.get().saturating_mul(1_000_000),
                    pw_base_ticks: base_frames,
                    pw_now_ns: now_us * 1_000,
                    pw_delay_ns: 0,
                    pw_ticks: frames,
                    pw_rate_num: 1,
                    pw_rate_denom: 48_000,
                    pw_buffered_frames: 0,
                    sample_rate_hz: 48_000,
                    is_playing: true,
                });
            }
            glib::ControlFlow::Continue
        });

        let lv_stats = lyrics_view.clone();
        glib::timeout_add_local(Duration::from_secs(2), move || {
            let s = lv_stats.frame_latency_stats();
            if s.count > 0 {
                println!(
                    "[demo] fluid=64x64 blend=screen blur=progressive font={:.0}px frames={} avg={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms over_target={} over_budget={} blur_downgraded={}",
                    lv_stats.main_font_px(),
                    s.count,
                    s.avg_ms,
                    s.p95_ms,
                    s.p99_ms,
                    s.max_ms,
                    s.over_target_count,
                    s.over_budget_count,
                    s.blur_downgraded
                );
            }
            glib::ControlFlow::Continue
        });

        // 严禁外套 GtkScrolledWindow：LyricsView 直接作为窗口内容并自管滚动
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Hesper Lyrics Demo (240Hz Benchmark)")
            .default_width(1120)
            .default_height(860)
            .child(&lyrics_view)
            .build();

        let lv_close = lyrics_view.clone();
        let stats_cell = Rc::clone(&final_stats_out);
        let final_font_close = Rc::clone(&final_font_out);
        window.connect_close_request(move |_| {
            stats_cell.set(Some(lv_close.frame_latency_stats()));
            final_font_close.set(lv_close.main_font_px());
            glib::Propagation::Proceed
        });

        window.present();

        if let Ok(ms_raw) = std::env::var("HESPER_SMOKE_EXIT_MS")
            && let Ok(ms) = ms_raw.parse::<u64>()
        {
            let win_weak = window.downgrade();
            glib::timeout_add_local_once(Duration::from_millis(ms), move || {
                if let Some(win) = win_weak.upgrade() {
                    win.close();
                }
            });
        }
    });

    let _exit = app.run_with_args::<&str>(&[]);

    if let Some(s) = final_stats.get() {
        println!(
            "[demo-final] fluid=64x64 blend=screen blur=progressive font={:.0}px frames={} avg={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms (target<{:.3}ms, budget<{:.3}ms) over_target={} over_budget={} blur_downgraded={}",
            final_font_px.get(),
            s.count,
            s.avg_ms,
            s.p95_ms,
            s.p99_ms,
            s.max_ms,
            TARGET_RENDER_MS,
            TARGET_FRAME_BUDGET_MS,
            s.over_target_count,
            s.over_budget_count,
            s.blur_downgraded
        );
    }

    Ok(())
}
