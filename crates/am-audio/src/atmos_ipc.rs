//! M3 Dolby Atmos（E-AC-3 JOC）子进程隔离渲染（Omniphony `orender` / `harletty-bridge`）
//! 与 HDMI IEC 61937 E-AC-3 封装 / Pause Bursts 保活模块。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use am_core::{AudioFallbackEvent, AudioFallbackState, BitPerfectBadge, NonBitPerfectReason};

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

fn find_binary(env_key: &str, default_name: &str) -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var(env_key) {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(default_name);
        if candidate.is_file() {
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

/// 受控生命周期的 `orender` 独立子进程句柄（Drop 时确保 kill + wait 防止僵尸进程）。
pub struct OrenderSubprocess {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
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
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法获取 orender stdin 管道".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法获取 orender stdout 管道".to_string())?;
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// 喂入一帧 E-AC-3 JOC 码流。
    pub fn write_eac3_frame(&mut self, frame: &[u8]) -> Result<(), String> {
        self.stdin
            .write_all(frame)
            .map_err(|e| format!("写入 orender stdin 失败: {e}"))
    }

    /// 读取渲染后的 `F32LE` PCM 并转换为 `S32LE`。
    pub fn read_rendered_s32le(
        &mut self,
        raw_buf: &mut [u8],
        out: &mut Vec<i32>,
    ) -> Result<usize, String> {
        let n = self
            .stdout
            .read(raw_buf)
            .map_err(|e| format!("读取 orender stdout 失败: {e}"))?;
        let aligned = n - (n % 4);
        decode_f32le_bytes_to_s32le(&raw_buf[..aligned], out);
        Ok(out.len())
    }

    /// 非阻塞检查子进程是否已异常退出。
    pub fn check_exited(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(format!("orender 子进程已退出: {status}")),
            Ok(None) => None,
            Err(e) => Some(format!("查询 orender 子进程状态失败: {e}")),
        }
    }
}

impl Drop for OrenderSubprocess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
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
    raw_read_buf: Vec<u8>,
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
                raw_read_buf: Vec::new(),
            },
            AudioFallbackState::AtmosSubprocessOrender => {
                if let Some(bin) = discovery.orender_path.as_deref() {
                    match OrenderSubprocess::spawn(bin, orender_args) {
                        Ok(proc) => Self {
                            state: AudioFallbackState::AtmosSubprocessOrender,
                            mode: AtmosPipelineMode::OrenderSubprocess(Box::new(proc)),
                            raw_read_buf: vec![0u8; 32 * 1024],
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
                                raw_read_buf: Vec::new(),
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
                        raw_read_buf: Vec::new(),
                    }
                }
            }
            AudioFallbackState::CoreEac3PcmFallback { ref reason } => Self {
                mode: AtmosPipelineMode::CoreEac3PcmFallback {
                    reason: reason.clone(),
                },
                state,
                raw_read_buf: Vec::new(),
            },
            other => {
                let reason = format!("非 Atmos 路由状态 ({other:?})，使用 5.1 Core PCM 回退");
                Self {
                    state: AudioFallbackState::CoreEac3PcmFallback {
                        reason: reason.clone(),
                    },
                    mode: AtmosPipelineMode::CoreEac3PcmFallback { reason },
                    raw_read_buf: Vec::new(),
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

    /// 处理单帧原始 E-AC-3 JOC 负载；若子进程异常退出，原地显式转移至 `CoreEac3PcmFallback`。
    pub fn process_eac3_frame(&mut self, payload: &[u8]) -> AtmosPumpOutput {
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
                    self.state = self
                        .state
                        .transition(AudioFallbackEvent::OrenderSubprocessFailed {
                            reason: exit_reason.clone(),
                        });
                    self.mode = AtmosPipelineMode::CoreEac3PcmFallback {
                        reason: exit_reason.clone(),
                    };
                    return AtmosPumpOutput::FallbackToFfmpegCore {
                        reason: exit_reason,
                    };
                }
                if let Err(reason) = proc.write_eac3_frame(payload) {
                    self.state = self
                        .state
                        .transition(AudioFallbackEvent::OrenderSubprocessFailed {
                            reason: reason.clone(),
                        });
                    self.mode = AtmosPipelineMode::CoreEac3PcmFallback {
                        reason: reason.clone(),
                    };
                    return AtmosPumpOutput::FallbackToFfmpegCore { reason };
                }
                let mut pcm = Vec::new();
                match proc.read_rendered_s32le(&mut self.raw_read_buf, &mut pcm) {
                    Ok(_) => AtmosPumpOutput::RenderedPcmS32(pcm),
                    Err(reason) => {
                        self.state = self
                            .state
                            .transition(AudioFallbackEvent::OrenderSubprocessFailed {
                                reason: reason.clone(),
                            });
                        self.mode = AtmosPipelineMode::CoreEac3PcmFallback {
                            reason: reason.clone(),
                        };
                        AtmosPumpOutput::FallbackToFfmpegCore { reason }
                    }
                }
            }
            AtmosPipelineMode::CoreEac3PcmFallback { reason } => {
                AtmosPumpOutput::FallbackToFfmpegCore {
                    reason: reason.clone(),
                }
            }
        }
    }

    /// 暂停/空闲期生成 IEC 61937 Pause Burst（仅 HDMI 直通模式返回 `Some`，防止功放掉锁爆音）。
    pub fn pause_keepalive_burst(&self) -> Option<Vec<u8>> {
        matches!(self.mode, AtmosPipelineMode::HdmiIec61937)
            .then(Iec61937Packer::build_pause_burst)
    }

    /// HDMI 直通设备热拔出时显式触发降级转移。
    pub fn handle_passthrough_device_lost(&mut self, discovery: &OrenderDiscovery) {
        let next = self
            .state
            .transition(AudioFallbackEvent::PassthroughDeviceLost {
                orender_available: discovery.is_ready(),
            });
        *self = Self::from_route_state(next, discovery, &[]);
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
}
