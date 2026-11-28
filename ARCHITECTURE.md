# Hesper 技术架构决策总纲（Verifier 交叉核验版）

> **审查范围**：逐一审阅 [env-audit.md](docs/research/env-audit.md)、[api-drm.md](docs/research/api-drm.md)、[audio-atmos.md](docs/research/audio-atmos.md)、[ui-lyrics.md](docs/research/ui-lyrics.md)，并结合本机 C 头文件、`pacman -Qi` 与 crates.io API 依赖图二次核验。本文件仅作架构定型参考，不含任何业务代码。

---

## 1. 本机实测基线与 Verifier 交叉核验总览

### 1.1 本机环境真值表（严格对齐实测）

| 域 | 本机实测真值 | 与预设差异（🔴 标红）及架构影响 |
| :--- | :--- | :--- |
| **Rust / C 工具链** | `rustc 1.100.0` / `cargo 1.100.0`（Arch 包 `rust 1:1.100.0-1`）；`clang 23.1.5`（`libclang.so.23.1`） | 🔴 **无 `rustup`**：无法用 `rust-toolchain.toml` 锁版本，但 `1.100.0` 覆盖全部候选 crate MSRV（最高 `1.97.0`） |
| **UI 与资源编译** | `gtk4 4.24.2`（`LGPL-2.1-or-later`）、`libadwaita-1 1.10.0`（`LGPL-2.1-or-later`）、`glib-compile-resources 2.90.2`（`glib-2.0 2.90.2`） | 🔴 **未安装 `blueprint-compiler`**：不可强绑 `.blp` 编译链；原生 `.ui` XML + `glib-build-tools 0.22.8`（`gio ^0.22.0`）就绪 |
| **Wayland 与显示** | `Hyprland 0.57.2`（`aquamarine 0.16.0`）；`decoration:blur:enabled=true, size=10, passes=3`；`eDP-1` `2560x1600@240.00Hz`（`scale=1.6`, `hdr=yes`, `vrrCapable=yes`, `vrr=false`）；`hypridle` 在线 | 🔴 **`Hyprland 0.57.2` 高于预设 `0.56+`**，与 `gtk4 4.24.2` 均已编译 `ext_background_effect_manager_v1`；🔴 **`vrr=false` 下固定 240Hz 仅 4.167 ms/帧预算**，内部实时模糊极易超时掉帧 |
| **PipeWire 与声卡** | `pipewire 1.6.12`、`wireplumber 0.5.19`；默认外部 USB DAC（PCM `44.1k–768kHz` + DSD）；板载音频芯片（`44.1k–192kHz`）；`HDA NVidia` HDMI/DP | 🔴 **`clock.allowed-rates = [ 48000 ]` 默认锁频**（`~/.config/pipewire` 不存在）；🔴 **HDMI/DP 全部 `available: no`**（`Profile: off`），本机当前无 HDMI 直通测试外设 |
| **FFmpeg 系统库** | `ffmpeg 2:9.1-1`（`n9.1`, `libavcodec 63.24.100`, `libavformat 63.16.100`, `libavutil 61.19.100`, `libswresample 7.6.100`） | 🔴 **版本高于 7/8 预期且为 `GPL-3.0-only`**：`rsmpeg 0.18.0` 不兼容；进程内链接系统 FFmpeg 具有 GPL-3.0 传染风险 |
| **Atmos 与密钥环** | `org.freedesktop.secrets` 在线（`gnome-keyring-daemon`）；AUR 提供 `orender 0.7.0-1` 与 `harletty-bridge 0.9.0-2`（均对齐 `bridge_api 0.6.0`） | 🔴 **本机未装 `orender` 与 `/usr/lib/orender`**：Atmos 引擎须作为可选外置子进程，缺失时自动降级 E-AC-3 5.1 Core / 立体声 |

### 1.2 Verifier 二次核验关键修正与冲突裁决

1. **跨报告冲突裁决（`env-audit.md` vs `audio-atmos.md`：常规解码器与 GPL 边界）**：
   - `audio-atmos.md` 主推进程内链接 `ffmpeg-next 9.1.0`；但本轮 `LC_ALL=C pacman -Qi ffmpeg` 实测 Arch 系统 `ffmpeg 2:9.1-1` 许可证为 **`GPL-3.0-only`**（与 `--enable-gpl --enable-version3` 编译参数一致）。若 Hesper 目标为 MIT/Apache-2.0 宽松许可，进程内链接系统 FFmpeg 与链接 `liborender.so` 具有**同等 GPL-3.0 传染风险**；而 `symphonia 0.6.1`（MPL-2.0）又在源码中拒收 HE-AAC/SBR 与多声道且缺失 E-AC-3 5.1 Core。
   - **裁决**：架构层引入统一 `AudioDecoder` Trait 与进程边界抽象，将最终许可证定位与解码器组合列为**用户首要拍板项 D1**。
2. **遗漏项补全（`glib-build-tools` 与依赖图对齐）**：
   - 原 4 份报告未核查 `glib-build-tools`。本轮实测确认 `/usr/bin/glib-compile-resources 2.90.2` 可用，且 crates.io 最新 **`glib-build-tools 0.22.8`**（`MIT`, MSRV `1.92`, 依赖 `gio ^0.22.0`）与 `gtk4 0.11.5`、`libadwaita 0.9.2`（均依赖 `glib/gio ^0.22`）完全匹配。
3. **不稳定/高风险 Crate 修正**：
   - `ui-lyrics.md` 引用的 `material-color-utilities` 在 crates.io 无稳定版（仅 `1.0.0-dev.18`），**修正为稳定版 `material-colors 0.5.0`**（`MIT OR Apache-2.0`, MSRV `1.97.0`）。
   - `widevine 0.1.0` 在 crates.io 为 **`GPL-3.0`** 且停更于 `2024-11-25`，不可直接纳入宽松协议核心依赖。
4. **已废弃 API 二次核对**：
   - `/usr/include/gtk-4.0/gsk/gskglshader.h:43` 实测确认 `GskGLShader` 已标 `GDK_DEPRECATED_TYPE_IN_4_16_FOR(GtkGLArea)`，**严禁使用**。
   - `/usr/include/pipewire-0.3/pipewire/stream.h:599-610` 确认 `pw_stream_get_time_n`（对应 `pipewire 0.10.1` `v0_3_50` feature）与 `pw_stream_get_nsec` 均标注 RT-safe；`pw_stream_get_time` 与 `glib::MainContext::channel` 已废弃，分别替换为 `Stream::time()` 与 `async-channel 2.5.0`。

---

## 2. 剔除与修正清单

| # | 被剔除 / 修正方案 | 剔除依据（实测 / 源码 / 许可证） | 替代归宿 |
| :-: | :--- | :--- | :--- |
| 1 | `rsmpeg 0.18.0+ffmpeg.8.0` / `rusty_ffmpeg 0.17.0` | 仅支持至 `ffmpeg8`，与本机 `ffmpeg 2:9.1-1`（`libavcodec 63`）ABI 不兼容 | 锁定 `ffmpeg-next 9.1.0`（或纯 Rust `symphonia 0.6.1`） |
| 2 | 纯 `symphonia 0.6.1` 作为唯一全格式解码器 | 源码明确拒收 `asc.sbr_present`（HE-AAC）、`channels > 2` 及无 E-AC-3 解码器 | `AudioDecoder` Trait 配合 FFmpeg 后端处理 HE-AAC / E-AC-3 |
| 3 | `Adam v1.5.0` 进程内 `libhybris` + 22 个 `.so` 模式 | 全局 `g_fp_call_mutex` 串行每帧解密、C 层崩溃牵连主进程、依赖三方托管 `.so` | `Wrapper v2 1.0.1` 外部容器 + `Temari 0.3.1` 客户端并行解密 |
| 4 | “无 FairPlay 时可直连免 DRM 明文 AAC 256 kbps” | 源码实证 `webPlayback` `28:ctrp256` 需 Widevine L3，`enhancedHls` 固定键仅解第 0 片 | 无任何 CDM 时仅播 `previews`；兜底 AAC 256 须经 Widevine L3 |
| 5 | 直接引入 crates.io `widevine 0.1.0` 或内置公共 `.wvd` | `widevine 0.1.0` 为 `GPL-3.0` 且停更；公共 `.wvd` 存在吊销与合规风险 | 交由拍板项 D2（放弃内置或由用户自备 `.wvd` + 自研非 GPL 层） |
| 6 | 进程内动态链接 `liborender.so` / `harletty-dolby-bridge` | `GPL-3.0` 强传染 + `abi_stable` 跨 FFI panic 直接触发 `exit(1)`/`abort()` | 独立 `orender 0.7.0` 子进程 + Pipe/UDS IPC 隔离 |
| 7 | `GskGLShader` 及全分辨率 240Hz `GtkGLArea` 流体着色器 | `GskGLShader` 自 GTK 4.16 废弃；全屏多 octave GLSL 易击穿 4.167ms 且阻碍 direct scanout | 64×64/128×128 离屏 `GdkMemoryTexture` + `GskTextureScaleNode` |
| 8 | 窗口内部悬浮播放栏实时 `backdrop-filter` 模糊 | 覆盖滚动列表每帧打断 Vulkan 合批与拷贝背景，4.167ms/240Hz 下必成掉帧热点 | 默认 M3 Tonal 高不透明度表面 + 1px 描边 + `GskShadowNode` |
| 9 | 强绑 `blueprint-compiler` 与 `material-color-utilities` | 本机未装 `blueprint-compiler`；`material-color-utilities` 仅 `1.0.0-dev.18` | 原生 `.ui` XML + `glib-build-tools 0.22.8`；换用 `material-colors 0.5.0` |
| 10 | Electron/WebView 壳层及复用 `harv`/`Cider 1` 源码 | 违反纯原生硬性红线；`harv`（`GPL-3.0-or-later`）与 `Cider 1`（`AGPL-3.0`）强传染 | 纯原生 `gtk4 + libadwaita`，仅借鉴设计语义 |

---

## 3. 总体架构蓝图与模块边界

```mermaid
flowchart TB
  subgraph UI["UI 域: GLib MainContext (GTK4 4.24.2 + libadwaita 1.10.0)"]
    U1["M3 界面与封面取色 (material-colors)"]
    U2["三类模糊: 窗口外 ext-background-effect-v1 / 景深 push_blur / 内部 Tonal"]
    U3["TTML 逐字歌词 (roxmltree) + 64x64/128x128 流体纹理 + GdkFrameClock 240Hz 外推"]
  end

  subgraph ASYNC["异步控制与媒体域: Tokio 1.54.1"]
    A1["hesper-auth: JS提取dev-token + Cookie导入 + oo7(Secret Service)"]
    A2["hesper-drm-wrapper: P0/P1/P2队列 -> 127.0.0.1 HTTP (/playback, /context)"]
    A3["hesper-drm-decrypt: temari 0.3.1 并行CBCS + fMP4修正 + Range Seek/Prefetch"]
    A4["AudioDecoder 抽象 + Atmos 回退状态机 (Passthrough -> Subprocess -> 5.1 Core)"]
  end

  subgraph RT["实时音频域: PipeWire 1.6.12 (pipewire 0.10.1 v0_3_50)"]
    R1["rtrb 无锁 SPSC 消费 + 同率Gapless / DrainingForRateSwitch 跨率重建"]
    R2["Streaming 后 Registry 核对 Driver 时钟 + pw_stream_get_time_n 原子快照"]
  end

  subgraph EXT["进程外强隔离边界"]
    E1["Docker: Wrapper v2 1.0.1 (Unlicense+私有APK, 仅127.0.0.1, 持久化设备ID)"]
    E2["可选子进程: orender 0.7.0 + harletty_dolby_bridge 0.9.0 (GPL-3.0, 48k F32LE)"]
  end

  U1 <-->|"async-channel / mpsc::try_send"| A1
  U3 <-->|"AtomicClockSnapshot (SeqLock/Atomic, 零锁读取)"| R2
  A2 <-->|"127.0.0.1 HTTP (无TLS/单worker锁)"| E1
  A2 --> A3 --> A4
  A4 -->|"rtrb SPSC (ALAC 44.1-192k / 5.1 Core / IEC61937)"| R1
  A4 <-->|"Pipe/UDS: E-AC-3 JOC <-> 48k F32LE RawF32"| E2
```

### 关键运行时契约与分流边界
1. **三要素认证与 401/403 恢复**：无 WebView 默认路径（`music.apple.com` 前端 JS 提取 `developer-token` + `HESPER_DEV_TOKEN` 覆盖；外部浏览器 Netscape Cookie / 手动导入 `media-user-token` 经 `oo7 0.7.3` 存 `gnome-keyring-daemon`）。遇 `401/403` 先强刷一次 `developer-token` 并重放幂等请求，再失败则冻结 Prefetch、零化失效 Token 并触发非阻塞重登录。
2. **Fragment Seeking 与单锁隔离**：CMAF 解密按 `tfhd.sample_description_index` 切钥（`1` 为预取固定键，`2` 为 Temari 上下文），非 pattern CBCS 拼接同 sample 加密区间后送 `temari` 并行解密，跳过整段时遍历累加 `moof` 下全部 `trun` 时长；`Wrapper v2` 单 worker 锁严格按 `P0（首播/Seek）> P1（<15s 预开）> P2（后台预取）` 调度，遇 `playback_lease_unavailable` 或密文校验异常自动 `POST /session/restore` 重开当前分片。
3. **音频严格分流与 PipeWire 时钟真源**：
   - **ALAC/FLAC/AAC**：走原生采样率 Hi-Res PCM 直出，同率复用 `pw_stream` 实现 Gapless，跨率经 `DrainingForRateSwitch` 排空重建；流进入 `Streaming` 后才经 Registry/Driver 核验真实采样率（区分 `allowed-rates` 未配与 Sink 锁频），结合 `pw_stream_get_time_n()`、`pw_sys::pw_stream_get_nsec()` 与单调 `generation` 发布同步真源。
   - **E-AC-3 JOC（Atmos）**：仅在启用 HDMI 直通且 Sink `EnumFormat` 支持 `SPA_AUDIO_IEC958_CODEC_EAC3` 时走 **IEC 61937（48 kHz 时基 / 192 kHz 载波 + Pause Bursts + 按设备/模式记忆 `av_offset_ms`）**；否则默认拉起 `orender` 子进程输出 48 kHz F32LE 回灌自有 PipeWire 流，并在 `orender` 缺失/崩溃时自动降级至 E-AC-3 5.1 Core PCM。
4. **三类模糊与高刷防御**：窗口级 `ext-background-effect-v1` 必须显式声明 CSS `backdrop-filter` 防清空模糊且尊重 Hyprland 自身参数；歌词景深 `GtkSnapshot::push_blur` 限制小半径（`4–10`）与局部裁剪，快滑降为透明度渐变；内部悬浮栏默认采用 M3 Tonal 表面确保 240Hz 零掉帧。

---

## 4. 经核验的推荐技术栈与依赖基线

| 职责域 | 推荐 Crate / 组件（已核验准确版本） | 必需 Feature / 规格 | 许可证 | MSRV / 约束说明 |
| :--- | :--- | :--- | :--- | :--- |
| **UI 骨架** | `gtk4 = "0.11.5"`、`libadwaita = "0.9.2"` | `v4_16`~`v4_24`、`v1_6`~`v1_10`（见 D4） | `MIT` | MSRV `1.92`；对齐本机 `gtk4 4.24.2` / `libadwaita 1.10.0` |
| **资源编译** | `glib = "0.22.11"`、`glib-build-tools = "0.22.8"` | 依赖本机 `glib-compile-resources 2.90.2` | `MIT` | MSRV `1.92`；替代 `blueprint-compiler` 强依赖 |
| **动态取色** | `material-colors = "0.5.0"` | `quantize`, `std` | `MIT OR Apache-2.0` | MSRV `1.97.0`（本机 `1.100.0` 满足）；替代未稳定 crate |
| **TTML 解析** | `roxmltree = "0.21.2"`（辅助 `quick-xml = "0.42.0"`） | `default` | `MIT OR Apache-2.0` | MSRV `1.60`；零拷贝解析 Apple Music TTML 与侧车翻译 |
| **异步与网络** | `tokio = "1.54.1"`、`reqwest = "0.13.5"` | `rt-multi-thread`, `process`, `sync` | `MIT` / `Apache-2.0` | MSRV `1.85`；承载 API、流控与子进程监督 |
| **跨线程桥接** | `async-channel = "2.5.0"`、`rtrb = "0.4.1"` | `default` | `MIT OR Apache-2.0` | 取代已废弃 `MainContext::channel`；RT 零分配 SPSC |
| **密钥环存储** | `oo7 = "0.7.3"` | `tokio`, `native_crypto` | `MIT` | MSRV `1.95`；直连本机在线 `org.freedesktop.secrets` |
| **FairPlay 解密** | `temari = "0.3.1"` + 外部 `Wrapper v2 1.0.1` | 客户端并发 CBCS 解密 | `MIT` + `Unlicense` | MSRV `1.70`；Wrapper 仅绑定 `127.0.0.1` |
| **PipeWire 输出** | `pipewire = "0.10.1"`、`libspa = "0.10.1"` | `v0_3_50` + 窄 `*-sys 0.10.1` | `MIT` | MSRV `1.80`；`pw_stream_get_nsec` 与 `AudioInfoIec958` 需 `*-sys` |
| **常规解码器** | `symphonia = "0.6.1"` 和/或 `ffmpeg-next = "9.1.0"` | 见拍板项 D1 | `MPL-2.0` / `WTFPL`+`GPL-3.0` | `ffmpeg-next 9.1.0` 唯一匹配本机 `libavcodec 63`（见 D1） |
| **Atmos 渲染** | 外部 `orender 0.7.0` + `harletty-bridge 0.9.0` | `bridge_api 0.6.0`（独立子进程） | `GPL-3.0` 家族 | AUR 可用，本机未安装；按可选组件降级隔离 |

---

## 5. 核心风险登记册与缓解/替代方案

1. **🔴 解码器 GPL-3.0 传染与 Arch FFmpeg SONAME 滚动风险**：系统 `ffmpeg 2:9.1-1` 为 `GPL-3.0-only` 且随 Arch 滚动升级 `.so` 主版本号；**缓解**：抽象 `AudioDecoder` Trait，或采用 `symphonia` 主解码 + 进程外/可分离 FFmpeg（具体见 D1）。
2. **🔴 PipeWire 默认 `clock.allowed-rates = [ 48000 ]` 静默重采样**：未经用户配置前所有 44.1/96/192 kHz Hi-Res 都会被重采样；**缓解**：启动检测 `pw-metadata` 并提供一键写入 `~/.config/pipewire/pipewire.conf.d/99-hesper-hires.conf` 向导。
3. **🔴 `Wrapper v2 1.0.1` 耦合、安全面与 ARM64 风险**：强绑定 AM `3.6.0-beta (build 1109)`、无鉴权/TLS、单锁并发返 `503`，且 ARM64 未端到端验证；**缓解**：强制校验 `/info` 与回环地址、`P0/P1/P2` 调度、持久化 `wrapper_data` 卷并在 UI 明确取消挂起 2FA。
4. **🔴 AAC 256 kbps 兜底对 Widevine L3 的依赖与 `.wvd` 合规风险**：无 FairPlay 时完整 AAC 256 并非明文；**缓解**：严禁内嵌 GPL `widevine` crate 或不明来源 `.wvd`（见 D2）。
5. **🔴 240Hz（4.167ms/帧，`vrr=false`）帧预算击穿与模糊误用**：`ext-background-effect-v1` 未声明即清空模糊，内部模糊和大半径 `push_blur` 易掉帧；**缓解**：三类模糊严格分层 + 帧耗时 > 3.5ms 自动降级。
6. **🔴 Atmos / HDMI 硬件本机缺席与 `bridge_api` 严格锁版本**：本机无 `orender` 且 HDMI 全 `available: no`；**缓解**：`orender` 子进程超时/崩溃显式回退 E-AC-3 5.1 Core，直通联调延至外设就绪。
7. **🔴 `pipewire-rs 0.10.1` 两处绑定缺口**：需窄范围封装 `pw_sys::pw_stream_get_nsec` 与 `spa_sys::spa_audio_info_iec958`，集中审计 `unsafe` 边界。
8. **🔴 无 `rustup` 与 Apple JS `developer-token` 提取漂移**：以系统最新 `rustc` 为准并保留 `HESPER_DEV_TOKEN` 环境变量/配置逃生口。

---

## 6. 建议分阶段路线（仅架构节奏参考）

- **M1（核心播放闭环）**：`hesper-auth` + `Wrapper v2 + Temari` + `AudioDecoder` + PipeWire 动态采样率直出 + 基础曲库/队列。
- **M2a（原生逐字歌词基线）**：GTK4 + libadwaita M3 动态取色 + `roxmltree` 全特性 TTML + 240Hz `GdkFrameClock` 稳帧歌词页。
- **M2b（GPU 流体与视觉打磨）**：64×64/128×128 离屏流体纹理 + `GskTextureScaleNode` + 帧耗时自适应降级 + `ext-background-effect-v1` 实测调优。
- **M3（空间音频与硬件直通）**：独立 `orender` 子进程 IPC（48k F32LE）与接驳 AVR 后的 HDMI IEC 61937 直通联调。

---

## 7. 必须由我拍板的关键决策项清单（D1–D7）

| 编号 | 决策事项 | 可选方案对比 | 架构影响 | 架构师推荐 |
| :-: | :--- | :--- | :--- | :--- |
| **D1** | **项目许可证与常规解码器** | **A.** 仓库直接采用 `GPL-3.0-or-later`，进程内统一用 `ffmpeg-next 9.1.0`；<br>**B.** 仓库保持 `MIT/Apache-2.0`，立体声主用 `symphonia 0.6.1`，HE-AAC/E-AC-3 走独立隔离解码子进程（或 LGPL FFmpeg 编译构建） | 直接决定 Hesper 开源许可证、是否需维护双解码管道及子进程边界 | **若可接受 GPL-3.0 选 A**（研发阻力最低）；**若坚持 MIT/Apache 选 B**（双端抽象工作量略增） |
| **D2** | **无 FairPlay 时 AAC 256 兜底去留** | **A.** 不引入 Widevine L3，无 Wrapper 时仅支持 `previews` 试听并引导配置；<br>**B.** 支持用户自备 `.wvd`（非 GPL 自研 L3 协议层），解锁 `28:ctrp256` AAC 256 | 决定是否需要实现 Widevine 协议交互与 `AES-CTR` 管线，及合规边界 | **推荐 A**（专注无损/Atmos 主路径，彻底规避 `.wvd` 合规与维护负担） |
| **D3** | **`Wrapper v2` 容器托管方式** | **A.** 外部运行模式：用户自行 `docker compose up`，Hesper 仅连接 `127.0.0.1` 并做 `/info` 校验；<br>**B.** Hesper 内置调用 `docker compose` 生命周期管理 | 影响权限范围、沙盒（Flatpak）兼容性与异常恢复复杂度 | **推荐 A**（兼容所有容器运行时与未来隔离环境，边界清晰） |
| **D4** | **GTK4 / libadwaita 最低版本基线** | **A.** 紧跟本机 `gtk4 v4_24` + `libadwaita v1_10`；<br>**B.** Rust crate feature 下探 `v4_16` + `v1_6`，高版本能力做兼容判断 | 决定非 Arch 滚动发行版（Ubuntu/Fedora/Flatpak）的可编译范围 | **推荐 B**（`v4_16`/`v1_6` 已具备 `AdwBottomSheet` 与 `GskTextureScaleNode`，兼顾跨发行版） |
| **D5** | **Bit-Perfect 与软件音量默认策略** | **A.** 默认允许软件音量（动态切徽章「Bit-Perfect」↔「Lossless」），提供 Strict 锁 100% 开关；<br>**B.** 默认强制 Strict Bit-Perfect 锁死软件音量 | 决定首次上手体验（静音/爆音风险 vs 发烧友直出纯度） | **推荐 A**（安全防爆音，同时为直出用户提供一键严格锁定） |
| **D6** | **UI 模板格式与构建链** | **A.** 纯 Rust 组件 + 原生 `.ui` XML（`glib-build-tools 0.22.8`，零额外工具）；<br>**B.** 补装系统 `blueprint-compiler` 并启用 `gtk4/blueprint` | 影响本机开箱即编译能力与 UI 代码可读性 | **推荐 A**（零外部构建器缺口；若偏好 `.blp` 语法则需先 `pacman -S blueprint-compiler`） |
| **D7** | **Atmos / HDMI 直通排期** | **A.** 排入 **M3**：M1/M2 专注无损直出与原生歌词，Atmos 子进程与直通后续解耦接入；<br>**B.** **M1 同步联调**：立即从 AUR 安装 `orender` + `harletty-bridge` 并行验证 | 决定早期环境准备成本与 M1 交付周期（当前本机缺 `orender` 与 HDMI 外设） | **推荐 A**（不在本机缺少真实 AVR 外设时阻塞核心播放器落地） |
