# Hesper 工程实施总计划（PLAN）

> **状态**：已获批准并完成全部 7 处细节修订（**当前暂不创建 `Cargo.toml` 或任何业务代码，等待用户发送 `/learn` 固化规则后再启动 M1a**）。
> **技术依据**：[ARCHITECTURE.md](ARCHITECTURE.md) 及已拍板决策 `D1–D7`、`Q1–Q5`。
> **本机实测锚点**：Arch Linux `rustc 1.100.0`（无 `rustup`）、`gtk4 4.24.2`、`libadwaita-1 1.10.0`、`glib-compile-resources 2.90.2`、`blueprint-compiler 0.22.2`、`libpipewire-0.3 1.6.12`、`ffmpeg 2:9.1-1`（`libavcodec 63.24.100`, `GPL-3.0-only`）、`Hyprland 0.57.2`、`eDP-1 2560x1600@240.00Hz`（`vrr=false`, `4.167 ms/帧`）。

---

## Issue #49 Stage 1 · 点播后端边界

- 在 `am-core` 增补可动态派发的 `PlaybackBackend`，负责解析点播计划、预取下一首、失效缓存。计划只向调用方公开展示元数据、实际音质、候选档位与按位置打开阻塞读取器的入口。协议状态留在适配器内。
- `am-api` 封装现有 Wrapper v2 实现。GUI 与无头播放共用输入契约，读取器接收原取消令牌，区分实际分片时间基准与绝对精确跳转目标。音频解码、路由、时钟、Strict、队列与直播契约保持不变。
- 本检查点不改变默认后端、登录方式、配置格式或设置页。

## Issue #49 Stage 2 · 独立 amhelper 后端

- 在线播放主路径由 `am-api::AmhelperBackend` 启动外部 `amhelper` 进程，通过 stdin JSON 初始化、回环 HTTP 协议选流、预热下一首并传输增量解密 MP4。Hesper 通过现有 `PlaybackInput` 将字节流交给 `am-audio` 解码，绝不使用上游 `player` 输出音频。
- 子进程按需启动，使用随机回环路径握手、健康探测、故障重启和 Drop/父进程退出清理。外部 `amhelper` 原生账号状态位于 Hesper 数据目录下的 `amhelper/`，可用 `HESPER_AMHELPER_STATE_DIR` 指定其他已配置账号目录，执行文件可由 `HESPER_AMHELPER_BIN` 指定。
- Hesper 通过 `/token` 仅探测 helper 会话是否可用，不搬运会话 token。首次账号 provision 仍由上游 `amcore` 工具写入 helper stateDir，GUI 显示配置提示。
- `/song` 不支持 Range。Seek 关闭旧读取器并从流头重开，之后由 Hesper 的在线 FFmpeg 前向跳过路径定位。预取使用 `ahead=1`。

## 1. 决策基线汇总（D1–D7 + Q1–Q5）

| 决策号 | 拍板定案 | 对代码与架构的刚性约束 |
| :-: | :--- | :--- |
| **D1** | 接受 **`GPL-3.0-or-later`**；常规解码进程内用 `ffmpeg-next 9.1.0`（保留 `AudioDecoder` Trait） | 全仓库使用 `GPL-3.0-or-later`；M3 `orender`/`harletty-bridge` 仍走独立子进程 + IPC 防跨 FFI panic 崩溃 |
| **D2** | 不引入 Widevine L3；无 FairPlay 时仅支持 `previews` 并引导配置 `Wrapper v2` | 不实现 `.wvd`/CENC 逻辑，零 GPL `widevine` crate 风险 |
| **D3** | `Wrapper v2 1.0.1` 由外部自启（Docker / rootless Podman），仅允许回环地址 | 强校验 `127.0.0.1`/`::1`/`localhost`；`Temari 0.3.1` 客户端并行解密，**无客户端全局串行锁** |
| **D4** | `gtk4` (`v4_16`) / `libadwaita` (`v1_6`) 下探基线；运行时兼容 GTK 4.24.2 + Hyprland 0.57.2 | 窗口级 `ext-background-effect-v1` 仅靠 `backdrop-filter` 声明区域、强度归合成器；内部悬浮栏默认 M3 Tonal 表面 |
| **D5** | 默认允许软件音量与日常占频，UI 实时如实标黄/标绿；Strict 模式锁 100% 且切率失败直接报错 | `BitPerfectBadge` 状态实时由 `AudioClockSnapshot` + `Driver` 采样率校验驱动，Strict 返回 `ClockMismatch` |
| **D6** | **Blueprint (`.blp`) + `glib-build-tools 0.22.8`**（本机已实测安装 `blueprint-compiler 0.22.2`） | `am-ui/build.rs` 调用 `blueprint-compiler batch-compile` 再编译 `.gresource` |
| **D7** | Atmos / HDMI 直通延至 **M3**；M1 先打通本地无损 + 在线 FairPlay 无损闭环并锁定 M2 骨架 | 尽早锁定 `Cargo.lock` 与 `am-lyrics` 契约，进入 240Hz `M2a` 原生 UI/歌词研发 |
| **Q1** | **6 个核心 Crate**：`am-core`、`am-audio`、`am-api`、`am-lyrics`、`am-ui`、根包 `hesper` | 严格单向无环依赖，核心契约集中冻结在 `am-core` |
| **Q2** | `mpsc` 命令 + `watch` 状态 + 无锁 `AtomicClockSnapshot`；Strict 失败立即停播并返回 `ClockMismatch` | 零锁跨线程控制面，Strict 模式附带一键 `99-hesper-hires.conf` 配置引导 |
| **Q3** | 顶层 `.hesper-dark`/`.hesper-light` CSS class + `LyricsView::set_palette(&DynamicPalette)` 显式推送 | `am-lyrics` 240Hz 渲染热路径**零 CSS 查找与解析** |
| **Q4** | M1a / M1b 使用无头 CLI 子命令（`hesper smoke ...`）实测，M2 骨架锁定再启动首个 GTK4 窗口 | M1 专注音质、DRM 与流控稳定性，不被 GUI 布局拖慢 |
| **Q5** | XDG TOML 配置（含设备/模式偏移、Strict、逃生口）+ 文件缓存；MPRIS2 / `hypridle` 接口预留、M2b 落地 | 零 SQLite 开销启动 M1/M2a，M2b 再按个人曲库规模决定是否引入本地索引 |

---

## 2. Cargo Workspace 模块拆分、目录结构与根 `Cargo.toml`

### 2.1 Crate 职责与单向依赖图

```text
hesper (根二进制: CLI 验收 + 桌面入口组装)
 ├── am-ui      (Blueprint .blp 视图, material-colors 动态取色, 三类模糊, 徽章/设置)
 │    ├── am-lyrics (roxmltree TTML 解析, 自管滚动/VSync 240Hz LyricsView)
 │    │    └── am-core
 │    └── am-core
 ├── am-audio   (AudioDecoder Trait, ffmpeg-next StreamIo, PipeWire RT/切率/验钟, M3 Atmos IPC)
 │    └── am-core
 └── am-api     (Auth/oo7, JS dev-token, Wrapper v2 回环客户端, Temari 并行解密, Seek/Prefetch)
      └── am-core (冻结契约/状态机/无锁时钟接口/偏移存储/色板/回退状态机; 零重依赖)
```

### 2.2 目标目录结构

```text
hesper/
├── .gitignore                  # 保留阶段 0 已建立的忽略规则，严禁覆盖
├── Cargo.toml
├── Cargo.lock                  # M2 骨架锁定阶段补全成员并提交全量锁定版本
├── src/
│   ├── main.rs                 # CLI 解析与模式分发（headless smoke vs gui feature 桌面入口）
│   ├── cli.rs                  # M1a/M1b 无头验收子命令
│   └── app.rs                  # M2+ Tokio / PipeWire / GLib 三域总装（仅 gui feature 编译）
└── crates/
    ├── am-core/src/
    │   ├── lib.rs
    │   ├── cache.rs            # XDG $XDG_CACHE_HOME/hesper/{artwork,lyrics} 磁盘缓存与体积统计/清理
    │   ├── playback.rs         # PlaybackController, PlaybackState, Command/Snapshot/Event
    │   ├── clock.rs            # AudioClockSnapshot (含 pw_base_ticks), AudioClockReader, i128 外推规则
    │   ├── offset.rs           # OutputRouteMode, DeviceOffsetKey, LyricsOffsetStore
    │   ├── theme.rs            # RgbaColor, DynamicPalette
    │   ├── fallback.rs         # AudioRouteTarget, AudioFallbackState, 路由分流与回退状态机
    │   └── config.rs           # XDG TOML 配置模型（首次启动 0600 生成持久化随机 device_id、dev-token 逃生口、Strict 等）
    ├── am-audio/src/
    │   ├── lib.rs
    │   ├── decoder.rs          # AudioDecoder Trait + ffmpeg-next 9.1.0 (input_from_stream_with_interrupt + AtomicBool，严格阻塞 Read)
    │   ├── pipewire_engine.rs  # pipewire 0.10.1 (v0_3_50) 动态切率, DrainingForRateSwitch, 验钟
    │   ├── ffi_pw.rs           # 集中窄 unsafe: pw_stream_get_nsec 与 spa_audio_info_iec958 (M3)
    │   └── atmos_ipc.rs        # M3 独立 orender 子进程与 HDMI IEC 61937 封装
    ├── am-api/src/
    │   ├── lib.rs
    │   ├── auth.rs             # music.apple.com JS 提取 dev-token, 逃生口, oo7 0.7.3, 401/403 恢复
    │   ├── amp.rs              # storefront, 订阅/audioTraits 探测, catalog/play/assets (无 ALAC 自动回退 AAC 256), previews
    │   ├── wrapper.rs          # Wrapper v2 1.0.1 回环客户端 (/info 校验, 2FA 取消, P0/P1/P2 队列)
    │   ├── decrypt.rs          # Temari 0.3.1 并行解密, aes/cbc 第 0 片预取键, CMAF 多 trun/subsample 修补
    │   └── stream.rs           # Fragment-Level Seeking, Prefetch (awaitPlaybackIdle, 256 MiB 限额), 租约重开
    ├── am-lyrics/
    │   ├── examples/
    │   │   └── demo.rs         # M2a 独立 240Hz 歌词压测二进制（加载本地 .ttml 与封面图）
    │   └── src/
    │       ├── lib.rs
    │       ├── ttml.rs         # roxmltree Apple Music TTML 解析 (Word/Line, x-bg, agent, 翻译/音译)
    │       ├── layout.rs       # 行折行, 弹簧阻尼物理滚动, 240Hz GdkFrameClock 插值
    │       └── view.rs         # LyricsView 自定义 GtkWidget (冻结挂载契约, 禁外套 GtkScrolledWindow)
    └── am-ui/
        ├── build.rs            # blueprint-compiler batch-compile -> glib_build_tools::compile_resources
        ├── resources/
        │   ├── hesper.gresource.xml
        │   ├── style.css       # M3 动态变量 + .hesper-dark/.hesper-light + 窗口级 backdrop-filter
        │   └── ui/*.blp        # window.blp, player_bar.blp, auth_dialog.blp, settings_dialog.blp
        └── src/
            ├── lib.rs
            ├── palette.rs      # material-colors 0.5.0 提取 DynamicPalette + 注入 GtkCssProvider
            ├── window.rs       # AdwApplicationWindow, AdwNavigationSplitView, AdwBottomSheet
            ├── badges.rs       # Bit-Perfect 绿/黄/错徽章与 PipeWire 99-hesper-hires.conf 引导
            └── dialogs.rs      # Cookie 导入 / Wrapper 2FA / 设备偏移校准面板
```

### 2.3 根 `Cargo.toml` 全文基线（分阶段注册 `members` 与可选 `gui` feature）

> **分阶段注册规则**：`[workspace.dependencies]` 提前锁定 M1 + M2a 完整版本基线；`[workspace].members` 按里程碑逐步加入，避免 M1 阶段因未创建 `am-lyrics`/`am-ui` 目录而阻塞构建：
> - **M1a**：`members = [".", "crates/am-core", "crates/am-audio"]`（根包仅启用无头 CLI，不编译 GTK/UI）
> - **M1b**：追加 `"crates/am-api"`（并启用根包 `online` / `am-api` 可选依赖）
> - **M2 骨架锁定**：补齐 `"crates/am-lyrics"`、`"crates/am-ui"`，将根包默认 feature 切为 `default = ["online", "gui"]`，生成并提交全量 `Cargo.lock`

```toml
[workspace]
resolver = "2"
# 下述为 M2 骨架锁定及之后的完整 members；M1a 仅先注册 "."、"crates/am-core"、"crates/am-audio"，M1b 追加 "crates/am-api"
members = [
    ".",
    "crates/am-core",
    "crates/am-audio",
    "crates/am-api",
    "crates/am-lyrics",
    "crates/am-ui",
]

[workspace.package]
version = "0.1.0"
edition = "2024"
license = "GPL-3.0-or-later"
rust-version = "1.97"

[workspace.dependencies]
# 内部工作区 Crate
am-core = { path = "crates/am-core" }
am-audio = { path = "crates/am-audio" }
am-api = { path = "crates/am-api" }
am-lyrics = { path = "crates/am-lyrics" }
am-ui = { path = "crates/am-ui" }

# UI 与资源工具链（D4 下探 v4_16/v1_6；D6 走 am-ui/build.rs blueprint-compiler + glib-build-tools，不用 gtk4/blueprint proc-macro）
gtk4 = { version = "0.11.5", features = ["v4_16"] }
libadwaita = { version = "0.9.2", features = ["v1_6"] }
glib = "0.22.11"
glib-build-tools = "0.22.8"
material-colors = { version = "0.5.0", features = ["quantize", "std"] }
roxmltree = "0.21.2"
quick-xml = "0.42.0"

# 音频解码与 PipeWire（D1 选定 ffmpeg-next 9.1.0，pipewire 启用 v0_3_50）
ffmpeg-next = "9.1.0"
pipewire = { version = "0.10.1", features = ["v0_3_50"] }
libspa = "0.10.1"
pipewire-sys = "0.10.1"
libspa-sys = "0.10.1"

# API、DRM 与系统密钥环
temari = "0.3.1"
oo7 = { version = "0.7.3", features = ["tokio", "native_crypto"] }
aes = "0.9.4"
cbc = "0.2.1"
sha2 = "0.11.2"
hex = "0.4.3"
base64 = "0.23.1"
zeroize = { version = "1.9.2", features = ["derive"] }

# 异步、无锁桥接与基础库
tokio = { version = "1.54.1", features = ["rt-multi-thread", "sync", "net", "process", "time", "io-util", "macros", "fs"] }
reqwest = { version = "0.13.5", features = ["json", "stream", "cookies"] }
async-channel = "2.5.0"
rtrb = "0.4.1"
futures-util = "0.3.34"
parking_lot = "0.13.0"
serde = { version = "1.0.229", features = ["derive"] }
serde_json = "1.0.154"
toml = "1.2.3"
thiserror = "2.0.21"
anyhow = "1.0.105"
tracing = "0.1.44"
tracing-subscriber = { version = "0.3.23", features = ["env-filter"] }
directories = "6.0.0"
url = "2.5.9"
bytes = "1.12.2"
image = { version = "0.25.10", default-features = false, features = ["jpeg", "png", "webp"] }
rand = "0.10.4"
uuid = { version = "1.29.3", features = ["v4"] }
regex = "1.13.2"
clap = { version = "4.6.10", features = ["derive"] }

[package]
name = "hesper"
version.workspace = true
edition.workspace = true
license.workspace = true
rust-version.workspace = true

[features]
# M1a 默认空（纯无头本地 CLI）；M1b 设为 ["online"]；M2 骨架锁定切换为 ["online", "gui"]
default = []
online = ["dep:am-api"]
gui = ["dep:am-lyrics", "dep:am-ui", "dep:gtk4", "dep:libadwaita", "dep:glib", "dep:async-channel"]

[dependencies]
am-core.workspace = true
am-audio.workspace = true
am-api = { workspace = true, optional = true }
am-lyrics = { workspace = true, optional = true }
am-ui = { workspace = true, optional = true }
tokio.workspace = true
gtk4 = { workspace = true, optional = true }
libadwaita = { workspace = true, optional = true }
glib = { workspace = true, optional = true }
async-channel = { workspace = true, optional = true }
clap.workspace = true
anyhow.workspace = true
tracing.workspace = true
tracing-subscriber.workspace = true
```

---

## 3. `am-core` 冻结的核心契约

### 3.1 `PlaybackController` 与状态机（`crates/am-core/src/playback.rs`）

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackState {
    Idle,
    PreBuffering { track_id: String, buffered_bytes: u64, target_bytes: u64 },
    Playing,
    Paused,
    DrainingForRateSwitch { from_hz: u32, to_hz: u32, next_track_id: String },
    Seeking { target_ms: u64 },
    Error(PlaybackError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NonBitPerfectReason {
    SoftwareVolumeActive,        // 音量 < 100%
    AllowedRatesNotConfigured,   // 如本机 default.clock.allowed-rates=[48000]
    ClockLockedByOtherStream,    // 浏览器/他端占用当前 Driver 时钟
    SinkFormatUnsupported,       // 目标 Sink 不支持当前原生采样率
    AtmosDownmixed,              // 降级为 5.1 Core / 立体声混缩
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BitPerfectBadge {
    /// 绿标：以 Driver 真实 `clock.rate == 曲目采样率` + 无重采样 + 软件音量 100% 为准；
    /// 严禁把 `pw_buffered_frames == 0` 当作 Bit-Perfect 硬条件（避免正常输出缓冲误报黄标）。
    BitPerfect { rate_hz: u32, bit_depth: u8 },
    NonBitPerfect { track_hz: u32, output_hz: u32, reason: NonBitPerfectReason }, // 黄标（D5）
    PassthroughIec61937 { carrier_hz: u32 },                    // M3 硬件直通
    AtmosRendered { renderer: String },                         // M3 orender 空间渲染
    Inactive,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlaybackError {
    #[error("Strict Bit-Perfect 模式阻止播放：请求 {requested_hz} Hz，实际硬件时钟 {actual_hz} Hz ({reason:?})")]
    ClockMismatch { requested_hz: u32, actual_hz: u32, reason: NonBitPerfectReason },
    #[error("认证失效，需要重新登录：{0}")]
    AuthExpired(String),
    #[error("DRM/解密错误：{0}")]
    DrmFailure(String),
    #[error("音频设备或解码错误：{0}")]
    AudioFailure(String),
}
```

- **双通道 + 事件预留**：
  - 命令入口：`tokio::sync::mpsc::Sender<PlaybackCommand>`（`PlayTrack`、`Pause`、`Resume`、`SeekMs(u64)`、`SetVolume(f32)`、`SetStrictBitPerfect(bool)`、`Next`、`Previous`）。
  - 离散状态：`tokio::sync::watch::Receiver<PlaybackSnapshot>`（含 `state`、`current_track`、`badge`、`volume`、`strict_bit_perfect`、`route_mode`、`active_sink_name`）。
  - 桌面事件（M2b MPRIS2 / `hypridle` / 音频热插拔）：`tokio::sync::broadcast::Sender<PlaybackEvent>`（含 `TrackChanged`、`StateChanged`、`Seeked`、`BadgeChanged`、`RateSwitched`、`AudioDeviceChanged { previous_sink, current_sink, reconnected }`）。

### 3.2 只读时钟查询接口（`crates/am-core/src/clock.rs`）

```rust
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioClockSnapshot {
    pub generation: u64,          // 每次切歌、Seek、DrainingForRateSwitch 重建流或恢复播放重锚定递增
    pub logical_base_pts_ns: u64, // 本 generation 锚点处的曲目逻辑位置（纳秒）
    pub pw_base_ticks: u64,       // 本 generation 锚点处的已提交帧基准（pw_stream_get_time_n().ticks）
    pub pw_now_ns: i64,           // pw_stream_get_time_n().now
    pub pw_delay_ns: i64,         // pw_stream_get_time_n().delay 折算纳秒
    pub pw_ticks: u64,            // pw_stream_get_time_n().ticks（当前累计提交帧）
    pub pw_rate_num: u32,
    pub pw_rate_denom: u32,
    pub pw_buffered_frames: u64,  // v0_3_50 buffered 字段（用于扣除输出队列缓冲延迟，严禁作为 Bit-Perfect 硬条件）
    pub sample_rate_hz: u32,
    pub is_playing: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ClockReading {
    pub generation: u64,
    pub position_ms: u64,
    pub effective_lyric_ms: i64,  // position_ms as i64 + offset_ms（允许负偏移预滚）
}

pub trait AudioClockReader: Send + Sync {
    /// 零锁读取由 PipeWire RT 回调发布的最新快照（SeqLock / 原子交换，绝不阻塞）。
    fn read_snapshot(&self) -> AudioClockSnapshot;

    /// 结合 `pw_stream_get_nsec()` 当前时钟与设备/模式毫秒偏移计算外推位置。
    /// 若 `generation == 0`、`pw_rate_denom == 0` 或 `sample_rate_hz == 0` 返回 `None`；消费端必须丢弃旧 `generation`。
    fn extrapolated_position_ms(&self, now_pw_ns: u64, offset_ms: i32) -> Option<ClockReading>;
}
```

- **外推公式不变量（全流程 `i128` 运算，防溢出与跳变）**：
  - **暂停冻结规则**：当 `is_playing == false` 时**停止外推**（`delta_ns = 0`，直接返回暂停冻结时刻的曲目位置）；恢复播放时由状态机重新锚定 `logical_base_pts_ns` 与 `pw_base_ticks`（并递增 `generation`）。
  - **播放外推公式（`is_playing == true`）**：
    1. `delta_ns = (now_pw_ns as i128 - snap.pw_now_ns as i128).clamp(0, 200_000_000)`（钳位在 `[0, 200ms]` 防止挂起/唤醒瞬时突跳）；
    2. `played_ticks = (snap.pw_ticks as i128 - snap.pw_base_ticks as i128).max(0)`；
    3. `played_ns = played_ticks * (snap.pw_rate_num as i128) * 1_000_000_000 / (snap.pw_rate_denom as i128)`；
    4. `buffered_ns = (snap.pw_buffered_frames as i128) * 1_000_000_000 / (snap.sample_rate_hz as i128)`；
    5. `audible_pts_ns = (snap.logical_base_pts_ns as i128 + played_ns + delta_ns - snap.pw_delay_ns as i128 - buffered_ns).max(0)`（扣除 `pw_delay_ns` 与 `pw_buffered_frames` 折算延迟并钳位 `>= 0`）；
    6. `position_ms = (audible_pts_ns / 1_000_000) as u64`，`effective_lyric_ms = position_ms as i64 + offset_ms as i64`。

### 3.3 按输出设备/模式记忆的毫秒级歌词偏移（`crates/am-core/src/offset.rs`）

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputRouteMode {
    PcmBitPerfect,
    PcmStandard,
    AtmosBinaural,
    AtmosMultichannel,
    HdmiPassthrough,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct DeviceOffsetKey {
    pub sink_node_name: String, // 例如 "alsa_output.usb-Generic_USB_DAC-00.analog-stereo"
    pub mode: OutputRouteMode,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct LyricsOffsetStore {
    /// 精确键 "<sink_node_name>::<mode>" -> 偏移（毫秒，正数提前歌词，负数延后）
    pub entries: std::collections::BTreeMap<String, i32>,
}
```

- 持久化路径：`$XDG_CONFIG_HOME/hesper/config.toml`；查询顺序：`精确 (sink, mode)` → `同 sink 下 PcmStandard` → `0 ms`。
- 全屏页仅在内存中保存临时歌词偏移，切歌自动归零，忽略旧配置的 `lyrics_offsets.tracks`。歌词时钟叠加设备校准与临时偏移，正值提前。设置页只修改设备校准。
- **持久化随机 `device_id` 与桌面配置（`crates/am-core/src/config.rs`）**：首次启动时以 `0600` 权限原子生成并持久化独立随机 64-bit `device_id`（及设备上下文标识），仅在用户主动触发“忘记设备”时轮换，避免固定 ID 引发 Apple 风控或会话互踢；同时持久化 `idle_inhibit_enabled`（默认 `false`）、三独立播控状态（`shuffle`、`repeat: RepeatMode`、`autoplay`）、上次打开顶层页面 `last_page: Option<String>`（无配置偏好 `None` 时已登录默认 `"home"`、未登录默认 `"new"`；兼容历史 `"library"` 映射至 `"library_songs"`；覆盖 `"search"` / `"home"` / `"new"` / `"radio"` / `"library_recently_added"` / `"library_artists"` / `"library_albums"` / `"library_songs"` / `"library_made_for_you"` / `"playlists_all"` / `"playlists_favorites"` / `"settings"`）以及全屏歌词视觉设置 `lyrics_blend_plus_lighter`（默认 `true`）与 `lyrics_show_translations`（默认 `true`）。
- **三独立播控与来源队列状态机（`crates/am-core/src/queue.rs`）**：`RepeatMode`（`Off` / `All` / `One`）、`PlaybackControlState`（正交 `shuffle` / `repeat` / `autoplay`）、`QueueSource`（`None` / `Playlist` / `Album` / `LibrarySongs` / `SearchSingle` / `Station { id, name }` / `Artist` / `Chart`）、`QueueEntryOrigin`（`Manual` / `Autoplay`）与 `PlaybackQueueEngine`（负责独立 Fisher-Yates 洗牌序、`needs_autoplay_prefill`、`trim_unplayed_autoplay`、`ordered_display_indices` 与 MPRIS2 `Shuffle` / `LoopStatus` 映射）。
- **播放会话与历史（`crates/am-core/src/session.rs`）**：在私有 `playback_session.toml` 中原子保存队列、播放进度与最近 100 条播放历史。历史按最新优先排序，合并相邻的同一曲目，只保存可用于重新查询曲目的元数据。没有 `history` 字段的旧会话仍可按空历史加载。
- **XDG 磁盘缓存（`crates/am-core/src/cache.rs`）**：`$XDG_CACHE_HOME/hesper/{artwork,lyrics}` 原子落盘封面图与 TTML 歌词，`clear_media_cache()` 仅清理媒体缓存并保留 `developer_token.json`。

### 3.4 M3 动态色板结构体（`crates/am-core/src/theme.rs`）

全局 UI 直接使用 MCU TonalSpot 角色，`lyric_active` 为播放封面的浅色 primary_fixed，`fluid_stops` 为独立 AutoPalette 四色。`HesperConfig.fluid` 保存 `FluidSettings`，引擎 Mesh / Isolation，共用 30 / 60 / 90 / 120 fps 或跟随显示器、暂停冻结开关及 `render_scale: FluidRenderScale`（TOML 字符串 `"0.5"` / `"0.75"` / `"1.0"`）。比例仅缩放流光背景的渲染尺寸，切换时实时生效。旧配置缺失字段分别默认 Mesh、60 fps、暂停继续流动、1.0x。

```rust
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RgbaColor {
    pub r: f32, pub g: f32, pub b: f32, pub a: f32, // 线性/sRGB 浮点 0.0..=1.0
}

#[derive(Debug, Clone, PartialEq)]
pub struct DynamicPalette {
    pub seed_argb: u32,
    pub is_dark: bool,
    pub accent: RgbaColor,
    pub on_accent: RgbaColor,
    pub surface_tint: RgbaColor,
    pub surface_container: RgbaColor,
    pub lyric_active: RgbaColor,
    pub lyric_inactive: RgbaColor,
    pub lyric_bg_vocal: RgbaColor,
    pub fluid_stops: [RgbaColor; 4], // 供 M2a 静态渐变 & M2b 64x64 离屏流体纹理使用
}
```

### 3.5 显式音频回退状态机与分流边界（`crates/am-core/src/fallback.rs`）

```text
流分类边界（严禁越界）：
  - ALAC / FLAC / AAC (2ch)  ──▶ 永远走 Hi-Res PCM 直出，严禁进入 orender
  - E-AC-3 JOC (Atmos)       ──▶ 仅走 Atmos/IEC61937 状态机，严禁走 Hi-Res 多采样率切率

显式回退状态机（AudioFallbackState）：
  [Detecting]
    ├─ (HDMI直通开启 && Sink支持 IEC958 EAC3) ──▶ PassthroughIec61937 (192k载波, 锁100%, Pause Bursts)
    │     └─ [热拔出 / 协商失败] ────────────────┐
    └─ (直通关闭/不支持) ────────────────────────┴──▶ AtmosSubprocessOrender (48k F32LE, M3可用时)
                                                        └─ [orender缺失 / 子进程崩溃超限] ──▶ CoreEac3PcmFallback (ffmpeg eac3 5.1/2ch + 黄标提示)
```

### 3.6 `am-ui` 与 `am-lyrics` 视图挂载契约（M2 骨架锁定冻结）

1. **自管滚动（禁止外套滚动容器）**：`am_lyrics::LyricsView` 内部直接管理行坐标、物理弹簧阻尼滚动与点击 Seek 热区，**`am-ui` 严禁在 `LyricsView` 外包裹 `GtkScrolledWindow`**。
2. **布局扩展约定**：`LyricsView::new()` 构造默认设置 `hexpand = true`、`vexpand = true`、`overflow = gtk::Overflow::Hidden`；`am-ui` 在 Blueprint / Rust 挂载时不得覆写为 `false`。
3. **亮暗模式与零 CSS 热路径色板下发**：
   - `am-ui` 随 `AdwStyleManager` 在顶层窗口维护 `.hesper-dark` / `.hesper-light` CSS class；
   - 封面变化或主题切换时由 `am-ui` 调用 `lyrics_view.set_palette(&palette)` 显式推送 `DynamicPalette`，`am-lyrics` 240Hz `snapshot()` 内禁止查询 `GtkStyleContext` 或解析 CSS。
4. **240Hz 帧预算守则**：仅在 `is_playing == true` 或物理滚动未收敛时挂接 `GdkFrameClock::add_tick_callback`，静止自动注销；单帧绘制目标 `< 2.5 ms`，连续超时 `> 3.5 ms` 自动关闭非聚焦行 `push_blur` 景深。
5. **冻结公共方法签名**：
   ```rust
   impl LyricsView {
       pub fn new(clock_reader: Arc<dyn AudioClockReader>) -> Self;
       pub fn set_lyrics(&self, lyrics: Option<Arc<ParsedLyrics>>); // None 时渲染无歌词/纯音乐占位
       pub fn set_palette(&self, palette: &DynamicPalette);
       pub fn set_offset_ms(&self, offset_ms: i32);
       pub fn set_playing(&self, playing: bool);
       pub fn connect_seek_requested<F: Fn(u64) + 'static>(&self, f: F);
       // Phase B2 扩展控制方法（非破坏性新增）
       pub fn set_blend_plus_lighter(&self, enabled: bool);
       pub fn set_show_translations(&self, show: bool);
       pub fn bind_shared_background(&self, bg: &FluidBackgroundView);
   }
   ```

---

## 4. 垂直切片里程碑与验收标准

### M1a：本地无损 PipeWire 动态切率 + Driver 真实时钟校验
- **交付范围**：保留阶段 0 `.gitignore`；搭建 Workspace 初始成员（`[".", "crates/am-core", "crates/am-audio"]`，根包保持 `default = []` 无头 CLI，隔离 UI 依赖）；实现 `am-core` 冻结契约与 `config.rs` 首次启动持久化随机 `device_id`；`am-audio` 从 M1a 起即统一使用 `ffmpeg-next 9.1.0` `input_from_stream_with_interrupt` 挂载 `Arc<AtomicBool>` 取消令牌（自定义 `Read + Seek` 严格阻塞、绝不返回 `WouldBlock`/`TimedOut`）；落地 PipeWire 同率 Gapless 复用、跨率 `DrainingForRateSwitch`、`Streaming` 后经 Registry/Driver 核对真实时钟与 `pw_stream_get_time_n` + `generation` 快照、Strict vs 非 Strict 语义。
- **验收命令与通过标准**：
  - `cargo test -p am-core -p am-audio` 全部通过（覆盖状态机转移、`i128` 时钟外推与 `generation` 防跳变、暂停冻结、Offset 回退、`device_id` 持久化与取消令牌中断解复用）。
  - 本机实测：`hesper smoke play-local <44.1k.m4a> <96k.m4a> <192k.m4a>`：
    - 默认状态（`clock.allowed-rates=[48000]`）下：**非 Strict 模式**可播但输出明确打印 `NonBitPerfect(AllowedRatesNotConfigured)`；**`--strict` 模式**直接停播返回 `ClockMismatch` 并输出 `99-hesper-hires.conf` 指引。
    - 配置多采样率后对外置 USB DAC 实测：`pw-top` 与日志显示真实 Driver `clock.rate` 依次切换 `44100 -> 96000 -> 192000`、无重采样且音量 `100%`，同率切歌无流重建、跨率无爆音，徽章稳定判定为 `BitPerfect`。

### M1b：在线认证与 FairPlay 无损流控闭环（两段式 Commit）
- **Checkpoint 1（先 commit）**：追加 `"crates/am-api"` 至 `members` 并启用根包 `online` feature；
  - 实现 `music.apple.com` JS 提取 `developer-token` + XDG 缓存 + `HESPER_DEV_TOKEN`/TOML 手动覆盖逃生口；
  - 外部浏览器 Netscape Cookie / 手动 Token 导入 + `oo7 0.7.3` 对接 `gnome-keyring-daemon`；
  - `401/403` 单次刷新 + 冻结降级状态机；`/v1/me/account?meta=subscription` 获取 `storefront`/订阅/`audioTraits`；
  - 无 Wrapper 配置时播放在线 `previews` 试听并输出 Wrapper v2 引导信息。
  - **验收**：`hesper smoke auth-check` 成功提取 `developer-token`、读写 `oo7` 密钥环并完成 `previews` 无头播放 → **Commit Checkpoint 1**。
- **Checkpoint 2**：`Wrapper v2 1.0.1` + `Temari 0.3.1` + Fragment Seeking + Prefetch
  - 回环白名单校验（非 `127.0.0.1`/`::1`/`localhost` 拒绝连接）、`/info` 协议校验、2FA 取消句柄、`P0/P1/P2` 调度；
  - `Temari 0.3.1` 客户端多线程并行解密（无全局锁）+ 第 0 片预取固定键（`aes`/`cbc`）+ CMAF 修补（多 `trun` 累加、subsample 拼接）；
  - **无 ALAC 资源的旧曲目**：自动回退至 Enhanced HLS **AAC 256 kbps**，复用同一套 FairPlay（`Wrapper v2 + Temari`）解密与 `am-audio` 播放链路；
  - Fragment-Level Range Seeking（验证通过 `AtomicBool` 中断令牌立即打断阻塞 `AVIOContext` 无卡死）、在线 Prefetch（`awaitPlaybackIdle` + `256 MiB` 缓冲上限）、`playback_lease_unavailable` 自动重开当前分片。
  - **验收**：`cargo test -p am-api` 通过 CMAF 多 `trun`/CBCS subsample 单元测试；`hesper smoke play-online <adam_id>` 验证首播、Seek 跳转与下一首预取不抢占 `P0` 锁 → **Commit Checkpoint 2**。

### M2 骨架锁定（并行开发冻结闸门，独立 Commit）
- **交付范围**：
  - 在 `[workspace].members` 补齐 `"crates/am-lyrics"` 与 `"crates/am-ui"`，将根包默认 feature 切为 `default = ["online", "gui"]`，生成并锁定全量 `Cargo.lock`；
  - 冻结 `am-core` 全部公开契约与 `crates/am-lyrics` 空白占位 `LyricsView` 签名/挂载属性（含 `examples/demo.rs` 占位）；
  - 落地 `am-ui/build.rs`（`blueprint-compiler 0.22.2` `batch-compile` + `glib-build-tools 0.22.8`）及最小 `window.blp` 冒烟窗口。
- **验收**：`cargo check --workspace` 零错误、`cargo test --workspace` 通过，在本机 `Hyprland 0.57.2` 成功弹出 GTK4 + Blueprint 冒烟窗口并正确渲染主题 → **Commit 骨架锁定**。

### M2a：240Hz 原生 UI 与逐字歌词 MVP（两阶段：双路并行 → 单 Agent 总装审查）
- **阶段一（两路并行，使用独立 `CARGO_TARGET_DIR` + `--locked` 严禁争抢锁）**：
  - **Track A（`am-lyrics`）**：`roxmltree` Apple Music TTML 全特性解析（Word/Line、`ttm:agent`、`x-bg`、`iTunesMetadata` 翻译/音译）+ 240Hz `GdkFrameClock` 逐字渐变与物理自管滚动 + M2a 静态渐变背景（使用 `DynamicPalette::fluid_stops`）+ 独立压测二进制 `crates/am-lyrics/examples/demo.rs`（加载本地 `.ttml` 与封面图实测 240Hz 帧耗时）。
  - **Track B（`am-ui`）**：Blueprint 主界面（`AdwNavigationSplitView` + `AdwBottomSheet`）、搜索/播放队列/认证引导/设置页、`material-colors 0.5.0` 封面取色、三类模糊分流（窗口级 `ext-background-effect-v1` + `.hesper-dark`/`.hesper-light`，内部悬浮栏默认 M3 Tonal 表面）、Bit-Perfect 实时徽章（绿/黄/报错提示与偏移调节）。
- **阶段二（单 Agent 总装 + 全量审查）**：
  - 两路分别通过 `cargo test --locked` 与 `cargo run --locked -p am-lyrics --example demo -- <local.ttml> <cover.jpg>` 验收后，由**单一 Agent** 总装根包 `hesper`（`src/app.rs` 完成 Tokio ↔ GLib `async-channel` ↔ PipeWire RT 三域闭环），打通歌词点击 Seek、封面切换主题与设备偏移自动切换，并做全 Workspace 审查。
- **总装验收**：在 `2560x1600@240Hz`（`vrr=false`）下实测连续播放与歌词滚动，单帧绘制耗时稳定 `< 4.167 ms`（目标 `< 2.5 ms`），确认 Hyprland 窗后模糊不被清空且内部悬浮栏零掉帧。

### M2b：完整曲库与流体/景深视觉增强
- 个人资料库页面（收藏/专辑/歌单/缓存管理）、MPRIS2 媒体控制与 Wayland `zwp_idle_inhibit_manager_v1`（防 `hypridle` 休眠）；
- 64×64 / 128×128 离屏 `GdkMemoryTexture` 流体背景交由 `GskTextureScaleNode` 在 Vulkan GSK 中放大合成，叠加小半径裁剪 `GtkSnapshot::push_blur` 非聚焦歌词景深（连续 `> 3.5 ms` 自动降级）。

### Phase C（Issue #3）：发现页、资料库/播放列表补全与官方 5 键播控
- **官方三分组侧边栏**（纯音频客户端跳过“音乐视频”）：顶层发现（搜索 / 主页 / 新发现 / 广播）+ 资料库（最近添加 / 艺人及详情 / 专辑 / 歌曲 / 专属推荐）+ 播放列表（所有播放列表 / 喜爱歌曲 / 侧边栏动态用户歌单）+ 底部设置；无 `last_page` 偏好时已登录默认进入 `"home"`、未登录默认进入 `"new"`，未登录态下新发现/点播广播/搜索可逛可试听，个人页面引导登录；
- **Radio 分流（Issue #9）**：点播仍使用原有 tracks 白名单与 `QueueSource::Station` 的 next-tracks 续播。直播音频台由 playParams 请求 `/v1/play/assets`，只播放明确无 DRM 的 HLS。加密直播返回 `PlaybackError::UnsupportedLiveDrm` 并提示用户。广播页展示单集、节目及编辑链接，点击后在 Apple Music 官网打开。若编辑货架无直播台，使用当前地区目录 FM 搜索补充直播音频台。
- **直播契约**：`am-core` 共享直播分片、清单窗口与追踪器。队列及快照仅以 `live:<station_id>` 标识直播，`TrackMetadata::is_live()` 判定，时长与持久化位置均为零。重新播放时解析新地址，不持久化签名 URL。带内元数据按会话更新快照。带 START-DATE 的 DATERANGE 按分片起点生效，使用 PROGRAM-DATE-TIME 与连续分片时长定位，缺少可靠时间基准时暂不采用。GTK 与 MPRIS 禁止跳转，切回点播时恢复。
- **官方 5 键独立随机/循环播控**：主界面底栏与全屏沉浸歌词页统一升级为对称 5 键（`🔀` — `⏮` — `⏸` — `⏭` — `🔁`），移除右下角旧单键，与队列抽屉及 MPRIS2 四端双向同步；
- **分阶段切片落地**：按 `C1`（契约 + AMP API + 5 键播控）→ `C2`（三分组侧边栏 + 资料库/艺人/播放列表）→ `C3`（发现页 + 货架 + 电台续播）依次通过 CI 对齐全量门禁后合入。

### M3：Dolby Atmos 独立子进程 + HDMI IEC 61937 直通
- 接入 `orender 0.7.0` + `harletty-bridge 0.9.0`（`bridge_api 0.6.0`）受控子进程（Pipe/UDS 输 E-AC-3 JOC，回读 48 kHz F32LE `RawF32` 回灌 Hesper PipeWire 流），严格执行崩溃/缺失显式回退至 FFmpeg E-AC-3 5.1 Core；
- 基于 `libspa-sys` 构建 `SPA_AUDIO_IEC958_CODEC_EAC3` Pod（48 kHz 时基 / 192 kHz 载波、锁 100% 音量、Pause Bursts 保活、按 AVR 设备记忆 `av_offset_ms`），待接驳支持 Atmos 的 HDMI AVR 后完成端到端实测。

---

## Issue #18 的非破坏性契约扩展

- `HesperConfig` 增加默认空的 `pinned_song_ids`，与既有播放列表、艺人和专辑置顶一样，仅保存本机资料库排序偏好。旧配置通过 `serde(default)` 兼容，不调用 Apple Music 置顶写接口。
- `QueueEngine::move_at(from_idx, to_idx)` 允许调整当前曲目之后的手动待播项。保持当前曲目、播放位置和自动推荐边界不变，随机播放时拒绝重排，返回值表示是否实际变更。
- 保持既有音频、时钟、解密及歌词渲染契约不变。上述扩展以离线单元测试和完整 workspace 门禁验收。

## Issue #9 动态封面契约

- `HesperConfig.motion_artwork` 默认为 `true`，旧配置通过 `serde(default)` 兼容。关闭开关、系统减少动画或省电模式下仅展示静态封面。
- 专辑详情、艺人 Hero 和全屏歌词页共用一个可取消的软解槽位，首帧通过 200 ms 淡入。底栏与网格卡片保留静态图，视频时钟独立于音频播放时钟。
- 目标物理长边按 480、720、1080、1440 px 分桶，同档按本机可用的 AV1、VP9、HEVC、H.264 顺序选择。排除 Dolby Vision，当前 RGBA8 管线只在没有 SDR 变体时尝试 HDR。
- 恢复和切歌时按歌词页尺寸预热专辑视频。离开视口或失焦时停止解码，已启动的下载继续并按归一化变体 URI 落盘。磁盘 LRU 上限为 128 MiB，计入封面缓存统计与清理。

## 5. 审批门禁

> [!IMPORTANT]
> 本计划已获批准并完成全部 7 处细节修订。**当前保持仓库洁净，等待你紧接着发送 `/learn` 固化开发规范与规则后，再启动 M1a 业务代码实现**。
