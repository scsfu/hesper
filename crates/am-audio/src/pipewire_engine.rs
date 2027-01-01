//! PipeWire 实时音频直出引擎（M1a）。
//!
//! 关键特性：
//! - 独立 PipeWire `MainLoop` 线程 + Registry 监听 `settings` / `default` 元数据与 Sink `ParamType::Format`；
//! - 同率 Gapless 复用当前 `pw_stream`；跨率经 `DrainingForRateSwitch` 排空后重建流；
//! - 流进入 `Streaming` 后才核对真实 Driver 时钟并裁决 `BitPerfectBadge`；
//! - RT 回调零锁、零分配从 `rtrb` 消费 `S32LE` PCM，经 `Stream::time()` (`pw_stream_get_time_n`) 发布 `AudioClockSnapshot`。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use am_core::{
    AtomicClockStore, AudioClockReader, AudioClockSnapshot, AudioFallbackEvent, AudioFallbackState,
    BitPerfectBadge, HiresPipewireConfigGuide, OutputRouteMode, PlaybackController, PlaybackError,
    PlaybackEvent, PlaybackSnapshot, PlaybackState, StreamMediaKind, TrackMetadata,
    compute_extrapolated_position,
};
use libspa_sys as spa_sys;
use pipewire as pw;
use pw::metadata::Metadata;
use pw::node::Node;
use pw::properties::properties;
use pw::proxy::{Listener, ProxyT};
use pw::spa;
use pw::stream::{StreamFlags, StreamListener, StreamRc, StreamState};
use pw::types::ObjectType;
use rtrb::{Consumer, Producer, RingBuffer};
use tokio::sync::{broadcast, mpsc, watch};

use crate::atmos_ipc::{
    AtmosPacketPipeline, AtmosPumpOutput, OrenderDiscovery, build_orender_launch_plan,
    iec61937_burst_to_s32le_slots,
};
use crate::decoder::{AudioDecoder, DecodedPcmChunk, DecoderError, FfmpegDecoder};
use crate::ffi_pw::{build_iec958_eac3_format_pod, build_s32le_format_pod, stream_get_nsec};
use crate::rate_switch::{
    DriverClockObservation, RateSwitchAction, RateSwitchPlanner, verify_driver_clock,
};

const RING_BUFFER_SECONDS: usize = 2;
// Allow a prefetched successor to open and verify its clock before the
// boundary. Keep the full ring for network jitter during normal playback.
const HANDOFF_LEAD_MS: usize = 150;
const SINK_MAX_CHANNELS: usize = 8;
const PREFILL_FRAME_LIMIT: usize = 4_096;

/// 单曲播放结果报告（供无头 CLI 与日志展示）。
#[derive(Debug, Clone)]
pub struct TrackPlaybackReport {
    pub track: TrackMetadata,
    pub badge: BitPerfectBadge,
    pub driver_rate_hz: u32,
    pub allowed_rates_hz: Vec<u32>,
    pub active_sink_name: String,
    pub switch_action: String,
    pub last_position_ms: u64,
}

/// `hesper smoke play-local` 执行汇总。
#[derive(Debug, Clone)]
pub struct PlayLocalOutcome {
    pub reports: Vec<TrackPlaybackReport>,
}

/// 延迟构造解码器的装箱闭包类型别名。
pub type OpenDecoderFn =
    Box<dyn FnOnce(Arc<AtomicBool>) -> Result<Box<dyn AudioDecoder>, PlaybackError> + Send>;

/// 通用音轨解码器打开描述（供 M1a 本地文件与 M1b 在线/试听流统一复用播放引擎）。
pub struct DecoderTrackSource {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// 若读取器已完成分片级 Seek，填写实际起播逻辑时间基准（毫秒）。
    pub start_pts_ms: u64,
    /// 打开解码器后追加精细 `seek_ms`（如片段内精确跳转）。
    pub post_open_seek_ms: Option<u64>,
    pub open_decoder: OpenDecoderFn,
}

/// 交互式单曲解码循环结束原因（区分自然结束、外部取消、需要分片重开的新位置 Seek）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackEndReason {
    Completed,
    Cancelled,
    SeekRestartRequired(u64),
}

/// 跨线程实时控制交互式播放（暂停/恢复、音量、Strict 校验、进度 Seek、取消）。
pub struct InteractiveTrackControl {
    paused: AtomicBool,
    volume_bits: AtomicU32,
    strict: AtomicBool,
    pending_seek_ms: AtomicU64,
    has_pending_seek: AtomicBool,
    cancel: Arc<AtomicBool>,
}

impl InteractiveTrackControl {
    pub fn new(strict: bool, volume: f32) -> Self {
        Self {
            paused: AtomicBool::new(false),
            volume_bits: AtomicU32::new(volume.clamp(0.0, 1.0).to_bits()),
            strict: AtomicBool::new(strict),
            pending_seek_ms: AtomicU64::new(0),
            has_pending_seek: AtomicBool::new(false),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Acquire))
    }

    pub fn set_strict(&self, strict: bool) {
        self.strict.store(strict, Ordering::Release);
    }

    pub fn is_strict(&self) -> bool {
        self.strict.load(Ordering::Acquire)
    }

    pub fn request_seek_ms(&self, ms: u64) {
        self.pending_seek_ms.store(ms, Ordering::Release);
        self.has_pending_seek.store(true, Ordering::Release);
    }

    pub fn take_pending_seek_ms(&self) -> Option<u64> {
        if self.has_pending_seek.swap(false, Ordering::AcqRel) {
            Some(self.pending_seek_ms.load(Ordering::Acquire))
        } else {
            None
        }
    }

    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

/// 通过 `rtrb` 与同步命令驱动 PipeWire 线程的内部消息。
enum PwCmd {
    OpenStream {
        owner_id: u64,
        rate_hz: u32,
        channels: u16,
        volume: f32,
        initial_paused: bool,
        iec958_eac3_passthrough: bool,
        consumer: Consumer<i32>,
        generation: u64,
        generation_seq: Arc<AtomicU64>,
        min_publish_generation: Arc<AtomicU64>,
        logical_base_pts_ns: u64,
        gapless_anchor: Arc<GaplessAnchor>,
        reply: std::sync::mpsc::Sender<Result<bool, String>>,
    },
    TransferOwner(u64),
    DrainAndClose {
        reply: std::sync::mpsc::Sender<()>,
    },
    DiscardAndClose {
        reply: std::sync::mpsc::Sender<()>,
    },
    DiscardAndCloseIfOwner {
        owner_id: u64,
        reply: std::sync::mpsc::Sender<()>,
    },
    SetVolume {
        owner_id: Option<u64>,
        volume: f32,
    },
    SetPaused {
        owner_id: Option<u64>,
        paused: bool,
    },
    QueryRuntimeInfo {
        reply: std::sync::mpsc::Sender<PwRuntimeTelemetry>,
    },
    Shutdown,
}

#[derive(Debug, Clone, Default)]
struct PwRuntimeTelemetry {
    active_stream_owner_id: Option<u64>,
    is_streaming: bool,
    stream_error: bool,
    stream_disconnected: bool,
    stream_graph_rate_hz: u32,
    driver_rate_hz: u32,
    allowed_rates_hz: Vec<u32>,
    active_sink_name: String,
    sink_supported_rates: Vec<u32>,
    supports_iec958_eac3: bool,
    sink_count: usize,
    topology_version: u64,
    now_pw_ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotplugDecision {
    NoAction,
    ReconnectAndReverify,
    DeviceUnavailable,
}

fn evaluate_hotplug_transition(
    prev_sink: &str,
    curr_sink: &str,
    stream_error: bool,
    stream_disconnected: bool,
    is_streaming: bool,
    is_paused: bool,
    sink_count: usize,
) -> HotplugDecision {
    if sink_count == 0 {
        return HotplugDecision::DeviceUnavailable;
    }
    let sink_switched = !curr_sink.is_empty() && !prev_sink.is_empty() && prev_sink != curr_sink;
    let stream_lost = stream_error || stream_disconnected || (!is_paused && !is_streaming);
    if sink_switched || stream_lost {
        HotplugDecision::ReconnectAndReverify
    } else {
        HotplugDecision::NoAction
    }
}

fn bounded_prefill_samples(
    total_pushed_frames: u64,
    channels: usize,
    available_samples: usize,
) -> usize {
    let frame_room = PREFILL_FRAME_LIMIT.saturating_sub(total_pushed_frames as usize);
    available_samples.min(frame_room.saturating_mul(channels.max(1)))
}

struct SinkInfoCache {
    node_name: String,
    active_rate_hz: u32,
    supported_rates: Vec<u32>,
    supports_iec958_eac3: bool,
}

struct BoundSinkNode {
    info: SinkInfoCache,
    _proxy: Node,
    _listener: Box<dyn Listener>,
}

struct RegistryState {
    default_sink_name: String,
    settings_clock_rate_hz: u32,
    allowed_rates_hz: Vec<u32>,
    force_rate_hz: u32,
    sink_nodes: HashMap<u32, BoundSinkNode>,
    metadata_proxies: Vec<Box<dyn ProxyT>>,
    metadata_listeners: Vec<Box<dyn Listener>>,
}

impl RegistryState {
    fn new() -> Self {
        Self {
            default_sink_name: String::new(),
            settings_clock_rate_hz: 0,
            allowed_rates_hz: Vec::new(),
            force_rate_hz: 0,
            sink_nodes: HashMap::new(),
            metadata_proxies: Vec::new(),
            metadata_listeners: Vec::new(),
        }
    }

    fn active_sink(&self) -> Option<&SinkInfoCache> {
        if !self.default_sink_name.is_empty()
            && let Some(s) = self
                .sink_nodes
                .values()
                .find(|s| s.info.node_name == self.default_sink_name)
        {
            return Some(&s.info);
        }
        self.sink_nodes.values().next().map(|b| &b.info)
    }
}

/// 同采样率 Gapless 切曲时的无锁样本边界锚点。
#[derive(Default)]
struct GaplessAnchor {
    pending: AtomicBool,
    boundary_frame: AtomicU64,
    next_generation: AtomicU64,
    next_base_pts_ns: AtomicU64,
}

impl GaplessAnchor {
    fn schedule(&self, boundary_frame: u64, next_generation: u64, next_base_pts_ns: u64) {
        self.boundary_frame.store(boundary_frame, Ordering::Release);
        self.next_generation
            .store(next_generation, Ordering::Release);
        self.next_base_pts_ns
            .store(next_base_pts_ns, Ordering::Release);
        self.pending.store(true, Ordering::Release);
    }
}

struct StreamUserData {
    consumer: Consumer<i32>,
    channels: usize,
    sample_rate_hz: u32,
    clock_store: Arc<AtomicClockStore>,
    generation: u64,
    generation_seq: Arc<AtomicU64>,
    min_publish_generation: Arc<AtomicU64>,
    logical_base_pts_ns: u64,
    paused_pts_ns: u64,
    was_ever_streaming: bool,
    pw_base_ticks: Option<u64>,
    consumed_frames: u64,
    gapless_anchor: Arc<GaplessAnchor>,
    is_playing: bool,
    drain_requested: bool,
    drained_flag: Arc<AtomicBool>,
    is_streaming_flag: Arc<AtomicBool>,
    stream_error_flag: Arc<AtomicBool>,
    stream_disconnected_flag: Arc<AtomicBool>,
    topology_version: Arc<AtomicU64>,
    stream_graph_rate: Arc<AtomicU64>,
    end_of_input: Arc<AtomicBool>,
    intentional_close: Arc<AtomicBool>,
}

fn frozen_clock(snap: AudioClockSnapshot, now_ns: u64, end_ms: Option<u64>) -> AudioClockSnapshot {
    let position_ms = end_ms
        .filter(|&ms| ms > 0)
        .or_else(|| compute_extrapolated_position(&snap, now_ns, 0).map(|r| r.position_ms))
        .unwrap_or(snap.logical_base_pts_ns / 1_000_000);
    AudioClockSnapshot {
        generation: snap.generation,
        logical_base_pts_ns: position_ms.saturating_mul(1_000_000),
        pw_rate_num: 1,
        pw_rate_denom: snap.pw_rate_denom,
        sample_rate_hz: snap.sample_rate_hz,
        ..Default::default()
    }
}

struct ActiveStream {
    owner_id: u64,
    stream: StreamRc,
    _listener: StreamListener<StreamUserData>,
    channels: u16,
    is_paused: bool,
    iec958_eac3_passthrough: bool,
    is_streaming_flag: Arc<AtomicBool>,
    stream_error_flag: Arc<AtomicBool>,
    stream_disconnected_flag: Arc<AtomicBool>,
    drained_flag: Arc<AtomicBool>,
    stream_graph_rate: Arc<AtomicU64>,
    end_of_input: Arc<AtomicBool>,
    intentional_close: Arc<AtomicBool>,
    pending_drain_reply: Option<std::sync::mpsc::Sender<()>>,
}

/// PipeWire 线程句柄。
struct PipeWireThread {
    tx: pw::channel::Sender<PwCmd>,
    topology_version: Arc<AtomicU64>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl PipeWireThread {
    fn spawn(
        clock_store: Arc<AtomicClockStore>,
        active_owner_id: Arc<AtomicU64>,
    ) -> Result<Self, String> {
        let (pw_tx, pw_rx) = pw::channel::channel::<PwCmd>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let topology_version = Arc::new(AtomicU64::new(1));
        let topo_loop = Arc::clone(&topology_version);

        let join = std::thread::Builder::new()
            .name("hesper-pipewire".to_string())
            .spawn(move || {
                run_pipewire_loop(pw_rx, clock_store, active_owner_id, topo_loop, ready_tx);
            })
            .map_err(|e| format!("启动 PipeWire 线程失败: {e}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                tx: pw_tx,
                topology_version,
                join: Some(join),
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(e) => {
                let _ = join.join();
                Err(format!("等待 PipeWire 主循环就绪超时: {e}"))
            }
        }
    }

    fn send(&self, cmd: PwCmd) -> Result<(), String> {
        self.tx
            .send(cmd)
            .map_err(|_| "PipeWire 通道已关闭".to_string())
    }
}

impl Drop for PipeWireThread {
    fn drop(&mut self) {
        let _ = self.tx.send(PwCmd::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn install_registry_listener(
    registry: &pw::registry::RegistryRc,
    reg_state: &Rc<RefCell<RegistryState>>,
    topology_version: &Arc<AtomicU64>,
) -> pw::registry::Listener {
    let reg_weak = registry.downgrade();
    let reg_state_cb = Rc::clone(reg_state);
    let reg_state_rm = Rc::clone(reg_state);
    let topo_global = Arc::clone(topology_version);
    let topo_rm = Arc::clone(topology_version);

    registry
        .add_listener_local()
        .global(move |obj| {
            let Some(reg) = reg_weak.upgrade() else {
                return;
            };
            match obj.type_ {
                ObjectType::Metadata => {
                    let meta_name = obj
                        .props
                        .and_then(|p| p.get("metadata.name"))
                        .unwrap_or("")
                        .to_string();
                    if meta_name != "settings" && meta_name != "default" {
                        return;
                    }
                    if let Ok(meta) = reg.bind::<Metadata, _>(obj) {
                        let st = Rc::clone(&reg_state_cb);
                        let is_settings = meta_name == "settings";
                        let topo_meta = Arc::clone(&topo_global);
                        let listener = meta
                            .add_listener_local()
                            .property(move |_subject, key, _ty, value| {
                                let Some(k) = key else {
                                    return 0;
                                };
                                let mut guard = st.borrow_mut();
                                if is_settings {
                                    match k {
                                        "clock.rate" => {
                                            if let Some(v) =
                                                value.and_then(|s| s.trim().parse::<u32>().ok())
                                            {
                                                guard.settings_clock_rate_hz = v;
                                            }
                                        }
                                        "clock.allowed-rates" => {
                                            if let Some(v) = value {
                                                guard.allowed_rates_hz = parse_rate_list(v);
                                            }
                                        }
                                        "clock.force-rate" => {
                                            if let Some(v) =
                                                value.and_then(|s| s.trim().parse::<u32>().ok())
                                            {
                                                guard.force_rate_hz = v;
                                            }
                                        }
                                        _ => {}
                                    }
                                } else if (k == "default.audio.sink"
                                    || k == "default.configured.audio.sink")
                                    && let Some(v) = value
                                    && let Some(name) = extract_json_name_field(v)
                                    && guard.default_sink_name != name
                                {
                                    guard.default_sink_name = name;
                                    topo_meta.fetch_add(1, Ordering::Release);
                                }
                                0
                            })
                            .register();
                        let mut guard = reg_state_cb.borrow_mut();
                        guard.metadata_proxies.push(Box::new(meta));
                        guard.metadata_listeners.push(Box::new(listener));
                    }
                }
                ObjectType::Node => {
                    let is_sink = obj
                        .props
                        .and_then(|p| p.get("media.class"))
                        .is_some_and(|c| c == "Audio/Sink");
                    if !is_sink {
                        return;
                    }
                    let node_name = obj
                        .props
                        .and_then(|p| p.get("node.name"))
                        .unwrap_or("unknown-sink")
                        .to_string();
                    let node_id = obj.id;
                    if let Ok(node) = reg.bind::<Node, _>(obj) {
                        node.subscribe_params(&[
                            spa::param::ParamType::Format,
                            spa::param::ParamType::EnumFormat,
                        ]);
                        node.enum_params(0, Some(spa::param::ParamType::Format), 0, u32::MAX);
                        node.enum_params(0, Some(spa::param::ParamType::EnumFormat), 0, u32::MAX);

                        let st_info = Rc::clone(&reg_state_cb);
                        let st_param = Rc::clone(&reg_state_cb);
                        let topo_param = Arc::clone(&topo_global);
                        let listener = node
                            .add_listener_local()
                            .info(move |info| {
                                if let Some(props) = info.props()
                                    && let Some(name) = props.get("node.name")
                                    && let mut guard = st_info.borrow_mut()
                                    && let Some(bound) = guard.sink_nodes.get_mut(&node_id)
                                {
                                    bound.info.node_name = name.to_string();
                                }
                            })
                            .param(move |_seq, id, _index, _next, param| {
                                let Some(pod) = param else {
                                    return;
                                };
                                let mut guard = st_param.borrow_mut();
                                let Some(bound) = guard.sink_nodes.get_mut(&node_id) else {
                                    return;
                                };
                                if id == spa::param::ParamType::Format {
                                    let mut raw = spa::param::audio::AudioInfoRaw::new();
                                    if raw.parse(pod).is_ok() && raw.rate() > 0 {
                                        bound.info.active_rate_hz = raw.rate();
                                    }
                                } else if id == spa::param::ParamType::EnumFormat {
                                    collect_rates_from_enum_pod(
                                        pod,
                                        &mut bound.info.supported_rates,
                                    );
                                    if detect_iec958_eac3_from_enum_pod(pod)
                                        && !bound.info.supports_iec958_eac3
                                    {
                                        bound.info.supports_iec958_eac3 = true;
                                        topo_param.fetch_add(1, Ordering::Release);
                                    }
                                }
                            })
                            .register();
                        let mut guard = reg_state_cb.borrow_mut();
                        guard.sink_nodes.insert(
                            node_id,
                            BoundSinkNode {
                                info: SinkInfoCache {
                                    node_name,
                                    active_rate_hz: 0,
                                    supported_rates: Vec::new(),
                                    supports_iec958_eac3: false,
                                },
                                _proxy: node,
                                _listener: Box::new(listener),
                            },
                        );
                        topo_global.fetch_add(1, Ordering::Release);
                    }
                }
                _ => {}
            }
        })
        .global_remove(move |id| {
            let mut guard = reg_state_rm.borrow_mut();
            if guard.sink_nodes.remove(&id).is_some() {
                topo_rm.fetch_add(1, Ordering::Release);
            }
        })
        .register()
}

fn install_core_error_listener(
    core: &pw::core::CoreRc,
    disconnected: Arc<AtomicBool>,
) -> pw::core::Listener {
    core.add_listener_local()
        .error(move |id, _seq, res, _message| {
            if id != pw::core::PW_ID_CORE {
                return;
            }
            tracing::warn!(res, "PipeWire Core connection failed");
            disconnected.store(true, Ordering::Release);
        })
        .register()
}

fn next_core_reconnect_delay_ms(current_ms: u64) -> u64 {
    current_ms.max(100).saturating_mul(2).min(2_000)
}

fn run_pipewire_loop(
    pw_rx: pw::channel::Receiver<PwCmd>,
    clock_store: Arc<AtomicClockStore>,
    active_owner_id: Arc<AtomicU64>,
    topology_version: Arc<AtomicU64>,
    ready_tx: std::sync::mpsc::Sender<Result<(), String>>,
) {
    pw::init();

    let mainloop = match pw::main_loop::MainLoopRc::new(None) {
        Ok(m) => m,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("创建 PipeWire MainLoop 失败: {e}")));
            return;
        }
    };
    let context = match pw::context::ContextRc::new(&mainloop, None) {
        Ok(c) => c,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("创建 PipeWire Context 失败: {e}")));
            return;
        }
    };
    let core = match context.connect_rc(None) {
        Ok(c) => c,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("连接 PipeWire Core 失败: {e}")));
            return;
        }
    };
    let registry = match core.get_registry_rc() {
        Ok(r) => r,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("获取 PipeWire Registry 失败: {e}")));
            return;
        }
    };

    let reg_state = Rc::new(RefCell::new(RegistryState::new()));
    let reg_listener = install_registry_listener(&registry, &reg_state, &topology_version);

    let active_stream: Rc<RefCell<Option<ActiveStream>>> = Rc::new(RefCell::new(None));
    let active_stream_cb = Rc::clone(&active_stream);
    let disconnected = Arc::new(AtomicBool::new(false));
    let core_listener = install_core_error_listener(&core, Arc::clone(&disconnected));
    let core_cb = Rc::new(RefCell::new(core));
    let core_reconnect = Rc::clone(&core_cb);
    let registry_reconnect = RefCell::new(Some(registry));
    let registry_listener_reconnect = RefCell::new(Some(reg_listener));
    let core_listener_reconnect = RefCell::new(Some(core_listener));
    let mainloop_cb = mainloop.clone();
    let reg_state_cmd = Rc::clone(&reg_state);
    let clock_store_cb = Arc::clone(&clock_store);
    let topo_cmd = Arc::clone(&topology_version);
    let owner_cmd = Arc::clone(&active_owner_id);

    let _rx_guard = pw_rx.attach(mainloop.loop_(), move |cmd| match cmd {
        PwCmd::OpenStream {
            owner_id,
            rate_hz,
            channels,
            volume,
            initial_paused,
            iec958_eac3_passthrough,
            consumer,
            generation,
            generation_seq,
            min_publish_generation,
            logical_base_pts_ns,
            gapless_anchor,
            reply,
        } => {
            // 在 PipeWire 线程内原子复核所有权代号：已被新 Seek/切歌/停止取代的旧 OpenStream 绝不可覆盖当前活动流
            if owner_id != owner_cmd.load(Ordering::Acquire) {
                let _ = reply.send(Ok(false));
                return;
            }
            if let Some(prev) = active_stream_cb.borrow_mut().take() {
                prev.intentional_close.store(true, Ordering::Release);
            }
            let res = create_and_connect_stream(
                &core_cb.borrow(),
                owner_id,
                rate_hz,
                channels,
                volume,
                initial_paused,
                iec958_eac3_passthrough,
                consumer,
                Arc::clone(&clock_store_cb),
                generation,
                generation_seq,
                min_publish_generation,
                logical_base_pts_ns,
                gapless_anchor,
                Arc::clone(&topo_cmd),
            );
            match res {
                Ok(stream) => {
                    *active_stream_cb.borrow_mut() = Some(stream);
                    let _ = reply.send(Ok(true));
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            }
        }
        PwCmd::TransferOwner(owner_id) => {
            if owner_id == owner_cmd.load(Ordering::Acquire)
                && let Some(active) = active_stream_cb.borrow_mut().as_mut()
            {
                active.owner_id = owner_id;
            }
        }
        PwCmd::DrainAndClose { reply } => {
            let mut slot = active_stream_cb.borrow_mut();
            if let Some(active) = slot.as_mut() {
                active.end_of_input.store(true, Ordering::Release);
                if active.drained_flag.load(Ordering::Acquire) {
                    active.intentional_close.store(true, Ordering::Release);
                    *slot = None;
                    let _ = reply.send(());
                } else {
                    // The process callback submits the remaining ring frames before flushing.
                    active.pending_drain_reply = Some(reply);
                }
            } else {
                let _ = reply.send(());
            }
        }
        PwCmd::DiscardAndClose { reply } => {
            let mut slot = active_stream_cb.borrow_mut();
            if let Some(active) = slot.take() {
                active.intentional_close.store(true, Ordering::Release);
                active.end_of_input.store(true, Ordering::Release);
                let now = stream_get_nsec(&active.stream);
                let _ = active.stream.flush(false);
                drop(active);
                let snap = clock_store_cb.read_snapshot();
                clock_store_cb.publish(frozen_clock(snap, now, None));
            }
            let _ = reply.send(());
        }
        PwCmd::DiscardAndCloseIfOwner { owner_id, reply } => {
            let mut slot = active_stream_cb.borrow_mut();
            if slot.as_ref().is_some_and(|a| a.owner_id == owner_id)
                && let Some(active) = slot.take()
            {
                active.intentional_close.store(true, Ordering::Release);
                active.end_of_input.store(true, Ordering::Release);
                let now = stream_get_nsec(&active.stream);
                let _ = active.stream.flush(false);
                drop(active);
                let snap = clock_store_cb.read_snapshot();
                clock_store_cb.publish(frozen_clock(snap, now, None));
            }
            let _ = reply.send(());
        }
        PwCmd::SetVolume { owner_id, volume } => {
            if let Some(active) = active_stream_cb.borrow().as_ref()
                && owner_id.is_none_or(|id| active.owner_id == id)
            {
                // M3 红线：HDMI IEC 61937 直通会话期间强制锁定 1.0 软件音量，禁止破坏压缩码流。
                let eff_vol = if active.iec958_eac3_passthrough {
                    1.0
                } else {
                    volume.clamp(0.0, 1.0)
                };
                let vols = vec![eff_vol; active.channels.max(1) as usize];
                let _ = active
                    .stream
                    .set_control(spa_sys::SPA_PROP_channelVolumes, &vols);
            }
        }
        PwCmd::SetPaused { owner_id, paused } => {
            if let Some(active) = active_stream_cb.borrow_mut().as_mut()
                && owner_id.is_none_or(|id| active.owner_id == id)
                && active.is_paused != paused
            {
                active.is_paused = paused;
                let _ = active.stream.set_active(!paused);
            }
        }
        PwCmd::QueryRuntimeInfo { reply } => {
            // 完成排空挂起回调检查（若 drained 已完成则立即通知）
            {
                let mut slot = active_stream_cb.borrow_mut();
                if let Some(active) = slot.as_mut()
                    && active.drained_flag.load(Ordering::Acquire)
                    && let Some(drain_reply) = active.pending_drain_reply.take()
                {
                    active.intentional_close.store(true, Ordering::Release);
                    *slot = None;
                    let _ = drain_reply.send(());
                }
            }

            let st = reg_state_cmd.borrow();
            let sink = st.active_sink();
            let active_sink_name = sink.map(|s| s.node_name.clone()).unwrap_or_default();
            let sink_rate = sink.map(|s| s.active_rate_hz).unwrap_or(0);
            let sink_supported_rates = sink.map(|s| s.supported_rates.clone()).unwrap_or_default();
            let supports_iec958_eac3 = sink.map(|s| s.supports_iec958_eac3).unwrap_or(false);
            let driver_rate_hz = if sink_rate > 0 {
                sink_rate
            } else {
                st.settings_clock_rate_hz
            };

            let (
                active_stream_owner_id,
                is_streaming,
                stream_error,
                stream_disconnected,
                stream_graph_rate_hz,
                now_pw_ns,
            ) = if let Some(active) = active_stream_cb.borrow().as_ref() {
                (
                    Some(active.owner_id),
                    active.is_streaming_flag.load(Ordering::Acquire),
                    active.stream_error_flag.load(Ordering::Acquire),
                    active.stream_disconnected_flag.load(Ordering::Acquire),
                    active.stream_graph_rate.load(Ordering::Acquire) as u32,
                    stream_get_nsec(&active.stream),
                )
            } else {
                (None, false, false, false, 0, 0)
            };

            let _ = reply.send(PwRuntimeTelemetry {
                active_stream_owner_id,
                is_streaming,
                stream_error,
                stream_disconnected,
                stream_graph_rate_hz,
                driver_rate_hz,
                allowed_rates_hz: st.allowed_rates_hz.clone(),
                active_sink_name,
                sink_supported_rates,
                supports_iec958_eac3,
                sink_count: st.sink_nodes.len(),
                topology_version: topo_cmd.load(Ordering::Acquire),
                now_pw_ns,
            });
        }
        PwCmd::Shutdown => {
            if let Some(prev) = active_stream_cb.borrow_mut().take() {
                prev.intentional_close.store(true, Ordering::Release);
            }
            mainloop_cb.quit();
        }
    });

    // 定时器轮询已完成的 Drain 通知，避免 DrainingForRateSwitch 在空载时等待下一次 QueryRuntimeInfo
    let active_for_timer = Rc::clone(&active_stream);
    let _timer = mainloop.loop_().add_timer(move |_| {
        let mut slot = active_for_timer.borrow_mut();
        if let Some(active) = slot.as_mut()
            && active.drained_flag.load(Ordering::Acquire)
            && let Some(drain_reply) = active.pending_drain_reply.take()
        {
            active.intentional_close.store(true, Ordering::Release);
            *slot = None;
            let _ = drain_reply.send(());
        }
    });
    let _ = _timer.update_timer(
        Some(Duration::from_millis(10)),
        Some(Duration::from_millis(10)),
    );

    let retry_at = std::cell::Cell::new(None);
    let retry_delay_ms = std::cell::Cell::new(100u64);
    let _reconnect_timer = mainloop.loop_().add_timer(move |_| {
        if disconnected.swap(false, Ordering::AcqRel) {
            if let Some(active) = active_stream.borrow_mut().take() {
                active.intentional_close.store(true, Ordering::Release);
            }
            *registry_listener_reconnect.borrow_mut() = None;
            *core_listener_reconnect.borrow_mut() = None;
            *registry_reconnect.borrow_mut() = None;
            *reg_state.borrow_mut() = RegistryState::new();
            retry_at.set(Some(Instant::now()));
            retry_delay_ms.set(100);
        }

        if retry_at.get().is_none_or(|at| at > Instant::now()) {
            return;
        }

        match context.connect_rc(None) {
            Ok(reconnected_core) => match reconnected_core.get_registry_rc() {
                Ok(reconnected_registry) => {
                    disconnected.store(false, Ordering::Release);
                    let registry_listener = install_registry_listener(
                        &reconnected_registry,
                        &reg_state,
                        &topology_version,
                    );
                    let core_listener =
                        install_core_error_listener(&reconnected_core, Arc::clone(&disconnected));
                    *core_reconnect.borrow_mut() = reconnected_core;
                    *registry_reconnect.borrow_mut() = Some(reconnected_registry);
                    *registry_listener_reconnect.borrow_mut() = Some(registry_listener);
                    *core_listener_reconnect.borrow_mut() = Some(core_listener);
                    retry_at.set(None);
                    retry_delay_ms.set(100);
                    topology_version.fetch_add(1, Ordering::Release);
                    tracing::info!("PipeWire Core and Registry reconnected");
                }
                Err(error) => {
                    tracing::warn!(%error, "PipeWire Registry recreation failed");
                    let delay = retry_delay_ms.get().min(2_000);
                    retry_at.set(Some(Instant::now() + Duration::from_millis(delay)));
                    retry_delay_ms.set(next_core_reconnect_delay_ms(delay));
                }
            },
            Err(error) => {
                let delay = retry_delay_ms.get().min(2_000);
                tracing::warn!(%error, retry_ms = delay, "PipeWire reconnect will retry");
                retry_at.set(Some(Instant::now() + Duration::from_millis(delay)));
                retry_delay_ms.set(next_core_reconnect_delay_ms(delay));
            }
        }
    });
    let _ = _reconnect_timer.update_timer(
        Some(Duration::from_millis(100)),
        Some(Duration::from_millis(100)),
    );

    let _ = ready_tx.send(Ok(()));
    mainloop.run();
}

#[allow(clippy::too_many_arguments)]
fn create_and_connect_stream(
    core: &pw::core::CoreRc,
    owner_id: u64,
    rate_hz: u32,
    channels: u16,
    volume: f32,
    initial_paused: bool,
    iec958_eac3_passthrough: bool,
    consumer: Consumer<i32>,
    clock_store: Arc<AtomicClockStore>,
    generation: u64,
    generation_seq: Arc<AtomicU64>,
    min_publish_generation: Arc<AtomicU64>,
    logical_base_pts_ns: u64,
    gapless_anchor: Arc<GaplessAnchor>,
    topology_version: Arc<AtomicU64>,
) -> Result<ActiveStream, String> {
    let rate_prop = format!("1/{rate_hz}");
    let ch_prop = channels.to_string();
    let stream = StreamRc::new(
        core.clone(),
        "hesper-audio",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_ROLE => "Music",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            *pw::keys::NODE_RATE => rate_prop.as_str(),
            *pw::keys::AUDIO_CHANNELS => ch_prop.as_str(),
        },
    )
    .map_err(|e| format!("创建 PipeWire Stream 失败: {e}"))?;

    let drained_flag = Arc::new(AtomicBool::new(false));
    let is_streaming_flag = Arc::new(AtomicBool::new(false));
    let stream_error_flag = Arc::new(AtomicBool::new(false));
    let stream_disconnected_flag = Arc::new(AtomicBool::new(false));
    let stream_graph_rate = Arc::new(AtomicU64::new(0));
    let end_of_input = Arc::new(AtomicBool::new(false));
    let intentional_close = Arc::new(AtomicBool::new(false));

    let user_data = StreamUserData {
        consumer,
        channels: channels.max(1) as usize,
        sample_rate_hz: rate_hz,
        clock_store,
        generation,
        generation_seq,
        min_publish_generation,
        logical_base_pts_ns,
        paused_pts_ns: logical_base_pts_ns,
        was_ever_streaming: false,
        pw_base_ticks: None,
        consumed_frames: 0,
        gapless_anchor,
        is_playing: !initial_paused,
        drain_requested: false,
        drained_flag: Arc::clone(&drained_flag),
        is_streaming_flag: Arc::clone(&is_streaming_flag),
        stream_error_flag: Arc::clone(&stream_error_flag),
        stream_disconnected_flag: Arc::clone(&stream_disconnected_flag),
        topology_version,
        stream_graph_rate: Arc::clone(&stream_graph_rate),
        end_of_input: Arc::clone(&end_of_input),
        intentional_close: Arc::clone(&intentional_close),
    };

    let listener = stream
        .add_local_listener_with_user_data(user_data)
        .state_changed(|stream, data, _old, new| {
            // 主动切歌/Seek/停止触发的拆流回调绝不误报热插拔断连，也不回写过期暂停时钟
            if data.intentional_close.load(Ordering::Acquire) {
                data.is_streaming_flag.store(false, Ordering::Release);
                data.is_playing = false;
                return;
            }
            let streaming = matches!(new, StreamState::Streaming);
            let is_paused = matches!(new, StreamState::Paused);
            let prev_streaming = data.is_streaming_flag.swap(streaming, Ordering::AcqRel);

            if let StreamState::Error(ref err_msg) = new {
                tracing::warn!(error = %err_msg, "PipeWire stream entered Error state");
                data.stream_error_flag.store(true, Ordering::Release);
                data.topology_version.fetch_add(1, Ordering::Release);
            } else if matches!(new, StreamState::Unconnected) && data.was_ever_streaming {
                data.stream_disconnected_flag.store(true, Ordering::Release);
                data.topology_version.fetch_add(1, Ordering::Release);
            }

            if streaming {
                let is_resume = data.was_ever_streaming && !prev_streaming;
                if is_resume
                    && data.generation >= data.min_publish_generation.load(Ordering::Acquire)
                {
                    // 暂停恢复：递增 generation，清空 pw_base_ticks 等待首个有效 process() 重锚
                    data.generation = data.generation_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    data.logical_base_pts_ns = data.paused_pts_ns;
                    data.pw_base_ticks = None;
                }
                data.was_ever_streaming = true;
                data.is_playing = true;
                if !is_resume
                    && data.generation >= data.min_publish_generation.load(Ordering::Acquire)
                    && let Ok(t) = stream.time()
                {
                    let rate = t.rate();
                    if rate.denom > 0 {
                        if data.pw_base_ticks.is_none() {
                            data.pw_base_ticks = Some(t.ticks());
                        }
                        data.stream_graph_rate
                            .store(rate.denom as u64, Ordering::Release);
                        let delay_ns =
                            ((t.delay() as i128) * (rate.num.max(1) as i128) * 1_000_000_000
                                / (rate.denom as i128)) as i64;
                        data.clock_store.publish(AudioClockSnapshot {
                            generation: data.generation,
                            logical_base_pts_ns: data.logical_base_pts_ns,
                            pw_base_ticks: data.pw_base_ticks.unwrap_or(t.ticks()),
                            pw_now_ns: t.now(),
                            pw_delay_ns: delay_ns,
                            pw_ticks: t.ticks(),
                            pw_rate_num: rate.num.max(1),
                            pw_rate_denom: rate.denom,
                            pw_buffered_frames: t.buffered(),
                            sample_rate_hz: data.sample_rate_hz,
                            is_playing: true,
                        });
                    }
                }
            } else if is_paused && !data.drain_requested {
                // 暂停冻结：按当前流时基或最近一次已发布快照锁存逻辑位置并停用外推
                let now_ns = stream_get_nsec(stream);
                let frozen_ns = if prev_streaming {
                    let from_stream = stream.time().ok().and_then(|t| {
                        let rate = t.rate();
                        if rate.denom == 0 {
                            return None;
                        }
                        let delay_ns =
                            ((t.delay() as i128) * (rate.num.max(1) as i128) * 1_000_000_000
                                / (rate.denom as i128)) as i64;
                        let pre_snap = AudioClockSnapshot {
                            generation: data.generation,
                            logical_base_pts_ns: data.logical_base_pts_ns,
                            pw_base_ticks: data.pw_base_ticks.unwrap_or(t.ticks()),
                            pw_now_ns: t.now(),
                            pw_delay_ns: delay_ns,
                            pw_ticks: t.ticks(),
                            pw_rate_num: rate.num.max(1),
                            pw_rate_denom: rate.denom,
                            pw_buffered_frames: t.buffered(),
                            sample_rate_hz: data.sample_rate_hz,
                            is_playing: true,
                        };
                        compute_extrapolated_position(&pre_snap, now_ns, 0)
                            .map(|r| r.position_ms.saturating_mul(1_000_000))
                    });
                    from_stream.unwrap_or_else(|| {
                        let prev = data.clock_store.read_snapshot();
                        if prev.generation == data.generation {
                            compute_extrapolated_position(&prev, now_ns, 0)
                                .map(|r| r.position_ms.saturating_mul(1_000_000))
                                .unwrap_or(data.logical_base_pts_ns)
                        } else {
                            data.logical_base_pts_ns
                        }
                    })
                } else {
                    data.logical_base_pts_ns
                };

                data.paused_pts_ns = frozen_ns;
                data.logical_base_pts_ns = frozen_ns;
                data.pw_base_ticks = None;
                data.is_playing = false;
                if data.generation >= data.min_publish_generation.load(Ordering::Acquire) {
                    data.clock_store.publish(AudioClockSnapshot {
                        generation: data.generation,
                        logical_base_pts_ns: frozen_ns,
                        pw_base_ticks: 0,
                        pw_now_ns: i64::try_from(now_ns).unwrap_or(i64::MAX),
                        pw_delay_ns: 0,
                        pw_ticks: 0,
                        pw_rate_num: 1,
                        pw_rate_denom: data.sample_rate_hz.max(1),
                        pw_buffered_frames: 0,
                        sample_rate_hz: data.sample_rate_hz,
                        is_playing: false,
                    });
                }
            } else {
                data.is_playing = false;
            }
        })
        .drained(|_stream, data| {
            data.drained_flag.store(true, Ordering::Release);
        })
        .process(|stream, data| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                if data.generation >= data.min_publish_generation.load(Ordering::Acquire)
                    && let Ok(t) = stream.time()
                {
                    let rate = t.rate();
                    if rate.denom > 0 {
                        if data.pw_base_ticks.is_none() {
                            data.pw_base_ticks = Some(t.ticks());
                        }
                        data.stream_graph_rate
                            .store(rate.denom as u64, Ordering::Release);
                        let delay_ns =
                            ((t.delay() as i128) * (rate.num.max(1) as i128) * 1_000_000_000
                                / (rate.denom as i128)) as i64;
                        data.clock_store.publish(AudioClockSnapshot {
                            generation: data.generation,
                            logical_base_pts_ns: data.logical_base_pts_ns,
                            pw_base_ticks: data.pw_base_ticks.unwrap_or(t.ticks()),
                            pw_now_ns: t.now(),
                            pw_delay_ns: delay_ns,
                            pw_ticks: t.ticks(),
                            pw_rate_num: rate.num.max(1),
                            pw_rate_denom: rate.denom,
                            pw_buffered_frames: t.buffered(),
                            sample_rate_hz: data.sample_rate_hz,
                            is_playing: data.is_playing,
                        });
                    }
                }
                return;
            };
            let stride = std::mem::size_of::<i32>() * data.channels;
            let requested_frames = buffer.requested() as usize;
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let buf_data = &mut datas[0];
            let avail_samples = data.consumer.slots();

            let written_bytes = if let Some(slice) = buf_data.data() {
                let cap_frames = slice.len() / stride;
                let max_frames = if requested_frames > 0 {
                    cap_frames.min(requested_frames)
                } else {
                    cap_frames.min(1_024)
                };
                let readable_frames = (avail_samples / data.channels).min(max_frames);
                let mut written_frames = 0usize;

                if readable_frames > 0
                    && let Ok(chunk) = data.consumer.read_chunk(readable_frames * data.channels)
                {
                    let (first, second) = chunk.as_slices();
                    let mut byte_off = 0usize;
                    for &s in first.iter().chain(second.iter()) {
                        slice[byte_off..byte_off + 4].copy_from_slice(&s.to_le_bytes());
                        byte_off += 4;
                    }
                    written_frames = (first.len() + second.len()) / data.channels;
                    chunk.commit_all();
                    data.consumed_frames =
                        data.consumed_frames.saturating_add(written_frames as u64);
                    if data.gapless_anchor.pending.load(Ordering::Acquire)
                        && data.consumed_frames
                            >= data.gapless_anchor.boundary_frame.load(Ordering::Acquire)
                    {
                        data.gapless_anchor.pending.store(false, Ordering::Release);
                        data.generation =
                            data.gapless_anchor.next_generation.load(Ordering::Acquire);
                        data.logical_base_pts_ns =
                            data.gapless_anchor.next_base_pts_ns.load(Ordering::Acquire);
                        data.pw_base_ticks = stream.time().ok().map(|t| t.ticks());
                    }
                }

                // 若输入尚未结束且环形缓冲短暂不足，补零帧防止播放垃圾内存；若已结束则交由 flush(true) 排空。
                if written_frames == 0
                    && !data.end_of_input.load(Ordering::Acquire)
                    && max_frames > 0
                {
                    let fill_frames = max_frames.min(256);
                    let fill_bytes = fill_frames * stride;
                    slice[..fill_bytes].fill(0);
                    written_frames = fill_frames;
                }

                written_frames * stride
            } else {
                0
            };

            let chunk = buf_data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = stride as _;
            *chunk.size_mut() = written_bytes as _;

            // 在完成消费与 Gapless 切歌边界判定之后再发布实时时钟快照（并阻断已被取代的旧流写入）
            if data.generation >= data.min_publish_generation.load(Ordering::Acquire)
                && let Ok(t) = stream.time()
            {
                let rate = t.rate();
                if rate.denom > 0 {
                    if data.pw_base_ticks.is_none() {
                        data.pw_base_ticks = Some(t.ticks());
                    }
                    data.stream_graph_rate
                        .store(rate.denom as u64, Ordering::Release);
                    let delay_ns = ((t.delay() as i128) * (rate.num.max(1) as i128) * 1_000_000_000
                        / (rate.denom as i128)) as i64;
                    data.clock_store.publish(AudioClockSnapshot {
                        generation: data.generation,
                        logical_base_pts_ns: data.logical_base_pts_ns,
                        pw_base_ticks: data.pw_base_ticks.unwrap_or(t.ticks()),
                        pw_now_ns: t.now(),
                        pw_delay_ns: delay_ns,
                        pw_ticks: t.ticks(),
                        pw_rate_num: rate.num.max(1),
                        pw_rate_denom: rate.denom,
                        pw_buffered_frames: t.buffered(),
                        sample_rate_hz: data.sample_rate_hz,
                        is_playing: data.is_playing,
                    });
                }
            }

            // Dropping the PipeWire buffer queues its contents. A drain issued
            // before this point can complete without playing the final buffer.
            drop(buffer);
            if !data.drain_requested
                && data.end_of_input.load(Ordering::Acquire)
                && data.consumer.is_empty()
            {
                data.drain_requested = stream.flush(true).is_ok();
            }
        })
        .register()
        .map_err(|e| format!("注册 PipeWire StreamListener 失败: {e}"))?;

    let pod_bytes = if iec958_eac3_passthrough {
        build_iec958_eac3_format_pod(crate::atmos_ipc::IEC61937_EAC3_CARRIER_HZ)?
    } else {
        build_s32le_format_pod(rate_hz, channels as u32)?
    };
    let pod =
        spa::pod::Pod::from_bytes(&pod_bytes).ok_or_else(|| "构造 SPA Pod 失败".to_string())?;
    let mut params = [pod];

    let mut flags = StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    if initial_paused {
        flags |= StreamFlags::INACTIVE;
    }

    stream
        .connect(spa::utils::Direction::Output, None, flags, &mut params)
        .map_err(|e| format!("连接 PipeWire Stream 失败: {e}"))?;

    let eff_vol = if iec958_eac3_passthrough {
        1.0
    } else {
        volume.clamp(0.0, 1.0)
    };
    let vols = vec![eff_vol; channels.max(1) as usize];
    let _ = stream.set_control(spa_sys::SPA_PROP_channelVolumes, &vols);

    Ok(ActiveStream {
        owner_id,
        stream,
        _listener: listener,
        channels,
        is_paused: initial_paused,
        iec958_eac3_passthrough,
        is_streaming_flag,
        stream_error_flag,
        stream_disconnected_flag,
        drained_flag,
        stream_graph_rate,
        end_of_input,
        intentional_close,
        pending_drain_reply: None,
    })
}

#[derive(Default)]
struct InteractiveAudioState {
    planner: RateSwitchPlanner,
    active_producer: Option<Producer<i32>>,
    active_anchor: Option<Arc<GaplessAnchor>>,
    total_pushed_frames: u64,
    active_iec958_passthrough: bool,
}

/// 高层本地无损播放引擎（供 M1a CLI 与 M2+ 桌面前端复用）。
pub struct LocalPlaybackEngine {
    pw: PipeWireThread,
    clock_store: Arc<AtomicClockStore>,
    controller: PlaybackController,
    cmd_rx: Option<mpsc::Receiver<am_core::PlaybackCommand>>,
    snap_tx: watch::Sender<PlaybackSnapshot>,
    event_tx: broadcast::Sender<PlaybackEvent>,
    generation_seq: Arc<AtomicU64>,
    min_publish_generation: Arc<AtomicU64>,
    /// 单调递增的活动流会话所有权代号：防止被取消的旧播放线程延迟退出时误杀新会话流或回写 `Idle`。
    active_owner_id: Arc<AtomicU64>,
    interactive: std::sync::Mutex<InteractiveAudioState>,
    audio_quality_priority: std::sync::atomic::AtomicU8,
    hdmi_passthrough_enabled: AtomicBool,
    atmos_output_mode: std::sync::atomic::AtomicU8,
}

impl LocalPlaybackEngine {
    pub fn new(initial_strict: bool, initial_volume: f32) -> Result<Self, String> {
        let clock_store = Arc::new(AtomicClockStore::new());
        let active_owner_id = Arc::new(AtomicU64::new(0));
        let pw = PipeWireThread::spawn(Arc::clone(&clock_store), Arc::clone(&active_owner_id))?;
        let initial = PlaybackSnapshot {
            strict_bit_perfect: initial_strict,
            volume: initial_volume.clamp(0.0, 1.0),
            ..PlaybackSnapshot::default()
        };
        let (controller, cmd_rx, snap_tx, event_tx) = PlaybackController::channel(initial);
        Ok(Self {
            pw,
            clock_store,
            controller,
            cmd_rx: Some(cmd_rx),
            snap_tx,
            event_tx,
            generation_seq: Arc::new(AtomicU64::new(0)),
            min_publish_generation: Arc::new(AtomicU64::new(0)),
            active_owner_id,
            interactive: std::sync::Mutex::new(InteractiveAudioState::default()),
            audio_quality_priority: std::sync::atomic::AtomicU8::new(
                am_core::AudioQualityPriority::HiResLossless.as_u8(),
            ),
            hdmi_passthrough_enabled: AtomicBool::new(false),
            atmos_output_mode: std::sync::atomic::AtomicU8::new(
                am_core::AtmosOutputMode::Binaural.as_u8(),
            ),
        })
    }

    /// M3：同步运行期 Atmos 与 HDMI IEC 61937 直通偏好开关。
    pub fn set_audio_preferences(
        &self,
        quality_priority: am_core::AudioQualityPriority,
        hdmi_passthrough_enabled: bool,
    ) {
        self.audio_quality_priority
            .store(quality_priority.as_u8(), Ordering::Release);
        self.hdmi_passthrough_enabled
            .store(hdmi_passthrough_enabled, Ordering::Release);
    }

    pub fn audio_quality_priority(&self) -> am_core::AudioQualityPriority {
        am_core::AudioQualityPriority::from_u8(self.audio_quality_priority.load(Ordering::Acquire))
    }

    pub fn hdmi_passthrough_enabled(&self) -> bool {
        self.hdmi_passthrough_enabled.load(Ordering::Acquire)
    }

    /// M3：设置杜比全景声 `orender` 输出模式（耳机双耳或 12 套扬声器预设）。
    pub fn set_atmos_output_mode(&self, mode: am_core::AtmosOutputMode) {
        self.atmos_output_mode
            .store(mode.as_u8(), Ordering::Release);
    }

    pub fn atmos_output_mode(&self) -> am_core::AtmosOutputMode {
        am_core::AtmosOutputMode::from_u8(self.atmos_output_mode.load(Ordering::Acquire))
    }

    /// 仅在启用 HDMI 直通且音质优先级为 Dolby Atmos 时允许协商 IEC 61937 直通。
    pub fn effective_hdmi_passthrough_enabled(&self) -> bool {
        self.hdmi_passthrough_enabled()
            && self.audio_quality_priority() == am_core::AudioQualityPriority::DolbyAtmos
    }

    pub fn take_command_receiver(&mut self) -> Option<mpsc::Receiver<am_core::PlaybackCommand>> {
        self.cmd_rx.take()
    }

    pub fn snapshot_sender(&self) -> watch::Sender<PlaybackSnapshot> {
        self.snap_tx.clone()
    }

    pub fn event_sender(&self) -> broadcast::Sender<PlaybackEvent> {
        self.event_tx.clone()
    }

    pub fn query_active_sink_name(&self) -> Option<String> {
        self.query_telemetry()
            .ok()
            .map(|t| t.active_sink_name)
            .filter(|s| !s.is_empty())
    }

    /// M3：查询当前活动 PipeWire Sink 是否声明支持 `SPA_AUDIO_IEC958_CODEC_EAC3` 直通。
    pub fn query_sink_supports_iec958_eac3(&self) -> bool {
        self.query_telemetry()
            .map(|t| t.supports_iec958_eac3)
            .unwrap_or(false)
    }

    /// M3：结合当前 Sink 能力与 `orender` 可用性，确定性裁决音频路由状态机。
    pub fn evaluate_atmos_route(
        &self,
        kind: StreamMediaKind,
        track_rate_hz: u32,
        passthrough_enabled: bool,
        orender_available: bool,
    ) -> AudioFallbackState {
        let sink_supports_iec958_eac3 = self.query_sink_supports_iec958_eac3();
        AudioFallbackState::DetectingCapabilities.transition(AudioFallbackEvent::StartStream {
            kind,
            track_rate_hz,
            passthrough_enabled,
            sink_supports_iec958_eac3,
            orender_available,
        })
    }

    pub fn topology_version(&self) -> u64 {
        self.pw.topology_version.load(Ordering::Acquire)
    }

    pub fn clock_reader(&self) -> Arc<dyn AudioClockReader> {
        Arc::clone(&self.clock_store) as Arc<dyn AudioClockReader>
    }

    pub fn controller(&self) -> PlaybackController {
        self.controller.clone()
    }

    /// 立即递增 `generation` 并将原子时钟重置为指定起播毫秒位置，同时封锁旧代 PipeWire 回调继续回写滞后时间戳。
    ///
    /// 用于自动切歌开始加载下一首前瞬间归零歌词与进度条，而不提前打断同率 Gapless 尾音排空。
    pub fn reset_clock_for_track_transition(&self, start_pts_ms: u64) -> u64 {
        let new_gen = self.generation_seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.min_publish_generation
            .store(new_gen, Ordering::Release);
        self.clock_store.publish(AudioClockSnapshot {
            generation: new_gen,
            logical_base_pts_ns: start_pts_ms.saturating_mul(1_000_000),
            pw_base_ticks: 0,
            pw_now_ns: 0,
            pw_delay_ns: 0,
            pw_ticks: 0,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: false,
        });
        new_gen
    }

    fn is_active_owner(&self, owner_id: u64) -> bool {
        self.active_owner_id.load(Ordering::Acquire) == owner_id
    }

    fn update_snapshot_if_owner<F: FnOnce(&mut PlaybackSnapshot)>(
        &self,
        owner_id: u64,
        f: F,
    ) -> bool {
        let mut applied = false;
        self.snap_tx.send_if_modified(|s| {
            if !self.is_active_owner(owner_id) {
                return false;
            }
            f(s);
            applied = true;
            true
        });
        applied
    }

    /// 仅当 `owner_id` 仍是当前活动流所有权持有者时执行清理与状态落盘，
    /// 彻底阻断被取代的旧解码线程延迟退出时误关新会话 PipeWire 流或把状态覆盖为 `Idle`。
    fn finish_owned_stream_on_stop(&self, owner_id: u64, error_state: Option<PlaybackError>) {
        if !self.is_active_owner(owner_id) {
            return;
        }
        let mut transitioned = false;
        if let Ok(mut st) = self.interactive.lock() {
            if !self.is_active_owner(owner_id) {
                return;
            }
            drop(st.active_producer.take());
            st.active_anchor = None;
            st.total_pushed_frames = 0;
            st.planner = RateSwitchPlanner::default();
            st.active_iec958_passthrough = false;

            let (d_tx, d_rx) = std::sync::mpsc::channel();
            let _ = self.pw.send(PwCmd::DiscardAndCloseIfOwner {
                owner_id,
                reply: d_tx,
            });
            let _ = d_rx.recv_timeout(Duration::from_millis(500));

            if !self.is_active_owner(owner_id) {
                return;
            }
            self.snap_tx.send_if_modified(|s| {
                if !self.is_active_owner(owner_id) {
                    return false;
                }
                s.state = match error_state {
                    Some(err) => PlaybackState::Error(err),
                    None => PlaybackState::Idle,
                };
                s.badge = BitPerfectBadge::Inactive;
                transitioned = true;
                true
            });
        }
        if transitioned {
            let _ = self
                .event_tx
                .send(PlaybackEvent::StateChanged { is_playing: false });
        }
    }

    /// 立即丢弃当前活动流并重置时钟到 `start_pts_ms`（用于手动切歌/点歌/Seek 瞬时归零与止音）。
    pub fn discard_active_stream_and_reset_clock(&self, start_pts_ms: u64) -> u64 {
        self.replace_active_stream(None, start_pts_ms)
    }

    /// Revoke ownership before cancellation, so a fast worker cannot publish
    /// a transient Idle between the outgoing track and the new selection.
    pub fn replace_active_stream(
        &self,
        previous: Option<&InteractiveTrackControl>,
        start_pts_ms: u64,
    ) -> u64 {
        self.active_owner_id.fetch_add(1, Ordering::SeqCst);
        if let Some(previous) = previous {
            previous.request_cancel();
        }
        if let Ok(mut st) = self.interactive.lock() {
            drop(st.active_producer.take());
            st.active_anchor = None;
            st.total_pushed_frames = 0;
            st.planner = RateSwitchPlanner::default();
            st.active_iec958_passthrough = false;

            let (d_tx, d_rx) = std::sync::mpsc::channel();
            let _ = self.pw.send(PwCmd::DiscardAndClose { reply: d_tx });
            let _ = d_rx.recv_timeout(Duration::from_millis(300));
            self.reset_clock_for_track_transition(start_pts_ms)
        } else {
            self.reset_clock_for_track_transition(start_pts_ms)
        }
    }

    /// Decoder EOF can precede audible EOF by a full ring. Keep the coordinator
    /// responsive to a new selection while the last buffers reach the device.
    pub fn drain_completed_track(self: &Arc<Self>) {
        let owner = self.active_owner_id.load(Ordering::Acquire);
        let engine = Arc::clone(self);
        tokio::task::spawn_blocking(move || engine.finish_eof(owner));
    }

    fn finish_eof(&self, owner: u64) {
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let Ok(mut state) = self.interactive.lock() else {
                return;
            };
            if !self.is_active_owner(owner) || state.active_producer.is_none() {
                return;
            }
            *state = InteractiveAudioState::default();
            let _ = self.pw.send(PwCmd::DrainAndClose { reply: tx });
        }
        let mut remaining = Duration::from_secs(RING_BUFFER_SECONDS as u64 + 2);
        let result = loop {
            if !self.is_active_owner(owner) {
                return;
            }
            let started = Instant::now();
            match rx.recv_timeout(Duration::from_millis(100)) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if self.controller.snapshot().state != PlaybackState::Paused {
                        remaining = remaining.saturating_sub(started.elapsed());
                        if remaining.is_zero() {
                            break Err(std::sync::mpsc::RecvTimeoutError::Timeout);
                        }
                    }
                }
                result => break result,
            }
        };
        let Ok(_guard) = self.interactive.lock() else {
            return;
        };
        if !self.is_active_owner(owner) {
            return;
        }
        let next_state = match result {
            Ok(()) => {
                let end = self
                    .controller
                    .snapshot()
                    .current_track
                    .filter(|track| !track.is_live())
                    .map(|track| track.duration_ms);
                let snap = self.clock_store.read_snapshot();
                self.clock_store
                    .publish(frozen_clock(snap, snap.pw_now_ns.max(0) as u64, end));
                PlaybackState::Idle
            }
            Err(err) => {
                let (reply, closed) = std::sync::mpsc::channel();
                let _ = self.pw.send(PwCmd::DiscardAndCloseIfOwner {
                    owner_id: owner,
                    reply,
                });
                let _ = closed.recv_timeout(Duration::from_millis(500));
                PlaybackState::Error(PlaybackError::AudioFailure(format!(
                    "PipeWire 排空失败: {err}"
                )))
            }
        };
        if self.update_snapshot_if_owner(owner, |s| {
            s.state = next_state;
            s.badge = BitPerfectBadge::Inactive;
        }) {
            let _ = self
                .event_tx
                .send(PlaybackEvent::StateChanged { is_playing: false });
        }
    }

    /// Explicit stop discards queued frames and freezes the current audible position.
    pub fn stop_and_drain(&self) {
        self.active_owner_id.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut st) = self.interactive.lock() {
            drop(st.active_producer.take());
            st.active_anchor = None;
            st.total_pushed_frames = 0;
            st.planner = RateSwitchPlanner::default();
            st.active_iec958_passthrough = false;

            let (d_tx, d_rx) = std::sync::mpsc::channel();
            let _ = self.pw.send(PwCmd::DiscardAndClose { reply: d_tx });
            let _ = d_rx.recv_timeout(Duration::from_millis(500));

            self.update_snapshot(|s| {
                s.state = PlaybackState::Idle;
                s.badge = BitPerfectBadge::Inactive;
            });
        }
        let _ = self
            .event_tx
            .send(PlaybackEvent::StateChanged { is_playing: false });
    }

    /// 交互式单曲播放（供 M2a 桌面端使用：支持同率 Gapless、跨率切率、实时暂停/音量/Strict 验钟与 Seek）。
    pub fn play_interactive_source(
        &self,
        source: DecoderTrackSource,
        ctrl: Arc<InteractiveTrackControl>,
        supports_in_place_seek: bool,
    ) -> Result<TrackEndReason, PlaybackError> {
        self.play_interactive_source_with_start(source, ctrl, supports_in_place_seek, || {})
    }

    /// Run `on_started` on the playback worker once audio has been queued and the clock verified.
    pub fn play_interactive_source_with_start(
        &self,
        source: DecoderTrackSource,
        ctrl: Arc<InteractiveTrackControl>,
        supports_in_place_seek: bool,
        on_started: impl FnOnce(),
    ) -> Result<TrackEndReason, PlaybackError> {
        let mut on_started = Some(on_started);
        let t5_start = Instant::now();
        let decode_cancel = ctrl.cancel_token();
        if ctrl.is_cancelled() || decode_cancel.load(Ordering::Acquire) {
            return Ok(TrackEndReason::Cancelled);
        }

        let t_open = Instant::now();
        let mut decoder = match (source.open_decoder)(Arc::clone(&decode_cancel)) {
            Ok(dec) => dec,
            Err(_) if ctrl.is_cancelled() || decode_cancel.load(Ordering::Acquire) => {
                return Ok(TrackEndReason::Cancelled);
            }
            Err(err) => return Err(err),
        };
        let t5_decoder_open_ms = t_open.elapsed().as_millis() as u64;
        if ctrl.is_cancelled() || decode_cancel.load(Ordering::Acquire) {
            return Ok(TrackEndReason::Cancelled);
        }

        let t_seek = Instant::now();
        if let Some(seek_ms) = source.post_open_seek_ms
            && seek_ms > 0
        {
            match decoder.seek_ms(seek_ms) {
                Ok(()) => {}
                Err(crate::decoder::DecoderError::Cancelled) => {
                    return Ok(TrackEndReason::Cancelled);
                }
                Err(e) => return Err(PlaybackError::AudioFailure(e.to_string())),
            }
        }
        let t5_post_open_seek_ms = t_seek.elapsed().as_millis() as u64;
        if ctrl.is_cancelled() || decode_cancel.load(Ordering::Acquire) {
            return Ok(TrackEndReason::Cancelled);
        }
        let mut base_pts_ms = source
            .post_open_seek_ms
            .filter(|&ms| ms > source.start_pts_ms)
            .unwrap_or(source.start_pts_ms);
        let mut logical_base_pts_ns = base_pts_ms.saturating_mul(1_000_000);

        let info = decoder.info().clone();
        let mut track = TrackMetadata {
            track_id: source.track_id,
            title: source.title,
            artist: source.artist,
            album: source.album,
            codec: info.codec_name.clone(),
            sample_rate_hz: info.sample_rate_hz,
            bit_depth: info.bit_depth,
            channels: info.channels,
            duration_ms: info.duration_ms,
        };

        let mut prev_state = self
            .interactive
            .lock()
            .map_err(|_| PlaybackError::AudioFailure("播放引擎状态锁已损坏".to_string()))?;

        // 持锁二次复检取消态：保证在 discard_active_stream_and_reset_clock 之后才进锁的旧线程绝不会再建流
        if ctrl.is_cancelled() || decode_cancel.load(Ordering::Acquire) {
            return Ok(TrackEndReason::Cancelled);
        }
        let my_owner = self.active_owner_id.fetch_add(1, Ordering::SeqCst) + 1;

        let mut orender_output_channels: Option<u16> = None;
        let mut atmos_pipe = if info.is_eac3_codec() {
            let discovery = OrenderDiscovery::probe();
            let route_state = self.evaluate_atmos_route(
                StreamMediaKind::DolbyAtmosEac3Joc,
                48_000,
                self.hdmi_passthrough_enabled(),
                discovery.is_ready(),
            );
            let launch_plan =
                build_orender_launch_plan(self.atmos_output_mode(), &discovery, None, None).ok();
            let arg_refs: Vec<&str> = launch_plan
                .as_ref()
                .map(|plan| plan.args.iter().map(String::as_str).collect())
                .unwrap_or_default();
            let pipe = AtmosPacketPipeline::from_route_state(route_state, &discovery, &arg_refs);
            if matches!(pipe.state(), AudioFallbackState::AtmosSubprocessOrender) {
                orender_output_channels = launch_plan.map(|p| p.output_channels);
            }
            Some(pipe)
        } else {
            None
        };
        let mut use_iec958_passthrough = matches!(
            atmos_pipe.as_ref().map(AtmosPacketPipeline::state),
            Some(AudioFallbackState::PassthroughIec61937)
        );
        // IEC 61937 E-AC-3 载波固定使用 192 kHz / 2ch 容器；orender 子进程使用目标输出模式声道数；常规 PCM / 回退保持源流参数。
        let mut stream_rate_hz = if use_iec958_passthrough {
            crate::atmos_ipc::IEC61937_EAC3_CARRIER_HZ
        } else {
            info.sample_rate_hz
        };
        let mut stream_channels: u16 = if use_iec958_passthrough {
            2
        } else if let Some(ch) = orender_output_channels {
            ch
        } else {
            info.channels
        };

        // 严禁在 PCM Bit-Perfect 与 IEC 61937 直通 / Atmos 之间 Gapless 复用流，必须先排空重建。
        let mut action = prev_state
            .planner
            .plan_next(stream_rate_hz, stream_channels);
        if matches!(action, RateSwitchAction::ReuseGapless)
            && (use_iec958_passthrough != prev_state.active_iec958_passthrough
                || atmos_pipe.is_some())
        {
            let from_hz = prev_state.planner.active_rate_hz.unwrap_or(stream_rate_hz);
            action = RateSwitchAction::DrainAndRecreate {
                from_hz,
                to_hz: stream_rate_hz,
            };
        }

        let mut t5_drain_ms = 0;
        if let RateSwitchAction::DrainAndRecreate { from_hz, to_hz } = action {
            let drain_started = Instant::now();
            self.update_snapshot_if_owner(my_owner, |s| {
                s.state = PlaybackState::DrainingForRateSwitch {
                    from_hz,
                    to_hz,
                    next_track_id: track.track_id.clone(),
                };
            });
            *prev_state = InteractiveAudioState::default();
            self.pw
                .send(PwCmd::TransferOwner(my_owner))
                .map_err(PlaybackError::AudioFailure)?;
            let (d_tx, d_rx) = std::sync::mpsc::channel();
            self.pw
                .send(PwCmd::DrainAndClose { reply: d_tx })
                .map_err(PlaybackError::AudioFailure)?;
            drop(prev_state);
            let mut drain_budget = Duration::from_secs(3);
            loop {
                if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                    return Ok(TrackEndReason::Cancelled);
                }
                let started = Instant::now();
                match d_rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(()) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !drain_budget.is_zero() => {
                        if !ctrl.is_paused() {
                            drain_budget = drain_budget.saturating_sub(started.elapsed());
                        }
                    }
                    Err(err) => {
                        if !self.is_active_owner(my_owner) || ctrl.is_cancelled() {
                            return Ok(TrackEndReason::Cancelled);
                        }
                        let error =
                            PlaybackError::AudioFailure(format!("PipeWire 切率排空失败: {err}"));
                        self.finish_owned_stream_on_stop(my_owner, Some(error.clone()));
                        return Err(error);
                    }
                }
            }
            t5_drain_ms = drain_started.elapsed().as_millis() as u64;
            prev_state = self
                .interactive
                .lock()
                .map_err(|_| PlaybackError::AudioFailure("播放引擎状态锁已损坏".to_string()))?;
            if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                return Ok(TrackEndReason::Cancelled);
            }
            let _ = self
                .event_tx
                .send(PlaybackEvent::RateSwitched { from_hz, to_hz });
        }

        let mut current_volume = if use_iec958_passthrough {
            1.0
        } else {
            ctrl.volume()
        };
        let mut current_strict = ctrl.is_strict();
        let open_paused = ctrl.is_paused();
        let generation = self.generation_seq.fetch_add(1, Ordering::SeqCst) + 1;
        if !matches!(action, RateSwitchAction::ReuseGapless) {
            self.min_publish_generation
                .store(generation, Ordering::Release);
        }

        let (mut producer, mut active_anchor, mut total_pushed_frames) = match action {
            RateSwitchAction::ReuseGapless if prev_state.active_producer.is_some() => {
                if let Some(anchor) = prev_state.active_anchor.as_ref() {
                    anchor.schedule(
                        prev_state.total_pushed_frames,
                        generation,
                        logical_base_pts_ns,
                    );
                }
                let _ = self.pw.send(PwCmd::TransferOwner(my_owner));
                (
                    prev_state.active_producer.take().expect("checked"),
                    prev_state.active_anchor.take(),
                    prev_state.total_pushed_frames,
                )
            }
            _ => {
                let anchor = Arc::new(GaplessAnchor::default());
                let ring_elems = (stream_rate_hz as usize)
                    * (stream_channels as usize).min(SINK_MAX_CHANNELS)
                    * RING_BUFFER_SECONDS;
                let (prod, cons) = RingBuffer::<i32>::new(ring_elems.max(16_384));
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                self.pw
                    .send(PwCmd::OpenStream {
                        owner_id: my_owner,
                        rate_hz: stream_rate_hz,
                        channels: stream_channels,
                        volume: current_volume,
                        initial_paused: open_paused,
                        iec958_eac3_passthrough: use_iec958_passthrough,
                        consumer: cons,
                        generation,
                        generation_seq: Arc::clone(&self.generation_seq),
                        min_publish_generation: Arc::clone(&self.min_publish_generation),
                        logical_base_pts_ns,
                        gapless_anchor: Arc::clone(&anchor),
                        reply: reply_tx,
                    })
                    .map_err(PlaybackError::AudioFailure)?;
                let installed = reply_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|e| PlaybackError::AudioFailure(format!("建流超时: {e}")))?
                    .map_err(PlaybackError::AudioFailure)?;
                if !installed {
                    return Ok(TrackEndReason::Cancelled);
                }
                prev_state
                    .planner
                    .record_active(stream_rate_hz, stream_channels);
                prev_state.active_iec958_passthrough = use_iec958_passthrough;
                (prod, Some(anchor), 0u64)
            }
        };
        drop(prev_state);

        // 非 Strict 新开流场景下在等流收敛前先预填首批 PCM，消除首个 PipeWire process() 静音缓冲帧
        let frames_before_prefill = total_pushed_frames;
        let mut decoder_eof = false;
        let mut tail_progress = None;
        let mut force_stream_reconnect = false;
        let mut pending_samples: Option<(Vec<i32>, usize, u64)> = None;
        if !matches!(action, RateSwitchAction::ReuseGapless)
            && !current_strict
            && !ctrl.is_paused()
            && !ctrl.is_cancelled()
            && self.is_active_owner(my_owner)
        {
            let prefill_topo = self.pw.topology_version.load(Ordering::Acquire);
            for _ in 0..2 {
                if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                    self.finish_owned_stream_on_stop(my_owner, None);
                    return Ok(TrackEndReason::Cancelled);
                }
                let prev_atmos_state = atmos_pipe.as_ref().map(|p| p.state().clone());
                let prefill_res = read_next_playback_chunk(
                    decoder.as_mut(),
                    &mut atmos_pipe,
                    stream_channels as usize,
                    Some(&decode_cancel),
                );
                let next_iec958 = matches!(
                    atmos_pipe.as_ref().map(AtmosPacketPipeline::state),
                    Some(AudioFallbackState::PassthroughIec61937)
                );
                if use_iec958_passthrough && !next_iec958 {
                    // 直通路径在预填期回退至 PCM：禁止把 PCM 样本推入 IEC 61937 流，改为立即重连 PCM 流。
                    use_iec958_passthrough = false;
                    stream_rate_hz = info.sample_rate_hz;
                    stream_channels = info.channels;
                    current_volume = ctrl.volume();
                    force_stream_reconnect = true;
                    if let Ok(Some(chunk)) = prefill_res {
                        pending_samples = Some((chunk.samples_s32, 0usize, chunk.frames as u64));
                    }
                    break;
                }
                if prev_atmos_state.as_ref() != atmos_pipe.as_ref().map(AtmosPacketPipeline::state)
                    && let Some(ref pipe) = atmos_pipe
                {
                    let badge = pipe.badge();
                    let route_mode = pipe.state().route_mode(false);
                    if self.update_snapshot_if_owner(my_owner, |s| {
                        s.badge = badge.clone();
                        s.route_mode = route_mode;
                    }) {
                        let _ = self.event_tx.send(PlaybackEvent::BadgeChanged(badge));
                    }
                }
                match prefill_res {
                    Ok(Some(chunk)) => {
                        let channels = (stream_channels as usize).max(1);
                        let prefill_samples = bounded_prefill_samples(
                            total_pushed_frames,
                            channels,
                            chunk.samples_s32.len(),
                        );
                        match push_all_blocking_with_pause_and_ctrl(
                            &mut producer,
                            &chunk.samples_s32[..prefill_samples],
                            &ctrl,
                            &decode_cancel,
                            &self.pw.topology_version,
                            prefill_topo,
                        ) {
                            PushChunkOutcome::Completed => {
                                total_pushed_frames = total_pushed_frames
                                    .saturating_add((prefill_samples / channels) as u64);
                                if prefill_samples < chunk.samples_s32.len() {
                                    let remaining_frames =
                                        (chunk.samples_s32.len() - prefill_samples) / channels;
                                    pending_samples = Some((
                                        chunk.samples_s32,
                                        prefill_samples,
                                        remaining_frames as u64,
                                    ));
                                }
                            }
                            PushChunkOutcome::Paused(written_rel)
                            | PushChunkOutcome::TopologyChanged(written_rel) => {
                                total_pushed_frames = total_pushed_frames
                                    .saturating_add((written_rel / channels) as u64);
                                let next_offset = written_rel;
                                let remaining_frames =
                                    (chunk.samples_s32.len() - next_offset) / channels;
                                pending_samples =
                                    Some((chunk.samples_s32, next_offset, remaining_frames as u64));
                                break;
                            }
                            PushChunkOutcome::Seek => break,
                            PushChunkOutcome::Abandoned(written_rel) => {
                                if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                                    self.finish_owned_stream_on_stop(my_owner, None);
                                    return Ok(TrackEndReason::Cancelled);
                                }
                                total_pushed_frames = total_pushed_frames
                                    .saturating_add((written_rel / channels) as u64);
                                let next_offset = written_rel;
                                let remaining_frames =
                                    (chunk.samples_s32.len() - next_offset) / channels;
                                pending_samples =
                                    Some((chunk.samples_s32, next_offset, remaining_frames as u64));
                                force_stream_reconnect = true;
                                break;
                            }
                            PushChunkOutcome::Cancelled => {
                                self.finish_owned_stream_on_stop(my_owner, None);
                                return Ok(TrackEndReason::Cancelled);
                            }
                        }
                        if total_pushed_frames >= PREFILL_FRAME_LIMIT as u64 {
                            break;
                        }
                    }
                    Ok(None) => {
                        decoder_eof = true;
                        break;
                    }
                    Err(crate::decoder::DecoderError::Cancelled) => {
                        self.finish_owned_stream_on_stop(my_owner, None);
                        return Ok(TrackEndReason::Cancelled);
                    }
                    Err(e) => {
                        if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                            return Ok(TrackEndReason::Cancelled);
                        }
                        let err = PlaybackError::from(e);
                        self.finish_owned_stream_on_stop(my_owner, Some(err.clone()));
                        return Err(err);
                    }
                }
            }
        }

        if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
            self.finish_owned_stream_on_stop(my_owner, None);
            return Ok(TrackEndReason::Cancelled);
        }

        let start_paused = ctrl.is_paused();
        if !self.update_snapshot_if_owner(my_owner, |s| {
            // Probing fragmented online MP4 may only see the first fragment.
            // Previews and local sources have their own decoder duration.
            if !track.is_live()
                && !supports_in_place_seek
                && let Some(current) = s
                    .current_track
                    .as_ref()
                    .filter(|t| t.track_id == track.track_id && t.duration_ms > 0)
            {
                track.duration_ms = current.duration_ms;
            }
            // The first live segment may have published ID3 during FFmpeg probing.
            if track.is_live()
                && let Some(current) = s
                    .current_track
                    .as_ref()
                    .filter(|t| t.track_id == track.track_id)
            {
                track.title.clone_from(&current.title);
                track.artist.clone_from(&current.artist);
            }
            s.current_track = Some(track.clone());
            s.state = if start_paused {
                PlaybackState::Paused
            } else {
                PlaybackState::Playing
            };
            s.volume = current_volume;
            s.strict_bit_perfect = current_strict;
        }) {
            return Ok(TrackEndReason::Cancelled);
        }
        if start_paused != open_paused || matches!(action, RateSwitchAction::ReuseGapless) {
            let _ = self.pw.send(PwCmd::SetPaused {
                owner_id: Some(my_owner),
                paused: start_paused,
            });
        }
        let _ = self
            .event_tx
            .send(PlaybackEvent::TrackChanged(Some(track.clone())));

        let verify_now = |tele: &PwRuntimeTelemetry, vol: f32, strict_flag: bool| {
            let sink_supports_rate = tele.sink_supported_rates.is_empty()
                || tele.sink_supported_rates.contains(&info.sample_rate_hz);
            verify_driver_clock(&DriverClockObservation {
                track_rate_hz: info.sample_rate_hz,
                track_bit_depth: info.bit_depth,
                driver_rate_hz: tele.driver_rate_hz,
                stream_graph_rate_hz: tele.stream_graph_rate_hz,
                allowed_rates_hz: tele.allowed_rates_hz.clone(),
                sink_supports_rate,
                volume: vol,
                strict_bit_perfect: strict_flag,
            })
        };

        let streaming_started = Instant::now();
        let mut needs_clock_verify = false;
        let mut telemetry = if start_paused {
            needs_clock_verify = true;
            self.query_telemetry()
                .map_err(PlaybackError::AudioFailure)?
        } else {
            match self.wait_for_streaming_and_query_cancellable(
                Duration::from_secs(2),
                Some(&decode_cancel),
                Some(my_owner),
                Some(&ctrl),
            )? {
                Some(t) => {
                    if ctrl.is_paused() {
                        needs_clock_verify = true;
                    }
                    t
                }
                None => {
                    self.finish_owned_stream_on_stop(my_owner, None);
                    return Ok(TrackEndReason::Cancelled);
                }
            }
        };
        tracing::debug!(
            track_id = %track.track_id,
            codec = %info.codec_name,
            sample_rate_hz = info.sample_rate_hz,
            bit_depth = info.bit_depth,
            start_pts_ms = base_pts_ms,
            prefilled_frames = total_pushed_frames,
            t5_decoder_open_ms,
            t5_post_open_seek_ms,
            ?action,
            t5_drain_ms,
            t5_streaming_ms = streaming_started.elapsed().as_millis() as u64,
            t5_first_frame_ms = t5_start.elapsed().as_millis() as u64,
            "[timing] play_interactive_source t5(FFmpeg open + PipeWire streaming ready)"
        );

        if !needs_clock_verify {
            if let Some(ref pipe) = atmos_pipe {
                let badge = pipe.badge();
                let route_mode = pipe.state().route_mode(false);
                if !self.update_snapshot_if_owner(my_owner, |s| {
                    s.badge = badge.clone();
                    s.driver_rate_hz = telemetry.driver_rate_hz;
                    s.allowed_rates_hz = telemetry.allowed_rates_hz.clone();
                    s.active_sink_name = telemetry.active_sink_name.clone();
                    s.route_mode = route_mode;
                }) {
                    return Ok(TrackEndReason::Cancelled);
                }
                let _ = self.event_tx.send(PlaybackEvent::BadgeChanged(badge));
            } else {
                let verdict = verify_now(&telemetry, current_volume, current_strict);
                if !self.update_snapshot_if_owner(my_owner, |s| {
                    s.badge = verdict.badge.clone();
                    s.driver_rate_hz = telemetry.driver_rate_hz;
                    s.allowed_rates_hz = telemetry.allowed_rates_hz.clone();
                    s.active_sink_name = telemetry.active_sink_name.clone();
                    s.route_mode = if matches!(verdict.badge, BitPerfectBadge::BitPerfect { .. }) {
                        OutputRouteMode::PcmBitPerfect
                    } else {
                        OutputRouteMode::PcmStandard
                    };
                }) {
                    return Ok(TrackEndReason::Cancelled);
                }
                let _ = self
                    .event_tx
                    .send(PlaybackEvent::BadgeChanged(verdict.badge.clone()));

                if let Err(err) = verdict.strict_result {
                    self.finish_owned_stream_on_stop(my_owner, Some(err.clone()));
                    return Err(err);
                }
            }
        }

        let mut last_paused = start_paused;
        let mut last_topology_version = telemetry.topology_version;
        let mut last_sink_name = telemetry.active_sink_name.clone();
        let mut last_hotplug_check = Instant::now();
        if !needs_clock_verify
            && total_pushed_frames > frames_before_prefill
            && !ctrl.is_cancelled()
            && self.is_active_owner(my_owner)
            && let Some(started) = on_started.take()
        {
            started();
        }
        loop {
            if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                decode_cancel.store(true, Ordering::Release);
                self.finish_owned_stream_on_stop(my_owner, None);
                return Ok(TrackEndReason::Cancelled);
            }

            let current_topo = self.pw.topology_version.load(Ordering::Acquire);
            if force_stream_reconnect
                || current_topo != last_topology_version
                || last_hotplug_check.elapsed() >= Duration::from_millis(300)
            {
                last_hotplug_check = Instant::now();
                let mut check_tele = self.query_telemetry().unwrap_or_else(|_| telemetry.clone());
                let owner_stream_lost = check_tele.active_stream_owner_id != Some(my_owner);
                if force_stream_reconnect
                    || owner_stream_lost
                    || current_topo != last_topology_version
                    || check_tele.topology_version != last_topology_version
                    || check_tele.stream_error
                    || check_tele.stream_disconnected
                {
                    let triggered_by_abandon = force_stream_reconnect;
                    force_stream_reconnect = false;
                    // 防抖 120ms 等待 WirePlumber 默认 Sink 与热拔出重绑定稳定
                    for _ in 0..6 {
                        if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                            decode_cancel.store(true, Ordering::Release);
                            self.finish_owned_stream_on_stop(my_owner, None);
                            return Ok(TrackEndReason::Cancelled);
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    check_tele = self.query_telemetry().unwrap_or(check_tele);
                    if check_tele.sink_count == 0 {
                        std::thread::sleep(Duration::from_millis(200));
                        check_tele = self.query_telemetry().unwrap_or(check_tele);
                    }
                    if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                        decode_cancel.store(true, Ordering::Release);
                        self.finish_owned_stream_on_stop(my_owner, None);
                        return Ok(TrackEndReason::Cancelled);
                    }
                    last_topology_version = check_tele.topology_version;
                    let effective_disconnected = check_tele.stream_disconnected
                        || triggered_by_abandon
                        || check_tele.active_stream_owner_id != Some(my_owner);

                    match evaluate_hotplug_transition(
                        &last_sink_name,
                        &check_tele.active_sink_name,
                        check_tele.stream_error,
                        effective_disconnected,
                        check_tele.is_streaming,
                        last_paused,
                        check_tele.sink_count,
                    ) {
                        HotplugDecision::NoAction => {
                            if !check_tele.active_sink_name.is_empty() {
                                last_sink_name = check_tele.active_sink_name.clone();
                            }
                            telemetry = check_tele;
                        }
                        HotplugDecision::DeviceUnavailable => {
                            let err = PlaybackError::AudioFailure(
                                "音频输出设备已断开且无可用回退设备".to_string(),
                            );
                            self.finish_owned_stream_on_stop(my_owner, Some(err.clone()));
                            return Err(err);
                        }
                        HotplugDecision::ReconnectAndReverify => {
                            let prev_sink = last_sink_name.clone();
                            let resume_ms = self
                                .clock_store
                                .extrapolated_position_ms(check_tele.now_pw_ns, 0)
                                .map(|r| r.position_ms)
                                .unwrap_or(base_pts_ms);

                            if supports_in_place_seek {
                                match decoder.seek_ms(resume_ms) {
                                    Ok(()) => {}
                                    Err(crate::decoder::DecoderError::Cancelled) => {
                                        self.finish_owned_stream_on_stop(my_owner, None);
                                        return Ok(TrackEndReason::Cancelled);
                                    }
                                    Err(e) => {
                                        let err = PlaybackError::from(e);
                                        self.finish_owned_stream_on_stop(
                                            my_owner,
                                            Some(err.clone()),
                                        );
                                        return Err(err);
                                    }
                                }
                                pending_samples = None;
                                decoder_eof = false;
                                tail_progress = None;
                                base_pts_ms = resume_ms;
                                logical_base_pts_ns = base_pts_ms.saturating_mul(1_000_000);
                                total_pushed_frames = 0;
                            } else {
                                let pushed_ns = (total_pushed_frames as u128)
                                    .saturating_mul(1_000_000_000)
                                    / (u128::from(stream_rate_hz.max(1)));
                                logical_base_pts_ns =
                                    logical_base_pts_ns.saturating_add(pushed_ns as u64);
                                base_pts_ms = logical_base_pts_ns / 1_000_000;
                                total_pushed_frames = 0;
                            }

                            // 若正在进行 HDMI IEC 61937 直通而新 Sink 不再支持直通，则显式降级为 orender/5.1 Core PCM
                            if let Some(ref mut pipe) = atmos_pipe
                                && matches!(pipe.state(), AudioFallbackState::PassthroughIec61937)
                                && !check_tele.supports_iec958_eac3
                            {
                                let discovery = OrenderDiscovery::probe();
                                let launch_plan = build_orender_launch_plan(
                                    self.atmos_output_mode(),
                                    &discovery,
                                    None,
                                    None,
                                )
                                .ok();
                                let arg_refs: Vec<&str> = launch_plan
                                    .as_ref()
                                    .map(|plan| plan.args.iter().map(String::as_str).collect())
                                    .unwrap_or_default();
                                pipe.handle_passthrough_device_lost_with_args(
                                    &discovery, &arg_refs,
                                );
                                use_iec958_passthrough =
                                    matches!(pipe.state(), AudioFallbackState::PassthroughIec61937);
                                stream_rate_hz = if use_iec958_passthrough {
                                    crate::atmos_ipc::IEC61937_EAC3_CARRIER_HZ
                                } else {
                                    info.sample_rate_hz
                                };
                                stream_channels = if use_iec958_passthrough {
                                    2
                                } else if matches!(
                                    pipe.state(),
                                    AudioFallbackState::AtmosSubprocessOrender
                                ) {
                                    launch_plan
                                        .map(|p| p.output_channels)
                                        .unwrap_or_else(|| self.atmos_output_mode().channel_count())
                                } else {
                                    info.channels
                                };
                                current_volume = if use_iec958_passthrough {
                                    1.0
                                } else {
                                    ctrl.volume()
                                };
                                // 清除旧直通容器尚未发送的残留突发帧，避免误写进 PCM 流
                                pending_samples = None;
                            }

                            if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                                return Ok(TrackEndReason::Cancelled);
                            }

                            let (d_tx, d_rx) = std::sync::mpsc::channel();
                            let _ = self.pw.send(PwCmd::DiscardAndCloseIfOwner {
                                owner_id: my_owner,
                                reply: d_tx,
                            });
                            let _ = d_rx.recv_timeout(Duration::from_millis(500));

                            let mut reconnected_pair = None;
                            let mut last_open_err = String::new();
                            for attempt in 0..3 {
                                if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                                    return Ok(TrackEndReason::Cancelled);
                                }
                                if attempt > 0 {
                                    std::thread::sleep(Duration::from_millis(200));
                                }
                                let new_gen =
                                    self.generation_seq.fetch_add(1, Ordering::SeqCst) + 1;
                                self.min_publish_generation
                                    .store(new_gen, Ordering::Release);
                                let anchor = Arc::new(GaplessAnchor::default());
                                let ring_elems = (stream_rate_hz as usize)
                                    * (stream_channels as usize).min(SINK_MAX_CHANNELS)
                                    * RING_BUFFER_SECONDS;
                                let (prod, cons) = RingBuffer::<i32>::new(ring_elems.max(16_384));
                                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                                if let Err(e) = self.pw.send(PwCmd::OpenStream {
                                    owner_id: my_owner,
                                    rate_hz: stream_rate_hz,
                                    channels: stream_channels,
                                    volume: current_volume,
                                    initial_paused: last_paused,
                                    iec958_eac3_passthrough: use_iec958_passthrough,
                                    consumer: cons,
                                    generation: new_gen,
                                    generation_seq: Arc::clone(&self.generation_seq),
                                    min_publish_generation: Arc::clone(
                                        &self.min_publish_generation,
                                    ),
                                    logical_base_pts_ns,
                                    gapless_anchor: Arc::clone(&anchor),
                                    reply: reply_tx,
                                }) {
                                    last_open_err = e;
                                    continue;
                                }
                                match reply_rx.recv_timeout(Duration::from_secs(3)) {
                                    Ok(Ok(true)) => {
                                        let tele_after = if last_paused || ctrl.is_paused() {
                                            needs_clock_verify = true;
                                            self.query_telemetry()
                                                .map_err(PlaybackError::AudioFailure)?
                                        } else {
                                            let Some(t) = self
                                                .wait_for_streaming_and_query_cancellable(
                                                    Duration::from_secs(2),
                                                    Some(&decode_cancel),
                                                    Some(my_owner),
                                                    Some(&ctrl),
                                                )?
                                            else {
                                                return Ok(TrackEndReason::Cancelled);
                                            };
                                            if ctrl.is_paused() {
                                                needs_clock_verify = true;
                                            }
                                            t
                                        };
                                        reconnected_pair = Some((prod, anchor, tele_after));
                                        break;
                                    }
                                    Ok(Ok(false)) => {
                                        return Ok(TrackEndReason::Cancelled);
                                    }
                                    Ok(Err(e)) => last_open_err = e,
                                    Err(e) => last_open_err = format!("重连建流超时: {e}"),
                                }
                            }

                            let Some((new_prod, new_anchor, new_tele)) = reconnected_pair else {
                                let err = PlaybackError::AudioFailure(format!(
                                    "热插拔重连 PipeWire 流失败: {last_open_err}"
                                ));
                                self.finish_owned_stream_on_stop(my_owner, Some(err.clone()));
                                return Err(err);
                            };

                            if let Ok(mut st) = self.interactive.lock()
                                && self.is_active_owner(my_owner)
                            {
                                st.planner.record_active(stream_rate_hz, stream_channels);
                                st.active_iec958_passthrough = use_iec958_passthrough;
                            }

                            producer = new_prod;
                            active_anchor = Some(new_anchor);
                            telemetry = new_tele;
                            last_topology_version = telemetry.topology_version;
                            last_hotplug_check = Instant::now();
                            if !telemetry.active_sink_name.is_empty() {
                                last_sink_name = telemetry.active_sink_name.clone();
                            }

                            if !needs_clock_verify {
                                if let Some(ref pipe) = atmos_pipe {
                                    let badge = pipe.badge();
                                    let route_mode = pipe.state().route_mode(false);
                                    if !self.update_snapshot_if_owner(my_owner, |s| {
                                        s.badge = badge.clone();
                                        s.volume = current_volume;
                                        s.driver_rate_hz = telemetry.driver_rate_hz;
                                        s.allowed_rates_hz = telemetry.allowed_rates_hz.clone();
                                        s.active_sink_name = telemetry.active_sink_name.clone();
                                        s.route_mode = route_mode;
                                    }) {
                                        return Ok(TrackEndReason::Cancelled);
                                    }
                                    let _ = self.event_tx.send(PlaybackEvent::AudioDeviceChanged {
                                        previous_sink: prev_sink,
                                        current_sink: telemetry.active_sink_name.clone(),
                                        reconnected: true,
                                    });
                                    let _ = self.event_tx.send(PlaybackEvent::BadgeChanged(badge));
                                } else {
                                    let updated_verdict =
                                        verify_now(&telemetry, current_volume, current_strict);
                                    if !self.update_snapshot_if_owner(my_owner, |s| {
                                        s.badge = updated_verdict.badge.clone();
                                        s.driver_rate_hz = telemetry.driver_rate_hz;
                                        s.allowed_rates_hz = telemetry.allowed_rates_hz.clone();
                                        s.active_sink_name = telemetry.active_sink_name.clone();
                                        s.route_mode = if matches!(
                                            updated_verdict.badge,
                                            BitPerfectBadge::BitPerfect { .. }
                                        ) {
                                            OutputRouteMode::PcmBitPerfect
                                        } else {
                                            OutputRouteMode::PcmStandard
                                        };
                                    }) {
                                        return Ok(TrackEndReason::Cancelled);
                                    }
                                    let _ = self.event_tx.send(PlaybackEvent::AudioDeviceChanged {
                                        previous_sink: prev_sink,
                                        current_sink: telemetry.active_sink_name.clone(),
                                        reconnected: true,
                                    });
                                    let _ = self.event_tx.send(PlaybackEvent::BadgeChanged(
                                        updated_verdict.badge.clone(),
                                    ));

                                    if let Err(err) = updated_verdict.strict_result {
                                        self.finish_owned_stream_on_stop(
                                            my_owner,
                                            Some(err.clone()),
                                        );
                                        return Err(err);
                                    }
                                }
                            } else {
                                let _ = self.event_tx.send(PlaybackEvent::AudioDeviceChanged {
                                    previous_sink: prev_sink,
                                    current_sink: telemetry.active_sink_name.clone(),
                                    reconnected: true,
                                });
                            }
                        }
                    }
                }
            }

            if let Some(target_ms) = ctrl.take_pending_seek_ms() {
                pending_samples = None;
                decoder_eof = false;
                tail_progress = None;
                if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                    return Ok(TrackEndReason::Cancelled);
                }
                if !supports_in_place_seek {
                    decode_cancel.store(true, Ordering::Release);
                    let (d_tx, d_rx) = std::sync::mpsc::channel();
                    let _ = self.pw.send(PwCmd::DiscardAndCloseIfOwner {
                        owner_id: my_owner,
                        reply: d_tx,
                    });
                    let _ = d_rx.recv_timeout(Duration::from_millis(500));
                    if let Ok(mut st) = self.interactive.lock()
                        && self.is_active_owner(my_owner)
                    {
                        drop(st.active_producer.take());
                        st.active_anchor = None;
                        st.total_pushed_frames = 0;
                        st.planner = RateSwitchPlanner::default();
                        st.active_iec958_passthrough = false;
                    }
                    self.update_snapshot_if_owner(my_owner, |s| {
                        s.state = PlaybackState::Seeking { target_ms };
                    });
                    return Ok(TrackEndReason::SeekRestartRequired(target_ms));
                }

                // 本地/试听支持原地精细 Seek：丢弃旧 PipeWire 队列并重锚定流时钟
                self.update_snapshot_if_owner(my_owner, |s| {
                    s.state = PlaybackState::Seeking { target_ms };
                });
                match decoder.seek_ms(target_ms) {
                    Ok(()) => {}
                    Err(crate::decoder::DecoderError::Cancelled) => {
                        self.finish_owned_stream_on_stop(my_owner, None);
                        return Ok(TrackEndReason::Cancelled);
                    }
                    Err(e) => {
                        let err = PlaybackError::from(e);
                        self.finish_owned_stream_on_stop(my_owner, Some(err.clone()));
                        return Err(err);
                    }
                }
                base_pts_ms = target_ms;
                logical_base_pts_ns = base_pts_ms.saturating_mul(1_000_000);
                total_pushed_frames = 0;

                if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                    return Ok(TrackEndReason::Cancelled);
                }

                let (d_tx, d_rx) = std::sync::mpsc::channel();
                let _ = self.pw.send(PwCmd::DiscardAndCloseIfOwner {
                    owner_id: my_owner,
                    reply: d_tx,
                });
                let _ = d_rx.recv_timeout(Duration::from_millis(500));

                if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                    return Ok(TrackEndReason::Cancelled);
                }

                // 立即将原子时钟归位到目标 Seek 位置并递增代际，消除建流前的旧位置回闪
                let new_gen = self.reset_clock_for_track_transition(target_ms);
                let seek_paused = ctrl.is_paused();
                let anchor = Arc::new(GaplessAnchor::default());
                let ring_elems = (stream_rate_hz as usize)
                    * (stream_channels as usize).min(SINK_MAX_CHANNELS)
                    * RING_BUFFER_SECONDS;
                let (prod, cons) = RingBuffer::<i32>::new(ring_elems.max(16_384));
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                self.pw
                    .send(PwCmd::OpenStream {
                        owner_id: my_owner,
                        rate_hz: stream_rate_hz,
                        channels: stream_channels,
                        volume: current_volume,
                        initial_paused: seek_paused,
                        iec958_eac3_passthrough: use_iec958_passthrough,
                        consumer: cons,
                        generation: new_gen,
                        generation_seq: Arc::clone(&self.generation_seq),
                        min_publish_generation: Arc::clone(&self.min_publish_generation),
                        logical_base_pts_ns,
                        gapless_anchor: Arc::clone(&anchor),
                        reply: reply_tx,
                    })
                    .map_err(PlaybackError::AudioFailure)?;
                let installed = reply_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|e| PlaybackError::AudioFailure(format!("Seek 重建流超时: {e}")))?
                    .map_err(PlaybackError::AudioFailure)?;
                if !installed {
                    return Ok(TrackEndReason::Cancelled);
                }

                producer = prod;
                active_anchor = Some(anchor);
                last_paused = seek_paused;
                force_stream_reconnect = false;
                last_hotplug_check = Instant::now();
                last_topology_version = self.pw.topology_version.load(Ordering::Acquire);
                if !self.update_snapshot_if_owner(my_owner, |s| {
                    s.state = if last_paused {
                        PlaybackState::Paused
                    } else {
                        PlaybackState::Playing
                    };
                }) {
                    return Ok(TrackEndReason::Cancelled);
                }
                let _ = self.event_tx.send(PlaybackEvent::Seeked {
                    position_ms: target_ms,
                });
            }

            let want_vol = if use_iec958_passthrough {
                1.0
            } else {
                ctrl.volume()
            };
            let want_strict = ctrl.is_strict();
            if (want_vol - current_volume).abs() > 1e-4 || want_strict != current_strict {
                if (want_vol - current_volume).abs() > 1e-4 {
                    let _ = self.pw.send(PwCmd::SetVolume {
                        owner_id: Some(my_owner),
                        volume: want_vol,
                    });
                    current_volume = want_vol;
                }
                current_strict = want_strict;
                if let Ok(fresh_tele) = self.query_telemetry() {
                    telemetry = fresh_tele;
                }
                if let Some(ref pipe) = atmos_pipe {
                    let badge = pipe.badge();
                    let route_mode = pipe.state().route_mode(false);
                    if !self.update_snapshot_if_owner(my_owner, |s| {
                        s.volume = current_volume;
                        s.strict_bit_perfect = current_strict;
                        s.badge = badge.clone();
                        s.route_mode = route_mode;
                    }) {
                        return Ok(TrackEndReason::Cancelled);
                    }
                    let _ = self.event_tx.send(PlaybackEvent::BadgeChanged(badge));
                } else {
                    let updated_verdict = verify_now(&telemetry, current_volume, current_strict);
                    if !self.update_snapshot_if_owner(my_owner, |s| {
                        s.volume = current_volume;
                        s.strict_bit_perfect = current_strict;
                        s.badge = updated_verdict.badge.clone();
                        s.route_mode = if matches!(
                            updated_verdict.badge,
                            BitPerfectBadge::BitPerfect { .. }
                        ) {
                            OutputRouteMode::PcmBitPerfect
                        } else {
                            OutputRouteMode::PcmStandard
                        };
                    }) {
                        return Ok(TrackEndReason::Cancelled);
                    }
                    let _ = self
                        .event_tx
                        .send(PlaybackEvent::BadgeChanged(updated_verdict.badge.clone()));
                    if let Err(err) = updated_verdict.strict_result {
                        self.finish_owned_stream_on_stop(my_owner, Some(err.clone()));
                        return Err(err);
                    }
                }
            }

            let want_paused = ctrl.is_paused();
            if want_paused != last_paused {
                let _ = self.pw.send(PwCmd::SetPaused {
                    owner_id: Some(my_owner),
                    paused: want_paused,
                });
                last_paused = want_paused;
                let mut changed = false;
                self.snap_tx.send_if_modified(|s| {
                    if !self.is_active_owner(my_owner) {
                        return false;
                    }
                    let target = if want_paused {
                        PlaybackState::Paused
                    } else {
                        PlaybackState::Playing
                    };
                    if s.state != target {
                        s.state = target;
                        changed = true;
                        true
                    } else {
                        false
                    }
                });
                if changed {
                    let _ = self.event_tx.send(PlaybackEvent::StateChanged {
                        is_playing: !want_paused,
                    });
                }
            }

            if want_paused {
                tail_progress = None;
                std::thread::sleep(Duration::from_millis(12));
                continue;
            }

            if needs_clock_verify {
                let Some(fresh_tele) = self.wait_for_streaming_and_query_cancellable(
                    Duration::from_secs(2),
                    Some(&decode_cancel),
                    Some(my_owner),
                    Some(&ctrl),
                )?
                else {
                    self.finish_owned_stream_on_stop(my_owner, None);
                    return Ok(TrackEndReason::Cancelled);
                };
                telemetry = fresh_tele;
                if !ctrl.is_paused() {
                    needs_clock_verify = false;
                    last_topology_version = telemetry.topology_version;
                    if !telemetry.active_sink_name.is_empty() {
                        last_sink_name = telemetry.active_sink_name.clone();
                    }
                    if let Some(ref pipe) = atmos_pipe {
                        let badge = pipe.badge();
                        let route_mode = pipe.state().route_mode(false);
                        if !self.update_snapshot_if_owner(my_owner, |s| {
                            s.badge = badge.clone();
                            s.driver_rate_hz = telemetry.driver_rate_hz;
                            s.allowed_rates_hz = telemetry.allowed_rates_hz.clone();
                            s.active_sink_name = telemetry.active_sink_name.clone();
                            s.route_mode = route_mode;
                        }) {
                            return Ok(TrackEndReason::Cancelled);
                        }
                        let _ = self.event_tx.send(PlaybackEvent::BadgeChanged(badge));
                    } else {
                        let verdict = verify_now(&telemetry, current_volume, current_strict);
                        if !self.update_snapshot_if_owner(my_owner, |s| {
                            s.badge = verdict.badge.clone();
                            s.driver_rate_hz = telemetry.driver_rate_hz;
                            s.allowed_rates_hz = telemetry.allowed_rates_hz.clone();
                            s.active_sink_name = telemetry.active_sink_name.clone();
                            s.route_mode =
                                if matches!(verdict.badge, BitPerfectBadge::BitPerfect { .. }) {
                                    OutputRouteMode::PcmBitPerfect
                                } else {
                                    OutputRouteMode::PcmStandard
                                };
                        }) {
                            return Ok(TrackEndReason::Cancelled);
                        }
                        let _ = self
                            .event_tx
                            .send(PlaybackEvent::BadgeChanged(verdict.badge.clone()));
                        if let Err(err) = verdict.strict_result {
                            self.finish_owned_stream_on_stop(my_owner, Some(err.clone()));
                            return Err(err);
                        }
                    }
                }
            }

            // Decoder EOF may arrive two seconds ahead of the sink. Continue
            // servicing commands and hotplug on the outgoing worker until the
            // tail fits the handoff window, without reading past decoder EOF.
            if decoder_eof {
                if producer.is_abandoned() {
                    force_stream_reconnect = true;
                    continue;
                }
                let queued = producer.buffer().capacity() - producer.slots();
                let lead_frames = stream_rate_hz as usize * HANDOFF_LEAD_MS / 1000;
                if queued > lead_frames * stream_channels as usize {
                    // A connected but stalled sink must not keep the worker
                    // alive indefinitely. Pauses and seeks reset this deadline.
                    let (previous, since) = tail_progress.get_or_insert((queued, Instant::now()));
                    if *previous != queued {
                        *previous = queued;
                        *since = Instant::now();
                    } else if since.elapsed() >= Duration::from_secs(3) {
                        let error = PlaybackError::AudioFailure("PipeWire 尾音排空停滞".into());
                        self.finish_owned_stream_on_stop(my_owner, Some(error.clone()));
                        return Err(error);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                let mut state = self
                    .interactive
                    .lock()
                    .map_err(|_| PlaybackError::AudioFailure("播放引擎状态锁已损坏".to_string()))?;
                if !self.is_active_owner(my_owner) {
                    return Ok(TrackEndReason::Cancelled);
                }
                state.active_producer = Some(producer);
                state.active_anchor = active_anchor;
                state.total_pushed_frames = total_pushed_frames;
                return Ok(TrackEndReason::Completed);
            }

            let next_chunk = if let Some((samples, offset, frames)) = pending_samples.take() {
                Ok(Some((samples, offset, frames)))
            } else {
                let prev_atmos_state = atmos_pipe.as_ref().map(|p| p.state().clone());
                let read_res = read_next_playback_chunk(
                    decoder.as_mut(),
                    &mut atmos_pipe,
                    stream_channels as usize,
                    Some(&decode_cancel),
                )
                .map(|opt| opt.map(|chunk| (chunk.samples_s32, 0usize, chunk.frames as u64)));
                if prev_atmos_state.as_ref() != atmos_pipe.as_ref().map(AtmosPacketPipeline::state)
                    && let Some(ref pipe) = atmos_pipe
                {
                    let badge = pipe.badge();
                    let route_mode = pipe.state().route_mode(false);
                    if self.update_snapshot_if_owner(my_owner, |s| {
                        s.badge = badge.clone();
                        s.route_mode = route_mode;
                    }) {
                        let _ = self.event_tx.send(PlaybackEvent::BadgeChanged(badge));
                    }
                    let next_iec958 =
                        matches!(pipe.state(), AudioFallbackState::PassthroughIec61937);
                    if use_iec958_passthrough && !next_iec958 {
                        // 运行中直通退化为 PCM：切回 PCM 参数并强制重建流，禁止向 IEC 61937 流喂入原始 PCM。
                        use_iec958_passthrough = false;
                        stream_rate_hz = info.sample_rate_hz;
                        stream_channels = info.channels;
                        current_volume = ctrl.volume();
                        if let Ok(Some((samples, offset, frames))) = read_res {
                            pending_samples = Some((samples, offset, frames));
                        }
                        force_stream_reconnect = true;
                        continue;
                    }
                }
                read_res
            };

            match next_chunk {
                Ok(Some((samples, offset, frames))) => {
                    match push_all_blocking_with_pause_and_ctrl(
                        &mut producer,
                        &samples[offset..],
                        &ctrl,
                        &decode_cancel,
                        &self.pw.topology_version,
                        last_topology_version,
                    ) {
                        PushChunkOutcome::Completed => {
                            total_pushed_frames = total_pushed_frames.saturating_add(frames);
                            if frames > 0
                                && !ctrl.is_cancelled()
                                && self.is_active_owner(my_owner)
                                && let Some(started) = on_started.take()
                            {
                                started();
                            }
                        }
                        PushChunkOutcome::TopologyChanged(written_rel)
                        | PushChunkOutcome::Paused(written_rel) => {
                            let ch = (stream_channels as usize).max(1);
                            let written_frames = (written_rel / ch) as u64;
                            total_pushed_frames =
                                total_pushed_frames.saturating_add(written_frames);
                            let next_off = offset.saturating_add(written_rel);
                            if next_off < samples.len() {
                                let remaining_frames = ((samples.len() - next_off) / ch) as u64;
                                pending_samples = Some((samples, next_off, remaining_frames));
                            }
                            continue;
                        }
                        PushChunkOutcome::Seek => {
                            continue;
                        }
                        PushChunkOutcome::Abandoned(written_rel) => {
                            if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                                self.finish_owned_stream_on_stop(my_owner, None);
                                return Ok(TrackEndReason::Cancelled);
                            }
                            let ch = (stream_channels as usize).max(1);
                            let written_frames = (written_rel / ch) as u64;
                            total_pushed_frames =
                                total_pushed_frames.saturating_add(written_frames);
                            let next_off = offset.saturating_add(written_rel);
                            if next_off < samples.len() {
                                let remaining_frames = ((samples.len() - next_off) / ch) as u64;
                                pending_samples = Some((samples, next_off, remaining_frames));
                            }
                            // 消费端意外断开时强制触发热插拔/重连检测，避免线程丢包或静默空转到 EOF
                            force_stream_reconnect = true;
                            continue;
                        }
                        PushChunkOutcome::Cancelled => {
                            self.finish_owned_stream_on_stop(my_owner, None);
                            return Ok(TrackEndReason::Cancelled);
                        }
                    }
                }
                Ok(None) => decoder_eof = true,
                Err(crate::decoder::DecoderError::Cancelled) => {
                    self.finish_owned_stream_on_stop(my_owner, None);
                    return Ok(TrackEndReason::Cancelled);
                }
                Err(e) => {
                    if ctrl.is_cancelled() || !self.is_active_owner(my_owner) {
                        return Ok(TrackEndReason::Cancelled);
                    }
                    let err = PlaybackError::from(e);
                    self.finish_owned_stream_on_stop(my_owner, Some(err.clone()));
                    return Err(err);
                }
            }
        }
    }

    /// 依次播放本地文件列表（自动执行同率 Gapless 复用与跨率 `DrainingForRateSwitch`）。
    pub fn play_local_sequence<F>(
        &self,
        paths: &[PathBuf],
        strict_bit_perfect: bool,
        volume: f32,
        max_secs_per_track: Option<u64>,
        cancel: Arc<AtomicBool>,
        on_progress: F,
    ) -> Result<PlayLocalOutcome, PlaybackError>
    where
        F: FnMut(&PlaybackSnapshot, u64, u64),
    {
        let sources: Vec<DecoderTrackSource> = paths
            .iter()
            .enumerate()
            .map(|(idx, path)| {
                let p = path.clone();
                let title = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown")
                    .to_string();
                DecoderTrackSource {
                    track_id: format!("local-{idx}"),
                    title,
                    artist: "Local Lossless".to_string(),
                    album: String::new(),
                    start_pts_ms: 0,
                    post_open_seek_ms: None,
                    open_decoder: Box::new(move |tok| {
                        let dec = FfmpegDecoder::open_file(&p, tok)
                            .map_err(|e| PlaybackError::AudioFailure(e.to_string()))?;
                        Ok(Box::new(dec) as Box<dyn AudioDecoder>)
                    }),
                }
            })
            .collect();

        self.play_sources(
            sources,
            strict_bit_perfect,
            volume,
            max_secs_per_track,
            cancel,
            on_progress,
        )
    }

    /// 依次播放任意 `DecoderTrackSource`（M1a 本地与 M1b 在线/试听流统一主路径）。
    pub fn play_sources<F>(
        &self,
        sources: Vec<DecoderTrackSource>,
        strict_bit_perfect: bool,
        volume: f32,
        max_secs_per_track: Option<u64>,
        cancel: Arc<AtomicBool>,
        mut on_progress: F,
    ) -> Result<PlayLocalOutcome, PlaybackError>
    where
        F: FnMut(&PlaybackSnapshot, u64, u64),
    {
        let mut planner = RateSwitchPlanner::default();
        let mut active_producer: Option<Producer<i32>> = None;
        let mut active_anchor: Option<Arc<GaplessAnchor>> = None;
        let mut total_pushed_frames: u64 = 0;
        let mut reports = Vec::with_capacity(sources.len());

        for source in sources {
            if cancel.load(Ordering::Acquire) {
                break;
            }

            let mut decoder = (source.open_decoder)(Arc::clone(&cancel))?;
            if let Some(seek_ms) = source.post_open_seek_ms
                && seek_ms > 0
            {
                decoder
                    .seek_ms(seek_ms)
                    .map_err(|e| PlaybackError::AudioFailure(e.to_string()))?;
            }
            let base_pts_ms = source
                .post_open_seek_ms
                .filter(|&ms| ms > source.start_pts_ms)
                .unwrap_or(source.start_pts_ms);
            let logical_base_pts_ns = base_pts_ms.saturating_mul(1_000_000);

            let info = decoder.info().clone();
            let track = TrackMetadata {
                track_id: source.track_id,
                title: source.title,
                artist: source.artist,
                album: source.album,
                codec: info.codec_name.clone(),
                sample_rate_hz: info.sample_rate_hz,
                bit_depth: info.bit_depth,
                channels: info.channels,
                duration_ms: info.duration_ms,
            };

            let action = planner.plan_next(info.sample_rate_hz, info.channels);
            let switch_label = match action {
                RateSwitchAction::CreateFreshStream => "CreateFreshStream".to_string(),
                RateSwitchAction::ReuseGapless => "ReuseGapless".to_string(),
                RateSwitchAction::DrainAndRecreate { from_hz, to_hz } => {
                    format!("DrainingForRateSwitch({from_hz}->{to_hz})")
                }
            };
            tracing::debug!(
                track = %track.title,
                rate_hz = info.sample_rate_hz,
                action = %switch_label,
                "规划 PipeWire 音轨切换动作"
            );

            if let RateSwitchAction::DrainAndRecreate { from_hz, to_hz } = action {
                // 1. 进入 DrainingForRateSwitch 状态，等待旧缓冲彻底排空
                self.update_snapshot(|s| {
                    s.state = PlaybackState::DrainingForRateSwitch {
                        from_hz,
                        to_hz,
                        next_track_id: track.track_id.clone(),
                    };
                });
                drop(active_producer.take());
                let (d_tx, d_rx) = std::sync::mpsc::channel();
                self.pw
                    .send(PwCmd::DrainAndClose { reply: d_tx })
                    .map_err(PlaybackError::AudioFailure)?;
                let _ = d_rx.recv_timeout(Duration::from_secs(3));
                let _ = self
                    .event_tx
                    .send(PlaybackEvent::RateSwitched { from_hz, to_hz });
            }

            let generation = self.generation_seq.fetch_add(1, Ordering::SeqCst) + 1;

            // 同率 Gapless 直接复用已有 rtrb 生产者；否则创建新环形缓冲并建流
            let producer = match action {
                RateSwitchAction::ReuseGapless if active_producer.is_some() => {
                    if let Some(anchor) = active_anchor.as_ref() {
                        anchor.schedule(total_pushed_frames, generation, logical_base_pts_ns);
                    }
                    active_producer.take().expect("checked")
                }
                _ => {
                    total_pushed_frames = 0;
                    let anchor = Arc::new(GaplessAnchor::default());
                    active_anchor = Some(Arc::clone(&anchor));
                    let ring_elems = (info.sample_rate_hz as usize)
                        * (info.channels as usize).min(SINK_MAX_CHANNELS)
                        * RING_BUFFER_SECONDS;
                    let (prod, cons) = RingBuffer::<i32>::new(ring_elems.max(16_384));
                    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                    let owner_id = self.active_owner_id.fetch_add(1, Ordering::SeqCst) + 1;
                    self.pw
                        .send(PwCmd::OpenStream {
                            owner_id,
                            rate_hz: info.sample_rate_hz,
                            channels: info.channels,
                            volume,
                            initial_paused: false,
                            iec958_eac3_passthrough: false,
                            consumer: cons,
                            generation,
                            generation_seq: Arc::clone(&self.generation_seq),
                            min_publish_generation: Arc::clone(&self.min_publish_generation),
                            logical_base_pts_ns,
                            gapless_anchor: anchor,
                            reply: reply_tx,
                        })
                        .map_err(PlaybackError::AudioFailure)?;
                    let installed = reply_rx
                        .recv_timeout(Duration::from_secs(3))
                        .map_err(|e| PlaybackError::AudioFailure(format!("建流超时: {e}")))?
                        .map_err(PlaybackError::AudioFailure)?;
                    if !installed {
                        break;
                    }
                    planner.record_active(info.sample_rate_hz, info.channels);
                    prod
                }
            };

            self.update_snapshot(|s| {
                s.current_track = Some(track.clone());
                s.state = PlaybackState::Playing;
                s.volume = volume;
                s.strict_bit_perfect = strict_bit_perfect;
            });
            let _ = self
                .event_tx
                .send(PlaybackEvent::TrackChanged(Some(track.clone())));

            // 等待流进入 Streaming 后再异步核对真实 Driver 时钟
            let telemetry = self.wait_for_streaming_and_query(Duration::from_secs(2))?;
            let sink_supports_rate = telemetry.sink_supported_rates.is_empty()
                || telemetry
                    .sink_supported_rates
                    .contains(&info.sample_rate_hz);

            let verdict = verify_driver_clock(&DriverClockObservation {
                track_rate_hz: info.sample_rate_hz,
                track_bit_depth: info.bit_depth,
                driver_rate_hz: telemetry.driver_rate_hz,
                stream_graph_rate_hz: telemetry.stream_graph_rate_hz,
                allowed_rates_hz: telemetry.allowed_rates_hz.clone(),
                sink_supports_rate,
                volume,
                strict_bit_perfect,
            });

            self.update_snapshot(|s| {
                s.badge = verdict.badge.clone();
                s.driver_rate_hz = telemetry.driver_rate_hz;
                s.allowed_rates_hz = telemetry.allowed_rates_hz.clone();
                s.active_sink_name = telemetry.active_sink_name.clone();
                s.route_mode = if matches!(verdict.badge, BitPerfectBadge::BitPerfect { .. }) {
                    OutputRouteMode::PcmBitPerfect
                } else {
                    OutputRouteMode::PcmStandard
                };
            });
            let _ = self
                .event_tx
                .send(PlaybackEvent::BadgeChanged(verdict.badge.clone()));

            if let Err(err) = verdict.strict_result {
                // Strict 模式立即停流并上报 ClockMismatch（含一键配置模板指引）
                let (d_tx, d_rx) = std::sync::mpsc::channel();
                let _ = self.pw.send(PwCmd::DrainAndClose { reply: d_tx });
                let _ = d_rx.recv_timeout(Duration::from_millis(500));
                self.update_snapshot(|s| {
                    s.state = PlaybackState::Error(err.clone());
                });
                return Err(err);
            }

            let mut producer = producer;
            let track_start = Instant::now();
            let mut last_print = Instant::now() - Duration::from_millis(250);
            let mut last_pos_ms = 0u64;

            // 解码并向 PipeWire 环形缓冲泵送 PCM
            loop {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                if let Some(max_s) = max_secs_per_track
                    && track_start.elapsed() >= Duration::from_secs(max_s)
                {
                    break;
                }

                match decoder.read_next_chunk() {
                    Ok(Some(chunk)) => {
                        push_all_blocking(&mut producer, &chunk.samples_s32, &cancel);
                        total_pushed_frames =
                            total_pushed_frames.saturating_add(chunk.frames as u64);
                        if last_print.elapsed() >= Duration::from_millis(250) {
                            let tele = self.query_telemetry().unwrap_or_default();
                            if let Some(reading) =
                                self.clock_store.extrapolated_position_ms(tele.now_pw_ns, 0)
                            {
                                last_pos_ms = reading.position_ms;
                                let snap = self.clock_store.read_snapshot();
                                on_progress(
                                    &self.controller.snapshot(),
                                    reading.position_ms,
                                    snap.pw_buffered_frames,
                                );
                            }
                            last_print = Instant::now();
                        }
                    }
                    Ok(None) => break,
                    Err(crate::decoder::DecoderError::Cancelled) => break,
                    Err(e) => return Err(PlaybackError::AudioFailure(e.to_string())),
                }
            }

            active_producer = Some(producer);
            reports.push(TrackPlaybackReport {
                track,
                badge: verdict.badge,
                driver_rate_hz: telemetry.driver_rate_hz,
                allowed_rates_hz: telemetry.allowed_rates_hz,
                active_sink_name: telemetry.active_sink_name,
                switch_action: switch_label,
                last_position_ms: last_pos_ms,
            });
        }

        // 收尾排空剩余缓冲
        drop(active_producer.take());
        let (d_tx, d_rx) = std::sync::mpsc::channel();
        let _ = self.pw.send(PwCmd::DrainAndClose { reply: d_tx });
        d_rx.recv_timeout(Duration::from_secs(3))
            .map_err(|err| PlaybackError::AudioFailure(format!("PipeWire 排空失败: {err}")))?;
        let snap = self.clock_store.read_snapshot();
        let end = reports
            .last()
            .filter(|_| max_secs_per_track.is_none() && !cancel.load(Ordering::Acquire))
            .map(|report| report.track.duration_ms);
        let frozen = frozen_clock(snap, snap.pw_now_ns.max(0) as u64, end);
        self.clock_store.publish(frozen);
        if let Some(report) = reports.last_mut() {
            report.last_position_ms = frozen.logical_base_pts_ns / 1_000_000;
        }
        self.update_snapshot(|s| {
            s.state = PlaybackState::Idle;
            s.badge = BitPerfectBadge::Inactive;
        });

        Ok(PlayLocalOutcome { reports })
    }

    pub fn set_volume(&self, volume: f32) -> Result<(), String> {
        self.pw.send(PwCmd::SetVolume {
            owner_id: None,
            volume,
        })
    }

    pub fn set_paused(&self, paused: bool) -> Result<(), String> {
        self.pw.send(PwCmd::SetPaused {
            owner_id: None,
            paused,
        })?;
        let mut changed = false;
        self.snap_tx.send_if_modified(|s| {
            let next = match (&s.state, paused) {
                (PlaybackState::Playing, true) => Some(PlaybackState::Paused),
                (PlaybackState::Paused, false) => Some(PlaybackState::Playing),
                _ => None,
            };
            if let Some(next_state) = next {
                s.state = next_state;
                changed = true;
                true
            } else {
                false
            }
        });
        if changed {
            let _ = self.event_tx.send(PlaybackEvent::StateChanged {
                is_playing: !paused,
            });
        }
        Ok(())
    }

    fn wait_for_streaming_and_query(
        &self,
        timeout: Duration,
    ) -> Result<PwRuntimeTelemetry, PlaybackError> {
        Ok(self
            .wait_for_streaming_and_query_cancellable(timeout, None, None, None)?
            .expect("non-cancellable query always returns telemetry"))
    }

    fn wait_for_streaming_and_query_cancellable(
        &self,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
        owner_id: Option<u64>,
        ctrl: Option<&InteractiveTrackControl>,
    ) -> Result<Option<PwRuntimeTelemetry>, PlaybackError> {
        let is_aborted = || {
            cancel.is_some_and(|c| c.load(Ordering::Acquire))
                || owner_id.is_some_and(|id| !self.is_active_owner(id))
        };
        let deadline = Instant::now() + timeout;
        loop {
            if is_aborted() {
                return Ok(None);
            }
            let tele = self
                .query_telemetry()
                .map_err(PlaybackError::AudioFailure)?;
            if ctrl.is_some_and(|c| c.is_paused()) {
                return Ok(Some(tele));
            }
            if tele.is_streaming && (tele.driver_rate_hz > 0 || tele.stream_graph_rate_hz > 0) {
                // 等待一小个 graph 周期让 Sink Format 参数完成重协商收敛（可被取消令牌、暂停或会话切换即时打断）
                for _ in 0..3 {
                    if is_aborted() {
                        return Ok(None);
                    }
                    if ctrl.is_some_and(|c| c.is_paused()) {
                        return Ok(Some(tele));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                if is_aborted() {
                    return Ok(None);
                }
                return self
                    .query_telemetry()
                    .map(Some)
                    .map_err(PlaybackError::AudioFailure);
            }
            if Instant::now() >= deadline {
                return Ok(Some(tele));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn query_telemetry(&self) -> Result<PwRuntimeTelemetry, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.pw.send(PwCmd::QueryRuntimeInfo { reply: tx })?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|e| format!("查询 PipeWire 运行时状态超时: {e}"))
    }

    fn update_snapshot<F: FnOnce(&mut PlaybackSnapshot)>(&self, f: F) {
        self.snap_tx.send_modify(f);
    }
}

/// 生成供用户快速开启多采样率的参考提示。
pub fn format_strict_mismatch_advice(err: &PlaybackError) -> String {
    format!(
        "{err}\n建议检查 `{}`，写入：\n{}",
        HiresPipewireConfigGuide::RELATIVE_CONF_PATH,
        HiresPipewireConfigGuide::recommended_conf_content()
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushChunkOutcome {
    Completed,
    Seek,
    Paused(usize),
    TopologyChanged(usize),
    Abandoned(usize),
    Cancelled,
}

fn push_all_blocking_with_pause_and_ctrl(
    producer: &mut Producer<i32>,
    mut samples: &[i32],
    ctrl: &InteractiveTrackControl,
    decode_cancel: &AtomicBool,
    topology_version: &AtomicU64,
    seen_topology: u64,
) -> PushChunkOutcome {
    let mut written_total = 0usize;
    while !samples.is_empty() {
        if ctrl.is_cancelled() || decode_cancel.load(Ordering::Acquire) {
            return PushChunkOutcome::Cancelled;
        }
        if ctrl.has_pending_seek.load(Ordering::Acquire) {
            return PushChunkOutcome::Seek;
        }
        if topology_version.load(Ordering::Acquire) != seen_topology {
            return PushChunkOutcome::TopologyChanged(written_total);
        }
        if ctrl.is_paused() {
            // 立刻退出推入循环，让外层播放线程在数毫秒内转发 PwCmd::SetPaused 并保留未写入切片
            return PushChunkOutcome::Paused(written_total);
        }
        if producer.is_abandoned() {
            return PushChunkOutcome::Abandoned(written_total);
        }
        let avail = producer.slots();
        if avail == 0 {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let n = avail.min(samples.len());
        if let Ok(mut chunk) = producer.write_chunk(n) {
            let (first, second) = chunk.as_mut_slices();
            let f_len = first.len();
            first.copy_from_slice(&samples[..f_len]);
            if !second.is_empty() {
                second.copy_from_slice(&samples[f_len..f_len + second.len()]);
            }
            chunk.commit_all();
            written_total += n;
            samples = &samples[n..];
        }
    }
    PushChunkOutcome::Completed
}

fn push_all_blocking(producer: &mut Producer<i32>, mut samples: &[i32], cancel: &AtomicBool) {
    while !samples.is_empty() && !cancel.load(Ordering::Acquire) {
        let avail = producer.slots();
        if avail == 0 {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let n = avail.min(samples.len());
        if let Ok(mut chunk) = producer.write_chunk(n) {
            let (first, second) = chunk.as_mut_slices();
            let f_len = first.len();
            first.copy_from_slice(&samples[..f_len]);
            if !second.is_empty() {
                second.copy_from_slice(&samples[f_len..f_len + second.len()]);
            }
            chunk.commit_all();
            samples = &samples[n..];
        }
    }
}

fn parse_rate_list(raw: &str) -> Vec<u32> {
    raw.split(|c: char| !c.is_ascii_digit())
        .filter_map(|tok| tok.parse::<u32>().ok())
        .filter(|&r| (8_000..=768_000).contains(&r))
        .collect()
}

fn extract_json_name_field(raw: &str) -> Option<String> {
    let idx = raw.find("\"name\"")?;
    let rest = &raw[idx + 6..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let stripped = after_colon.strip_prefix('"')?;
    let end = stripped.find('"')?;
    Some(stripped[..end].to_string())
}

fn collect_rates_from_enum_pod(pod: &spa::pod::Pod, out: &mut Vec<u32>) {
    use spa::pod::deserialize::PodDeserializer;
    use spa::pod::{ChoiceValue, Value};

    let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(pod.as_bytes()) else {
        return;
    };
    let mut rates_set: HashSet<u32> = out.iter().copied().collect();
    for prop in obj.properties {
        if prop.key == spa_sys::SPA_FORMAT_AUDIO_rate {
            match prop.value {
                Value::Int(r) if r > 0 => {
                    rates_set.insert(r as u32);
                }
                Value::Choice(ChoiceValue::Int(choice)) => match choice.1 {
                    spa::utils::ChoiceEnum::None(r) if r > 0 => {
                        rates_set.insert(r as u32);
                    }
                    spa::utils::ChoiceEnum::Enum {
                        default,
                        alternatives,
                    } => {
                        if default > 0 {
                            rates_set.insert(default as u32);
                        }
                        for r in alternatives {
                            if r > 0 {
                                rates_set.insert(r as u32);
                            }
                        }
                    }
                    spa::utils::ChoiceEnum::Range { min, max, default } => {
                        for common in [
                            44_100u32, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
                        ] {
                            if (common as i32) >= min && (common as i32) <= max {
                                rates_set.insert(common);
                            }
                        }
                        if default > 0 {
                            rates_set.insert(default as u32);
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
    let mut sorted: Vec<u32> = rates_set.into_iter().collect();
    sorted.sort_unstable();
    *out = sorted;
}

/// M3：按需分流 E-AC-3 JOC 原始包至 `AtmosPacketPipeline`，常规 PCM 与降级流严格走 FFmpeg 软解。
fn read_next_playback_chunk(
    decoder: &mut dyn AudioDecoder,
    atmos_pipe: &mut Option<AtmosPacketPipeline>,
    channels: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Option<DecodedPcmChunk>, DecoderError> {
    if let Some(pipe) = atmos_pipe.as_mut()
        && matches!(
            pipe.state(),
            AudioFallbackState::PassthroughIec61937 | AudioFallbackState::AtmosSubprocessOrender
        )
    {
        if let Some(pkt) = decoder.read_next_encoded_packet()? {
            match pipe.process_eac3_frame_cancellable(&pkt.data, cancel) {
                AtmosPumpOutput::Iec61937Burst(burst) => {
                    let mut slots = Vec::new();
                    iec61937_burst_to_s32le_slots(&burst, &mut slots);
                    let frames = slots.len() / 2;
                    return Ok(Some(DecodedPcmChunk {
                        samples_s32: slots,
                        frames,
                        pts_ms: pkt.pts_ms,
                    }));
                }
                AtmosPumpOutput::RenderedPcmS32(samples_s32) => {
                    let ch = channels.max(1);
                    let frames = samples_s32.len() / ch;
                    return Ok(Some(DecodedPcmChunk {
                        samples_s32,
                        frames,
                        pts_ms: pkt.pts_ms,
                    }));
                }
                AtmosPumpOutput::Cancelled => {
                    return Err(DecoderError::Cancelled);
                }
                AtmosPumpOutput::FallbackToFfmpegCore { .. } => {}
            }
        } else {
            return Ok(None);
        }
    }
    decoder.read_next_chunk()
}

/// M3：解析 Sink `SPA_PARAM_EnumFormat` Pod，检测是否声明 `SPA_AUDIO_IEC958_CODEC_EAC3`。
fn detect_iec958_eac3_from_enum_pod(pod: &spa::pod::Pod) -> bool {
    use spa::pod::deserialize::PodDeserializer;
    use spa::pod::{ChoiceValue, Value};

    let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(pod.as_bytes()) else {
        return false;
    };
    let target = spa_sys::SPA_AUDIO_IEC958_CODEC_EAC3;
    for prop in obj.properties {
        if prop.key == spa_sys::SPA_FORMAT_AUDIO_iec958Codec {
            match prop.value {
                Value::Id(id) if id.0 == target => return true,
                Value::Choice(ChoiceValue::Id(choice)) => match choice.1 {
                    spa::utils::ChoiceEnum::None(id) if id.0 == target => return true,
                    spa::utils::ChoiceEnum::Enum {
                        default,
                        alternatives,
                    } if default.0 == target || alternatives.iter().any(|id| id.0 == target) => {
                        return true;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefill_is_limited_to_4096_frames_and_keeps_channel_alignment() {
        assert_eq!(bounded_prefill_samples(0, 2, 10_000_000), 8_192);
        assert_eq!(bounded_prefill_samples(4_000, 2, 10_000), 192);
        assert_eq!(bounded_prefill_samples(4_096, 2, 10_000), 0);
        assert_eq!(bounded_prefill_samples(0, 0, 10_000), 4_096);
    }

    #[test]
    fn pipewire_core_reconnect_backoff_is_bounded() {
        assert_eq!(next_core_reconnect_delay_ms(0), 200);
        assert_eq!(next_core_reconnect_delay_ms(100), 200);
        assert_eq!(next_core_reconnect_delay_ms(1_000), 2_000);
        assert_eq!(next_core_reconnect_delay_ms(2_000), 2_000);
    }

    #[test]
    fn parses_pipewire_metadata_rate_list_and_sink_json() {
        assert_eq!(parse_rate_list("[ 48000 ]"), vec![48_000]);
        assert_eq!(
            parse_rate_list("[ 44100, 48000, 96000, 192000 ]"),
            vec![44_100, 48_000, 96_000, 192_000]
        );
        assert_eq!(
            extract_json_name_field(
                "{\"name\":\"alsa_output.usb-Generic_USB_DAC-00.analog-stereo\"}"
            ),
            Some("alsa_output.usb-Generic_USB_DAC-00.analog-stereo".to_string())
        );
    }

    #[test]
    fn evaluates_hotplug_transitions_and_post_reconnect_strict_verification() {
        assert_eq!(
            evaluate_hotplug_transition("usb-dac", "usb-dac", false, false, true, false, 1),
            HotplugDecision::NoAction
        );
        assert_eq!(
            evaluate_hotplug_transition("usb-dac", "usb-dac", false, false, false, true, 1),
            HotplugDecision::NoAction
        );
        assert_eq!(
            evaluate_hotplug_transition("usb-dac", "builtin-spk", false, false, true, false, 1),
            HotplugDecision::ReconnectAndReverify
        );
        assert_eq!(
            evaluate_hotplug_transition("usb-dac", "usb-dac", false, true, false, true, 1),
            HotplugDecision::ReconnectAndReverify
        );
        assert_eq!(
            evaluate_hotplug_transition("usb-dac", "", true, false, false, false, 0),
            HotplugDecision::DeviceUnavailable
        );

        // 重连至仅支持 48kHz 的内置声卡：Strict 必须停播报错，非 Strict 必须可见标黄
        let strict_verdict = verify_driver_clock(&DriverClockObservation {
            track_rate_hz: 96_000,
            track_bit_depth: 24,
            driver_rate_hz: 48_000,
            stream_graph_rate_hz: 48_000,
            allowed_rates_hz: vec![48_000],
            sink_supports_rate: false,
            volume: 1.0,
            strict_bit_perfect: true,
        });
        assert!(matches!(
            strict_verdict.strict_result,
            Err(PlaybackError::ClockMismatch {
                requested_hz: 96_000,
                actual_hz: 48_000,
                ..
            })
        ));

        let non_strict_verdict = verify_driver_clock(&DriverClockObservation {
            track_rate_hz: 96_000,
            track_bit_depth: 24,
            driver_rate_hz: 48_000,
            stream_graph_rate_hz: 48_000,
            allowed_rates_hz: vec![48_000],
            sink_supports_rate: false,
            volume: 1.0,
            strict_bit_perfect: false,
        });
        assert!(non_strict_verdict.strict_result.is_ok());
        assert!(matches!(
            non_strict_verdict.badge,
            BitPerfectBadge::NonBitPerfect {
                track_hz: 96_000,
                output_hz: 48_000,
                ..
            }
        ));
    }

    #[test]
    fn push_all_blocking_returns_paused_immediately_without_deadlock() {
        let (mut producer, mut consumer) = RingBuffer::<i32>::new(8);
        let ctrl = InteractiveTrackControl::new(false, 1.0);
        let decode_cancel = AtomicBool::new(false);
        let topo = AtomicU64::new(1);

        // 先填满 4 个槽位使后续写入会阻塞在环形缓冲区上，仅部分样本能立刻写入
        let prefill = [1i32, 2, 3, 4];
        assert_eq!(
            push_all_blocking_with_pause_and_ctrl(
                &mut producer,
                &prefill,
                &ctrl,
                &decode_cancel,
                &topo,
                1,
            ),
            PushChunkOutcome::Completed
        );

        let chunk = [10i32, 20, 30, 40, 50, 60];
        ctrl.set_paused(true);
        let start = Instant::now();
        let outcome = push_all_blocking_with_pause_and_ctrl(
            &mut producer,
            &chunk,
            &ctrl,
            &decode_cancel,
            &topo,
            1,
        );
        assert!(
            start.elapsed() < Duration::from_millis(50),
            "Paused check must return immediately instead of sleeping in push loop"
        );
        assert_eq!(outcome, PushChunkOutcome::Paused(0));

        // 排空预填充并测试写入前半段后再暂停：应准确报告已写入样本数
        if let Ok(chunk) = consumer.read_chunk(4) {
            chunk.commit_all();
        }
        ctrl.set_paused(false);
        let large_chunk = vec![7i32; 16];
        // 放宽槽位后先填满前 8 个，再触发暂停
        let ctrl_arc = Arc::new(InteractiveTrackControl::new(false, 1.0));
        let ctrl_bg = Arc::clone(&ctrl_arc);
        let trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            ctrl_bg.set_paused(true);
        });
        let partial_outcome = push_all_blocking_with_pause_and_ctrl(
            &mut producer,
            &large_chunk,
            &ctrl_arc,
            &decode_cancel,
            &topo,
            1,
        );
        trigger.join().expect("join pause trigger");
        assert_eq!(partial_outcome, PushChunkOutcome::Paused(8));
    }

    struct SynthPcmDecoder {
        info: crate::decoder::AudioStreamInfo,
        total_frames: u64,
        pos_frames: u64,
    }

    impl crate::decoder::AudioDecoder for SynthPcmDecoder {
        fn info(&self) -> &crate::decoder::AudioStreamInfo {
            &self.info
        }

        fn read_next_chunk(
            &mut self,
        ) -> Result<Option<crate::decoder::DecodedPcmChunk>, crate::decoder::DecoderError> {
            if self.pos_frames >= self.total_frames {
                return Ok(None);
            }
            let frames = (1024usize).min((self.total_frames - self.pos_frames) as usize);
            let ch = self.info.channels as usize;
            let pts_ms = self.pos_frames.saturating_mul(1000) / u64::from(self.info.sample_rate_hz);
            self.pos_frames = self.pos_frames.saturating_add(frames as u64);
            Ok(Some(crate::decoder::DecodedPcmChunk {
                samples_s32: vec![0i32; frames * ch],
                frames,
                pts_ms,
            }))
        }

        fn seek_ms(&mut self, position_ms: u64) -> Result<(), crate::decoder::DecoderError> {
            let target = position_ms.saturating_mul(u64::from(self.info.sample_rate_hz)) / 1000;
            self.pos_frames = target.min(self.total_frames);
            Ok(())
        }
    }

    fn wait_for_pipewire_sink(engine: &LocalPlaybackEngine) -> bool {
        let wait_sink = Instant::now();
        while engine.query_telemetry().map(|t| t.sink_count).unwrap_or(0) == 0
            && wait_sink.elapsed() < Duration::from_millis(500)
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        engine.query_telemetry().map(|t| t.sink_count).unwrap_or(0) > 0
    }

    #[test]
    fn playing_paused_playing_roundtrip_freezes_clock_and_resumes_continuously() {
        let Ok(engine) = LocalPlaybackEngine::new(false, 1.0) else {
            eprintln!("跳过 PipeWire Playing->Paused->Playing 往返测试：PipeWire 不可用");
            return;
        };
        if !wait_for_pipewire_sink(&engine) {
            eprintln!("跳过 PipeWire Playing->Paused->Playing 往返测试：无可用输出 Sink");
            return;
        }
        let engine = Arc::new(engine);
        let ctrl = Arc::new(InteractiveTrackControl::new(false, 1.0));
        let snap_rx = engine.controller().subscribe_snapshots();
        let clock = engine.clock_reader();

        let source = DecoderTrackSource {
            track_id: "test-pause-roundtrip".to_string(),
            title: "Pause Roundtrip Test".to_string(),
            artist: "Hesper Test".to_string(),
            album: "Synthesized".to_string(),
            start_pts_ms: 0,
            post_open_seek_ms: None,
            open_decoder: Box::new(|_tok| {
                Ok(Box::new(SynthPcmDecoder {
                    info: crate::decoder::AudioStreamInfo {
                        codec_name: "PCM".to_string(),
                        sample_rate_hz: 48_000,
                        channels: 2,
                        bit_depth: 24,
                        duration_ms: 8_000,
                        sample_format_name: "s32".to_string(),
                    },
                    total_frames: 48_000 * 8,
                    pos_frames: 0,
                }))
            }),
        };

        let eng_worker = Arc::clone(&engine);
        let ctrl_worker = Arc::clone(&ctrl);
        let worker = std::thread::spawn(move || {
            eng_worker.play_interactive_source(source, ctrl_worker, true)
        });

        // 1. 等待进入 Playing 且时钟位置开始递增（> 100ms）
        let start_wait = Instant::now();
        loop {
            assert!(
                start_wait.elapsed() < Duration::from_secs(4),
                "等待起播超时，当前快照: {:?}",
                *snap_rx.borrow()
            );
            let snap_state = snap_rx.borrow().state.clone();
            let clk = clock.read_snapshot();
            let pos = clock
                .extrapolated_position_ms(clk.pw_now_ns.max(0) as u64, 0)
                .map(|r| r.position_ms)
                .unwrap_or(0);
            if matches!(snap_state, PlaybackState::Playing) && clk.is_playing && pos >= 120 {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        // 2. 触发暂停并验证低延迟响应（< 150ms）
        let pause_t0 = Instant::now();
        ctrl.set_paused(true);
        engine.set_paused(true).expect("send set_paused(true)");
        while !matches!(snap_rx.borrow().state, PlaybackState::Paused)
            || clock.read_snapshot().is_playing
        {
            assert!(
                pause_t0.elapsed() < Duration::from_millis(250),
                "暂停状态或时钟冻结超时: snap={:?}, is_playing={}",
                snap_rx.borrow().state,
                clock.read_snapshot().is_playing
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let frozen_snap = clock.read_snapshot();
        let frozen_pos_ms = clock
            .extrapolated_position_ms(
                (frozen_snap.pw_now_ns.max(0) as u64).saturating_add(50_000_000),
                0,
            )
            .map(|r| r.position_ms)
            .unwrap_or(0);

        // 3. 暂停停留 350ms：时钟必须保持完全静止（delta <= 5ms）
        std::thread::sleep(Duration::from_millis(350));
        assert_eq!(snap_rx.borrow().state, PlaybackState::Paused);
        let frozen_after_snap = clock.read_snapshot();
        assert!(!frozen_after_snap.is_playing);
        let frozen_after_ms = clock
            .extrapolated_position_ms(
                (frozen_after_snap.pw_now_ns.max(0) as u64).saturating_add(350_000_000),
                0,
            )
            .map(|r| r.position_ms)
            .unwrap_or(0);
        assert!(
            frozen_pos_ms.abs_diff(frozen_after_ms) <= 5,
            "暂停期间进度条不得继续前走: before={frozen_pos_ms}ms after={frozen_after_ms}ms"
        );

        // 4. 恢复播放并验证进度从冻结锚点连续增长（不能把 350ms 暂停时长算进已播放时间）
        let resume_t0 = Instant::now();
        ctrl.set_paused(false);
        engine.set_paused(false).expect("send set_paused(false)");
        while !matches!(snap_rx.borrow().state, PlaybackState::Playing)
            || !clock.read_snapshot().is_playing
        {
            assert!(
                resume_t0.elapsed() < Duration::from_millis(250),
                "恢复播放超时: snap={:?}, is_playing={}",
                snap_rx.borrow().state,
                clock.read_snapshot().is_playing
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(160));
        let resumed_snap = clock.read_snapshot();
        let resumed_pos_ms = clock
            .extrapolated_position_ms(resumed_snap.pw_now_ns.max(0) as u64, 0)
            .map(|r| r.position_ms)
            .unwrap_or(0);
        assert!(
            resumed_pos_ms > frozen_pos_ms,
            "恢复播放后进度应继续推进: frozen={frozen_pos_ms}ms resumed={resumed_pos_ms}ms"
        );
        assert!(
            resumed_pos_ms < frozen_pos_ms + 320,
            "恢复播放后不应跳变叠加 350ms 暂停时长: frozen={frozen_pos_ms}ms resumed={resumed_pos_ms}ms"
        );

        ctrl.request_cancel();
        let res = worker.join().expect("join interactive playback thread");
        assert!(matches!(res, Ok(TrackEndReason::Cancelled)));
    }

    #[test]
    fn automatic_rate_switch_keeps_the_tail_on_the_outgoing_clock() {
        let Ok(engine) = LocalPlaybackEngine::new(false, 0.0) else {
            return;
        };
        if !wait_for_pipewire_sink(&engine) {
            return;
        }
        let play = |id: &str, rate, frames| {
            let wav = crate::decoder::tests::synthesize_wav_pcm(rate, 2, 16, frames);
            let source = DecoderTrackSource {
                track_id: id.into(),
                title: id.into(),
                artist: String::new(),
                album: String::new(),
                start_pts_ms: 0,
                post_open_seek_ms: None,
                open_decoder: Box::new(move |cancel| {
                    Ok(Box::new(FfmpegDecoder::open_reader(
                        std::io::Cursor::new(wav),
                        Some("transition.wav"),
                        cancel,
                    )?))
                }),
            };
            let ctrl = Arc::new(InteractiveTrackControl::new(false, 0.0));
            let started = Instant::now();
            let mut ready = None;
            let end = engine
                .play_interactive_source_with_start(source, ctrl, true, || {
                    ready = Some(started.elapsed());
                })
                .unwrap();
            assert_eq!(end, TrackEndReason::Completed);
            ready.unwrap()
        };
        let start = Instant::now();
        play("first", 48_000, 120_000);
        let handoff = start.elapsed();
        engine.reset_clock_for_track_transition(0);
        let ready = play("next", 44_100, 11_025);
        let anchor = engine
            .interactive
            .lock()
            .unwrap()
            .active_anchor
            .clone()
            .unwrap();
        let reset = engine.reset_clock_for_track_transition(0);
        let same_rate = play("gapless", 44_100, 22_050);
        {
            let state = engine.interactive.lock().unwrap();
            assert!(Arc::ptr_eq(state.active_anchor.as_ref().unwrap(), &anchor));
            assert_eq!(state.total_pushed_frames, 33_075);
        }
        assert!(engine.clock_reader().read_snapshot().generation > reset);
        engine.finish_eof(engine.active_owner_id.load(Ordering::Acquire));
        eprintln!("handoff={handoff:?} next ready={ready:?} same rate={same_rate:?}");
        assert!(handoff >= Duration::from_millis(2200));
        assert!(ready < Duration::from_millis(800));
        assert!(same_rate < Duration::from_millis(800));
        assert_eq!(engine.controller().snapshot().state, PlaybackState::Idle);
    }

    #[test]
    fn interactive_eof_consumes_the_ring_before_publishing_idle() {
        let Ok(engine) = LocalPlaybackEngine::new(false, 0.0) else {
            return;
        };
        if !wait_for_pipewire_sink(&engine) {
            return;
        }
        let wav = crate::decoder::tests::synthesize_wav_pcm(48_000, 2, 16, 24_000);
        let source = DecoderTrackSource {
            track_id: "eof".into(),
            title: "EOF".into(),
            artist: String::new(),
            album: String::new(),
            start_pts_ms: 0,
            post_open_seek_ms: None,
            open_decoder: Box::new(move |cancel| {
                Ok(Box::new(FfmpegDecoder::open_reader(
                    std::io::Cursor::new(wav),
                    Some("eof.wav"),
                    cancel,
                )?))
            }),
        };
        let started = Instant::now();
        let ctrl = Arc::new(InteractiveTrackControl::new(false, 0.0));
        assert_eq!(
            engine.play_interactive_source(source, ctrl, true).unwrap(),
            TrackEndReason::Completed
        );
        assert_eq!(engine.controller().snapshot().state, PlaybackState::Playing);
        let owner = engine.active_owner_id.load(Ordering::Acquire);
        engine.finish_eof(owner.wrapping_sub(1));
        assert_eq!(engine.controller().snapshot().state, PlaybackState::Playing);
        engine.set_paused(true).unwrap();
        std::thread::scope(|scope| {
            let drain = scope.spawn(|| engine.finish_eof(owner));
            std::thread::sleep(Duration::from_millis(150));
            assert_eq!(engine.controller().snapshot().state, PlaybackState::Paused);
            assert!(!drain.is_finished());
            engine.set_paused(false).unwrap();
            drain.join().unwrap();
        });
        let stopped = engine.controller().snapshot();
        assert_eq!(stopped.state, PlaybackState::Idle);
        assert!(started.elapsed() >= Duration::from_millis(500));
        assert_eq!(stopped.current_track.unwrap().track_id, "eof");
        let clock = engine.clock_reader();
        assert!(!clock.read_snapshot().is_playing);
        assert_eq!(
            clock
                .extrapolated_position_ms(u64::MAX, 0)
                .unwrap()
                .position_ms,
            500
        );
    }

    #[test]
    fn drained_eof_latches_duration_but_manual_stop_preserves_audible_position() {
        for (duration, ticks) in [(171_000, 169_000), (233_000, 229_000)] {
            let snap = AudioClockSnapshot {
                generation: 7,
                pw_rate_num: 1,
                pw_rate_denom: 1_000,
                sample_rate_hz: 48_000,
                pw_ticks: ticks,
                pw_now_ns: 1_000_000_000,
                pw_delay_ns: 20_000_000,
                pw_buffered_frames: 480,
                is_playing: true,
                ..Default::default()
            };
            for (end, expected) in [
                (Some(duration), duration),
                (None, ticks + 70),
                (Some(0), ticks + 70),
            ] {
                let frozen = frozen_clock(snap, 1_100_000_000, end);
                assert!(!frozen.is_playing);
                assert_eq!(frozen.generation, 7);
                assert_eq!(frozen.pw_buffered_frames, 0);
                assert_eq!(frozen.pw_delay_ns, 0);
                assert_eq!(
                    compute_extrapolated_position(&frozen, 9_000_000_000, 0)
                        .unwrap()
                        .position_ms,
                    expected
                );
            }
        }
    }

    #[test]
    fn track_transition_clock_reset_zeros_position_and_blocks_stale_generations() {
        let Ok(engine) = LocalPlaybackEngine::new(false, 1.0) else {
            eprintln!("跳过 PipeWire 时钟重置测试：PipeWire 不可用");
            return;
        };
        let clock = engine.clock_reader();

        // 模拟上一首末段的高时间戳残留快照
        let stale_gen = engine.generation_seq.fetch_add(1, Ordering::SeqCst) + 1;
        engine.clock_store.publish(AudioClockSnapshot {
            generation: stale_gen,
            logical_base_pts_ns: 239_000_000_000,
            pw_base_ticks: 100,
            pw_now_ns: 5_000_000_000,
            pw_delay_ns: 0,
            pw_ticks: 100,
            pw_rate_num: 1,
            pw_rate_denom: 48_000,
            pw_buffered_frames: 0,
            sample_rate_hz: 48_000,
            is_playing: true,
        });

        let next_gen = engine.reset_clock_for_track_transition(0);
        assert!(next_gen > stale_gen);
        assert_eq!(
            engine.min_publish_generation.load(Ordering::Acquire),
            next_gen
        );

        let snap = clock.read_snapshot();
        assert_eq!(snap.generation, next_gen);
        assert!(!snap.is_playing);
        let reading = clock
            .extrapolated_position_ms(9_000_000_000, 0)
            .expect("valid reset reading");
        assert_eq!(reading.position_ms, 0);
        assert_eq!(reading.generation, next_gen);
    }

    /// 回归测试：复现在线回退 Seek（尤其拖回 0:00 命中明文缓存秒开）时，
    /// 旧播放线程延迟响应取消并调用 `stop_and_drain()` 误杀新会话 PipeWire 流与状态机。
    #[test]
    fn fast_backward_seek_to_zero_is_not_killed_by_stale_cancelled_worker() {
        let Ok(engine) = LocalPlaybackEngine::new(false, 1.0) else {
            eprintln!("跳过 PipeWire 回退 Seek 竞态测试：PipeWire 不可用");
            return;
        };
        let wait_sink = Instant::now();
        while engine.query_telemetry().map(|t| t.sink_count).unwrap_or(0) == 0
            && wait_sink.elapsed() < Duration::from_millis(500)
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        if engine.query_telemetry().map(|t| t.sink_count).unwrap_or(0) == 0 {
            eprintln!("跳过 PipeWire 回退 Seek 竞态测试：无可用输出 Sink");
            return;
        }
        let engine = Arc::new(engine);
        let snap_rx = engine.controller().subscribe_snapshots();
        let clock = engine.clock_reader();

        // 模拟旧在线会话（正在拉取远端分片，收到取消后约 45ms 才返回 Cancelled）
        struct SlowCancelDecoder {
            info: crate::decoder::AudioStreamInfo,
            total_frames: u64,
            pos_frames: u64,
            cancel: Arc<AtomicBool>,
            entered_slow_read: Arc<AtomicBool>,
        }
        impl crate::decoder::AudioDecoder for SlowCancelDecoder {
            fn info(&self) -> &crate::decoder::AudioStreamInfo {
                &self.info
            }
            fn read_next_chunk(
                &mut self,
            ) -> Result<Option<crate::decoder::DecodedPcmChunk>, crate::decoder::DecoderError>
            {
                if self.pos_frames >= 48_000 / 2 {
                    self.entered_slow_read.store(true, Ordering::Release);
                    // 模拟阻塞在网络分片读取/解密，取消后稍有延迟才退出
                    for _ in 0..200 {
                        if self.cancel.load(Ordering::Acquire) {
                            std::thread::sleep(Duration::from_millis(60));
                            return Err(crate::decoder::DecoderError::Cancelled);
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                if self.pos_frames >= self.total_frames {
                    return Ok(None);
                }
                let frames = 1024usize;
                let ch = self.info.channels as usize;
                let pts_ms =
                    self.pos_frames.saturating_mul(1000) / u64::from(self.info.sample_rate_hz);
                self.pos_frames = self.pos_frames.saturating_add(frames as u64);
                Ok(Some(crate::decoder::DecodedPcmChunk {
                    samples_s32: vec![0i32; frames * ch],
                    frames,
                    pts_ms,
                }))
            }
            fn seek_ms(&mut self, position_ms: u64) -> Result<(), crate::decoder::DecoderError> {
                self.pos_frames = (position_ms.saturating_mul(u64::from(self.info.sample_rate_hz))
                    / 1000)
                    .min(self.total_frames);
                Ok(())
            }
        }

        let entered_slow_read = Arc::new(AtomicBool::new(false));
        let entered_c = Arc::clone(&entered_slow_read);
        let ctrl1 = Arc::new(InteractiveTrackControl::new(false, 1.0));
        let src1 = DecoderTrackSource {
            track_id: "track-online-1".to_string(),
            title: "Online Track".to_string(),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            start_pts_ms: 15_000,
            post_open_seek_ms: None,
            open_decoder: Box::new(move |tok| {
                Ok(Box::new(SlowCancelDecoder {
                    info: crate::decoder::AudioStreamInfo {
                        codec_name: "alac".to_string(),
                        sample_rate_hz: 48_000,
                        channels: 2,
                        bit_depth: 16,
                        duration_ms: 60_000,
                        sample_format_name: "s16".to_string(),
                    },
                    total_frames: 48_000 * 60,
                    pos_frames: 0,
                    cancel: tok,
                    entered_slow_read: entered_c,
                }))
            }),
        };

        let eng1 = Arc::clone(&engine);
        let c1 = Arc::clone(&ctrl1);
        let worker1 = std::thread::spawn(move || eng1.play_interactive_source(src1, c1, false));

        // 等待会话 1 进入 Playing 且阻塞在读取下一分片
        let t0 = Instant::now();
        while !entered_slow_read.load(Ordering::Acquire)
            || !matches!(snap_rx.borrow().state, PlaybackState::Playing)
        {
            assert!(
                t0.elapsed() < Duration::from_secs(4),
                "worker1 startup timeout"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // 模拟 start_track_session 执行回退 Seek 到 0ms（命中明文缓存秒开）
        ctrl1.request_cancel();
        engine.discard_active_stream_and_reset_clock(0);

        let ctrl2 = Arc::new(InteractiveTrackControl::new(false, 1.0));
        let src2 = DecoderTrackSource {
            track_id: "track-online-1".to_string(),
            title: "Online Track".to_string(),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            start_pts_ms: 0,
            post_open_seek_ms: None,
            open_decoder: Box::new(|_tok| {
                Ok(Box::new(SynthPcmDecoder {
                    info: crate::decoder::AudioStreamInfo {
                        codec_name: "alac".to_string(),
                        sample_rate_hz: 48_000,
                        channels: 2,
                        bit_depth: 16,
                        duration_ms: 60_000,
                        sample_format_name: "s16".to_string(),
                    },
                    total_frames: 48_000 * 60,
                    pos_frames: 0,
                }))
            }),
        };
        let eng2 = Arc::clone(&engine);
        let c2 = Arc::clone(&ctrl2);
        let worker2 = std::thread::spawn(move || eng2.play_interactive_source(src2, c2, false));

        // 等待旧会话 1 彻底退出
        let res1 = worker1.join().expect("join worker1");
        assert!(matches!(res1, Ok(TrackEndReason::Cancelled)));

        // 旧会话退出后再观察 300ms：新会话 2 必须稳定处于 Playing，时钟持续从 0:00 附近向前推进，绝不被误杀成 Idle/Paused！
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            snap_rx.borrow().state,
            PlaybackState::Playing,
            "stale cancelled worker must NOT overwrite new seek session state to Idle"
        );
        let clk1 = clock.read_snapshot();
        assert!(
            clk1.is_playing,
            "stale cancelled worker must NOT freeze new seek session clock"
        );
        let pos1 = clock
            .extrapolated_position_ms(clk1.pw_now_ns.max(0) as u64, 0)
            .map(|r| r.position_ms)
            .unwrap_or(0);

        std::thread::sleep(Duration::from_millis(450));
        let clk2 = clock.read_snapshot();
        let pos2 = clock
            .extrapolated_position_ms(clk2.pw_now_ns.max(0) as u64, 0)
            .map(|r| r.position_ms)
            .unwrap_or(0);
        assert!(
            pos2 > pos1 && pos2 < 2_500,
            "new seek session at 0ms must keep advancing smoothly: pos1={pos1}ms pos2={pos2}ms clk1={clk1:?} clk2={clk2:?} tele={:?} snap={:?}",
            engine.query_telemetry(),
            snap_rx.borrow().state
        );

        // 验证后续 Pause -> Resume 依然正常有效
        ctrl2.set_paused(true);
        engine.set_paused(true).expect("pause after seek");
        let p_wait = Instant::now();
        while !matches!(snap_rx.borrow().state, PlaybackState::Paused) {
            assert!(p_wait.elapsed() < Duration::from_millis(300));
            std::thread::sleep(Duration::from_millis(5));
        }
        ctrl2.set_paused(false);
        engine.set_paused(false).expect("resume after seek");
        let r_wait = Instant::now();
        while !matches!(snap_rx.borrow().state, PlaybackState::Playing) {
            assert!(r_wait.elapsed() < Duration::from_millis(300));
            std::thread::sleep(Duration::from_millis(5));
        }

        ctrl2.request_cancel();
        let res2 = worker2.join().expect("join worker2");
        assert!(matches!(res2, Ok(TrackEndReason::Cancelled)));
    }

    #[test]
    fn push_all_blocking_exits_immediately_when_consumer_abandoned() {
        let (mut producer, consumer) = RingBuffer::<i32>::new(8);
        let ctrl = InteractiveTrackControl::new(false, 1.0);
        let decode_cancel = AtomicBool::new(false);
        let topo = AtomicU64::new(1);

        // 填满全部槽位后丢弃消费端：写入循环必须立即返回 Abandoned(0)，绝不死循环卡死线程
        let fill = [1i32; 8];
        assert_eq!(
            push_all_blocking_with_pause_and_ctrl(
                &mut producer,
                &fill,
                &ctrl,
                &decode_cancel,
                &topo,
                1,
            ),
            PushChunkOutcome::Completed
        );
        drop(consumer);

        let extra = [2i32; 4];
        let start = Instant::now();
        let outcome = push_all_blocking_with_pause_and_ctrl(
            &mut producer,
            &extra,
            &ctrl,
            &decode_cancel,
            &topo,
            1,
        );
        assert_eq!(outcome, PushChunkOutcome::Abandoned(0));
        assert!(
            start.elapsed() < Duration::from_millis(50),
            "abandoned consumer must not hang producer loop"
        );

        // 即使环形缓冲尚有空槽位，消费端已丢弃也必须第一时间返回 Abandoned(0) 而不是继续往死缓冲灌数据
        let (mut producer2, consumer2) = RingBuffer::<i32>::new(64);
        drop(consumer2);
        let outcome2 = push_all_blocking_with_pause_and_ctrl(
            &mut producer2,
            &extra,
            &ctrl,
            &decode_cancel,
            &topo,
            1,
        );
        assert_eq!(outcome2, PushChunkOutcome::Abandoned(0));
    }

    #[test]
    fn repeated_back_and_forth_seeks_including_zero_ms_keep_playback_alive() {
        let Ok(engine) = LocalPlaybackEngine::new(false, 1.0) else {
            eprintln!("跳过 PipeWire 连续往返 Seek 测试：PipeWire 不可用");
            return;
        };
        let wait_sink = Instant::now();
        while engine.query_telemetry().map(|t| t.sink_count).unwrap_or(0) == 0
            && wait_sink.elapsed() < Duration::from_millis(500)
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        if engine.query_telemetry().map(|t| t.sink_count).unwrap_or(0) == 0 {
            eprintln!("跳过 PipeWire 连续往返 Seek 测试：无可用输出 Sink");
            return;
        }
        let engine = Arc::new(engine);
        let snap_rx = engine.controller().subscribe_snapshots();
        let clock = engine.clock_reader();

        // 1. 测试原地 Seek（本地/试听路径）：连续前后多次 Seek（含 0ms / 150ms / 20_000ms / 0ms）
        let ctrl = Arc::new(InteractiveTrackControl::new(false, 1.0));
        let src = DecoderTrackSource {
            track_id: "test-inplace-seek".to_string(),
            title: "In-Place Seek Test".to_string(),
            artist: "Hesper".to_string(),
            album: "Test".to_string(),
            start_pts_ms: 0,
            post_open_seek_ms: None,
            open_decoder: Box::new(|_tok| {
                Ok(Box::new(SynthPcmDecoder {
                    info: crate::decoder::AudioStreamInfo {
                        codec_name: "PCM".to_string(),
                        sample_rate_hz: 48_000,
                        channels: 2,
                        bit_depth: 24,
                        duration_ms: 60_000,
                        sample_format_name: "s32".to_string(),
                    },
                    total_frames: 48_000 * 60,
                    pos_frames: 0,
                }))
            }),
        };
        let eng_w = Arc::clone(&engine);
        let ctrl_w = Arc::clone(&ctrl);
        let worker = std::thread::spawn(move || eng_w.play_interactive_source(src, ctrl_w, true));

        let t0 = Instant::now();
        while !matches!(snap_rx.borrow().state, PlaybackState::Playing) {
            assert!(t0.elapsed() < Duration::from_secs(4));
            std::thread::sleep(Duration::from_millis(10));
        }

        for target_ms in [25_000u64, 0, 18_000, 150, 0] {
            ctrl.request_seek_ms(target_ms);
            std::thread::sleep(Duration::from_millis(120));
            assert_eq!(
                snap_rx.borrow().state,
                PlaybackState::Playing,
                "in-place seek to {target_ms}ms must stay Playing"
            );
            let clk = clock.read_snapshot();
            let pos = clock
                .extrapolated_position_ms(clk.pw_now_ns.max(0) as u64, 0)
                .map(|r| r.position_ms)
                .unwrap_or(u64::MAX);
            assert!(
                pos.abs_diff(target_ms) <= 1_200,
                "in-place seek to {target_ms}ms landed at {pos}ms"
            );
        }

        ctrl.request_cancel();
        let res = worker.join().expect("join in-place worker");
        assert!(matches!(res, Ok(TrackEndReason::Cancelled)));

        // 2. 测试在线重开路径连续前后往返 Seek（不等待旧线程先 join，模拟快速拖动到 20s -> 0ms -> 10s -> 200ms -> 0ms）
        type WorkerJoin = std::thread::JoinHandle<Result<TrackEndReason, PlaybackError>>;
        let mut prev_worker: Option<(Arc<InteractiveTrackControl>, WorkerJoin)> = None;
        for target_ms in [20_000u64, 0, 10_000, 200, 0] {
            if let Some((old_ctrl, old_handle)) = prev_worker.take() {
                old_ctrl.request_cancel();
                engine.discard_active_stream_and_reset_clock(target_ms);
                // 刻意先启动新会话再回收旧线程，全面压测并发退场窗口
                let next_ctrl = Arc::new(InteractiveTrackControl::new(false, 1.0));
                let next_src = DecoderTrackSource {
                    track_id: "test-online-rapid-seek".to_string(),
                    title: "Online Rapid Seek".to_string(),
                    artist: "Hesper".to_string(),
                    album: "Test".to_string(),
                    start_pts_ms: target_ms,
                    post_open_seek_ms: (target_ms > 0 && target_ms < 1_000).then_some(target_ms),
                    open_decoder: Box::new(|_tok| {
                        Ok(Box::new(SynthPcmDecoder {
                            info: crate::decoder::AudioStreamInfo {
                                codec_name: "alac".to_string(),
                                sample_rate_hz: 48_000,
                                channels: 2,
                                bit_depth: 16,
                                duration_ms: 60_000,
                                sample_format_name: "s16".to_string(),
                            },
                            total_frames: 48_000 * 60,
                            pos_frames: 0,
                        }))
                    }),
                };
                let eng_n = Arc::clone(&engine);
                let ctrl_n = Arc::clone(&next_ctrl);
                let handle = std::thread::spawn(move || {
                    eng_n.play_interactive_source(next_src, ctrl_n, false)
                });
                let old_res = old_handle.join().expect("join old online worker");
                assert!(matches!(old_res, Ok(TrackEndReason::Cancelled)));
                prev_worker = Some((next_ctrl, handle));
            } else {
                let first_ctrl = Arc::new(InteractiveTrackControl::new(false, 1.0));
                let first_src = DecoderTrackSource {
                    track_id: "test-online-rapid-seek".to_string(),
                    title: "Online Rapid Seek".to_string(),
                    artist: "Hesper".to_string(),
                    album: "Test".to_string(),
                    start_pts_ms: target_ms,
                    post_open_seek_ms: None,
                    open_decoder: Box::new(|_tok| {
                        Ok(Box::new(SynthPcmDecoder {
                            info: crate::decoder::AudioStreamInfo {
                                codec_name: "alac".to_string(),
                                sample_rate_hz: 48_000,
                                channels: 2,
                                bit_depth: 16,
                                duration_ms: 60_000,
                                sample_format_name: "s16".to_string(),
                            },
                            total_frames: 48_000 * 60,
                            pos_frames: 0,
                        }))
                    }),
                };
                let eng_f = Arc::clone(&engine);
                let ctrl_f = Arc::clone(&first_ctrl);
                let handle = std::thread::spawn(move || {
                    eng_f.play_interactive_source(first_src, ctrl_f, false)
                });
                prev_worker = Some((first_ctrl, handle));
            }
            let wait = Instant::now();
            while !matches!(snap_rx.borrow().state, PlaybackState::Playing) {
                assert!(
                    wait.elapsed() < Duration::from_secs(4),
                    "online rapid seek to {target_ms}ms failed to reach Playing, state={:?}",
                    snap_rx.borrow().state
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(Duration::from_millis(80));
            assert_eq!(snap_rx.borrow().state, PlaybackState::Playing);
        }

        if let Some((last_ctrl, last_handle)) = prev_worker.take() {
            last_ctrl.request_cancel();
            let last_res = last_handle.join().expect("join final online worker");
            assert!(matches!(last_res, Ok(TrackEndReason::Cancelled)));
        }
    }

    /// 回归测试：过期的 `PwCmd::OpenStream`（例如旧会话在热插拔重连或原地 Seek 窗口滞后投递）
    /// 必须在 PipeWire 线程内被 `active_owner_id` 原子拒收，绝不可覆盖或丢弃当前新会话的活动流与消费端。
    #[test]
    fn stale_open_stream_cannot_clobber_active_owner_stream() {
        let Ok(engine) = LocalPlaybackEngine::new(false, 1.0) else {
            eprintln!("跳过 PipeWire 过期 OpenStream 隔离测试：PipeWire 不可用");
            return;
        };
        if !wait_for_pipewire_sink(&engine) {
            eprintln!("跳过 PipeWire 过期 OpenStream 隔离测试：无可用输出 Sink");
            return;
        }

        let live_owner = engine.active_owner_id.fetch_add(1, Ordering::SeqCst) + 1;
        let stale_owner = live_owner - 1;
        let gen1 = engine.generation_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let (live_prod, live_cons) = RingBuffer::<i32>::new(16_384);
        let (tx1, rx1) = std::sync::mpsc::channel();
        engine
            .pw
            .send(PwCmd::OpenStream {
                owner_id: live_owner,
                rate_hz: 48_000,
                channels: 2,
                volume: 1.0,
                initial_paused: false,
                iec958_eac3_passthrough: false,
                consumer: live_cons,
                generation: gen1,
                generation_seq: Arc::clone(&engine.generation_seq),
                min_publish_generation: Arc::clone(&engine.min_publish_generation),
                logical_base_pts_ns: 0,
                gapless_anchor: Arc::new(GaplessAnchor::default()),
                reply: tx1,
            })
            .expect("send live open");
        assert!(
            rx1.recv_timeout(Duration::from_secs(2))
                .expect("live open reply")
                .expect("live open ok")
        );

        // 模拟过期会话迟到投递 OpenStream：必须返回 Ok(false) 且不能破坏当前 live_owner 流与消费端
        let (_stale_prod, stale_cons) = RingBuffer::<i32>::new(16_384);
        let (tx2, rx2) = std::sync::mpsc::channel();
        engine
            .pw
            .send(PwCmd::OpenStream {
                owner_id: stale_owner,
                rate_hz: 48_000,
                channels: 2,
                volume: 1.0,
                initial_paused: false,
                iec958_eac3_passthrough: false,
                consumer: stale_cons,
                generation: gen1 + 1,
                generation_seq: Arc::clone(&engine.generation_seq),
                min_publish_generation: Arc::clone(&engine.min_publish_generation),
                logical_base_pts_ns: 99_000_000_000,
                gapless_anchor: Arc::new(GaplessAnchor::default()),
                reply: tx2,
            })
            .expect("send stale open");
        assert!(
            !rx2.recv_timeout(Duration::from_secs(2))
                .expect("stale open reply")
                .expect("stale open ok"),
            "stale OpenStream must be rejected by PipeWire thread"
        );
        assert!(
            !live_prod.is_abandoned(),
            "stale OpenStream must NOT drop live owner's ring buffer consumer"
        );
        let tele = engine.query_telemetry().expect("query telemetry");
        assert_eq!(
            tele.active_stream_owner_id,
            Some(live_owner),
            "live owner must remain active in PipeWire thread"
        );

        engine.stop_and_drain();
    }

    /// 回归测试：以暂停态建流以及在暂停态下向 0:00 回退 Seek 时，
    /// 不得在 `wait_for_streaming` 中白等 2 秒，应即时复位时钟并支持平滑恢复播放。
    #[test]
    fn paused_start_and_paused_in_place_seek_to_zero_do_not_stall_two_seconds() {
        let Ok(engine) = LocalPlaybackEngine::new(false, 1.0) else {
            eprintln!("跳过 PipeWire 暂停态 Seek 测试：PipeWire 不可用");
            return;
        };
        if !wait_for_pipewire_sink(&engine) {
            eprintln!("跳过 PipeWire 暂停态 Seek 测试：无可用输出 Sink");
            return;
        }
        let engine = Arc::new(engine);
        let snap_rx = engine.controller().subscribe_snapshots();
        let clock = engine.clock_reader();

        let ctrl = Arc::new(InteractiveTrackControl::new(false, 1.0));
        ctrl.set_paused(true);
        let src = DecoderTrackSource {
            track_id: "test-paused-seek".to_string(),
            title: "Paused Seek Test".to_string(),
            artist: "Hesper".to_string(),
            album: "Test".to_string(),
            start_pts_ms: 15_000,
            post_open_seek_ms: None,
            open_decoder: Box::new(|_tok| {
                Ok(Box::new(SynthPcmDecoder {
                    info: crate::decoder::AudioStreamInfo {
                        codec_name: "PCM".to_string(),
                        sample_rate_hz: 48_000,
                        channels: 2,
                        bit_depth: 24,
                        duration_ms: 60_000,
                        sample_format_name: "s32".to_string(),
                    },
                    total_frames: 48_000 * 60,
                    pos_frames: 48_000 * 15,
                }))
            }),
        };

        let t0 = Instant::now();
        let eng_w = Arc::clone(&engine);
        let ctrl_w = Arc::clone(&ctrl);
        let worker = std::thread::spawn(move || eng_w.play_interactive_source(src, ctrl_w, true));

        // 暂停态建流必须迅速落入 Paused 并响应原地 Seek 到 0ms（远小于 2s 超时）
        while !matches!(snap_rx.borrow().state, PlaybackState::Paused) {
            assert!(
                t0.elapsed() < Duration::from_secs(1),
                "paused start stalled: state={:?}",
                snap_rx.borrow().state
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let seek_t0 = Instant::now();
        ctrl.request_seek_ms(0);
        loop {
            let clk = clock.read_snapshot();
            let pos = clock
                .extrapolated_position_ms(clk.pw_now_ns.max(0) as u64, 0)
                .map(|r| r.position_ms)
                .unwrap_or(u64::MAX);
            if pos == 0
                && !clk.is_playing
                && matches!(snap_rx.borrow().state, PlaybackState::Paused)
            {
                break;
            }
            assert!(
                seek_t0.elapsed() < Duration::from_millis(800),
                "paused seek to 0ms stalled or failed to reset clock: pos={pos}ms snap={:?} clk={clk:?}",
                snap_rx.borrow().state
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // 恢复播放后必须正常进入 Playing 且时钟从 0ms 向前推进
        ctrl.set_paused(false);
        engine.set_paused(false).expect("resume after paused seek");
        let resume_t0 = Instant::now();
        while !matches!(snap_rx.borrow().state, PlaybackState::Playing)
            || !clock.read_snapshot().is_playing
        {
            assert!(
                resume_t0.elapsed() < Duration::from_secs(2),
                "resume after paused seek to 0ms failed: snap={:?} clk={:?}",
                snap_rx.borrow().state,
                clock.read_snapshot()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(220));
        let clk_after = clock.read_snapshot();
        let pos_after = clock
            .extrapolated_position_ms(clk_after.pw_now_ns.max(0) as u64, 0)
            .map(|r| r.position_ms)
            .unwrap_or(0);
        assert!(
            pos_after > 0 && pos_after < 2_000,
            "resumed playback from 0ms must advance smoothly: pos_after={pos_after}ms clk={clk_after:?}"
        );

        ctrl.request_cancel();
        let res = worker.join().expect("join paused-seek worker");
        assert!(matches!(res, Ok(TrackEndReason::Cancelled)));
    }
}
