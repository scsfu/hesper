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
    AtomicClockStore, AudioClockReader, AudioClockSnapshot, BitPerfectBadge,
    HiresPipewireConfigGuide, OutputRouteMode, PlaybackController, PlaybackError, PlaybackEvent,
    PlaybackSnapshot, PlaybackState, TrackMetadata, compute_extrapolated_position,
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

use crate::decoder::{AudioDecoder, FfmpegDecoder};
use crate::ffi_pw::{build_s32le_format_pod, stream_get_nsec};
use crate::rate_switch::{
    DriverClockObservation, RateSwitchAction, RateSwitchPlanner, verify_driver_clock,
};

const RING_BUFFER_SECONDS: usize = 2;
const SINK_MAX_CHANNELS: usize = 8;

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
        rate_hz: u32,
        channels: u16,
        volume: f32,
        consumer: Consumer<i32>,
        generation: u64,
        generation_seq: Arc<AtomicU64>,
        min_publish_generation: Arc<AtomicU64>,
        logical_base_pts_ns: u64,
        gapless_anchor: Arc<GaplessAnchor>,
        reply: std::sync::mpsc::Sender<Result<(), String>>,
    },
    DrainAndClose {
        reply: std::sync::mpsc::Sender<()>,
    },
    DiscardAndClose {
        reply: std::sync::mpsc::Sender<()>,
    },
    SetVolume(f32),
    SetPaused(bool),
    QueryRuntimeInfo {
        reply: std::sync::mpsc::Sender<PwRuntimeTelemetry>,
    },
    Shutdown,
}

#[derive(Debug, Clone, Default)]
struct PwRuntimeTelemetry {
    is_streaming: bool,
    stream_error: bool,
    stream_disconnected: bool,
    stream_graph_rate_hz: u32,
    driver_rate_hz: u32,
    allowed_rates_hz: Vec<u32>,
    active_sink_name: String,
    sink_supported_rates: Vec<u32>,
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

struct SinkInfoCache {
    node_name: String,
    active_rate_hz: u32,
    supported_rates: Vec<u32>,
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
    drained_flag: Arc<AtomicBool>,
    is_streaming_flag: Arc<AtomicBool>,
    stream_error_flag: Arc<AtomicBool>,
    stream_disconnected_flag: Arc<AtomicBool>,
    topology_version: Arc<AtomicU64>,
    stream_graph_rate: Arc<AtomicU64>,
    end_of_input: Arc<AtomicBool>,
}

struct ActiveStream {
    stream: StreamRc,
    _listener: StreamListener<StreamUserData>,
    channels: u16,
    is_paused: bool,
    is_streaming_flag: Arc<AtomicBool>,
    stream_error_flag: Arc<AtomicBool>,
    stream_disconnected_flag: Arc<AtomicBool>,
    drained_flag: Arc<AtomicBool>,
    stream_graph_rate: Arc<AtomicU64>,
    end_of_input: Arc<AtomicBool>,
    pending_drain_reply: Option<std::sync::mpsc::Sender<()>>,
}

/// PipeWire 线程句柄。
struct PipeWireThread {
    tx: pw::channel::Sender<PwCmd>,
    topology_version: Arc<AtomicU64>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl PipeWireThread {
    fn spawn(clock_store: Arc<AtomicClockStore>) -> Result<Self, String> {
        let (pw_tx, pw_rx) = pw::channel::channel::<PwCmd>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let topology_version = Arc::new(AtomicU64::new(1));
        let topo_loop = Arc::clone(&topology_version);

        let join = std::thread::Builder::new()
            .name("hesper-pipewire".to_string())
            .spawn(move || {
                run_pipewire_loop(pw_rx, clock_store, topo_loop, ready_tx);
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

fn run_pipewire_loop(
    pw_rx: pw::channel::Receiver<PwCmd>,
    clock_store: Arc<AtomicClockStore>,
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
    let reg_weak = registry.downgrade();
    let reg_state_cb = Rc::clone(&reg_state);
    let reg_state_rm = Rc::clone(&reg_state);
    let topo_global = Arc::clone(&topology_version);
    let topo_rm = Arc::clone(&topology_version);

    let _reg_listener = registry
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
        .register();

    let active_stream: Rc<RefCell<Option<ActiveStream>>> = Rc::new(RefCell::new(None));
    let active_stream_cb = Rc::clone(&active_stream);
    let core_cb = core.clone();
    let mainloop_cb = mainloop.clone();
    let reg_state_cmd = Rc::clone(&reg_state);
    let clock_store_cb = Arc::clone(&clock_store);
    let topo_cmd = Arc::clone(&topology_version);

    let _rx_guard = pw_rx.attach(mainloop.loop_(), move |cmd| match cmd {
        PwCmd::OpenStream {
            rate_hz,
            channels,
            volume,
            consumer,
            generation,
            generation_seq,
            min_publish_generation,
            logical_base_pts_ns,
            gapless_anchor,
            reply,
        } => {
            *active_stream_cb.borrow_mut() = None;
            let res = create_and_connect_stream(
                &core_cb,
                rate_hz,
                channels,
                volume,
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
                    let _ = reply.send(Ok(()));
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            }
        }
        PwCmd::DrainAndClose { reply } => {
            let mut slot = active_stream_cb.borrow_mut();
            if let Some(active) = slot.as_mut() {
                active.end_of_input.store(true, Ordering::Release);
                if active.drained_flag.load(Ordering::Acquire) {
                    *slot = None;
                    let _ = reply.send(());
                } else {
                    let _ = active.stream.flush(true);
                    active.pending_drain_reply = Some(reply);
                }
            } else {
                let _ = reply.send(());
            }
        }
        PwCmd::DiscardAndClose { reply } => {
            let mut slot = active_stream_cb.borrow_mut();
            if let Some(active) = slot.take() {
                active.end_of_input.store(true, Ordering::Release);
                let _ = active.stream.flush(false);
            }
            let _ = reply.send(());
        }
        PwCmd::SetVolume(vol) => {
            if let Some(active) = active_stream_cb.borrow().as_ref() {
                let vols = vec![vol.clamp(0.0, 1.0); active.channels.max(1) as usize];
                let _ = active
                    .stream
                    .set_control(spa_sys::SPA_PROP_channelVolumes, &vols);
            }
        }
        PwCmd::SetPaused(paused) => {
            if let Some(active) = active_stream_cb.borrow_mut().as_mut()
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
                    let _ = drain_reply.send(());
                    *slot = None;
                }
            }

            let st = reg_state_cmd.borrow();
            let sink = st.active_sink();
            let active_sink_name = sink.map(|s| s.node_name.clone()).unwrap_or_default();
            let sink_rate = sink.map(|s| s.active_rate_hz).unwrap_or(0);
            let sink_supported_rates = sink.map(|s| s.supported_rates.clone()).unwrap_or_default();
            let driver_rate_hz = if sink_rate > 0 {
                sink_rate
            } else {
                st.settings_clock_rate_hz
            };

            let (is_streaming, stream_error, stream_disconnected, stream_graph_rate_hz, now_pw_ns) =
                if let Some(active) = active_stream_cb.borrow().as_ref() {
                    (
                        active.is_streaming_flag.load(Ordering::Acquire),
                        active.stream_error_flag.load(Ordering::Acquire),
                        active.stream_disconnected_flag.load(Ordering::Acquire),
                        active.stream_graph_rate.load(Ordering::Acquire) as u32,
                        stream_get_nsec(&active.stream),
                    )
                } else {
                    (false, false, false, 0, 0)
                };

            let _ = reply.send(PwRuntimeTelemetry {
                is_streaming,
                stream_error,
                stream_disconnected,
                stream_graph_rate_hz,
                driver_rate_hz,
                allowed_rates_hz: st.allowed_rates_hz.clone(),
                active_sink_name,
                sink_supported_rates,
                sink_count: st.sink_nodes.len(),
                topology_version: topo_cmd.load(Ordering::Acquire),
                now_pw_ns,
            });
        }
        PwCmd::Shutdown => {
            *active_stream_cb.borrow_mut() = None;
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
            let _ = drain_reply.send(());
            *slot = None;
        }
    });
    let _ = _timer.update_timer(
        Some(Duration::from_millis(10)),
        Some(Duration::from_millis(10)),
    );

    let _ = ready_tx.send(Ok(()));
    mainloop.run();
}

#[allow(clippy::too_many_arguments)]
fn create_and_connect_stream(
    core: &pw::core::CoreRc,
    rate_hz: u32,
    channels: u16,
    volume: f32,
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
        is_playing: true,
        drained_flag: Arc::clone(&drained_flag),
        is_streaming_flag: Arc::clone(&is_streaming_flag),
        stream_error_flag: Arc::clone(&stream_error_flag),
        stream_disconnected_flag: Arc::clone(&stream_disconnected_flag),
        topology_version,
        stream_graph_rate: Arc::clone(&stream_graph_rate),
        end_of_input: Arc::clone(&end_of_input),
    };

    let listener = stream
        .add_local_listener_with_user_data(user_data)
        .state_changed(|stream, data, _old, new| {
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
                if is_resume {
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
            } else if is_paused {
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
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let buf_data = &mut datas[0];
            let avail_samples = data.consumer.slots();

            let written_bytes = if let Some(slice) = buf_data.data() {
                let max_frames = slice.len() / stride;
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

            if data.end_of_input.load(Ordering::Acquire) && data.consumer.slots() < data.channels {
                let _ = stream.flush(true);
            }
        })
        .register()
        .map_err(|e| format!("注册 PipeWire StreamListener 失败: {e}"))?;

    let pod_bytes = build_s32le_format_pod(rate_hz, channels as u32)?;
    let pod =
        spa::pod::Pod::from_bytes(&pod_bytes).ok_or_else(|| "构造 SPA Pod 失败".to_string())?;
    let mut params = [pod];

    stream
        .connect(
            spa::utils::Direction::Output,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut params,
        )
        .map_err(|e| format!("连接 PipeWire Stream 失败: {e}"))?;

    let vols = vec![volume.clamp(0.0, 1.0); channels.max(1) as usize];
    let _ = stream.set_control(spa_sys::SPA_PROP_channelVolumes, &vols);

    Ok(ActiveStream {
        stream,
        _listener: listener,
        channels,
        is_paused: false,
        is_streaming_flag,
        stream_error_flag,
        stream_disconnected_flag,
        drained_flag,
        stream_graph_rate,
        end_of_input,
        pending_drain_reply: None,
    })
}

#[derive(Default)]
struct InteractiveAudioState {
    planner: RateSwitchPlanner,
    active_producer: Option<Producer<i32>>,
    active_anchor: Option<Arc<GaplessAnchor>>,
    total_pushed_frames: u64,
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
    interactive: std::sync::Mutex<InteractiveAudioState>,
}

impl LocalPlaybackEngine {
    pub fn new(initial_strict: bool, initial_volume: f32) -> Result<Self, String> {
        let clock_store = Arc::new(AtomicClockStore::new());
        let pw = PipeWireThread::spawn(Arc::clone(&clock_store))?;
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
            interactive: std::sync::Mutex::new(InteractiveAudioState::default()),
        })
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

    /// 立即丢弃当前活动流并重置时钟到 `start_pts_ms`（用于手动切歌/点歌瞬时归零与止音）。
    pub fn discard_active_stream_and_reset_clock(&self, start_pts_ms: u64) -> u64 {
        if let Ok(mut st) = self.interactive.lock() {
            drop(st.active_producer.take());
            st.active_anchor = None;
            st.total_pushed_frames = 0;
            st.planner = RateSwitchPlanner::default();
        }
        let (d_tx, d_rx) = std::sync::mpsc::channel();
        let _ = self.pw.send(PwCmd::DiscardAndClose { reply: d_tx });
        let _ = d_rx.recv_timeout(Duration::from_millis(300));
        self.reset_clock_for_track_transition(start_pts_ms)
    }

    /// 排空并复位当前交互式音频流（停止播放时调用）。
    pub fn stop_and_drain(&self) {
        if let Ok(mut st) = self.interactive.lock() {
            drop(st.active_producer.take());
            st.active_anchor = None;
            st.total_pushed_frames = 0;
            st.planner = RateSwitchPlanner::default();
        }
        let (d_tx, d_rx) = std::sync::mpsc::channel();
        let _ = self.pw.send(PwCmd::DiscardAndClose { reply: d_tx });
        let _ = d_rx.recv_timeout(Duration::from_millis(500));

        let mut frozen = self.clock_store.read_snapshot();
        frozen.is_playing = false;
        self.clock_store.publish(frozen);

        self.update_snapshot(|s| {
            s.state = PlaybackState::Idle;
            s.badge = BitPerfectBadge::Inactive;
        });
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

        let mut prev_state = self
            .interactive
            .lock()
            .map_err(|_| PlaybackError::AudioFailure("播放引擎状态锁已损坏".to_string()))?;

        let action = prev_state
            .planner
            .plan_next(info.sample_rate_hz, info.channels);
        if let RateSwitchAction::DrainAndRecreate { from_hz, to_hz } = action {
            self.update_snapshot(|s| {
                s.state = PlaybackState::DrainingForRateSwitch {
                    from_hz,
                    to_hz,
                    next_track_id: track.track_id.clone(),
                };
            });
            drop(prev_state.active_producer.take());
            let (d_tx, d_rx) = std::sync::mpsc::channel();
            self.pw
                .send(PwCmd::DrainAndClose { reply: d_tx })
                .map_err(PlaybackError::AudioFailure)?;
            let _ = d_rx.recv_timeout(Duration::from_secs(3));
            let _ = self
                .event_tx
                .send(PlaybackEvent::RateSwitched { from_hz, to_hz });
        }

        let mut current_volume = ctrl.volume();
        let mut current_strict = ctrl.is_strict();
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
                (
                    prev_state.active_producer.take().expect("checked"),
                    prev_state.active_anchor.take(),
                    prev_state.total_pushed_frames,
                )
            }
            _ => {
                let anchor = Arc::new(GaplessAnchor::default());
                let ring_elems = (info.sample_rate_hz as usize)
                    * (info.channels as usize).min(SINK_MAX_CHANNELS)
                    * RING_BUFFER_SECONDS;
                let (prod, cons) = RingBuffer::<i32>::new(ring_elems.max(16_384));
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                self.pw
                    .send(PwCmd::OpenStream {
                        rate_hz: info.sample_rate_hz,
                        channels: info.channels,
                        volume: current_volume,
                        consumer: cons,
                        generation,
                        generation_seq: Arc::clone(&self.generation_seq),
                        min_publish_generation: Arc::clone(&self.min_publish_generation),
                        logical_base_pts_ns,
                        gapless_anchor: Arc::clone(&anchor),
                        reply: reply_tx,
                    })
                    .map_err(PlaybackError::AudioFailure)?;
                reply_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|e| PlaybackError::AudioFailure(format!("建流超时: {e}")))?
                    .map_err(PlaybackError::AudioFailure)?;
                prev_state
                    .planner
                    .record_active(info.sample_rate_hz, info.channels);
                (prod, Some(anchor), 0u64)
            }
        };
        drop(prev_state);

        // 非 Strict 新开流场景下在等流收敛前先预填首批 PCM，消除首个 PipeWire process() 静音缓冲帧
        let mut pre_eof = false;
        let mut pending_samples: Option<(Vec<i32>, usize, u64)> = None;
        if !matches!(action, RateSwitchAction::ReuseGapless)
            && !current_strict
            && !ctrl.is_paused()
            && !ctrl.is_cancelled()
        {
            let prefill_topo = self.pw.topology_version.load(Ordering::Acquire);
            for _ in 0..2 {
                match decoder.read_next_chunk() {
                    Ok(Some(chunk)) => {
                        match push_all_blocking_with_pause_and_ctrl(
                            &mut producer,
                            &chunk.samples_s32,
                            &ctrl,
                            &decode_cancel,
                            &self.pw.topology_version,
                            prefill_topo,
                        ) {
                            PushChunkOutcome::Completed => {
                                total_pushed_frames =
                                    total_pushed_frames.saturating_add(chunk.frames as u64);
                            }
                            PushChunkOutcome::Paused(written_rel)
                            | PushChunkOutcome::TopologyChanged(written_rel) => {
                                let ch = (info.channels as usize).max(1);
                                total_pushed_frames =
                                    total_pushed_frames.saturating_add((written_rel / ch) as u64);
                                if written_rel < chunk.samples_s32.len() {
                                    let rem = ((chunk.samples_s32.len() - written_rel) / ch) as u64;
                                    pending_samples = Some((chunk.samples_s32, written_rel, rem));
                                }
                                break;
                            }
                            PushChunkOutcome::Seek => break,
                            PushChunkOutcome::Cancelled => {
                                self.stop_and_drain();
                                return Ok(TrackEndReason::Cancelled);
                            }
                        }
                        if total_pushed_frames >= 4_096 {
                            break;
                        }
                    }
                    Ok(None) => {
                        pre_eof = true;
                        break;
                    }
                    Err(crate::decoder::DecoderError::Cancelled) => {
                        self.stop_and_drain();
                        return Ok(TrackEndReason::Cancelled);
                    }
                    Err(e) => {
                        self.stop_and_drain();
                        return Err(PlaybackError::AudioFailure(e.to_string()));
                    }
                }
            }
        }

        self.update_snapshot(|s| {
            s.current_track = Some(track.clone());
            s.state = if ctrl.is_paused() {
                PlaybackState::Paused
            } else {
                PlaybackState::Playing
            };
            s.volume = current_volume;
            s.strict_bit_perfect = current_strict;
        });
        if ctrl.is_paused() {
            let _ = self.pw.send(PwCmd::SetPaused(true));
        }
        let _ = self
            .event_tx
            .send(PlaybackEvent::TrackChanged(Some(track.clone())));

        let mut telemetry = match self.wait_for_streaming_and_query_cancellable(
            Duration::from_secs(2),
            Some(&decode_cancel),
        )? {
            Some(t) => t,
            None => {
                self.stop_and_drain();
                return Ok(TrackEndReason::Cancelled);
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
            t5_first_frame_ms = t5_start.elapsed().as_millis() as u64,
            "[timing] play_interactive_source t5(FFmpeg open + PipeWire streaming ready)"
        );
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

        let verdict = verify_now(&telemetry, current_volume, current_strict);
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
            self.stop_and_drain();
            self.update_snapshot(|s| {
                s.state = PlaybackState::Error(err.clone());
            });
            return Err(err);
        }

        let mut last_paused = ctrl.is_paused();
        let mut last_topology_version = telemetry.topology_version;
        let mut last_sink_name = telemetry.active_sink_name.clone();
        let mut last_hotplug_check = Instant::now();
        if pre_eof {
            if let Ok(mut st) = self.interactive.lock() {
                st.active_producer = Some(producer);
                st.active_anchor = active_anchor;
                st.total_pushed_frames = total_pushed_frames;
            }
            return Ok(TrackEndReason::Completed);
        }
        loop {
            if ctrl.is_cancelled() {
                decode_cancel.store(true, Ordering::Release);
                self.stop_and_drain();
                return Ok(TrackEndReason::Cancelled);
            }

            let current_topo = self.pw.topology_version.load(Ordering::Acquire);
            if current_topo != last_topology_version
                || last_hotplug_check.elapsed() >= Duration::from_millis(300)
            {
                last_hotplug_check = Instant::now();
                let mut check_tele = self.query_telemetry().unwrap_or_else(|_| telemetry.clone());
                if current_topo != last_topology_version
                    || check_tele.topology_version != last_topology_version
                    || check_tele.stream_error
                    || check_tele.stream_disconnected
                {
                    // 防抖 120ms 等待 WirePlumber 默认 Sink 与热拔出重绑定稳定
                    for _ in 0..6 {
                        if ctrl.is_cancelled() {
                            decode_cancel.store(true, Ordering::Release);
                            self.stop_and_drain();
                            return Ok(TrackEndReason::Cancelled);
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    check_tele = self.query_telemetry().unwrap_or(check_tele);
                    if check_tele.sink_count == 0 {
                        std::thread::sleep(Duration::from_millis(200));
                        check_tele = self.query_telemetry().unwrap_or(check_tele);
                    }
                    last_topology_version = check_tele.topology_version;

                    match evaluate_hotplug_transition(
                        &last_sink_name,
                        &check_tele.active_sink_name,
                        check_tele.stream_error,
                        check_tele.stream_disconnected,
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
                            self.stop_and_drain();
                            self.update_snapshot(|s| {
                                s.state = PlaybackState::Error(err.clone());
                            });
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
                                decoder
                                    .seek_ms(resume_ms)
                                    .map_err(|e| PlaybackError::AudioFailure(e.to_string()))?;
                                pending_samples = None;
                                base_pts_ms = resume_ms;
                                logical_base_pts_ns = base_pts_ms.saturating_mul(1_000_000);
                                total_pushed_frames = 0;
                            } else {
                                let pushed_ns = (total_pushed_frames as u128)
                                    .saturating_mul(1_000_000_000)
                                    / (u128::from(info.sample_rate_hz.max(1)));
                                logical_base_pts_ns =
                                    logical_base_pts_ns.saturating_add(pushed_ns as u64);
                                base_pts_ms = logical_base_pts_ns / 1_000_000;
                                total_pushed_frames = 0;
                            }

                            let (d_tx, d_rx) = std::sync::mpsc::channel();
                            let _ = self.pw.send(PwCmd::DiscardAndClose { reply: d_tx });
                            let _ = d_rx.recv_timeout(Duration::from_millis(500));

                            let mut reconnected_pair = None;
                            let mut last_open_err = String::new();
                            for attempt in 0..3 {
                                if attempt > 0 {
                                    std::thread::sleep(Duration::from_millis(200));
                                }
                                let new_gen =
                                    self.generation_seq.fetch_add(1, Ordering::SeqCst) + 1;
                                let anchor = Arc::new(GaplessAnchor::default());
                                let ring_elems = (info.sample_rate_hz as usize)
                                    * (info.channels as usize).min(SINK_MAX_CHANNELS)
                                    * RING_BUFFER_SECONDS;
                                let (prod, cons) = RingBuffer::<i32>::new(ring_elems.max(16_384));
                                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                                if let Err(e) = self.pw.send(PwCmd::OpenStream {
                                    rate_hz: info.sample_rate_hz,
                                    channels: info.channels,
                                    volume: current_volume,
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
                                    Ok(Ok(())) => {
                                        if last_paused {
                                            let _ = self.pw.send(PwCmd::SetPaused(true));
                                        }
                                        let tele_after = self
                                            .wait_for_streaming_and_query(Duration::from_secs(2))?;
                                        reconnected_pair = Some((prod, anchor, tele_after));
                                        break;
                                    }
                                    Ok(Err(e)) => last_open_err = e,
                                    Err(e) => last_open_err = format!("重连建流超时: {e}"),
                                }
                            }

                            let Some((new_prod, new_anchor, new_tele)) = reconnected_pair else {
                                let err = PlaybackError::AudioFailure(format!(
                                    "热插拔重连 PipeWire 流失败: {last_open_err}"
                                ));
                                self.stop_and_drain();
                                self.update_snapshot(|s| {
                                    s.state = PlaybackState::Error(err.clone());
                                });
                                return Err(err);
                            };

                            producer = new_prod;
                            active_anchor = Some(new_anchor);
                            telemetry = new_tele;
                            last_topology_version = telemetry.topology_version;
                            if !telemetry.active_sink_name.is_empty() {
                                last_sink_name = telemetry.active_sink_name.clone();
                            }

                            let updated_verdict =
                                verify_now(&telemetry, current_volume, current_strict);
                            self.update_snapshot(|s| {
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
                            });
                            let _ = self.event_tx.send(PlaybackEvent::AudioDeviceChanged {
                                previous_sink: prev_sink,
                                current_sink: telemetry.active_sink_name.clone(),
                                reconnected: true,
                            });
                            let _ = self
                                .event_tx
                                .send(PlaybackEvent::BadgeChanged(updated_verdict.badge.clone()));

                            if let Err(err) = updated_verdict.strict_result {
                                self.stop_and_drain();
                                self.update_snapshot(|s| {
                                    s.state = PlaybackState::Error(err.clone());
                                });
                                return Err(err);
                            }
                        }
                    }
                }
            }

            if let Some(target_ms) = ctrl.take_pending_seek_ms() {
                pending_samples = None;
                if !supports_in_place_seek {
                    decode_cancel.store(true, Ordering::Release);
                    let (d_tx, d_rx) = std::sync::mpsc::channel();
                    let _ = self.pw.send(PwCmd::DiscardAndClose { reply: d_tx });
                    let _ = d_rx.recv_timeout(Duration::from_millis(500));
                    if let Ok(mut st) = self.interactive.lock() {
                        drop(st.active_producer.take());
                        st.active_anchor = None;
                        st.total_pushed_frames = 0;
                        st.planner = RateSwitchPlanner::default();
                    }
                    self.update_snapshot(|s| {
                        s.state = PlaybackState::Seeking { target_ms };
                    });
                    return Ok(TrackEndReason::SeekRestartRequired(target_ms));
                }

                // 本地/试听支持原地精细 Seek：丢弃旧 PipeWire 队列并重锚定流时钟
                self.update_snapshot(|s| {
                    s.state = PlaybackState::Seeking { target_ms };
                });
                decoder
                    .seek_ms(target_ms)
                    .map_err(|e| PlaybackError::AudioFailure(e.to_string()))?;
                base_pts_ms = target_ms;
                logical_base_pts_ns = base_pts_ms.saturating_mul(1_000_000);
                total_pushed_frames = 0;

                let (d_tx, d_rx) = std::sync::mpsc::channel();
                let _ = self.pw.send(PwCmd::DiscardAndClose { reply: d_tx });
                let _ = d_rx.recv_timeout(Duration::from_millis(500));

                let new_gen = self.generation_seq.fetch_add(1, Ordering::SeqCst) + 1;
                let anchor = Arc::new(GaplessAnchor::default());
                let ring_elems = (info.sample_rate_hz as usize)
                    * (info.channels as usize).min(SINK_MAX_CHANNELS)
                    * RING_BUFFER_SECONDS;
                let (prod, cons) = RingBuffer::<i32>::new(ring_elems.max(16_384));
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                self.pw
                    .send(PwCmd::OpenStream {
                        rate_hz: info.sample_rate_hz,
                        channels: info.channels,
                        volume: current_volume,
                        consumer: cons,
                        generation: new_gen,
                        generation_seq: Arc::clone(&self.generation_seq),
                        min_publish_generation: Arc::clone(&self.min_publish_generation),
                        logical_base_pts_ns,
                        gapless_anchor: Arc::clone(&anchor),
                        reply: reply_tx,
                    })
                    .map_err(PlaybackError::AudioFailure)?;
                reply_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|e| PlaybackError::AudioFailure(format!("Seek 重建流超时: {e}")))?
                    .map_err(PlaybackError::AudioFailure)?;

                producer = prod;
                active_anchor = Some(anchor);
                if last_paused {
                    let _ = self.pw.send(PwCmd::SetPaused(true));
                }
                self.update_snapshot(|s| {
                    s.state = if last_paused {
                        PlaybackState::Paused
                    } else {
                        PlaybackState::Playing
                    };
                });
                let _ = self.event_tx.send(PlaybackEvent::Seeked {
                    position_ms: target_ms,
                });
            }

            let want_vol = ctrl.volume();
            let want_strict = ctrl.is_strict();
            if (want_vol - current_volume).abs() > 1e-4 || want_strict != current_strict {
                if (want_vol - current_volume).abs() > 1e-4 {
                    let _ = self.pw.send(PwCmd::SetVolume(want_vol));
                    current_volume = want_vol;
                }
                current_strict = want_strict;
                if let Ok(fresh_tele) = self.query_telemetry() {
                    telemetry = fresh_tele;
                }
                let updated_verdict = verify_now(&telemetry, current_volume, current_strict);
                self.update_snapshot(|s| {
                    s.volume = current_volume;
                    s.strict_bit_perfect = current_strict;
                    s.badge = updated_verdict.badge.clone();
                    s.route_mode =
                        if matches!(updated_verdict.badge, BitPerfectBadge::BitPerfect { .. }) {
                            OutputRouteMode::PcmBitPerfect
                        } else {
                            OutputRouteMode::PcmStandard
                        };
                });
                let _ = self
                    .event_tx
                    .send(PlaybackEvent::BadgeChanged(updated_verdict.badge.clone()));
                if let Err(err) = updated_verdict.strict_result {
                    self.stop_and_drain();
                    self.update_snapshot(|s| {
                        s.state = PlaybackState::Error(err.clone());
                    });
                    return Err(err);
                }
            }

            let want_paused = ctrl.is_paused();
            if want_paused != last_paused {
                let _ = self.pw.send(PwCmd::SetPaused(want_paused));
                last_paused = want_paused;
                let mut changed = false;
                self.snap_tx.send_if_modified(|s| {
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
                std::thread::sleep(Duration::from_millis(12));
                continue;
            }

            let next_chunk = if let Some((samples, offset, frames)) = pending_samples.take() {
                Ok(Some((samples, offset, frames)))
            } else {
                decoder
                    .read_next_chunk()
                    .map(|opt| opt.map(|chunk| (chunk.samples_s32, 0usize, chunk.frames as u64)))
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
                        }
                        PushChunkOutcome::TopologyChanged(written_rel)
                        | PushChunkOutcome::Paused(written_rel) => {
                            let ch = (info.channels as usize).max(1);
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
                        PushChunkOutcome::Cancelled => {
                            self.stop_and_drain();
                            return Ok(TrackEndReason::Cancelled);
                        }
                    }
                }
                Ok(None) => {
                    if let Ok(mut st) = self.interactive.lock() {
                        st.active_producer = Some(producer);
                        st.active_anchor = active_anchor;
                        st.total_pushed_frames = total_pushed_frames;
                    }
                    return Ok(TrackEndReason::Completed);
                }
                Err(crate::decoder::DecoderError::Cancelled) => {
                    self.stop_and_drain();
                    return Ok(TrackEndReason::Cancelled);
                }
                Err(e) => {
                    self.stop_and_drain();
                    return Err(PlaybackError::AudioFailure(e.to_string()));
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
                    self.pw
                        .send(PwCmd::OpenStream {
                            rate_hz: info.sample_rate_hz,
                            channels: info.channels,
                            volume,
                            consumer: cons,
                            generation,
                            generation_seq: Arc::clone(&self.generation_seq),
                            min_publish_generation: Arc::clone(&self.min_publish_generation),
                            logical_base_pts_ns,
                            gapless_anchor: anchor,
                            reply: reply_tx,
                        })
                        .map_err(PlaybackError::AudioFailure)?;
                    reply_rx
                        .recv_timeout(Duration::from_secs(3))
                        .map_err(|e| PlaybackError::AudioFailure(format!("建流超时: {e}")))?
                        .map_err(PlaybackError::AudioFailure)?;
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
        let _ = d_rx.recv_timeout(Duration::from_secs(3));
        self.update_snapshot(|s| {
            s.state = PlaybackState::Idle;
        });

        Ok(PlayLocalOutcome { reports })
    }

    pub fn set_volume(&self, volume: f32) -> Result<(), String> {
        self.pw.send(PwCmd::SetVolume(volume))
    }

    pub fn set_paused(&self, paused: bool) -> Result<(), String> {
        self.pw.send(PwCmd::SetPaused(paused))?;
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
            .wait_for_streaming_and_query_cancellable(timeout, None)?
            .expect("non-cancellable query always returns telemetry"))
    }

    fn wait_for_streaming_and_query_cancellable(
        &self,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<PwRuntimeTelemetry>, PlaybackError> {
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Ok(None);
            }
            let tele = self
                .query_telemetry()
                .map_err(PlaybackError::AudioFailure)?;
            if tele.is_streaming && (tele.driver_rate_hz > 0 || tele.stream_graph_rate_hz > 0) {
                // 等待一小个 graph 周期让 Sink Format 参数完成重协商收敛（可被取消令牌即时打断）
                for _ in 0..3 {
                    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(10));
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn playing_paused_playing_roundtrip_freezes_clock_and_resumes_continuously() {
        let Ok(engine) = LocalPlaybackEngine::new(false, 1.0) else {
            eprintln!("跳过 PipeWire Playing->Paused->Playing 往返测试：PipeWire 不可用");
            return;
        };
        if engine.query_telemetry().map(|t| t.sink_count).unwrap_or(0) == 0 {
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
}
