//! 240Hz AMLL 原生歌词渲染、场景切换与压测二进制。
//!
//! 用法：
//! `cargo run --locked -p am-lyrics --example demo -- [local.ttml] [cover.jpg]`

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use am_core::{AtomicClockStore, AudioClockSnapshot, DynamicPalette, RgbaColor};
use am_lyrics::{LyricsView, ParsedLyrics, TARGET_FRAME_BUDGET_MS, TARGET_RENDER_MS, parse_ttml};
use anyhow::Context;
use clap::Parser;
use gtk4 as gtk;
use gtk4::{glib, prelude::*};

#[derive(Debug, Parser)]
#[command(
    name = "am-lyrics-demo",
    about = "Hesper 240Hz AMLL LyricsView interactive benchmark & testbed"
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

const SAMPLE_ALL_IN_ONE: &str = r#"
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
            <text for="L6">色彩的浪潮填满黑夜</text>
            <text for="L7">景深在焦点边缘柔和淡去</text>
            <text for="L8">两百四十赫兹依然清晰锐利</text>
          </translation>
        </translations>
        <transliterations>
          <transliteration xml:lang="en-Latn">
            <text for="L1">Ne-on lights a-cross the mid-night glass</text>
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
      <!-- 8.0s 长间奏空隙（严格满足 AMLL MIN_INTERLUDE_GAP_MS = 7000ms） -->
      <p begin="00:26.000" end="00:29.400" itunes:key="L6" ttm:agent="v1">
        <span begin="00:26.000" end="00:26.900">Waves </span>
        <span begin="00:26.900" end="00:27.800">of color </span>
        <span begin="00:27.800" end="00:28.600">fill </span>
        <span begin="00:28.600" end="00:29.400">the dark</span>
      </p>
      <p begin="00:29.600" end="00:33.000" itunes:key="L7" ttm:agent="v1">
        <span begin="00:29.600" end="00:30.400">Depth </span>
        <span begin="00:30.400" end="00:31.300">of focus </span>
        <span begin="00:31.300" end="00:32.200">softly </span>
        <span begin="00:32.200" end="00:33.000">fades</span>
      </p>
      <p begin="00:33.200" end="00:36.800" itunes:key="L8" ttm:agent="v2">
        <span begin="00:33.200" end="00:34.100">Clear </span>
        <span begin="00:34.100" end="00:35.100">and sharp </span>
        <span begin="00:35.100" end="00:36.000">at 240 </span>
        <span begin="00:36.000" end="00:36.800">hertz</span>
      </p>
    </div>
  </body>
</tt>
"#;

const SAMPLE_WORD_CJK_LATIN: &str = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    xml:lang="zh-Hans"
    itunes:timing="Word">
  <head>
    <metadata>
      <ttm:agent type="person" xml:id="v1"/>
      <iTunesMetadata xmlns="http://music.apple.com/lyric-ttml-internal">
        <translations>
          <translation xml:lang="en">
            <text for="W1">Midnight neon shines across the city</text>
            <text for="W2">Every word floats along the baseline</text>
          </translation>
        </translations>
      </iTunesMetadata>
    </metadata>
  </head>
  <body>
    <div>
      <p begin="00:00.300" end="00:04.500" itunes:key="W1" ttm:agent="v1">
        <span begin="00:00.300" end="00:01.100">午夜的 </span>
        <span begin="00:01.100" end="00:02.400">Neon </span>
        <span begin="00:02.400" end="00:03.200">照亮 </span>
        <span begin="00:03.200" end="00:04.500">城市</span>
      </p>
      <p begin="00:04.700" end="00:09.200" itunes:key="W2" ttm:agent="v1">
        <span begin="00:04.700" end="00:05.600">每个音节</span>
        <span begin="00:05.600" end="00:07.100">沿着基线</span>
        <span begin="00:07.100" end="00:09.200">glow</span>
      </p>
      <p begin="00:09.500" end="00:13.200" itunes:key="W3" ttm:agent="v1">
        <span begin="00:09.500" end="00:10.300">Spring </span>
        <span begin="00:10.300" end="00:11.600">physics </span>
        <span begin="00:11.600" end="00:13.200">breathe</span>
      </p>
    </div>
  </body>
</tt>
"#;

const SAMPLE_DUET: &str = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    xml:lang="en"
    itunes:timing="Word">
  <head>
    <metadata>
      <ttm:agent type="person" xml:id="v1"/>
      <ttm:agent type="person" xml:id="v2"/>
    </metadata>
  </head>
  <body>
    <div>
      <p begin="00:00.300" end="00:03.200" ttm:agent="v1">
        <span begin="00:00.300" end="00:01.300">Left voice </span>
        <span begin="00:01.300" end="00:02.200">leads the </span>
        <span begin="00:02.200" end="00:03.200">verse</span>
      </p>
      <p begin="00:03.400" end="00:06.500" ttm:agent="v2">
        <span begin="00:03.400" end="00:04.400">Right voice </span>
        <span begin="00:04.400" end="00:05.500">answers </span>
        <span begin="00:05.500" end="00:06.500">back</span>
      </p>
      <p begin="00:06.700" end="00:10.000" ttm:agent="v1">
        <span begin="00:06.700" end="00:08.000">Together </span>
        <span begin="00:08.000" end="00:10.000">in harmony</span>
      </p>
      <p begin="00:10.200" end="00:13.500" ttm:agent="v2">
        <span begin="00:10.200" end="00:11.800">Echoing </span>
        <span begin="00:11.800" end="00:13.500">forever</span>
      </p>
    </div>
  </body>
</tt>
"#;

const SAMPLE_BG_VOCAL: &str = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    xml:lang="en"
    itunes:timing="Word">
  <head>
    <metadata><ttm:agent type="person" xml:id="v1"/></metadata>
  </head>
  <body>
    <div>
      <p begin="00:00.300" end="00:04.000" ttm:agent="v1">
        <span begin="00:00.300" end="00:01.300">Main </span>
        <span begin="00:01.300" end="00:02.400">vocal </span>
        <span begin="00:02.400" end="00:03.500">line</span>
        <span ttm:role="x-bg">
          <span begin="00:02.200" end="00:03.000">(ooh </span>
          <span begin="00:03.000" end="00:04.000">yeah)</span>
        </span>
      </p>
      <p begin="00:04.200" end="00:08.000" ttm:agent="v1">
        <span ttm:role="x-bg">
          <span begin="00:04.200" end="00:05.200">(before main)</span>
        </span>
        <span begin="00:05.300" end="00:06.600">Pre-bg </span>
        <span begin="00:06.600" end="00:08.000">slides in</span>
      </p>
      <p begin="00:08.200" end="00:11.500" ttm:agent="v1">
        <span begin="00:08.200" end="00:09.800">Next line </span>
        <span begin="00:09.800" end="00:11.500">settles</span>
      </p>
    </div>
  </body>
</tt>
"#;

const SAMPLE_INTERLUDE_8S: &str = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    xml:lang="en"
    itunes:timing="Word">
  <head><metadata><ttm:agent type="person" xml:id="v1"/></metadata></head>
  <body>
    <div>
      <p begin="00:00.300" end="00:03.000" ttm:agent="v1">
        <span begin="00:00.300" end="00:01.600">Before the </span>
        <span begin="00:01.600" end="00:03.000">break</span>
      </p>
      <!-- 8.0s 间奏呼吸三点测试区间 (03.0s -> 11.0s) -->
      <p begin="00:11.000" end="00:14.200" ttm:agent="v1">
        <span begin="00:11.000" end="00:12.500">After the </span>
        <span begin="00:12.500" end="00:14.200">interlude</span>
      </p>
    </div>
  </body>
</tt>
"#;

const SAMPLE_UNSYNCED: &str = r#"
<tt xmlns="http://www.w3.org/ns/ttml" itunes:timing="None" xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions">
  <body>
    <div>
      <p>Unsynced plain-text reading mode</p>
      <p>Scroll freely with the mouse wheel or touchpad</p>
      <p>No blur distortion, no auto-align snap back</p>
      <p>Top feather fades in only after you scroll down</p>
      <p>Bottom feather stays crisp at the end of lyrics</p>
      <p>Line six for scrolling verification</p>
      <p>Line seven for scrolling verification</p>
      <p>Line eight for scrolling verification</p>
      <p>Line nine for scrolling verification</p>
      <p>Line ten for scrolling verification</p>
      <p>Line eleven for scrolling verification</p>
      <p>Line twelve for scrolling verification</p>
    </div>
  </body>
</tt>
"#;

#[derive(Clone, Copy)]
struct Scenario {
    label: &'static str,
    ttml: Option<&'static str>,
}

const SCENARIOS: [Scenario; 7] = [
    Scenario {
        label: "All-in-One",
        ttml: Some(SAMPLE_ALL_IN_ONE),
    },
    Scenario {
        label: "Word (CJK+Latin)",
        ttml: Some(SAMPLE_WORD_CJK_LATIN),
    },
    Scenario {
        label: "Duet (v1/v2)",
        ttml: Some(SAMPLE_DUET),
    },
    Scenario {
        label: "BG Vocal (x-bg)",
        ttml: Some(SAMPLE_BG_VOCAL),
    },
    Scenario {
        label: "8s Interlude",
        ttml: Some(SAMPLE_INTERLUDE_8S),
    },
    Scenario {
        label: "Unsynced",
        ttml: Some(SAMPLE_UNSYNCED),
    },
    Scenario {
        label: "Instrumental",
        ttml: None,
    },
];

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

fn format_ms(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}.{:01}", s / 60, s % 60, (ms % 1000) / 100)
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let custom_parsed: Option<Arc<ParsedLyrics>> = match args.ttml.as_deref() {
        Some(path) => {
            let src = std::fs::read_to_string(path)
                .with_context(|| format!("failed to read TTML {}", path.display()))?;
            Some(Arc::new(parse_ttml(&src).context("failed to parse TTML")?))
        }
        None => None,
    };

    let palette = match args.cover.as_deref() {
        Some(path) => extract_palette_from_cover(path)?,
        None => DynamicPalette::default_dark(),
    };

    let app = gtk::Application::builder()
        .application_id("io.github.hesper.LyricsDemo")
        .build();

    let speed = args.speed.clamp(0.1, 8.0);
    let init_start_ms = args.start_ms;
    let total_elapsed = Rc::new(Cell::new(0.0f64));
    let elapsed_out = Rc::clone(&total_elapsed);
    let final_stats = Rc::new(Cell::new(None));
    let final_stats_out = Rc::clone(&final_stats);
    let final_font_px = Rc::new(Cell::new(0.0f32));
    let final_font_out = Rc::clone(&final_font_px);

    app.connect_activate(move |app| {
        let initial_parsed = custom_parsed.clone().or_else(|| {
            SCENARIOS[0]
                .ttml
                .and_then(|src| parse_ttml(src).ok().map(Arc::new))
        });
        let initial_dur = initial_parsed
            .as_ref()
            .map(|p| p.duration_ms())
            .unwrap_or(18_000)
            .max(18_000);
        let clamped_start = init_start_ms.min(initial_dur);

        let clock = Arc::new(AtomicClockStore::new());
        let generation = Rc::new(Cell::new(1u64));
        let is_playing = Rc::new(Cell::new(true));
        let duration_ms = Rc::new(Cell::new(initial_dur));
        let anchor_pts_ms = Rc::new(Cell::new(clamped_start));
        let anchor_wall_us = Rc::new(Cell::new(glib::monotonic_time()));
        let paused_pts_ms = Rc::new(Cell::new(clamped_start));
        let suppress_seek_scale = Rc::new(Cell::new(false));

        let now_ns = anchor_wall_us.get().saturating_mul(1_000);
        publish_clock_anchor(&clock, generation.get(), clamped_start, now_ns, true);

        let lyrics_view = LyricsView::new(clock.clone());
        lyrics_view.set_palette(&palette);
        lyrics_view.set_immersive_style(true);
        lyrics_view.set_blend_plus_lighter(true);
        lyrics_view.set_lyrics(initial_parsed);
        lyrics_view.set_playing(true);

        let seek_adj = gtk::Adjustment::new(clamped_start as f64, 0.0, initial_dur as f64, 100.0, 1000.0, 0.0);
        let seek_scale = gtk::Scale::new(gtk::Orientation::Horizontal, Some(&seek_adj));
        seek_scale.set_hexpand(true);
        seek_scale.set_draw_value(false);
        let time_label = gtk::Label::new(Some(&format!(
            "{} / {}",
            format_ms(clamped_start),
            format_ms(initial_dur)
        )));

        let apply_seek = {
            let clock = Arc::clone(&clock);
            let gen_rc = Rc::clone(&generation);
            let pts = Rc::clone(&anchor_pts_ms);
            let wall = Rc::clone(&anchor_wall_us);
            let paused_pts = Rc::clone(&paused_pts_ms);
            let playing = Rc::clone(&is_playing);
            move |target_ms: u64| {
                let now_us = glib::monotonic_time();
                let next_gen = gen_rc.get() + 1;
                gen_rc.set(next_gen);
                pts.set(target_ms);
                paused_pts.set(target_ms);
                wall.set(now_us);
                publish_clock_anchor(&clock, next_gen, target_ms, now_us * 1_000, playing.get());
            }
        };

        {
            let apply_seek = apply_seek.clone();
            lyrics_view.connect_seek_requested(move |target_ms| {
                apply_seek(target_ms);
                println!("[demo] seek requested -> {target_ms} ms");
            });
        }

        {
            let apply_seek = apply_seek.clone();
            let sup = Rc::clone(&suppress_seek_scale);
            seek_scale.connect_value_changed(move |sc| {
                if !sup.get() {
                    apply_seek(sc.value().max(0.0) as u64);
                }
            });
        }

        // 顶部紧凑测试条（播放/暂停、重播、Blend、翻译、场景切换、Seek 条）
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        controls.set_margin_start(10);
        controls.set_margin_end(10);
        controls.set_margin_top(6);
        controls.set_margin_bottom(6);

        let play_btn = gtk::Button::with_label("Pause");
        {
            let lv = lyrics_view.clone();
            let playing = Rc::clone(&is_playing);
            let pts = Rc::clone(&anchor_pts_ms);
            let wall = Rc::clone(&anchor_wall_us);
            let paused_pts = Rc::clone(&paused_pts_ms);
            let gen_rc = Rc::clone(&generation);
            let clock = Arc::clone(&clock);
            let btn_ref = play_btn.clone();
            play_btn.connect_clicked(move |_| {
                let now_us = glib::monotonic_time();
                let next_play = !playing.get();
                playing.set(next_play);
                if next_play {
                    let resume_ms = paused_pts.get();
                    pts.set(resume_ms);
                    wall.set(now_us);
                    let next_gen = gen_rc.get() + 1;
                    gen_rc.set(next_gen);
                    publish_clock_anchor(&clock, next_gen, resume_ms, now_us * 1_000, true);
                    btn_ref.set_label("Pause");
                } else {
                    let elapsed = (((now_us - wall.get()).max(0) as f64) / 1000.0 * speed) as u64;
                    let cur = pts.get() + elapsed;
                    paused_pts.set(cur);
                    let next_gen = gen_rc.get() + 1;
                    gen_rc.set(next_gen);
                    publish_clock_anchor(&clock, next_gen, cur, now_us * 1_000, false);
                    btn_ref.set_label("Play");
                }
                lv.set_playing(next_play);
            });
        }
        controls.append(&play_btn);

        let restart_btn = gtk::Button::with_label("Restart");
        {
            let apply_seek = apply_seek.clone();
            restart_btn.connect_clicked(move |_| {
                apply_seek(0);
            });
        }
        controls.append(&restart_btn);

        let blend_btn = gtk::ToggleButton::with_label("Blend");
        blend_btn.set_active(true);
        {
            let lv = lyrics_view.clone();
            blend_btn.connect_toggled(move |b| {
                lv.set_blend_plus_lighter(b.is_active());
            });
        }
        controls.append(&blend_btn);

        let trans_btn = gtk::ToggleButton::with_label("Trans");
        trans_btn.set_active(true);
        {
            let lv = lyrics_view.clone();
            trans_btn.connect_toggled(move |b| {
                lv.set_show_translations(b.is_active());
            });
        }
        controls.append(&trans_btn);

        if custom_parsed.is_none() {
            let labels: Vec<&str> = SCENARIOS.iter().map(|s| s.label).collect();
            let dropdown = gtk::DropDown::from_strings(&labels);
            dropdown.set_selected(0);
            let lv = lyrics_view.clone();
            let dur_rc = Rc::clone(&duration_ms);
            let adj = seek_adj.clone();
            let apply_seek = apply_seek.clone();
            dropdown.connect_selected_notify(move |dd| {
                let idx = dd.selected() as usize;
                if let Some(sc) = SCENARIOS.get(idx) {
                    let parsed = sc.ttml.and_then(|s| parse_ttml(s).ok().map(Arc::new));
                    let d = parsed.as_ref().map(|p| p.duration_ms()).unwrap_or(18_000).max(12_000);
                    dur_rc.set(d);
                    adj.set_upper(d as f64);
                    lv.set_lyrics(parsed);
                    apply_seek(0);
                }
            });
            controls.append(&dropdown);
        }

        controls.append(&seek_scale);
        controls.append(&time_label);

        // 驱动虚拟时钟样本持续前进，模拟 PipeWire RT 快照更新
        let clock_tick = Arc::clone(&clock);
        let gen_tick = Rc::clone(&generation);
        let pts_tick = Rc::clone(&anchor_pts_ms);
        let wall_tick = Rc::clone(&anchor_wall_us);
        let playing_tick = Rc::clone(&is_playing);
        let dur_tick = Rc::clone(&duration_ms);
        let sup_tick = Rc::clone(&suppress_seek_scale);
        let adj_tick = seek_adj.clone();
        let lbl_tick = time_label.clone();
        glib::timeout_add_local(Duration::from_millis(20), move || {
            let total_d = dur_tick.get();
            if !playing_tick.get() {
                return glib::ControlFlow::Continue;
            }
            let now_us = glib::monotonic_time();
            let elapsed_ms = (((now_us - wall_tick.get()).max(0) as f64) / 1000.0 * speed) as u64;
            let current_ms = pts_tick.get() + elapsed_ms;
            let effective_ms = if current_ms >= total_d {
                let next_gen = gen_tick.get() + 1;
                gen_tick.set(next_gen);
                pts_tick.set(0);
                wall_tick.set(now_us);
                publish_clock_anchor(&clock_tick, next_gen, 0, now_us * 1_000, true);
                0
            } else {
                let frames = current_ms * 48;
                let base_frames = pts_tick.get() * 48;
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
                current_ms
            };
            sup_tick.set(true);
            adj_tick.set_value(effective_ms as f64);
            sup_tick.set(false);
            lbl_tick.set_label(&format!("{} / {}", format_ms(effective_ms), format_ms(total_d)));
            glib::ControlFlow::Continue
        });

        let bench_started = Instant::now();
        let lv_stats = lyrics_view.clone();
        let started_tick = bench_started;
        glib::timeout_add_local(Duration::from_secs(2), move || {
            let s = lv_stats.frame_latency_stats();
            if s.count > 0 {
                let elapsed_s = started_tick.elapsed().as_secs_f64().max(0.001);
                let fps = (s.count as f64) / elapsed_s;
                println!(
                    "[demo] fluid=64x64(oklab) blend=screen blur=progressive font={:.0}px frames={} fps={:.1} avg={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms over_target={} over_budget={} blur_downgraded={}",
                    lv_stats.main_font_px(),
                    s.count,
                    fps,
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

        // 严禁外套 GtkScrolledWindow：LyricsView 直接作为扩展内容挂载并自管滚动
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&controls);
        root.append(&lyrics_view);

        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Hesper AMLL Lyrics Demo (240Hz Benchmark)")
            .default_width(1120)
            .default_height(860)
            .child(&root)
            .build();

        let lv_close = lyrics_view.clone();
        let stats_cell = Rc::clone(&final_stats_out);
        let final_font_close = Rc::clone(&final_font_out);
        let elapsed_close = Rc::clone(&elapsed_out);
        window.connect_close_request(move |_| {
            stats_cell.set(Some(lv_close.frame_latency_stats()));
            final_font_close.set(lv_close.main_font_px());
            elapsed_close.set(bench_started.elapsed().as_secs_f64().max(0.001));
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
        let elapsed_s = total_elapsed.get().max(0.001);
        let fps = (s.count as f64) / elapsed_s;
        println!(
            "[demo-final] fluid=64x64(oklab) blend=screen blur=progressive font={:.0}px frames={} fps={:.1} avg={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms (target<{:.3}ms, budget<{:.3}ms) over_target={} over_budget={} blur_downgraded={}",
            final_font_px.get(),
            s.count,
            fps,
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
