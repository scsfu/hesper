//! M1a 无头验收 CLI 子命令定义与执行器。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use am_audio::LocalPlaybackEngine;
use am_audio::pipewire_engine::format_strict_mismatch_advice;
use am_core::{BitPerfectBadge, HesperConfig};
use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "hesper",
    version,
    about = "Hesper 原生 Apple Music Linux 客户端"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<RootCommand>,
}

#[derive(Debug, Subcommand)]
pub enum RootCommand {
    /// 阶段性无头冒烟测试与硬件校验子命令（M1a/M1b）
    Smoke {
        #[command(subcommand)]
        action: SmokeCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum SmokeCommand {
    /// 播放本地无损文件序列，实时校验 PipeWire 动态切率、Driver 时钟与 Bit-Perfect 徽章
    PlayLocal(PlayLocalArgs),
}

#[derive(Debug, Args)]
pub struct PlayLocalArgs {
    /// 开启 Strict Bit-Perfect：切率失败、被占频或音量 != 100% 时立即报错停播
    #[arg(long)]
    pub strict: bool,

    /// 软件音量（0.0..=1.0；默认读取配置 1.0）
    #[arg(long)]
    pub volume: Option<f32>,

    /// 每首曲目最多播放秒数（可选，便于自动化脚本快速连切测试）
    #[arg(long)]
    pub max_secs: Option<u64>,

    /// 待按顺序播放的本地音频文件列表（如 44.1kHz 96kHz 192kHz ALAC/FLAC/WAV）
    #[arg(required = true)]
    pub files: Vec<PathBuf>,
}

pub async fn run_smoke(cmd: SmokeCommand) -> Result<()> {
    match cmd {
        SmokeCommand::PlayLocal(args) => run_play_local(args).await,
    }
}

async fn run_play_local(args: PlayLocalArgs) -> Result<()> {
    let (config, cfg_path) = HesperConfig::load_or_init().context("初始化 Hesper 配置失败")?;
    let strict = args.strict || config.strict_bit_perfect;
    let volume = args.volume.unwrap_or(config.volume).clamp(0.0, 1.0);

    println!(
        "[config] path={} device_id={} strict={} volume={:.2}",
        cfg_path.display(),
        config.device_id,
        strict,
        volume
    );

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_sig = Arc::clone(&cancel);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\n[signal] 收到 Ctrl-C，触发取消令牌优雅停播...");
            cancel_sig.store(true, Ordering::Release);
        }
    });

    let engine = LocalPlaybackEngine::new(strict, volume)
        .map_err(|e| anyhow::anyhow!("初始化音频引擎失败: {e}"))?;
    let clock_reader = engine.clock_reader();

    let files = args.files.clone();
    let max_secs = args.max_secs;
    let cancel_worker = Arc::clone(&cancel);

    let outcome = tokio::task::spawn_blocking(move || {
        engine.play_local_sequence(
            &files,
            strict,
            volume,
            max_secs,
            cancel_worker,
            |snap, pos_ms, buffered_frames| {
                let track = snap
                    .current_track
                    .as_ref()
                    .map(|t| format!("{} ({} {}ch {}bit/{}Hz)", t.title, t.codec, t.channels, t.bit_depth, t.sample_rate_hz))
                    .unwrap_or_else(|| "-".to_string());
                let clk = clock_reader.read_snapshot();
                println!(
                    "[progress] track=\"{}\" driver_hz={} allowed={:?} badge={} pos_ms={} gen={} buffered_frames={}",
                    track,
                    snap.driver_rate_hz,
                    snap.allowed_rates_hz,
                    format_badge(&snap.badge),
                    pos_ms,
                    clk.generation,
                    buffered_frames,
                );
            },
        )
    })
    .await
    .context("音频工作线程异常退出")?;

    match outcome {
        Ok(summary) => {
            println!(
                "\n=== M1a PlayLocal 汇总 ({} 首) ===",
                summary.reports.len()
            );
            for r in &summary.reports {
                println!(
                    "  * {} | {} {}bit/{}Hz | action={} | sink={} | driver={}Hz | allowed={:?} | badge={} | last_pos={}ms",
                    r.track.title,
                    r.track.codec,
                    r.track.bit_depth,
                    r.track.sample_rate_hz,
                    r.switch_action,
                    r.active_sink_name,
                    r.driver_rate_hz,
                    r.allowed_rates_hz,
                    format_badge(&r.badge),
                    r.last_position_ms,
                );
            }
            Ok(())
        }
        Err(err) => {
            eprintln!("\n[error] {}", format_strict_mismatch_advice(&err));
            Err(anyhow::anyhow!("{err}"))
        }
    }
}

fn format_badge(badge: &BitPerfectBadge) -> String {
    match badge {
        BitPerfectBadge::BitPerfect { rate_hz, bit_depth } => {
            format!("GREEN:BitPerfect({rate_hz}Hz/{bit_depth}bit)")
        }
        BitPerfectBadge::NonBitPerfect {
            track_hz,
            output_hz,
            reason,
        } => {
            format!("YELLOW:NonBitPerfect(track={track_hz}Hz->out={output_hz}Hz,{reason:?})")
        }
        BitPerfectBadge::PassthroughIec61937 { carrier_hz } => {
            format!("GREEN:PassthroughIec61937({carrier_hz}Hz)")
        }
        BitPerfectBadge::AtmosRendered { renderer } => {
            format!("ATMOS:{renderer}")
        }
        BitPerfectBadge::Inactive => "INACTIVE".to_string(),
    }
}
