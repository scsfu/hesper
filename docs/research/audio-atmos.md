# Hesper 音频播放与杜比全景声（Dolby Atmos）调研报告

## 0. 核心结论与最大风险（TL;DR）

### 核心架构结论
1. **常规解码首选 `ffmpeg-next 9.1.0` 单一后端** `[已核对源码/本机实测]`
   - 本机 Arch 已滚动至 `ffmpeg 2:9.1-1`（`libavcodec 63.24.100`），`ffmpeg-next 9.1.0`（`ffmpeg-sys-next 9.1.1`）原生兼容 FFmpeg 9.1 并提供安全的 `StreamIo::from_read_seek` 自定义 `AVIOContext` 封装，可一套通吃 ALAC / FLAC / AAC / E-AC-3 5.1 Core。
   - `rsmpeg 0.18.0+ffmpeg.8.0` 仍停留在 FFmpeg 8；`symphonia 0.6.1`（MPL-2.0）仅适合作为无 C 依赖的立体声（ALAC/FLAC/AAC-LC）可选备选，因其不支持 E-AC-3 与 HE-AAC/SBR。
2. **PipeWire Hi-Res 直出依托动态建流 + Streaming 后时钟实测** `[已核对源码/本机实测]`
   - 本机 `libpipewire-0.3 1.6.12` + `pipewire-rs 0.10.1`（启用 `v0_3_50` feature）支持 `pw_stream_get_time_n()` RT-safe 进度读取，`pw_stream_get_nsec()` 需通过 `pw_sys` 调用。
   - 同采样率采用节点复用实现 Gapless，跨采样率采用 `DrainingForRateSwitch` 排空重建，并仅在流进入 `Streaming` 后通过 Registry/Driver 节点属性核验真实采样率。
3. **Dolby Atmos（E-AC-3 JOC）强制采用「`orender` 独立子进程 + IPC 隔离」** `[已核对源码/本机实测]`
   - `mgth/Omniphony`（`orender 0.7.0`）与 `harletty-bridge 0.9.0`（`bridge_api 0.6.0`）均为 `GPL-3.0` 家族协议，且桥接插件 panic 跨越 `abi_stable` 边界会直接触发 `exit(1)`/`abort()`。
   - 必须通过子进程 + IPC 隔离规避 GPL 传染与崩溃拖垮主进程，失败时显式回退至 FFmpeg E-AC-3 5.1 Core PCM。

### 最大风险与本机实测真值对齐（对齐 `@env-audit` `#7`，偏离预期项标红 🔴）

| 检查项 | 本机实测 / 上游真值 | 风险等级与调整方案 |
| --- | --- | --- |
| PipeWire 时钟 | `pipewire 1.6.12` / `wireplumber 0.5.19`；`clock.rate = 48000`，`clock.allowed-rates = [ 48000 ]`，`~/.config/pipewire` 与 `/etc/pipewire/pipewire.conf.d/` 为空 `[已核对源码/本机实测]` | 🔴 **默认锁死 48 kHz**：所有 44.1/96/192 kHz Hi-Res 均会被重采样至 48 kHz；需在首启检测并引导写入 `default.clock.allowed-rates` |
| FFmpeg 与 Rust 绑定 | `ffmpeg 2:9.1-1`（`n9.1`，`libavcodec 63.24.100`，`libavformat 63.16.100`，`libavutil 61.19.100`，`libswresample 7.6.100`，另有 `.so.58`）；`rustc 1.100.0` `[已核对源码/本机实测]` | 🔴 **高于常见 FFmpeg 7/8 预期**：`rsmpeg 0.18.0+ffmpeg.8.0` / `rusty_ffmpeg 0.17.0+ffmpeg.8.1` 仅支持至 `ffmpeg8`，不可用；必须锁定 `ffmpeg-next 9.1.0` |
| 可用音频 Sink | 外置 USB DAC（`s32le 2ch 48kHz`，支持 PCM 44.1k–768kHz + DSD）；板载音频芯片（PCM 44.1k–192kHz）；GPU HDMI 全未连接 `[已核对源码/本机实测]` | 🔴 **无活跃 HDMI Sink**：`HDA NVidia` 全部 `available: no` / `Profile: off`，IEC 61937 硬件直通需接驳真实 HDMI AVR 后实测；USB DAC 当前为 `analog-stereo` |
| Omniphony / 桥接 | 本机未安装 `orender` 与 `/usr/lib/orender`；AUR 提供 `orender 0.7.0-1`（`bridge_api 0.6.0`）与 `harletty-bridge 0.9.0-2` `[已核对源码/本机实测]` | 🔴 **运行时缺失**：主程序将其视为可选外部组件，缺失时自动禁用空间渲染并显式回退 E-AC-3 5.1 Core PCM |
| `pipewire-rs` 绑定 | `pipewire 0.10.1` / `libspa 0.10.1`（MIT，MSRV 1.80，含 `v0_3_50`..`v1_2_0`） `[已核对源码/本机实测]` | 🔴 **两处绑定缺口**：`Stream` 尚未封装 `pw_stream_get_nsec()`（源码标 `TODO`），需调用 `pw_sys`；`libspa` 未封装 `AudioInfoIec958`，直通 Pod 需用 `spa_sys` |

---

## 1. 常规解码选型对比：Symphonia 分离方案 vs 统一 FFmpeg

### 1.1 核心能力与版本兼容性对比

| 评估维度 | 方案 A：纯 Rust `symphonia 0.6.1` + 独立 E-AC-3 后端 | 方案 B：统一 FFmpeg（`ffmpeg-next 9.1.0`） |
| --- | --- | --- |
| 容器解复用 | `symphonia-format-isomp4` 原生解复用 MP4 / fMP4 分片 `[已核对源码/本机实测]` | `libavformat 63` 原生解复用 MP4 / fMP4 / ADTS / CAF `[已核对源码/本机实测]` |
| ALAC / FLAC | `symphonia-codec-alac` / `bundle-flac` 纯 Rust `#![forbid(unsafe_code)]` `[已核对源码/本机实测]` | 原生 `alac` / `flac` 解码，支持 16/24/32-bit 与全采样率 `[已核对源码/本机实测]` |
| AAC 支持边界 | 🔴 `symphonia-codec-aac` 源码明确拒绝 `asc.sbr_present`（HE-AAC）、`channels > 2` 及 `samples != 1024`，仅支持立体声 AAC-LC `[已核对源码/本机实测]` | 完整支持 AAC-LC、HE-AAC v1/v2（SBR/PS）及多声道 AAC `[已核对源码/本机实测]` |
| E-AC-3 5.1 Core | 🔴 **完全缺失**：`Cargo.toml` 无 `ac3`/`eac3` crate，必须另引 FFmpeg 或 C 解码器 `[已核对源码/本机实测]` | 原生 `eac3` 解码器输出 5.1 Core PCM，一套管道统一处理 `[已核对源码/本机实测]` |
| 本机编译与运行 | MSRV 1.85，与本机 `rustc 1.100.0` 完全兼容，零 C 运行时依赖 `[已核对源码/本机实测]` | `ffmpeg-next 9.1.0` + `ffmpeg-sys-next 9.1.1`（2026-11-11）直接匹配本机 `n9.1` `[已核对源码/本机实测]` |
| 许可证 | `symphonia` 为 MPL-2.0（对 MIT/Apache/闭源主程序静态链接友好） `[已核对源码/本机实测]` | `ffmpeg-next` 为 WTFPL；系统 `ffmpeg` 启用 `--enable-gpl --enable-version3` `[已核对源码/本机实测]` |

### 1.2 解密内存流（Decrypted Memory Stream）对接评估
Apple Music 分段流经下载与 DRM 解密后位于内存中，两种解码引擎的内存流接入机制如下：

1. **`symphonia::core::io::MediaSource`**：
   - 为自定义解密内存流实现 `std::io::Read + std::io::Seek + Send + Sync` 与 `MediaSource`（实现 `is_seekable() -> true` 与 `byte_len()`），再包装为 `MediaSourceStream` 送入 `isomp4` `[已核对源码/本机实测]`。
   - 优势在于全安全 Rust、Seek 可直接映射至加密分片偏移表、无 C 侧缓冲区二次拷贝；劣势是仍无法覆盖 E-AC-3 5.1 Core 与 HE-AAC，最终不得不引入第二套解复用/解码管线。
2. **FFmpeg 自定义 `AVIOContext`（`ffmpeg-next 9.1.0`）**：
   - 核对 `zmwangx/rust-ffmpeg v9.1.0`（`src/format/context/stream_io.rs` 与 `src/format/mod.rs`），`StreamIo::from_read_seek` 与 `input_from_stream_with_interrupt` 已完整提供安全的 `AVIOContext` 封装 `[已核对源码/本机实测]`。
   - `StreamIo` 内部通过 `Opaque<T>` 持有 32 KiB 窗口与 `scratch: Vec<u8>` 中转缓冲（避免 FFmpeg 未初始化缓冲区污染 Rust slice），并将 `AVIOInterruptCB` 镜像至读写回调，支持实时取消阻塞探测与 Seek（返回 `Error::Exit`） `[已核对源码/本机实测]`。
   - **关键约束**：`StreamIo` 源码注释明确要求底层 `Read + Seek + Send` 必须为**阻塞 I/O**；返回 `WouldBlock`/`TimedOut` 会令 `AVIOContext` 状态永久中毒（仅内部重试 `Interrupted`）。因此 Tokio 异步网络/解密协程必须通过带背压的同步环形缓冲区向解码线程供流 `[已核对源码/本机实测]`。

### 1.3 Arch 滚动升级 FFmpeg SONAME 成本与选型结论
- **SONAME 维护成本**：`ffmpeg-sys-next` 默认经 `pkg-config` 动态链接 `/usr/lib/libavcodec.so.63`。Arch Linux 每次升级 FFmpeg 主版本（如未来 `.63` → `.64`），未重编的预编译二进制会直接报缺库错误，需通过 AUR `PKGBUILD` 绑定 `ffmpeg` 依赖触发重建（或依赖兼容包如 `.so.58`）；而静态 `build` feature 虽可避开 SONAME 变动，但编译开销大且可能触发 `--enable-gpl` 静态传染 `[已核对源码/本机实测]`。
- **最终选型结论**：**采用统一 `ffmpeg-next 9.1.0` 作为 Hesper 主力常规解码后端**，以单套 `StreamIo` + `libavformat`/`libavcodec` 消除双栈 fMP4 Seek/中断/Gapless 同步割裂，并解决 HE-AAC 与 E-AC-3 5.1 Core；同时将解码器抽象为内部 `AudioDecoder` Trait，保留未来平滑接入纯 Rust `symphonia` 立体声后端的扩展口 `[已核对源码/本机实测]`。

```toml
# 已按本机 Arch 环境（ffmpeg 2:9.1-1 / libpipewire 1.6.12）核验的推荐依赖基线
ffmpeg-next = "9.1.0"                                  # 对齐 libavcodec 63.24.100（rsmpeg 0.18 仅至 ffmpeg8）
pipewire    = { version = "0.10.1", features = ["v0_3_50"] } # 启用 pw_stream_get_time_n()
libspa      = "0.10.1"                                 # IEC958 Pod 需补充 spa_sys
# 可选立体声纯 Rust 后备：symphonia = { version = "0.6.1", features = ["alac", "flac", "aac", "isomp4"] }
```

---

## 2. Rust + PipeWire Hi-Res 无损直出（ALAC Bit-Perfect）

### 2.1 动态采样率直出与切歌状态机
本机实测外置 USB DAC 硬件支持 PCM `44.1 / 48 / 88.2 / 96 / 176.4 / 192 / 352.8 / 384 / 705.6 / 768 kHz`（`S32_LE`/`S16_LE`），板载声卡支持 `44.1–192 kHz` `[已核对源码/本机实测]`。管线需按曲目原生采样率动态协商：

- **同率 Gapless 节点复用**：下一首 `(sample_rate, channels, format)` 与当前 `Streaming` 流完全一致时，禁止销毁或重连 `pw_stream`；解码线程在上一首末尾帧后无缝写入下一首首帧，保证零断音与零 DAC 重锁 `[仅文档/待验证]`。
- **跨率 `DrainingForRateSwitch` 优雅切换**：采样率变化（如 `44.1 → 96/192 kHz`）时，禁止强行截断缓冲或交由系统混率，状态机按以下流程切换 `[仅文档/待验证]`：
  ```text
  Streaming (Rate A)
    ──[切歌 Rate B != A]──▶ DrainingForRateSwitch (停止写入新帧，等待 ring + pw_time.queued/buffered 清零并 flush(drain=true))
    ──[drained 触发]──────▶ Reconfiguring (销毁旧 stream，按 Rate B + node.rate="1/B" 构造 AudioInfoRaw 并 connect)
    ──[state = Streaming]─▶ ClockVerifying (Registry 核对 Driver 真实时钟) ──▶ Streaming (Rate B)
  ```

### 2.2 Streaming 后真实硬件时钟核验（避开异步竞态）
- **避开刚建流读旧率窗口**：调用 `pw_stream_connect()` 后流尚处于 `Connecting`/`Paused`，Graph 尚未完成重算，此时读取的图时钟通常是旧采样率或默认 `48000`。**必须等待 `StreamListener::state_changed` 首次进入 `StreamState::Streaming`（并经历首个 `process` 周期或 `ParamChanged(Format)` 稳定）后**，再读取时钟 `[已核对源码/本机实测]`。
- **Registry / Driver 节点核验与三态区分** `[已核对源码/本机实测]`：
  通过 PipeWire Registry 监听 `settings` metadata（`clock.rate`、`clock.allowed-rates`、`clock.force-rate`）及目标 Sink 驱动节点（`node.driver == true`）属性，区分以下三种真实状态：
  1. **真 Bit-Perfect 锁定**：`pw_time.rate.denom == track_rate` 且 `pw_time.buffered == 0`（无 `libspa-audioconvert` 重采样缓冲）。
  2. **🔴 `allowed-rates` 未配置/受限（本机当前状态）**：`pw-metadata -n settings` 仅允许 `[ 48000 ]`，即便外置 USB DAC 硬件支持 192 kHz，图时钟仍锁定 48 kHz。Hesper 应在设置页提供一键生成 `~/.config/pipewire/pipewire.conf.d/99-hesper-hires.conf` 的建议模板：
     ```ini
     context.properties = {
         default.clock.allowed-rates = [ 44100 48000 88200 96000 176400 192000 ]
     }
     ```
  3. **Sink 硬件锁频或独占占用**：`allowed-rates` 已放行，但目标 Sink `EnumFormat` 不含该率（或被其他不可抢占流锁频），UI 诚实显示实际输出速率（如 `重采样输出 48 kHz`）。

### 2.3 Bit-Perfect 与软件音量互斥策略及进度真源
- **软件音量互斥策略**：PipeWire 软件音量（`SPA_PROP_channelVolumes != 1.0`）会执行浮点乘法缩放，破坏 Bit-Perfect 整数位直通。Hesper 应显式二选一互斥 `[仅文档/待验证]`：
  - **Strict Bit-Perfect 模式**：强制锁定软件音量为 `100%`（0 dB），禁用应用内软件 EQ 与增益，音量控制仅透传至 ALSA 硬件 Mixer（如支持）或提示使用功放旋钮；
  - **自由调音模式**：允许用户调节软件音量；当音量 `< 100%` 或检测到外部软件 DSP 介入时，UI 立即将音频徽章由「Bit-Perfect」降级为「Lossless（软件音量缩放）」。
- **RT-safe 音画/逐字歌词同步进度真源** `[已核对源码/本机实测]`：
  - 核对 `pipewire 0.10.1` 源码（`pipewire/src/stream/mod.rs` 第 377–403 行）：启用 `v0_3_50` feature 后，`Stream::time()` 底层调用 `pw_stream_get_time_n()`，RT-safe 返回含 `now`、`rate`、`ticks`、`delay`、`queued` 及 `v0_3_50` 新增字段 `buffered`、`queued_buffers`、`avail_buffers` 的 `Time` 结构。
  - 插值当前纳秒时间需调用 `pw_sys::pw_stream_get_nsec(stream.as_raw_ptr())`（🔴 `pipewire 0.10.1` 源码仍标注 `TODO` 未提供安全封装；本机 `libpipewire 1.6.12` >= 1.1.0 已原生提供该符号），并按 `stream.h` 规范计算：
    ```text
    elapsed_ticks = (rate.denom * (pw_stream_get_nsec(stream) - pw_time.now)) / (rate.num * 1_000_000_000)
    ```
  - **防切率/Seek 跳变**：由播放状态机维护原子单调 `generation: u64`（每次 Seek、切歌、`DrainingForRateSwitch` 重建时递增）与 `logical_base_pts_ns`；音频回调发布的进度快照绑定 `(generation, logical_base_pts_ns, played_frames, sample_rate)`，UI/歌词消费端丢弃旧 `generation` 快照并结合 `ticks` 增量检测 xrun，彻底消除切率或 Seek 时的进度回跳 `[仅文档/待验证]`。

### 2.4 ALAC 与 Dolby Atmos 严格分流边界

| 媒体流特征 | 路由归属 | 解码/渲染引擎 | 目标输出格式 | 严禁越界行为 |
| --- | --- | --- | --- | --- |
| `alac` / `flac` / `aac`（2ch, 44.1–192 kHz） | **Hi-Res PCM 直出** | `ffmpeg-next 9.1.0` | 原生采样率 `S32LE`/`S16LE` | 严禁进入 `orender` 或强制重采样至 48 kHz `[仅文档/待验证]` |
| `ec-3` + JOC（开启硬件直通且 Sink 支持） | **HDMI Bitstream** | IEC 61937 封装器 | 192 kHz 载波 `iec958` 突发 | 严禁任何重采样或软件音量缩放 `[仅文档/待验证]` |
| `ec-3` + JOC（耳机 / 非直通扬声器） | **Atmos 空间渲染** | `orender` 子进程 + `harletty-dolby-bridge` | 48 kHz `F32LE` 双耳/VBAP | 严禁走多采样率 Hi-Res 切率路径 `[仅文档/待验证]` |
| `ec-3`（`orender` 缺失或崩溃回退） | **5.1 Core 降级** | `ffmpeg-next` (`eac3`) | 48 kHz PCM（5.1 或混缩 2ch） | 需向 UI 显式上报降级状态 `[仅文档/待验证]` |

---

## 3. E-AC-3 JOC 杜比全景声链路与 HDMI 直通

### 3.1 `mgth/Omniphony` 与 `harletty-bridge` 源码核验
- **无内置解码器与插件扫描路径**：核对 `mgth/Omniphony v0.7.0`（`BRIDGE_API.md`），`orender` 不包含任何专利解码器，运行时按以下优先级通过 `abi_stable 0.11` `dlopen` 加载外部插件 `[已核对源码/本机实测]`：
  1. 命令行 `--bridge-path` 或 `~/.config/omniphony/config.yaml` 中的 `render.bridge_paths`；
  2. 环境变量 `$ORENDER_BRIDGE_FILE`；
  3. 自动扫描首个存在有效 `*_bridge.so` 的目录：可执行文件目录 → `$ORENDER_BRIDGE_DIR` → `~/.local/share/omniphony/lib` → `/usr/lib/orender`（不跨目录合并）。
- **`harletty-bridge v0.9.0` 拆分与 `bridge_api` 严格版本匹配** `[已核对源码/本机实测]`：
  - 自 `v0.9.0` 起不再打包单一 `.so`，而在 `/usr/lib/orender/` 安装按编码家族拆分的三个动态库：`libharletty_dolby_bridge.so`（E-AC-3 JOC / TrueHD）、`libharletty_dts_bridge.so`、`libharletty_iamf_bridge.so`。
  - `Omniphony` 强制要求宿主与插件的 **`bridge_api` 次版本号完全相同**（通过 `abi-baseline.txt` 校验）：`orender 0.7.0` 与 `harletty-bridge 0.9.0` 均基于 `bridge_api 0.6.0` 构建，可精确匹配（旧版 `0.4.x` 会被拒载）。
- **🔴 本机状态**：本机当前未安装 `orender` 与 `/usr/lib/orender`；AUR 已有精确配对的 `orender 0.7.0-1` 与 `harletty-bridge 0.9.0-2` `[已核对源码/本机实测]`。

### 3.2 48 kHz F32LE 输出与「独立子进程 + IPC 隔离」论证
- **为什么禁止进程内链接 `liborender.so`** `[已核对源码/本机实测]`：
  1. **GPL-3.0 许可证传染隔离**：`orender` 为 `GPL-3.0-only`（工作区 `GPL-3.0-or-later`），`harletty-dolby-bridge` 因链接 `Omniphony` 的 `bridge_api`/`spdif` 同样构成 `GPL-3.0-or-later` 组合产物。进程内链接会直接传染 Hesper 主程序；独立子进程 + IPC 属于系统聚合边界，可保持主程序许可证独立。
  2. **防插件崩溃拖垮宿主**：`BRIDGE_API.md` 明确指出任何跨越 `abi_stable` / `extern "C"` 边界的 Rust panic 会直接调用 `exit(1)` / `abort()` 杀死宿主进程。隔离为子进程后，异常仅体现为管道 EOF，主程序可无缝降级而不丢失队列与 UI。
- **IPC 架构设计**：
  - 核对 `Omniphony` `file_sink.rs` 与 `src/main.rs`，`orender` CLI 原生支持从标准输入读取流，并通过 `FileAudioWriter`（`RawF32` 无头小端 `f32` 或流式 `CAF`）输出 **48 kHz F32LE** 双耳 HRTF（2ch）或 VBAP 多声道 PCM，支持 OSC 实时调参 `[已核对源码/本机实测]`。
  - Hesper 主进程以受控子进程拉起 `orender`：通过异步管道/Unix Domain Socket 喂入 E-AC-3 JOC 帧，从 stdout/共享内存读取 **48 kHz F32LE** 帧并注入 Hesper 自有 PipeWire 流，从而统一复用第 2 节的时钟、音量与进度引擎，避免双进程抢占同一 Sink `[仅文档/待验证]`：
    ```text
    [Hesper 主进程: Tokio 解密] ──(Pipe/UDS: E-AC-3 JOC 帧)──▶ [独立子进程: orender + harletty_dolby_bridge]
                                                                       │ (48 kHz F32LE RawF32 / CAF)
    [Hesper PipeWire 输出引擎] ◀──(Pipe/memfd: 48 kHz F32LE)───────────┘
    ```
    （注：OSC 控制通道独立绑定回环端口，子进程异常退出时关闭管道并立即触发状态机降级。）

### 3.3 HDMI 硬件直通（IEC 61937）与显式回退状态机
- **HDMI IEC 61937 完整链路关键点（待接驳真实 AVR 验证）**：
  1. **双时钟基准与突发封装**：E-AC-3 JOC 经 IEC 61937 封装为 Burst（Payload Type 21 = E-AC-3）；内容时基为 **48 kHz**，而 E-AC-3 over HDMI 的高带宽 IEC 60958 载波流率为 **4 × 48 kHz = 192 kHz**（2ch 16-bit 封装帧语义） `[仅文档/待验证]`。
  2. **PipeWire 格式声明**：本机 `/usr/include/spa-0.2/spa/param/audio/iec958.h` 已定义 `SPA_AUDIO_IEC958_CODEC_EAC3`，但 🔴 `libspa 0.10.1` 未封装 `AudioInfoIec958`（仅含 `raw.rs`），需调用 `spa_sys::spa_audio_info_iec958` 与 `spa_pod_builder` 手动构建 `MediaSubtype::Iec958` Pod `[已核对源码/本机实测]`。
  3. **禁重采样/禁数字音量与 Pause Bursts**：直通流必须禁用重采样并将数字音量锁定 `100%`（防止破坏 `0xF872/0x4E1F` 同步字）；在暂停、Seek 或短暂欠载期间持续发送 **IEC 61937 Pause Bursts**（Type 3），维持功放锁相不掉线，避免恢复播放后前 0.5–1 秒吞音 `[仅文档/待验证]`。
  4. **按设备/模式记忆毫秒级延迟偏移**：在 `pw_time.delay` 基础上持久化 `(sink_node_name, mode) -> av_offset_ms`，分别记忆 `pcm_bitperfect`、`atmos_binaural` 与 `hdmi_passthrough` 的毫秒补偿（覆盖 AVR 解码固有延迟） `[仅文档/待验证]`。
- **显式回退状态机**：
  ```text
  DetectingCapabilities (校验用户直通开关 + 目标 Sink EnumFormat 是否支持 iec958；🔴 本机当前 HDA NVidia 未连接)
    ├──[满足且用户启用]──▶ PassthroughIec61937 (HDMI 192k 载波直通，锁 100% 音量 + Pause Bursts)
    │                        └──[设备拔出 / 协商失败 / 不支持 EAC3]──┐
    └──[不满足或直通关闭]────────────────────────────────────────────┴──▶ AtmosSubprocessOrender
                                                                            (orender + harletty-dolby-bridge, 48k F32LE)
                                                                              └──[二进制/插件缺失或子进程崩溃超限]──▶ CoreEac3PcmFallback
                                                                                                                        (ffmpeg-next E-AC-3 5.1 Core PCM + UI 降级提示)
  ```

---

## 4. 后续实现阶段验证清单（针对 `[仅文档/待验证]` 项）

1. **PipeWire 动态切率实测**：在本机配置 `default.clock.allowed-rates` 后，以外置 USB DAC 实测 44.1 → 96 → 192 kHz 切换，通过 `pw-top` 与 `Stream::time()` 验证 `DrainingForRateSwitch` 无爆音且 `pw_time.rate.denom` 与 `buffered == 0` 对齐。
2. **`pw_stream_get_nsec` 与防跳变验证**：验证 `pipewire 0.10.1` (`v0_3_50`) + `pw_sys::pw_stream_get_nsec` 在连续 Seek、切率与 xrun 下的单调 `generation` 快照平滑度。
3. **`orender` 子进程 IPC 压测**：在测试环境安装 AUR `orender 0.7.0-1` + `harletty-bridge 0.9.0-2` 后，验证标准输入 E-AC-3 JOC → `RawF32` 48 kHz F32LE 吞吐延迟及 `kill -9`/panic 下的自动降级与回收。
4. **HDMI IEC 61937 联调**：在接入支持 Dolby Atmos 的 HDMI AVR 后，实测 `spa_sys::spa_audio_info_iec958` Pod 协商、192 kHz 载波锁相、Pause Bursts 保活及 `av_offset_ms` 音画同步。
