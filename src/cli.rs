//! M1a / M1b 无头验收 CLI 子命令定义与执行器。

#[cfg(feature = "online")]
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "online")]
use am_api::amp::{AmpClient, default_http_client, wrapper_v2_onboarding_guide};
#[cfg(feature = "online")]
use am_api::auth::{
    AuthSessionManager, DeveloperTokenProvider, KeyringStore, parse_media_user_token_from_file,
    validate_media_user_token,
};
use am_audio::LocalPlaybackEngine;
use am_audio::pipewire_engine::format_strict_mismatch_advice;
#[cfg(feature = "online")]
use am_audio::{AudioDecoder, DecoderTrackSource, FfmpegDecoder};
#[cfg(feature = "online")]
use am_core::PlaybackError;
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

    /// 校验 developer-token 自动提取/覆盖、`oo7` 密钥环与账号订阅探测（可选直接试听 preview）
    #[cfg(feature = "online")]
    AuthCheck(AuthCheckArgs),

    /// 从外部浏览器导出的 Netscape `cookies.txt` 或裸 Token 安全写入 `oo7` 系统密钥环
    #[cfg(feature = "online")]
    ImportCookie(ImportCookieArgs),

    /// 播放 Apple Music 目录试听片段（未配置 Wrapper v2 时的明文兜底验证）
    #[cfg(feature = "online")]
    Preview(PreviewArgs),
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

#[cfg(feature = "online")]
#[derive(Debug, Args)]
pub struct AuthCheckArgs {
    /// 未登录时默认查询的区域 storefront（如 us / jp / hk）
    #[arg(long, default_value = "us")]
    pub storefront: String,

    /// 可选：顺便下载并播放指定曲目 ID 的官方试听片段 (`previews`)
    #[arg(long)]
    pub preview: Option<String>,

    /// 若触发试听播放，开启 Strict Bit-Perfect 校验
    #[arg(long)]
    pub strict: bool,

    /// 试听软件音量（0.0..=1.0）
    #[arg(long)]
    pub volume: Option<f32>,

    /// 试听最大播放秒数
    #[arg(long)]
    pub max_secs: Option<u64>,
}

#[cfg(feature = "online")]
#[derive(Debug, Args)]
pub struct ImportCookieArgs {
    /// 从外部浏览器导出的 Netscape `cookies.txt` 路径
    #[arg(required_unless_present = "token", conflicts_with = "token")]
    pub cookie_file: Option<PathBuf>,

    /// 直接粘贴导入 `media-user-token`（与 `cookie_file` 二选一）
    #[arg(long, required_unless_present = "cookie_file")]
    pub token: Option<String>,
}

#[cfg(feature = "online")]
#[derive(Debug, Args)]
pub struct PreviewArgs {
    /// 曲目所在区域 storefront（登录态默认采用账号所属区）
    #[arg(long)]
    pub storefront: Option<String>,

    /// 开启 Strict Bit-Perfect 校验
    #[arg(long)]
    pub strict: bool,

    /// 软件音量（0.0..=1.0）
    #[arg(long)]
    pub volume: Option<f32>,

    /// 最大播放秒数
    #[arg(long)]
    pub max_secs: Option<u64>,

    /// Apple Music 目录曲目 Adam ID（如 1440857781）
    pub song_id: String,
}

pub async fn run_smoke(cmd: SmokeCommand) -> Result<()> {
    match cmd {
        SmokeCommand::PlayLocal(args) => run_play_local(args).await,
        #[cfg(feature = "online")]
        SmokeCommand::AuthCheck(args) => run_auth_check(args).await,
        #[cfg(feature = "online")]
        SmokeCommand::ImportCookie(args) => run_import_cookie(args).await,
        #[cfg(feature = "online")]
        SmokeCommand::Preview(args) => run_preview(args).await,
    }
}

fn spawn_ctrl_c_token() -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_sig = Arc::clone(&cancel);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\n[signal] 收到 Ctrl-C，触发取消令牌优雅停播...");
            cancel_sig.store(true, Ordering::Release);
        }
    });
    cancel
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

    let cancel = spawn_ctrl_c_token();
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
                    .map(|t| {
                        format!(
                            "{} ({} {}ch {}bit/{}Hz)",
                            t.title, t.codec, t.channels, t.bit_depth, t.sample_rate_hz
                        )
                    })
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

#[cfg(feature = "online")]
fn build_online_amp_client(config: &HesperConfig) -> Result<AmpClient<KeyringStore>> {
    let http = default_http_client().context("初始化 HTTP 客户端失败")?;
    let dev_provider = Arc::new(DeveloperTokenProvider::from_config(http.clone(), config));
    let keyring = Arc::new(KeyringStore::new());
    let auth = Arc::new(AuthSessionManager::new(dev_provider, keyring));
    Ok(AmpClient::new(http, auth))
}

#[cfg(feature = "online")]
async fn run_auth_check(args: AuthCheckArgs) -> Result<()> {
    let (config, cfg_path) = HesperConfig::load_or_init().context("初始化 Hesper 配置失败")?;
    println!(
        "[config] path={} device_id={} wrapper_url={}",
        cfg_path.display(),
        config.device_id,
        config.wrapper_url
    );

    let amp = build_online_amp_client(&config)?;
    let dev = amp
        .auth()
        .developer_token(false)
        .await
        .context("获取 developer-token 失败")?;
    println!(
        "[auth] developer-token source={:?} token={} exp_unix={:?}",
        dev.source,
        dev.token.mask(),
        dev.exp_unix
    );

    let mut active_storefront = args.storefront.clone();
    match amp.auth().media_user_token().await {
        Ok(Some(mut_tok)) => {
            println!(
                "[auth] oo7 media-user-token=present token={}",
                mut_tok.mask()
            );
            match amp.fetch_account_status().await {
                Ok(acc) => {
                    active_storefront = acc.storefront.clone();
                    println!(
                        "[account] storefront={} subscription_active={} restrictions={:?}",
                        acc.storefront, acc.subscription_active, acc.restrictions
                    );
                }
                Err(e) => {
                    eprintln!("[account] 账号探测失败: {e}");
                }
            }
        }
        Ok(None) => {
            println!(
                "[auth] oo7 media-user-token=absent（尚未登录；可用 `hesper smoke import-cookie <cookies.txt>` 或 `--token <token>` 导入）"
            );
        }
        Err(e) => {
            eprintln!("[auth] 读取 oo7 密钥环失败: {e}");
            return Err(anyhow::anyhow!("{e}"));
        }
    }

    if let Some(song_id) = args.preview {
        play_preview_song(
            &amp,
            &config,
            &active_storefront,
            &song_id,
            args.strict || config.strict_bit_perfect,
            args.volume.unwrap_or(config.volume).clamp(0.0, 1.0),
            args.max_secs,
        )
        .await?;
    } else {
        println!(
            "\n[onboarding]\n{}",
            wrapper_v2_onboarding_guide(&config.wrapper_url, None)
        );
    }

    Ok(())
}

#[cfg(feature = "online")]
async fn run_import_cookie(args: ImportCookieArgs) -> Result<()> {
    let (config, _) = HesperConfig::load_or_init().context("初始化 Hesper 配置失败")?;
    let amp = build_online_amp_client(&config)?;

    let secret_tok = if let Some(path) = args.cookie_file {
        parse_media_user_token_from_file(&path)
            .with_context(|| format!("从 `{}` 解析 media-user-token 失败", path.display()))?
    } else if let Some(raw) = args.token {
        validate_media_user_token(&raw).context("校验手动输入 Token 失败")?
    } else {
        anyhow::bail!("必须提供 cookies.txt 路径或 --token");
    };

    amp.auth()
        .import_media_user_token(secret_tok.clone())
        .await
        .context("写入 oo7 系统密钥环失败")?;
    let reloaded = amp
        .auth()
        .media_user_token()
        .await
        .context("回读 oo7 系统密钥环失败")?;
    println!(
        "[keyring] 已写入并核验 oo7 密钥环 token={}",
        reloaded
            .as_ref()
            .map(|t| t.mask())
            .unwrap_or_else(|| "<missing>".to_string())
    );

    match amp.fetch_account_status().await {
        Ok(acc) => {
            println!(
                "[account] 验证通过 storefront={} subscription_active={} restrictions={:?}",
                acc.storefront, acc.subscription_active, acc.restrictions
            );
        }
        Err(e) => {
            eprintln!("[account] 注意：凭证已存入密钥环，但接口校验返回：{e}");
            return Err(anyhow::anyhow!("{e}"));
        }
    }
    Ok(())
}

#[cfg(feature = "online")]
async fn run_preview(args: PreviewArgs) -> Result<()> {
    let (config, _) = HesperConfig::load_or_init().context("初始化 Hesper 配置失败")?;
    let amp = build_online_amp_client(&config)?;

    let storefront = if let Some(sf) = args.storefront {
        sf
    } else if matches!(amp.auth().media_user_token().await, Ok(Some(_))) {
        match amp.fetch_account_status().await {
            Ok(acc) => acc.storefront,
            Err(_) => "us".to_string(),
        }
    } else {
        "us".to_string()
    };

    play_preview_song(
        &amp,
        &config,
        &storefront,
        &args.song_id,
        args.strict || config.strict_bit_perfect,
        args.volume.unwrap_or(config.volume).clamp(0.0, 1.0),
        args.max_secs,
    )
    .await
}

#[cfg(feature = "online")]
async fn play_preview_song(
    amp: &AmpClient<KeyringStore>,
    config: &HesperConfig,
    storefront: &str,
    song_id: &str,
    strict: bool,
    volume: f32,
    max_secs: Option<u64>,
) -> Result<()> {
    let song = amp
        .fetch_catalog_song(storefront, song_id)
        .await
        .with_context(|| format!("查询目录曲目 `{song_id}` (sf={storefront}) 失败"))?;

    println!(
        "[catalog] id={} title=\"{}\" artist=\"{}\" album=\"{}\" traits={:?}",
        song.id, song.name, song.artist_name, song.album_name, song.audio_traits
    );
    println!(
        "\n[onboarding]\n{}\n",
        wrapper_v2_onboarding_guide(&config.wrapper_url, Some(&song))
    );

    let preview = song
        .previews
        .first()
        .ok_or_else(|| anyhow::anyhow!("该曲目未提供明文 previews 试听 URL"))?;
    println!("[preview] 正在下载明文试听片段...");
    let bytes = amp
        .download_preview_bytes(&preview.url)
        .await
        .context("下载 preview 音频失败")?;
    println!(
        "[preview] 下载完成 ({} KiB)，送入 am-audio PipeWire 引擎播放...",
        bytes.len() / 1024
    );

    let cancel = spawn_ctrl_c_token();
    let engine = LocalPlaybackEngine::new(strict, volume)
        .map_err(|e| anyhow::anyhow!("初始化音频引擎失败: {e}"))?;
    let clock_reader = engine.clock_reader();

    let source = DecoderTrackSource {
        track_id: song.id.clone(),
        title: format!("{} [Preview]", song.name),
        artist: song.artist_name.clone(),
        album: song.album_name.clone(),
        start_pts_ms: 0,
        post_open_seek_ms: None,
        open_decoder: Box::new(move |tok| {
            let dec = FfmpegDecoder::open_reader(Cursor::new(bytes), Some("preview.m4a"), tok)
                .map_err(|e| PlaybackError::AudioFailure(e.to_string()))?;
            Ok(Box::new(dec) as Box<dyn AudioDecoder>)
        }),
    };

    let outcome = tokio::task::spawn_blocking(move || {
        engine.play_sources(
            vec![source],
            strict,
            volume,
            max_secs,
            cancel,
            |snap, pos_ms, buffered_frames| {
                let clk = clock_reader.read_snapshot();
                println!(
                    "[progress] track=\"{}\" driver_hz={} badge={} pos_ms={} gen={} buffered_frames={}",
                    snap.current_track
                        .as_ref()
                        .map(|t| t.title.as_str())
                        .unwrap_or("-"),
                    snap.driver_rate_hz,
                    format_badge(&snap.badge),
                    pos_ms,
                    clk.generation,
                    buffered_frames,
                );
            },
        )
    })
    .await
    .context("试听工作线程异常退出")?;

    match outcome {
        Ok(summary) => {
            if let Some(r) = summary.reports.first() {
                println!(
                    "\n=== M1b Preview 汇总 ===\n  * {} | {} {}bit/{}Hz | driver={}Hz | badge={} | last_pos={}ms",
                    r.track.title,
                    r.track.codec,
                    r.track.bit_depth,
                    r.track.sample_rate_hz,
                    r.driver_rate_hz,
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
