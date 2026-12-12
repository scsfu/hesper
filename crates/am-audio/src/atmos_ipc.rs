//! M3 Dolby Atmos（E-AC-3 JOC）子进程隔离渲染（Omniphony `orender` / `harletty-bridge`）
//! 与 HDMI IEC 61937 E-AC-3 封装 / Pause Bursts 保活模块。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use am_core::{
    AtmosOutputMode, AudioFallbackEvent, AudioFallbackState, BitPerfectBadge, HesperConfig,
    NonBitPerfectReason,
};

/// 环境变量覆盖 `orender` 可执行文件路径。
pub const ENV_HESPER_ORENDER_BIN: &str = "HESPER_ORENDER_BIN";
/// 环境变量覆盖 `harletty-bridge` 可执行文件路径。
pub const ENV_HESPER_HARLETTY_BRIDGE_BIN: &str = "HESPER_HARLETTY_BRIDGE_BIN";

/// IEC 61937 帧同步字 Pa / Pb（小端 16-bit 表示）。
pub const IEC61937_SYNC_PA: u16 = 0xF872;
pub const IEC61937_SYNC_PB: u16 = 0x4E1F;
/// IEC 61937 Data-Type：E-AC-3（21 / 0x15）。
pub const IEC61937_PC_EAC3: u16 = 0x0015;
/// IEC 61937 Data-Type：Pause Burst（3 / 0x03）。
pub const IEC61937_PC_PAUSE: u16 = 0x0003;
/// E-AC-3 IEC 61937 标准突发周期字节数（1536 立体声 16-bit 帧 = 6144 字节）。
pub const IEC61937_EAC3_BURST_BYTES: usize = 6144;
/// E-AC-3 48 kHz 基准对应的 4x IEC 61937 载波采样率。
pub const IEC61937_EAC3_CARRIER_HZ: u32 = 192_000;

/// 单次 `orender` IPC 写入或读取等待上限，防止子进程卡死阻塞音频线程。
const ORENDER_IO_TIMEOUT: Duration = Duration::from_secs(2);
/// `orender` 取消令牌轮询间隔。
const ORENDER_CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(15);
/// `orender` 通道有界容量，避免内存无界增长同时防止读写互锁。
const ORENDER_PIPE_QUEUE_DEPTH: usize = 16;

/// Omniphony 官方 `coord_mode: "cartesian"` 扬声器坐标条目。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeakerCoordSpec {
    pub name: &'static str,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub spatialize: bool,
}

impl SpeakerCoordSpec {
    const fn spk(name: &'static str, x: f32, y: f32, z: f32) -> Self {
        Self {
            name,
            x,
            y,
            z,
            spatialize: true,
        }
    }

    const fn lfe(x: f32, y: f32, z: f32) -> Self {
        Self {
            name: "LFE",
            x,
            y,
            z,
            spatialize: false,
        }
    }
}

const PRESET_2_0: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
];

const PRESET_2_1: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::lfe(0.0, 1.0, 0.0),
];

const PRESET_4_0: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("BL", -1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("BR", 1.0, -1.0, 0.0),
];

const PRESET_4_1: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::lfe(0.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("BL", -1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("BR", 1.0, -1.0, 0.0),
];

const PRESET_5_0: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("C", 0.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("BL", -1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("BR", 1.0, -1.0, 0.0),
];

const PRESET_5_1: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("C", 0.0, 1.0, 0.0),
    SpeakerCoordSpec::lfe(1.0, 1.0, -0.5),
    SpeakerCoordSpec::spk("BL", -1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("BR", 1.0, -1.0, 0.0),
];

const PRESET_6_1: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("C", 0.0, 1.0, 0.0),
    SpeakerCoordSpec::lfe(1.0, 1.0, -0.5),
    SpeakerCoordSpec::spk("SL", -1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("SR", 1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("RC", 0.0, -1.0, 0.0),
];

const PRESET_7_1: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("C", 0.0, 1.0, 0.0),
    SpeakerCoordSpec::lfe(1.0, 1.0, -0.5),
    SpeakerCoordSpec::spk("SL", -1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("SR", 1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("BL", -1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("BR", 1.0, -1.0, 0.0),
];

const PRESET_5_1_2: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("C", 0.0, 1.0, 0.0),
    SpeakerCoordSpec::lfe(1.0, 1.0, -0.5),
    SpeakerCoordSpec::spk("BL", -1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("BR", 1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("TFL", -1.0, 1.0, 1.0),
    SpeakerCoordSpec::spk("TFR", 1.0, 1.0, 1.0),
];

const PRESET_7_1_2: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("C", 0.0, 1.0, 0.0),
    SpeakerCoordSpec::lfe(1.0, 1.0, -0.5),
    SpeakerCoordSpec::spk("SL", -1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("SR", 1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("BL", -1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("BR", 1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("TFL", -1.0, 1.0, 1.0),
    SpeakerCoordSpec::spk("TFR", 1.0, 1.0, 1.0),
];

const PRESET_7_1_4: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("C", 0.0, 1.0, 0.0),
    SpeakerCoordSpec::lfe(1.0, 1.0, -1.0),
    SpeakerCoordSpec::spk("BL", -1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("BR", 1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("SL", -1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("SR", 1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("TFL", -1.0, 1.0, 1.0),
    SpeakerCoordSpec::spk("TFR", 1.0, 1.0, 1.0),
    SpeakerCoordSpec::spk("TBL", -1.0, -1.0, 1.0),
    SpeakerCoordSpec::spk("TBR", 1.0, -1.0, 1.0),
];

const PRESET_9_1_6: &[SpeakerCoordSpec] = &[
    SpeakerCoordSpec::spk("FL", -1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("FR", 1.0, 1.0, 0.0),
    SpeakerCoordSpec::spk("C", 0.0, 1.0, 0.0),
    SpeakerCoordSpec::lfe(1.0, 1.0, -0.5),
    SpeakerCoordSpec::spk("FWL", -1.0, 0.5, 0.0),
    SpeakerCoordSpec::spk("FWR", 1.0, 0.5, 0.0),
    SpeakerCoordSpec::spk("SL", -1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("SR", 1.0, 0.0, 0.0),
    SpeakerCoordSpec::spk("BL", -1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("BR", 1.0, -1.0, 0.0),
    SpeakerCoordSpec::spk("TFL", -1.0, 1.0, 1.0),
    SpeakerCoordSpec::spk("TFR", 1.0, 1.0, 1.0),
    SpeakerCoordSpec::spk("TSL", -1.0, 0.0, 1.0),
    SpeakerCoordSpec::spk("TSR", 1.0, 0.0, 1.0),
    SpeakerCoordSpec::spk("TBL", -1.0, -1.0, 1.0),
    SpeakerCoordSpec::spk("TBR", 1.0, -1.0, 1.0),
];

/// 返回 `mgth/Omniphony` 官方 12 套扬声器笛卡尔布局预设（双耳模式返回 `None`）。
pub fn builtin_speaker_preset(mode: AtmosOutputMode) -> Option<&'static [SpeakerCoordSpec]> {
    match mode {
        AtmosOutputMode::Binaural => None,
        AtmosOutputMode::Speakers2_0 => Some(PRESET_2_0),
        AtmosOutputMode::Speakers2_1 => Some(PRESET_2_1),
        AtmosOutputMode::Speakers4_0 => Some(PRESET_4_0),
        AtmosOutputMode::Speakers4_1 => Some(PRESET_4_1),
        AtmosOutputMode::Speakers5_0 => Some(PRESET_5_0),
        AtmosOutputMode::Speakers5_1 => Some(PRESET_5_1),
        AtmosOutputMode::Speakers6_1 => Some(PRESET_6_1),
        AtmosOutputMode::Speakers7_1 => Some(PRESET_7_1),
        AtmosOutputMode::Speakers5_1_2 => Some(PRESET_5_1_2),
        AtmosOutputMode::Speakers7_1_2 => Some(PRESET_7_1_2),
        AtmosOutputMode::Speakers7_1_4 => Some(PRESET_7_1_4),
        AtmosOutputMode::Speakers9_1_6 => Some(PRESET_9_1_6),
    }
}

/// 将扬声器坐标表序列化为 `mgth/Omniphony` 官方 `coord_mode: "cartesian"` YAML 格式。
pub fn format_omniphony_layout_yaml(specs: &[SpeakerCoordSpec]) -> String {
    let mut out = String::from("radius_m: 1.0\nspeakers:\n");
    for s in specs {
        out.push_str(&format!(
            "  - name: \"{}\"\n    coord_mode: \"cartesian\"\n    x: {:.1}\n    y: {:.1}\n    z: {:.1}\n    spatialize: {}\n",
            s.name, s.x, s.y, s.z, s.spatialize
        ));
    }
    out
}

/// 统计扬声器布局 YAML 中的声道条目数（解析 `- name:` 项）。
pub fn count_yaml_layout_channels(yaml: &str) -> Option<u16> {
    let count = yaml
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("- name:"))
        .count();
    u16::try_from(count).ok().filter(|&n| n > 0)
}

/// 查找系统或本地 `orender` 安装附带的官方扬声器布局文件 `<mode>.yaml`。
pub fn find_system_speaker_layout(
    mode: AtmosOutputMode,
    orender_bin: Option<&Path>,
) -> Option<PathBuf> {
    let key = mode.layout_key()?;
    let filename = format!("{key}.yaml");
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(bin) = orender_bin
        && let Some(bin_dir) = bin.parent()
    {
        candidates.push(bin_dir.join("layouts").join(&filename));
        candidates.push(bin_dir.join("../share/omniphony/layouts").join(&filename));
        candidates.push(bin_dir.join("../layouts").join(&filename));
    }
    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME") {
        let trimmed = xdg_data.trim();
        if !trimmed.is_empty() {
            candidates.push(
                PathBuf::from(trimmed)
                    .join("omniphony/layouts")
                    .join(&filename),
            );
        }
    }
    for sys_dir in [
        "/usr/local/share/omniphony/layouts",
        "/usr/share/omniphony/layouts",
        "/usr/local/share/orender/layouts",
        "/usr/share/orender/layouts",
    ] {
        candidates.push(Path::new(sys_dir).join(&filename));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 解析目标扬声器模式的布局文件：
/// 1. 若存在托管自定义布局 `$XDG_DATA_HOME/hesper/layouts/custom.yaml`，优先使用；
/// 2. 否则查找系统/本地安装的 Omniphony 官方布局文件；
/// 3. 若未找到，自动将内置官方 `coord_mode: "cartesian"` 布局写入 `$XDG_CACHE_HOME/hesper/layouts/<mode>.yaml`。
pub fn resolve_or_materialize_speaker_layout(
    mode: AtmosOutputMode,
    orender_bin: Option<&Path>,
    data_dir: Option<&Path>,
    cache_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let Some(key) = mode.layout_key() else {
        return Err("双耳模式不使用扬声器布局 YAML".to_string());
    };
    if let Some(dir) = data_dir {
        let custom = dir.join("layouts").join("custom.yaml");
        if custom.is_file() {
            return Ok(custom);
        }
    }
    if let Some(system_layout) = find_system_speaker_layout(mode, orender_bin) {
        return Ok(system_layout);
    }
    let specs =
        builtin_speaker_preset(mode).ok_or_else(|| format!("未找到扬声器预设 {key} 的内置坐标"))?;
    let yaml = format_omniphony_layout_yaml(specs);
    let cache_root = match cache_dir {
        Some(dir) => dir.to_path_buf(),
        None => HesperConfig::default_cache_dir()
            .map_err(|e| format!("无法解析缓存目录以写入扬声器布局: {e}"))?,
    };
    let out_dir = cache_root.join("layouts");
    std::fs::create_dir_all(&out_dir)
        .map_err(|e| format!("创建扬声器布局缓存目录失败 ({}): {e}", out_dir.display()))?;
    let out_path = out_dir.join(format!("{key}.yaml"));
    if std::fs::read_to_string(&out_path).ok().as_deref() != Some(yaml.as_str()) {
        std::fs::write(&out_path, yaml.as_bytes())
            .map_err(|e| format!("写入内置扬声器布局失败 ({}): {e}", out_path.display()))?;
    }
    Ok(out_path)
}

/// 面向当前配置的 `orender` 启动参数与输出声道规划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrenderLaunchPlan {
    pub args: Vec<String>,
    pub output_channels: u16,
    pub resolved_hrtf: Option<PathBuf>,
    pub resolved_layout: Option<PathBuf>,
}

fn escape_yaml_double_quoted(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

fn binaural_config_yaml(sofa: Option<&Path>) -> String {
    let mut config = String::from("render:\n  binaural:\n    output_mode: binaural\n");
    if let Some(sofa) = sofa {
        config.push_str(&format!(
            "    hrir_source: sofa\n    sofa_path: \"{}\"\n",
            escape_yaml_double_quoted(&sofa.to_string_lossy())
        ));
    }
    config
}

/// 根据 [`AtmosOutputMode`]、托管自定义 `.sofa` / `.yaml` 与 `orender` 内置双耳/官方布局生成启动参数。
pub fn build_orender_launch_plan(
    mode: AtmosOutputMode,
    discovery: &OrenderDiscovery,
    data_dir: Option<&Path>,
    cache_dir: Option<&Path>,
) -> Result<OrenderLaunchPlan, String> {
    let default_data = if data_dir.is_none() {
        HesperConfig::default_data_dir().ok()
    } else {
        None
    };
    let eff_data = data_dir.or(default_data.as_deref());
    let default_cache = if cache_dir.is_none() {
        HesperConfig::default_cache_dir().ok()
    } else {
        None
    };
    let eff_cache = cache_dir.or(default_cache.as_deref());

    if mode.is_binaural() {
        let resolved_hrtf = eff_data
            .map(|d| d.join("hrtf").join("custom.sofa"))
            .filter(|p| p.is_file());

        let Some(cache_root) = eff_cache else {
            return Ok(OrenderLaunchPlan {
                args: Vec::new(),
                output_channels: 2,
                resolved_hrtf,
                resolved_layout: None,
            });
        };
        std::fs::create_dir_all(cache_root).map_err(|e| {
            format!(
                "创建 orender 配置缓存目录失败 ({}): {e}",
                cache_root.display()
            )
        })?;
        let cfg_path = cache_root.join("orender-binaural.yaml");
        let cfg_yaml = binaural_config_yaml(resolved_hrtf.as_deref());
        if std::fs::read_to_string(&cfg_path).ok().as_deref() != Some(cfg_yaml.as_str()) {
            std::fs::write(&cfg_path, cfg_yaml.as_bytes())
                .map_err(|e| format!("写入 orender 双耳配置失败 ({}): {e}", cfg_path.display()))?;
        }
        Ok(OrenderLaunchPlan {
            args: vec![
                "--config".to_string(),
                cfg_path.to_string_lossy().into_owned(),
            ],
            output_channels: 2,
            resolved_hrtf,
            resolved_layout: None,
        })
    } else {
        let layout_path = resolve_or_materialize_speaker_layout(
            mode,
            discovery.orender_path.as_deref(),
            eff_data,
            eff_cache,
        )?;
        let output_channels = std::fs::read_to_string(&layout_path)
            .ok()
            .and_then(|raw| count_yaml_layout_channels(&raw))
            .unwrap_or_else(|| mode.channel_count());
        Ok(OrenderLaunchPlan {
            args: vec![
                "--enable-vbap".to_string(),
                "--speaker-layout".to_string(),
                layout_path.to_string_lossy().into_owned(),
            ],
            output_channels,
            resolved_hrtf: None,
            resolved_layout: Some(layout_path),
        })
    }
}

/// Omniphony 外部组件探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrenderDiscovery {
    pub orender_path: Option<PathBuf>,
    pub harletty_bridge_path: Option<PathBuf>,
}

impl OrenderDiscovery {
    /// 按环境变量优先、其次 `PATH` 顺序探测 `orender` 与 `harletty-bridge`。
    pub fn probe() -> Self {
        Self {
            orender_path: find_binary(ENV_HESPER_ORENDER_BIN, "orender"),
            harletty_bridge_path: find_binary(ENV_HESPER_HARLETTY_BRIDGE_BIN, "harletty-bridge"),
        }
    }

    /// 仅当 `orender` 存在时才允许进入子进程渲染（`harletty-bridge` 按需协同）。
    pub fn is_ready(&self) -> bool {
        self.orender_path.is_some()
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_binary(env_key: &str, default_name: &str) -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var(env_key) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if is_executable_file(&p) {
                return Some(p);
            }
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(default_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// 将 `orender` 输出的 `F32LE` 样本无溢出量化为 PipeWire 环形缓冲使用的 `S32LE`（`i32`）。
#[inline]
pub fn f32_to_s32le(sample: f32) -> i32 {
    if !sample.is_finite() {
        return 0;
    }
    let clamped = sample.clamp(-1.0, 1.0);
    if clamped >= 1.0 {
        i32::MAX
    } else if clamped <= -1.0 {
        i32::MIN
    } else {
        (clamped * (i32::MAX as f32)) as i32
    }
}

/// 批量将 `F32LE` 字节切片转换为交错 `S32LE` 样本。
pub fn decode_f32le_bytes_to_s32le(raw_f32le: &[u8], out: &mut Vec<i32>) {
    let count = raw_f32le.len() / 4;
    out.clear();
    out.reserve(count);
    for chunk in raw_f32le.as_chunks::<4>().0 {
        let f = f32::from_le_bytes(*chunk);
        out.push(f32_to_s32le(f));
    }
}

/// 流式 `F32LE -> S32LE` 字节分帧解码器：保留跨次 `read()` 的 0..3 字节残余，杜绝采样错位。
#[derive(Default)]
struct F32LeStreamDecoder {
    rem: [u8; 4],
    rem_len: usize,
}

impl F32LeStreamDecoder {
    fn decode_chunk(&mut self, incoming: &[u8], out: &mut Vec<i32>) {
        out.clear();
        if incoming.is_empty() {
            return;
        }
        let total = self.rem_len + incoming.len();
        out.reserve(total / 4);

        let mut slice = incoming;
        if self.rem_len > 0 {
            let need = 4 - self.rem_len;
            if slice.len() < need {
                self.rem[self.rem_len..self.rem_len + slice.len()].copy_from_slice(slice);
                self.rem_len += slice.len();
                return;
            }
            self.rem[self.rem_len..4].copy_from_slice(&slice[..need]);
            out.push(f32_to_s32le(f32::from_le_bytes(self.rem)));
            self.rem_len = 0;
            slice = &slice[need..];
        }

        let (chunks, tail) = slice.as_chunks::<4>();
        for chunk in chunks {
            out.push(f32_to_s32le(f32::from_le_bytes(*chunk)));
        }
        if !tail.is_empty() {
            self.rem[..tail.len()].copy_from_slice(tail);
            self.rem_len = tail.len();
        }
    }
}

/// `orender` IPC 交互错误类型（明确区分用户切歌取消与子进程故障）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrenderIoError {
    Cancelled,
    Failed(String),
}

/// 受控生命周期的 `orender` 独立子进程句柄：
/// - 独立 stdin 写线程与 stdout 读线程通过有界通道隔离，避免读写管道互锁与音频线程阻塞；
/// - 支持取消令牌中断与超时保护；
/// - `shutdown()` / `Drop` 时主动关闭管道、`kill` + `wait` 回收子进程并 join 后台线程，防止僵尸进程与句柄泄漏。
pub struct OrenderSubprocess {
    child: Mutex<Option<Child>>,
    stdin_tx: Option<mpsc::SyncSender<Vec<u8>>>,
    stdin_err: Arc<Mutex<Option<String>>>,
    stdin_thread: Option<JoinHandle<()>>,
    stdout_rx: mpsc::Receiver<Result<Vec<i32>, String>>,
    stdout_thread: Option<JoinHandle<()>>,
}

impl OrenderSubprocess {
    /// 启动独立 `orender` 子进程，输入 E-AC-3 JOC 原始帧并输出 48 kHz `F32LE` PCM。
    pub fn spawn(orender_bin: &Path, extra_args: &[&str]) -> Result<Self, String> {
        let mut cmd = Command::new(orender_bin);
        cmd.args(extra_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 orender 子进程失败 ({}): {e}", orender_bin.display()))?;
        let Some(mut stdin) = child.stdin.take() else {
            reap_child(&mut child);
            return Err("无法获取 orender stdin 管道".to_string());
        };
        let Some(mut stdout) = child.stdout.take() else {
            drop(stdin);
            reap_child(&mut child);
            return Err("无法获取 orender stdout 管道".to_string());
        };

        let (stdin_tx, stdin_rx) = mpsc::sync_channel::<Vec<u8>>(ORENDER_PIPE_QUEUE_DEPTH);
        let stdin_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let stdin_err_worker = Arc::clone(&stdin_err);
        let stdin_thread = std::thread::Builder::new()
            .name("hesper-orender-in".to_string())
            .spawn(move || {
                while let Ok(frame) = stdin_rx.recv() {
                    if let Err(e) = stdin.write_all(&frame) {
                        if let Ok(mut guard) = stdin_err_worker.lock() {
                            *guard = Some(format!("写入 orender stdin 失败: {e}"));
                        }
                        break;
                    }
                }
                drop(stdin);
            })
            .map_err(|e| {
                reap_child(&mut child);
                format!("启动 orender stdin 线程失败: {e}")
            })?;

        let (stdout_tx, stdout_rx) =
            mpsc::sync_channel::<Result<Vec<i32>, String>>(ORENDER_PIPE_QUEUE_DEPTH);
        let stdout_thread = match std::thread::Builder::new()
            .name("hesper-orender-out".to_string())
            .spawn(move || {
                let mut raw_buf = vec![0u8; 32 * 1024];
                let mut decoder = F32LeStreamDecoder::default();
                loop {
                    match stdout.read(&mut raw_buf) {
                        Ok(0) => {
                            let _ = stdout_tx
                                .send(Err("orender stdout EOF（子进程已关闭输出）".to_string()));
                            break;
                        }
                        Ok(n) => {
                            let mut samples = Vec::new();
                            decoder.decode_chunk(&raw_buf[..n], &mut samples);
                            if !samples.is_empty() && stdout_tx.send(Ok(samples)).is_err() {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            let _ = stdout_tx.send(Err(format!("读取 orender stdout 失败: {e}")));
                            break;
                        }
                    }
                }
                drop(stdout);
            }) {
            Ok(handle) => handle,
            Err(e) => {
                drop(stdin_tx);
                reap_child(&mut child);
                let _ = stdin_thread.join();
                return Err(format!("启动 orender stdout 线程失败: {e}"));
            }
        };

        Ok(Self {
            child: Mutex::new(Some(child)),
            stdin_tx: Some(stdin_tx),
            stdin_err,
            stdin_thread: Some(stdin_thread),
            stdout_rx,
            stdout_thread: Some(stdout_thread),
        })
    }

    /// 喂入一帧 E-AC-3 JOC 码流（可响应取消令牌且具备超时上限）。
    pub fn write_eac3_frame_cancellable(
        &mut self,
        frame: &[u8],
        cancel: Option<&AtomicBool>,
    ) -> Result<(), OrenderIoError> {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(OrenderIoError::Cancelled);
        }
        if let Some(reason) = self.take_stdin_error() {
            return Err(OrenderIoError::Failed(reason));
        }
        if let Some(exit_reason) = self.check_exited() {
            return Err(OrenderIoError::Failed(exit_reason));
        }
        let Some(tx) = self.stdin_tx.as_ref() else {
            return Err(OrenderIoError::Failed(
                "orender stdin 通道已关闭".to_string(),
            ));
        };

        let mut payload = frame.to_vec();
        let deadline = Instant::now() + ORENDER_IO_TIMEOUT;
        loop {
            match tx.try_send(payload) {
                Ok(()) => return Ok(()),
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    let reason = self
                        .take_stdin_error()
                        .or_else(|| self.check_exited())
                        .unwrap_or_else(|| "orender stdin 写入线程已断开".to_string());
                    return Err(OrenderIoError::Failed(reason));
                }
                Err(mpsc::TrySendError::Full(returned)) => {
                    payload = returned;
                    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                        return Err(OrenderIoError::Cancelled);
                    }
                    if let Some(exit_reason) = self.check_exited() {
                        return Err(OrenderIoError::Failed(exit_reason));
                    }
                    if Instant::now() >= deadline {
                        return Err(OrenderIoError::Failed(
                            "写入 orender stdin 超时（子进程可能已卡死）".to_string(),
                        ));
                    }
                    std::thread::sleep(ORENDER_CANCEL_POLL_INTERVAL);
                }
            }
        }
    }

    /// 兼容旧调用方的同步写入包装。
    pub fn write_eac3_frame(&mut self, frame: &[u8]) -> Result<(), String> {
        self.write_eac3_frame_cancellable(frame, None)
            .map_err(|e| match e {
                OrenderIoError::Cancelled => "orender 写入已取消".to_string(),
                OrenderIoError::Failed(msg) => msg,
            })
    }

    /// 读取渲染后的 `S32LE` PCM（支持取消令牌与超时上限，避免音频线程无限阻塞）。
    pub fn read_rendered_s32le_cancellable(
        &mut self,
        out: &mut Vec<i32>,
        cancel: Option<&AtomicBool>,
    ) -> Result<usize, OrenderIoError> {
        out.clear();
        let deadline = Instant::now() + ORENDER_IO_TIMEOUT;
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(OrenderIoError::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(OrenderIoError::Failed(
                    "读取 orender stdout 超时（子进程无响应）".to_string(),
                ));
            }
            let wait = remaining.min(ORENDER_CANCEL_POLL_INTERVAL);
            match self.stdout_rx.recv_timeout(wait) {
                Ok(Ok(mut chunk)) => {
                    out.append(&mut chunk);
                    // 非阻塞收集同一批次已就绪的后续样本，降低通道滞留
                    while let Ok(Ok(mut extra)) = self.stdout_rx.try_recv() {
                        out.append(&mut extra);
                    }
                    return Ok(out.len());
                }
                Ok(Err(reason)) => return Err(OrenderIoError::Failed(reason)),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(exit_reason) = self.check_exited() {
                        // 子进程退出后尝试排空可能已到达通道的最后错误/数据
                        if let Ok(Ok(mut last)) = self.stdout_rx.try_recv()
                            && !last.is_empty()
                        {
                            out.append(&mut last);
                            return Ok(out.len());
                        }
                        return Err(OrenderIoError::Failed(exit_reason));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let reason = self
                        .check_exited()
                        .unwrap_or_else(|| "orender stdout 读线程已断开".to_string());
                    return Err(OrenderIoError::Failed(reason));
                }
            }
        }
    }

    /// 兼容旧调用方的同步读取包装。
    pub fn read_rendered_s32le(
        &mut self,
        _raw_buf: &mut [u8],
        out: &mut Vec<i32>,
    ) -> Result<usize, String> {
        self.read_rendered_s32le_cancellable(out, None)
            .map_err(|e| match e {
                OrenderIoError::Cancelled => "orender 读取已取消".to_string(),
                OrenderIoError::Failed(msg) => msg,
            })
    }

    /// 非阻塞检查子进程是否已异常退出。
    pub fn check_exited(&self) -> Option<String> {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let child = guard.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => {
                *guard = None;
                Some(format!("orender 子进程已退出: {status}"))
            }
            Ok(None) => None,
            Err(e) => Some(format!("查询 orender 子进程状态失败: {e}")),
        }
    }

    /// 主动终止并回收 `orender` 子进程及配套 I/O 线程（幂等）。
    pub fn shutdown(&mut self) {
        // 先关闭 stdin 发送端，释放写入管道
        drop(self.stdin_tx.take());
        // 终止并回收子进程，使阻塞在 stdin/stdout 上的管道立即以 EPIPE/EOF 返回
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            reap_child(&mut child);
        }
        // 回收读写线程，确保退出前零线程/FD 泄漏
        if let Some(handle) = self.stdin_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
    }

    fn take_stdin_error(&self) -> Option<String> {
        self.stdin_err
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }
}

fn reap_child(child: &mut Child) {
    match child.try_wait() {
        Ok(Some(_)) => {}
        _ => {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for OrenderSubprocess {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// HDMI IEC 61937 E-AC-3 封装器与 Pause Bursts 保活生成器。
pub struct Iec61937Packer;

impl Iec61937Packer {
    /// 将单帧 E-AC-3 负载封装为 6144 字节标准 IEC 61937 突发块（`Pd` 以字节计，符合 E-AC-3 规范）。
    pub fn pack_eac3_burst(payload: &[u8]) -> Result<Vec<u8>, String> {
        const HEADER_BYTES: usize = 8;
        let max_payload = IEC61937_EAC3_BURST_BYTES - HEADER_BYTES;
        if payload.is_empty() || payload.len() > max_payload {
            return Err(format!(
                "E-AC-3 负载长度非法: {}（允许 1..={} 字节）",
                payload.len(),
                max_payload
            ));
        }

        let mut burst = vec![0u8; IEC61937_EAC3_BURST_BYTES];
        burst[0..2].copy_from_slice(&IEC61937_SYNC_PA.to_le_bytes());
        burst[2..4].copy_from_slice(&IEC61937_SYNC_PB.to_le_bytes());
        burst[4..6].copy_from_slice(&IEC61937_PC_EAC3.to_le_bytes());
        burst[6..8].copy_from_slice(&(payload.len() as u16).to_le_bytes());

        // IEC 61937 16-bit 字序字节交换（大端比特流 -> 16-bit LE 载波）
        let mut dst = HEADER_BYTES;
        let mut i = 0;
        while i + 1 < payload.len() {
            burst[dst] = payload[i + 1];
            burst[dst + 1] = payload[i];
            dst += 2;
            i += 2;
        }
        if i < payload.len() {
            burst[dst] = 0;
            burst[dst + 1] = payload[i];
        }
        Ok(burst)
    }

    /// 生成暂停/空闲期 HDMI AVR 保活用的 IEC 61937 Pause Burst（`Pc = 0x0003`，防功放掉锁爆音）。
    pub fn build_pause_burst() -> Vec<u8> {
        let mut burst = vec![0u8; IEC61937_EAC3_BURST_BYTES];
        burst[0..2].copy_from_slice(&IEC61937_SYNC_PA.to_le_bytes());
        burst[2..4].copy_from_slice(&IEC61937_SYNC_PB.to_le_bytes());
        burst[4..6].copy_from_slice(&IEC61937_PC_PAUSE.to_le_bytes());
        burst[6..8].copy_from_slice(&0u16.to_le_bytes());
        burst
    }
}

/// 将 IEC 61937 16-bit LE 突发块映射为 32-bit 槽位序列（高 16 位承载字序），供环形缓冲统一传输。
pub fn iec61937_burst_to_s32le_slots(burst: &[u8], out: &mut Vec<i32>) {
    out.clear();
    out.reserve(burst.len() / 2);
    for pair in burst.as_chunks::<2>().0 {
        let word = u16::from_le_bytes(*pair);
        out.push(((word as i16) as i32) << 16);
    }
}

/// 将 `AudioFallbackState` 确定性映射为 M3 UI 状态徽章。
pub fn badge_for_atmos_fallback(state: &AudioFallbackState) -> BitPerfectBadge {
    match state {
        AudioFallbackState::PassthroughIec61937 => BitPerfectBadge::PassthroughIec61937 {
            carrier_hz: IEC61937_EAC3_CARRIER_HZ,
        },
        AudioFallbackState::AtmosSubprocessOrender => BitPerfectBadge::AtmosRendered {
            renderer: "Omniphony orender".to_string(),
        },
        AudioFallbackState::CoreEac3PcmFallback { .. } => BitPerfectBadge::NonBitPerfect {
            track_hz: 48_000,
            output_hz: 48_000,
            reason: NonBitPerfectReason::AtmosDownmixed,
        },
        AudioFallbackState::DetectingCapabilities | AudioFallbackState::HiResPcmDirect { .. } => {
            BitPerfectBadge::Inactive
        }
    }
}

/// M3 Atmos 数据包泵出结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtmosPumpOutput {
    /// 已封装为 6144 字节 IEC 61937 E-AC-3 突发块（直通至 HDMI Sink）。
    Iec61937Burst(Vec<u8>),
    /// 已由 `orender` 子进程渲染为 48 kHz `S32LE` PCM 交错样本。
    RenderedPcmS32(Vec<i32>),
    /// 需交由 FFmpeg 5.1 Core 软解回退路径处理。
    FallbackToFfmpegCore { reason: String },
    /// 当前播放任务已被取消（切歌 / 停止 / 退出）。
    Cancelled,
}

/// M3 运行时管线活动模式。
pub enum AtmosPipelineMode {
    HdmiIec61937,
    OrenderSubprocess(Box<OrenderSubprocess>),
    CoreEac3PcmFallback { reason: String },
}

/// 统一管理 E-AC-3 JOC 分流、Pause Bursts 保活与子进程异常显式回退的运行期管线。
pub struct AtmosPacketPipeline {
    state: AudioFallbackState,
    mode: AtmosPipelineMode,
}

impl AtmosPacketPipeline {
    /// 根据已裁决的 `AudioFallbackState` 初始化运行期管线；若 `orender` 启动失败则显式回退至 5.1 Core。
    pub fn from_route_state(
        state: AudioFallbackState,
        discovery: &OrenderDiscovery,
        orender_args: &[&str],
    ) -> Self {
        match state {
            AudioFallbackState::PassthroughIec61937 => Self {
                state: AudioFallbackState::PassthroughIec61937,
                mode: AtmosPipelineMode::HdmiIec61937,
            },
            AudioFallbackState::AtmosSubprocessOrender => {
                if let Some(bin) = discovery.orender_path.as_deref() {
                    match OrenderSubprocess::spawn(bin, orender_args) {
                        Ok(proc) => Self {
                            state: AudioFallbackState::AtmosSubprocessOrender,
                            mode: AtmosPipelineMode::OrenderSubprocess(Box::new(proc)),
                        },
                        Err(reason) => {
                            let next = AudioFallbackState::AtmosSubprocessOrender.transition(
                                AudioFallbackEvent::OrenderSubprocessFailed {
                                    reason: reason.clone(),
                                },
                            );
                            Self {
                                state: next,
                                mode: AtmosPipelineMode::CoreEac3PcmFallback { reason },
                            }
                        }
                    }
                } else {
                    let reason = "orender 可执行文件缺失，回退 E-AC-3 5.1 Core PCM".to_string();
                    let next = AudioFallbackState::AtmosSubprocessOrender.transition(
                        AudioFallbackEvent::OrenderSubprocessFailed {
                            reason: reason.clone(),
                        },
                    );
                    Self {
                        state: next,
                        mode: AtmosPipelineMode::CoreEac3PcmFallback { reason },
                    }
                }
            }
            AudioFallbackState::CoreEac3PcmFallback { ref reason } => Self {
                mode: AtmosPipelineMode::CoreEac3PcmFallback {
                    reason: reason.clone(),
                },
                state,
            },
            other => {
                let reason = format!("非 Atmos 路由状态 ({other:?})，使用 5.1 Core PCM 回退");
                Self {
                    state: AudioFallbackState::CoreEac3PcmFallback {
                        reason: reason.clone(),
                    },
                    mode: AtmosPipelineMode::CoreEac3PcmFallback { reason },
                }
            }
        }
    }

    pub fn state(&self) -> &AudioFallbackState {
        &self.state
    }

    pub fn badge(&self) -> BitPerfectBadge {
        badge_for_atmos_fallback(&self.state)
    }

    /// 显式关闭内部子进程（例如切歌或应用退出时提前释放）。
    pub fn shutdown(&mut self) {
        if let AtmosPipelineMode::OrenderSubprocess(proc) = &mut self.mode {
            proc.shutdown();
        }
    }

    /// 处理单帧原始 E-AC-3 JOC 负载（支持取消令牌）；若子进程异常退出或超时，立即回收并转移至 `CoreEac3PcmFallback`。
    pub fn process_eac3_frame_cancellable(
        &mut self,
        payload: &[u8],
        cancel: Option<&AtomicBool>,
    ) -> AtmosPumpOutput {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return AtmosPumpOutput::Cancelled;
        }
        match &mut self.mode {
            AtmosPipelineMode::HdmiIec61937 => match Iec61937Packer::pack_eac3_burst(payload) {
                Ok(burst) => AtmosPumpOutput::Iec61937Burst(burst),
                Err(reason) => {
                    self.state = AudioFallbackState::CoreEac3PcmFallback {
                        reason: reason.clone(),
                    };
                    self.mode = AtmosPipelineMode::CoreEac3PcmFallback {
                        reason: reason.clone(),
                    };
                    AtmosPumpOutput::FallbackToFfmpegCore { reason }
                }
            },
            AtmosPipelineMode::OrenderSubprocess(proc) => {
                if let Some(exit_reason) = proc.check_exited() {
                    return self.transition_orender_failure(exit_reason);
                }
                match proc.write_eac3_frame_cancellable(payload, cancel) {
                    Ok(()) => {}
                    Err(OrenderIoError::Cancelled) => return AtmosPumpOutput::Cancelled,
                    Err(OrenderIoError::Failed(reason)) => {
                        return self.transition_orender_failure(reason);
                    }
                }
                let mut pcm = Vec::new();
                match proc.read_rendered_s32le_cancellable(&mut pcm, cancel) {
                    Ok(_) => AtmosPumpOutput::RenderedPcmS32(pcm),
                    Err(OrenderIoError::Cancelled) => AtmosPumpOutput::Cancelled,
                    Err(OrenderIoError::Failed(reason)) => self.transition_orender_failure(reason),
                }
            }
            AtmosPipelineMode::CoreEac3PcmFallback { reason } => {
                AtmosPumpOutput::FallbackToFfmpegCore {
                    reason: reason.clone(),
                }
            }
        }
    }

    /// 处理单帧原始 E-AC-3 JOC 负载（无取消令牌包装）。
    pub fn process_eac3_frame(&mut self, payload: &[u8]) -> AtmosPumpOutput {
        self.process_eac3_frame_cancellable(payload, None)
    }

    fn transition_orender_failure(&mut self, reason: String) -> AtmosPumpOutput {
        let ev = AudioFallbackEvent::OrenderSubprocessFailed {
            reason: reason.clone(),
        };
        self.state = self.state.transition(ev);
        // 替换 mode 会立即 Drop 原 OrenderSubprocess，触发 kill + wait + join
        self.mode = AtmosPipelineMode::CoreEac3PcmFallback {
            reason: reason.clone(),
        };
        AtmosPumpOutput::FallbackToFfmpegCore { reason }
    }

    /// 暂停/空闲期生成 IEC 61937 Pause Burst（仅 HDMI 直通模式返回 `Some`，防止功放掉锁爆音）。
    pub fn pause_keepalive_burst(&self) -> Option<Vec<u8>> {
        matches!(self.mode, AtmosPipelineMode::HdmiIec61937).then(Iec61937Packer::build_pause_burst)
    }

    /// HDMI 直通设备热拔出时显式触发降级转移（带自定义 `orender` 启动参数）。
    pub fn handle_passthrough_device_lost_with_args(
        &mut self,
        discovery: &OrenderDiscovery,
        orender_args: &[&str],
    ) {
        let next = self
            .state
            .transition(AudioFallbackEvent::PassthroughDeviceLost {
                orender_available: discovery.is_ready(),
            });
        *self = Self::from_route_state(next, discovery, orender_args);
    }

    /// HDMI 直通设备热拔出时显式触发降级转移。
    pub fn handle_passthrough_device_lost(&mut self, discovery: &OrenderDiscovery) {
        self.handle_passthrough_device_lost_with_args(discovery, &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32_to_s32le_clamps_and_handles_nan() {
        assert_eq!(f32_to_s32le(0.0), 0);
        assert_eq!(f32_to_s32le(1.5), i32::MAX);
        assert_eq!(f32_to_s32le(-1.5), i32::MIN);
        assert_eq!(f32_to_s32le(f32::NAN), 0);
    }

    #[test]
    fn f32le_stream_decoder_preserves_unaligned_pipe_boundaries() {
        let samples_in = [0.25f32, -0.5f32, 0.75f32];
        let mut raw = Vec::new();
        for s in samples_in {
            raw.extend_from_slice(&s.to_le_bytes());
        }

        let mut dec = F32LeStreamDecoder::default();
        let mut out = Vec::new();
        let mut collected = Vec::new();

        // 故意按 3 + 2 + 5 + 2 字节拆分模拟非对齐管道读取
        for chunk in [&raw[0..3], &raw[3..5], &raw[5..10], &raw[10..12]] {
            dec.decode_chunk(chunk, &mut out);
            collected.extend_from_slice(&out);
        }

        let expected: Vec<i32> = samples_in.into_iter().map(f32_to_s32le).collect();
        assert_eq!(collected, expected);
    }

    #[test]
    fn iec61937_eac3_burst_has_valid_header_and_swapped_payload() {
        let payload = [0x0B, 0x77, 0x12, 0x34];
        let burst = Iec61937Packer::pack_eac3_burst(&payload).expect("valid burst");
        assert_eq!(burst.len(), IEC61937_EAC3_BURST_BYTES);
        assert_eq!(u16::from_le_bytes([burst[0], burst[1]]), IEC61937_SYNC_PA);
        assert_eq!(u16::from_le_bytes([burst[2], burst[3]]), IEC61937_SYNC_PB);
        assert_eq!(u16::from_le_bytes([burst[4], burst[5]]), IEC61937_PC_EAC3);
        assert_eq!(u16::from_le_bytes([burst[6], burst[7]]), 4);
        assert_eq!(&burst[8..12], &[0x77, 0x0B, 0x34, 0x12]);
    }

    #[test]
    fn iec61937_pause_burst_uses_pause_data_type() {
        let pause = Iec61937Packer::build_pause_burst();
        assert_eq!(pause.len(), IEC61937_EAC3_BURST_BYTES);
        assert_eq!(u16::from_le_bytes([pause[4], pause[5]]), IEC61937_PC_PAUSE);
        assert_eq!(u16::from_le_bytes([pause[6], pause[7]]), 0);
    }

    #[test]
    fn iec61937_burst_packs_into_s32le_slots_and_pipeline_falls_back_cleanly() {
        let discovery = OrenderDiscovery {
            orender_path: None,
            harletty_bridge_path: None,
        };
        let mut pipe = AtmosPacketPipeline::from_route_state(
            AudioFallbackState::PassthroughIec61937,
            &discovery,
            &[],
        );
        assert_eq!(
            pipe.badge(),
            BitPerfectBadge::PassthroughIec61937 {
                carrier_hz: IEC61937_EAC3_CARRIER_HZ
            }
        );
        let out = pipe.process_eac3_frame(&[0x0B, 0x77, 0xAA, 0xBB]);
        let AtmosPumpOutput::Iec61937Burst(burst) = out else {
            panic!("expected IEC 61937 burst");
        };
        let mut slots = Vec::new();
        iec61937_burst_to_s32le_slots(&burst, &mut slots);
        assert_eq!(slots.len(), IEC61937_EAC3_BURST_BYTES / 2);
        assert!(pipe.pause_keepalive_burst().is_some());

        pipe.handle_passthrough_device_lost(&discovery);
        assert!(matches!(
            pipe.state(),
            AudioFallbackState::CoreEac3PcmFallback { .. }
        ));
        assert!(pipe.pause_keepalive_burst().is_none());
        assert_eq!(
            pipe.badge(),
            BitPerfectBadge::NonBitPerfect {
                track_hz: 48_000,
                output_hz: 48_000,
                reason: NonBitPerfectReason::AtmosDownmixed,
            }
        );
    }

    #[test]
    fn orender_spawn_failure_falls_back_to_core_pcm() {
        let discovery = OrenderDiscovery {
            orender_path: Some(PathBuf::from("/nonexistent/hesper-missing-orender-bin")),
            harletty_bridge_path: None,
        };
        let pipe = AtmosPacketPipeline::from_route_state(
            AudioFallbackState::AtmosSubprocessOrender,
            &discovery,
            &[],
        );
        assert!(matches!(
            pipe.state(),
            AudioFallbackState::CoreEac3PcmFallback { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn orender_eof_and_abnormal_exit_trigger_fallback_without_zombie() {
        let discovery = OrenderDiscovery {
            orender_path: Some(PathBuf::from("/bin/false")),
            harletty_bridge_path: None,
        };
        let mut pipe = AtmosPacketPipeline::from_route_state(
            AudioFallbackState::AtmosSubprocessOrender,
            &discovery,
            &[],
        );
        let out = pipe.process_eac3_frame(&[0x0B, 0x77, 0x00, 0x00]);
        assert!(matches!(out, AtmosPumpOutput::FallbackToFfmpegCore { .. }));
        assert!(matches!(
            pipe.state(),
            AudioFallbackState::CoreEac3PcmFallback { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn orender_cancel_interrupts_stalled_subprocess_promptly_and_reaps() {
        let discovery = OrenderDiscovery {
            orender_path: Some(PathBuf::from("/bin/sleep")),
            harletty_bridge_path: None,
        };
        let mut pipe = AtmosPacketPipeline::from_route_state(
            AudioFallbackState::AtmosSubprocessOrender,
            &discovery,
            &["30"],
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);
        let flipper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            cancel_trigger.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let out = pipe.process_eac3_frame_cancellable(&[0x0B, 0x77, 0x11, 0x22], Some(&cancel));
        let elapsed = started.elapsed();
        flipper.join().expect("flipper join");

        assert_eq!(out, AtmosPumpOutput::Cancelled);
        assert!(
            elapsed < Duration::from_millis(500),
            "cancel should interrupt stalled orender promptly, took {elapsed:?}"
        );
        // Drop 时必须立刻 kill + wait，不阻塞等待 sleep 30 结束
        let drop_start = Instant::now();
        drop(pipe);
        assert!(
            drop_start.elapsed() < Duration::from_millis(500),
            "dropping orender pipeline must reap child promptly"
        );
    }

    #[test]
    fn all_12_omniphony_speaker_presets_match_official_cartesian_spec() {
        let speaker_modes: Vec<AtmosOutputMode> = AtmosOutputMode::ALL
            .into_iter()
            .filter(|m| !m.is_binaural())
            .collect();
        assert_eq!(speaker_modes.len(), 12);

        for mode in speaker_modes {
            let specs = builtin_speaker_preset(mode).expect("preset exists");
            assert_eq!(
                specs.len(),
                usize::from(mode.channel_count()),
                "preset {mode:?} channel count mismatch"
            );
            let yaml = format_omniphony_layout_yaml(specs);
            assert!(yaml.contains("coord_mode: \"cartesian\""));
            assert_eq!(
                count_yaml_layout_channels(&yaml),
                Some(mode.channel_count())
            );
            for s in specs {
                if s.name == "LFE" {
                    assert!(!s.spatialize, "LFE must have spatialize: false in {mode:?}");
                } else {
                    assert!(
                        s.spatialize,
                        "{} must have spatialize: true in {mode:?}",
                        s.name
                    );
                }
            }
        }

        // 核查 7.1.4 特殊顺序（BL/BR 在 SL/SR 之前，LFE z = -1.0）及 9.1.6 宽度声道 FWL/FWR
        let p714 = builtin_speaker_preset(AtmosOutputMode::Speakers7_1_4).unwrap();
        let names_714: Vec<&str> = p714.iter().map(|s| s.name).collect();
        assert_eq!(
            names_714,
            vec![
                "FL", "FR", "C", "LFE", "BL", "BR", "SL", "SR", "TFL", "TFR", "TBL", "TBR"
            ]
        );
        assert_eq!(p714[3].z, -1.0);

        let p916 = builtin_speaker_preset(AtmosOutputMode::Speakers9_1_6).unwrap();
        let names_916: Vec<&str> = p916.iter().map(|s| s.name).collect();
        assert_eq!(
            names_916,
            vec![
                "FL", "FR", "C", "LFE", "FWL", "FWR", "SL", "SR", "BL", "BR", "TFL", "TFR", "TSL",
                "TSR", "TBL", "TBR"
            ]
        );
        assert_eq!(p916[4].y, 0.5);
        assert_eq!(p916[5].y, 0.5);
    }

    #[test]
    fn orender_launch_plan_resolves_binaural_sofa_and_vbap_speaker_layouts() {
        let root = std::env::temp_dir().join(format!("hesper-orender-plan-{}", std::process::id()));
        let data_dir = root.join("data");
        let cache_dir = root.join("cache");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let discovery = OrenderDiscovery {
            orender_path: None,
            harletty_bridge_path: None,
        };

        // 1. 默认双耳模式直接使用 orender 内置 HRIR (KEMAR)，不传自定义 SOFA。
        assert_eq!(
            binaural_config_yaml(None),
            "render:\n  binaural:\n    output_mode: binaural\n"
        );
        let bin_default = build_orender_launch_plan(
            AtmosOutputMode::Binaural,
            &discovery,
            Some(&data_dir),
            Some(&cache_dir),
        )
        .expect("default binaural plan");
        assert_eq!(bin_default.output_channels, 2);
        assert_eq!(bin_default.resolved_hrtf, None);
        assert_eq!(
            bin_default.args.first().map(String::as_str),
            Some("--config")
        );
        let cfg_text = std::fs::read_to_string(&bin_default.args[1]).unwrap();
        assert!(cfg_text.contains("output_mode: binaural"));
        assert!(!cfg_text.contains("hrir_source: sofa"));

        // 2. 放入托管 custom.sofa：显式启用自定义 SOFA HRTF
        let custom_sofa = data_dir.join("hrtf").join("custom.sofa");
        std::fs::create_dir_all(custom_sofa.parent().unwrap()).unwrap();
        std::fs::write(&custom_sofa, b"CUSTOM_SOFA").unwrap();
        let bin_custom = build_orender_launch_plan(
            AtmosOutputMode::Binaural,
            &discovery,
            Some(&data_dir),
            Some(&cache_dir),
        )
        .expect("binaural custom plan");
        assert_eq!(
            bin_custom.resolved_hrtf.as_deref(),
            Some(custom_sofa.as_path())
        );
        let cfg_text = std::fs::read_to_string(&bin_custom.args[1]).unwrap();
        assert!(cfg_text.contains("hrir_source: sofa"));
        assert!(cfg_text.contains("custom.sofa"));

        // 4. 音箱模式 7.1.4：自动落盘缓存 YAML 并传递 --enable-vbap --speaker-layout
        let spk_714 = build_orender_launch_plan(
            AtmosOutputMode::Speakers7_1_4,
            &discovery,
            Some(&data_dir),
            Some(&cache_dir),
        )
        .expect("7.1.4 speaker plan");
        assert_eq!(spk_714.output_channels, 12);
        assert_eq!(spk_714.args[0], "--enable-vbap");
        assert_eq!(spk_714.args[1], "--speaker-layout");
        assert!(spk_714.args[2].ends_with("layouts/7.1.4.yaml"));
        let yaml_714 = std::fs::read_to_string(&spk_714.args[2]).unwrap();
        assert!(yaml_714.contains("coord_mode: \"cartesian\""));

        // 5. 托管 custom.yaml 覆盖内置预设
        let custom_yaml = data_dir.join("layouts").join("custom.yaml");
        std::fs::create_dir_all(custom_yaml.parent().unwrap()).unwrap();
        std::fs::write(&custom_yaml, format_omniphony_layout_yaml(PRESET_5_1)).unwrap();
        let spk_custom = build_orender_launch_plan(
            AtmosOutputMode::Speakers7_1_4,
            &discovery,
            Some(&data_dir),
            Some(&cache_dir),
        )
        .expect("custom speaker plan");
        assert_eq!(
            spk_custom.resolved_layout.as_deref(),
            Some(custom_yaml.as_path())
        );
        assert_eq!(spk_custom.output_channels, 6);

        let _ = std::fs::remove_dir_all(&root);
    }
}
