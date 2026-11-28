# Hesper 环境与上游仓库探针审计报告

> **审计范围**：本阶段仅做只读环境探针、包元数据、Crates.io API 与上游仓库公开清单/源码核对，未修改或新增任何业务代码。
> **证据等级标注规范**：
> - `[已核对源码/本机实测]`：通过本机命令实测、ELF 二进制符号检查、AUR RPC、Crates.io API 或上游源码清单直接确认。
> - `[仅文档/待验证]`：源自项目文档描述，或需在后续运行期/实际连接外设后实机验证的结论。

---

## 1. 核心结论与最大风险（先行）

1. **🔴 FFmpeg 9.1 超前断代风险（最大编译期阻塞）** `[已核对源码/本机实测]`
   - 本机安装 `ffmpeg 2:9.1-1`（`n9.1`, `libavcodec 63.24.100`），**显著高于常见的 FFmpeg 7/8 预期**。
   - 候选 crate `rsmpeg` 截至 `0.18.0+ffmpeg.8.0`（2025-08-24）仅支持至 `ffmpeg8` feature，在本机将因 ABI/符号不匹配而无法直接编译；仅 `ffmpeg-next 9.1.0`（依赖 `ffmpeg-sys-next ^9.1.1`，2026-11-11 发布）已适配 FFmpeg 9.1。
   - **调整建议**：立体声主解码路径优先采用纯 Rust `symphonia 0.6.1`，规避 FFmpeg C ABI 升级耦合。
2. **🔴 PipeWire 默认时钟被锁死为单一 48kHz（最大音频保真度风险）** `[已核对源码/本机实测]`
   - `pw-metadata -n settings` 实测 `clock.rate = 48000` 且 `clock.allowed-rates = [ 48000 ]`，同时 `~/.config/pipewire` 不存在。
   - 尽管本机 外置 USB DAC硬件支持 PCM `44.1k–768kHz`，但未配置多采样率列表前，所有 `44.1 / 88.2 / 96 / 176.4 / 192 kHz` 无损流均会被 PipeWire 强制重采样至 48kHz。
3. **🔴 上游强传染性许可证边界风险（最大合规风险）** `[已核对源码/本机实测]`
   - `mgth/Omniphony`（`GPL-3.0-or-later`）、`harletty/harletty-bridge` 实时插件（源码为 `Apache-2.0`，但因链接 `bridge_api` 而在 `Cargo.toml` 声明为 `GPL-3.0-or-later`）、`iskaa02/harv`（`GPL-3.0-or-later`）、`Cider 1`（`AGPL-3.0`）均为强传染性协议；Arch 系统 `ffmpeg` 亦以 `--enable-gpl --enable-version3` 编译。
   - **调整建议**：若 Hesper 采用宽松协议（MIT/Apache-2.0），严禁进程内链接 `liborender.so` 或复制 `harv`/`Cider 1` 源码，空间音频必须采用进程外 IPC/CLI 隔离。
4. **🔴 空间音频引擎与 HDMI 直通硬件本机就绪度不足** `[已核对源码/本机实测]`
   - 本机未安装 `orender` 与 `harletty-bridge`（`/usr/lib/orender` 不存在），仅 AUR 可获取 `orender 0.7.0-1` 与 `harletty-bridge 0.9.0-2`。
   - `HDA NVidia` 声卡全部 HDMI/DP 端口处于 `available: no`（`Active Profile: off`），当前不具备 HDMI IEC 61937 直通外设实测条件。
5. **🔴 UI 构建工具链差异与 240Hz 帧率预算压力** `[已核对源码/本机实测]`
   - 本机使用 Arch 系统包 `rustc 1.100.0`（无 `rustup`），且 **未安装 `blueprint-compiler`**，若采用 `.blp` 界面文件需补装系统依赖或改用纯 Rust / 原生 `.ui` XML。
   - 本机桌面为 `Hyprland 0.57.2` + `gtk4 4.24.2`，双方二进制均已包含 `ext_background_effect_manager_v1` 模糊协议符号，但在 `2560x1600@240Hz`（单帧预算 **4.17ms**）下，GTK 内部半透明模糊叠加极易超预算掉帧。

---

## 2. 本机只读探针实测明细

### 2.1 Rust 工具链、编译器与桌面基础库

- **Rust 工具链** `[已核对源码/本机实测]`：
  - `/usr/bin/rustc`：`rustc 1.100.0 (0ef1bc386 2026-11-09) (Arch Linux rust 1:1.100.0-1)`。
  - `cargo 1.100.0 (3acc79c0c 2026-11-05)`，由 `pacman` 软件包 `rust 1:1.100.0-1` 拥有。
  - 🔴 **无 `rustup`**：工具链随 Arch 滚动更新，无法通过 `rust-toolchain.toml` 自动切换工具链；但 `1.100.0` 已覆盖所有候选 crate 最高 MSRV（`oo7` 要求的 `1.95`）。
- **C/C++ 与 UI 编译依赖** `[已核对源码/本机实测]`：
  - `clang 23.1.5`（`x86_64-pc-linux-gnu`），`ldconfig` 已存在 `/usr/lib/libclang.so.23.1` 与 `libclang.so`，满足 `bindgen` 编译需求。
  - 🔴 **`blueprint-compiler` 未安装**：`which blueprint-compiler` 与 `pacman -Q blueprint-compiler` 均未命中。
- **pkg-config 核心库版本** `[已核对源码/本机实测]`：
  - `gtk4`: **`4.24.2`**（高于常见 4.14–4.18 基线，默认 Vulkan GSK 渲染器）。
  - `libadwaita-1`: **`1.10.0`**。
  - `libpipewire-0.3`: **`1.6.12`**。
  - `libavcodec`: **`63.24.100`**、`libavformat`: **`63.16.100`**、`libavutil`: **`61.19.100`**、`libswresample`: **`7.6.100`**。
- **FFmpeg 系统包与共享库** `[已核对源码/本机实测]`：
  - `ffmpeg 2:9.1-1`（`ffmpeg version n9.1`，GCC 16 编译，启用 `--enable-gpl --enable-version3 --enable-shared --enable-vulkan` 等）。
  - `ldconfig -p` 存在 `/usr/lib/libavcodec.so.63`（主版本）及 `/usr/lib/libavcodec.so.58`（兼容旧库）。

### 2.2 PipeWire、WirePlumber 与音频设备快照

- **守护进程版本** `[已核对源码/本机实测]`：`pipewire 1.6.12`，`wireplumber 0.5.19`。
- **PipeWire 全局元数据 (`pw-metadata -n settings`)** `[已核对源码/本机实测]`：
  - `clock.rate`: `'48000'`
  - 🔴 **`clock.allowed-rates`**: `'[ 48000 ]'`（仅允许单一 48kHz 时钟）
  - `clock.quantum`: `'1024'`（`min-quantum: '32'`, `max-quantum: '2048'`）
  - `clock.force-rate`: `'0'`，`clock.force-quantum`: `'0'`
  - **配置目录状态**：`~/.config/pipewire` 不存在；`/etc/pipewire/*.conf.d` 均为空目录；`/usr/share/pipewire` 保留上游默认配置。
- **音频 Sink 与直通能力 (`wpctl status` / `pactl` / `pw-dump`)** `[已核对源码/本机实测]`：
  - **默认 USB DAC Sink**：`alsa_output.usb-Generic_USB_DAC-00.analog-stereo`（外置 USB DAC），当前 `s32le 2ch 48000Hz`（Formats: `pcm`）。`pw-dump` 枚举其硬件支持 Raw PCM `44100–768000Hz`（`S32LE`/`S16LE`）及 DSD `352800–3072000Hz`；所属声卡还暴露 `output:iec958-stereo` 与 `output:iec958-ac3-surround-51`（`available: yes`），当前 Profile 为 `output:analog-stereo`。
  - **板载声卡 Sink**：`alsa_output.pci-onboard.analog-stereo`（板载 HDA 声卡），`s32le 2ch 48000Hz`，硬件支持 PCM `44100–192000Hz`。
  - **HDMI/DP 声卡**：`alsa_card.pci-gpu-hdmi`（`HDA HDMI/DP`），包含 `hdmi-stereo` / `hdmi-surround` / `hdmi-surround71` 等 Profile，🔴 **全部 `available: no` 且 `Active Profile: off`**。

### 2.3 Omniphony / harletty-bridge、密钥环与桌面会话

- **Omniphony / harletty-bridge 状态** `[已核对源码/本机实测]`：
  - 🔴 **本机未安装**：`which orender` 无输出，`/usr/lib/orender` 不存在，`pacman -Q orender harletty-bridge` 未找到。
  - **AUR 可用性（AUR RPC v5）**：`orender 0.7.0-1`（`https://github.com/mgth/Omniphony`）、`harletty-bridge 0.9.0-2`（`https://github.com/harletty/harletty-bridge`）、`omniphony-studio 0.7.0-1`、`mpv-omniphony 0.7.0-1`。
  - **上游 `bridge_api` 匹配核对**：`Omniphony 0.7.0` 中 `bridge_api` crate 版本为 **`0.6.0`**（基于 `abi_stable`），`spdif` 为 `0.1.1`；`harletty-bridge 0.9.0` 中 `bridge-common` 与 `bridge-family-dolby` 均显式依赖 `bridge_api = "0.6.0"`，ABI 完全匹配。自 `0.9.0` 起 `harletty-bridge` 拆分为 `/usr/lib/orender/libharletty_{dolby,dts,iamf}_bridge.so`。
- **Secret Service 密钥环** `[已核对源码/本机实测]`：
  - `org.freedesktop.secrets` **在线**，由 `gnome-keyring-daemon`（`--components=pkcs11,secrets`）提供服务。
  - 已安装后端包：`gnome-keyring 1:51.1-1`、`kwallet 6.32.0-1`、`libsecret 0.21.8.2-1`（未安装 `keepassxc`）。
- **桌面会话与 Wayland 协议** `[已核对源码/本机实测]`：
  - 环境变量：`XDG_SESSION_TYPE=wayland`、`WAYLAND_DISPLAY=wayland-1`、`XDG_CURRENT_DESKTOP=Hyprland`。
  - 🔴 **合成器版本**：`Hyprland 0.57.2`（`v0.57.2`, `aquamarine 0.16.0`, `hyprgraphics 0.7.0`），**高于 Prompt 预设的 0.56+**。
  - 🔴 **显示器参数（`hyprctl monitors`）**：`eDP-1` 原生 **`2560x1600@240.00000`**（240Hz 笔记本内屏，scale `1.6`，可选模式 `60.00Hz`/`240.00Hz`，`hdr: yes`、`bt2020: yes`、`vrrCapable: yes`、`vrr: false`）。
  - **模糊协议核查**：Hyprland 当前开启 `decoration:blur:enabled = true`、`size = 10`、`passes = 3`；对 `/usr/bin/Hyprland` 与 `/usr/lib/libgtk-4.so.1` 做 `strings` 符号检查均确认存在 `ext_background_effect_manager_v1`、`ext_background_effect_surface_v1`（GTK4 亦含 `backdrop-filter`），但实际透明穿透模糊的视觉/性能表现仍属于 `[仅文档/待验证]`。
  - **Idle 守护进程**：`/usr/bin/hypridle` 已安装且运行中，但 `hypridle.service` 为 `disabled/inactive`（非 systemd unit 托管），播放防休眠应使用标准 Wayland `zwp_idle_inhibit_manager_v1` 或 `org.freedesktop.ScreenSaver`。

---

## 3. 目标开源仓库真实性、活跃度与许可证审计

1. **`glomatico/wrapper-v2`** `[已核对源码/本机实测]`
   - **状态与版本**：真实且活跃，最新 Tag `Wrapper v2 1.0.1`（2026-11-26，1.0.0 发布于 2026-11-19）。
   - **架构与接口**：已重构为 Rust HTTP supervisor `wrapperd`（`edition 2021`, `hyper 1` + `tokio 1`）+ 原生 C++ worker；提供 Temari 兼容上下文与 `/key` 接口，**v1.0.0 已彻底移除 `/decrypt` 端点**；x86_64 已验证，ARM64 仍未完整实机验证。
   - **许可证**：`Unlicense`（Public Domain，无传染性，进程外部署）。
2. **`WorldObservationLog/Temari`（已迁移至 `SyngUp/Temari`）** `[已核对源码/本机实测]`
   - **状态与版本**：GitHub 自动重定向至 `SyngUp/Temari`，最新 Tag `v0.3.1` / `bindings/go/v0.5.1`（2026-09-01）。
   - **架构与接口**：纯 `std` 零第三方依赖 Rust 库（`rlib` + `cdylib`，MSRV `1.70`），`temari 0.3.1` 已发布于 crates.io，实现 Apple FairPlay `SAMPLE-AES` 解密（依赖 wrapper 上下文）。
   - **许可证**：`MIT`（与主工程完全兼容）。
3. **`silentone12725/apple-music-linux`（现更名 Adam）** `[已核对源码/本机实测]`
   - **状态与版本**：真实且高频迭代，最新稳定版 `1.5.0`（2026-11-01），Nightly 发布至 `2026-11-24`。
   - **架构与接口**：Electron `^43` + Go 引擎 + C/C++ `libdrm_client.so` + `libvlc`；v1.5.0 改用 Apple 原生 `getKdContext` 密钥交换，按 `drm/fairplay-libs.lock` 拉取库文件，已删除 CoreFP/Wine 路线。
   - **许可证**：`MIT`（参考设计完全安全）。
4. **`mgth/Omniphony`** `[已核对源码/本机实测]`
   - **状态与版本**：真实且活跃，最新正式 Tag `Omniphony v0.7.0`（2026-10-13），主分支提交至 `2026-11-12`（integration builds 至 `2026-11-27`）。
   - **架构与接口**：Rust workspace（`edition 2024`, MSRV `1.89`），产出 `orender` CLI、`liborender.so`、`bridge_api 0.6.0`、`spdif 0.1.1` 与 VBAP/双耳空间渲染器。
   - **许可证**：🔴 **`GPL-3.0-or-later`**（AUR 标 `GPL-3.0-only`）；若 Hesper 非 GPL，严禁进程内链接 `liborender.so`。
5. **`harletty/harletty-bridge`** `[已核对源码/本机实测]`
   - **状态与版本**：真实且活跃，最新 Tag `harletty v0.9.0`（2026-10-13），提交至 `2026-11-27`。
   - **架构与接口**：拆分 `plugin-{dolby,dts,iamf}` 三个 `cdylib` 与离线 `harletty` CLI；`bridge-common` 与家族桥接均绑定 `bridge_api = "0.6.0"`，经 `dlopen` 供 `orender` 加载。
   - **许可证**：仓库/CLI 为 `Apache-2.0`；🔴 **实时桥接插件因链接 `bridge_api` 在 `Cargo.toml` 中声明为 `GPL-3.0-or-later`**。
6. **`iskaa02/harv`** `[已核对源码/本机实测]`
   - **状态与版本**：真实且活跃，最新 Tag `harv v0.2.3`（2026-11-21）。
   - **架构与接口**：Rust（`edition 2024`），`gtk4 0.11.5` (`v4_14`) + `libadwaita 0.9.2` (`v1_5`) + `tokio` + `async-channel` + `libmpv`；提供类 Apple Music 模糊背景与逐字歌词 UI 参考。
   - **许可证**：🔴 **`GPL-3.0-or-later`**；仅可参考渲染思路与控件结构，严禁直接复用代码。
7. **`Cider`（`ciderapp/Cider` 与 `ciderapp/Cider-2`）** `[已核对源码/本机实测]`
   - **状态与版本**：两代彻底分化——`ciderapp/Cider`（Cider 1，`v1.6.4`，2024-12 归档）为 Electron+Vue 开源项目；`Cider-2` 提交至 `2026-10-26`，**仓库仅用于公开 issue 追踪，源码不公开**。
   - **技术事实与许可证**：Cider 2 基于 Electron/.NET+Vue，其 README 明确注明 MusicKit.js 路径当前仍不支持无损解密；Cider 1 为 🔴 **`AGPL-3.0`**，Cider 2 为 🔴 **闭源商业软件（Proprietary）**。

---

## 4. 候选 Rust Crates 版本、Feature 与选型建议

> 以下版本、许可证、MSRV 与 Feature 均于 2026-11-28 经 Crates.io API 实测核对，本机 `rustc 1.100.0` 满足全部 MSRV 要求。`[已核对源码/本机实测]`

1. **`gtk4`**
   - 版本与协议：`0.11.5`（`MIT`，MSRV `1.92`，更新于 `2026-09-20`）。
   - 关键 Feature：`v4_16`~`v4_24`、`gnome_50`、`blueprint`、`xml_validation`；完整适配本机 `gtk4 4.24.2`。
   - 选型建议：启用 `v4_20` 或 `v4_24`，采用默认 Vulkan GSK 渲染器并避开 GTK 4.16 已废弃的 `GskGLShader`。
2. **`libadwaita`**
   - 版本与协议：`0.9.2`（`MIT`，未设 MSRV，更新于 `2026-07-07`）。
   - 关键 Feature：`v1_1`~`v1_10`、`gtk_v4_24`、`gio_v2_80`；精准对齐本机 `libadwaita-1 1.10.0`。
   - 选型建议：启用 `v1_9` 或 `v1_10` 以使用现代响应式布局组件与动态配色接口。
3. **`pipewire`**
   - 版本与协议：`0.10.1`（`MIT`，MSRV `1.80`，更新于 `2026-08-19`）。
   - 关键 Feature：`v0_3_32`、`v0_3_50` 直至 `v1_2_0`；完全覆盖本机 `libpipewire-0.3 1.6.12`。
   - 选型建议：启用 `v0_3_50`+ 以调用现代流时间（`pw_stream_get_time_n`）与时钟元数据接口。
4. **`symphonia`**
   - 版本与协议：`0.6.1`（`MPL-2.0`，MSRV `1.85`，更新于 `2026-08-13`）。
   - 关键 Feature：`aac`、`alac`、`isomp4`、`opt-simd`（AVX/SSE/NEON）。
   - 选型建议：**主推 AAC 256 与 ALAC 无损立体声解码器**，纯 Rust 零 C ABI 断代与 GPL 传染风险。
5. **`ffmpeg-next`**
   - 版本与协议：`9.1.0`（`WTFPL`，依赖 `ffmpeg-sys-next ^9.1.1`，更新于 `2026-11-11`）。
   - 关键 Feature：`codec`、`format`、`software-resampling`、`filter`；**目前唯一适配本机 FFmpeg 9.1 (`libavcodec 63`) 的封装**。
   - 选型建议：因系统 FFmpeg 以 `--enable-gpl --enable-version3` 编译，仅作为可选/视频边缘解码后端。
6. **`rsmpeg`**
   - 版本与协议：`0.18.0+ffmpeg.8.0`（`MIT`，MSRV `1.81`，更新于 `2025-08-24`）。
   - 关键 Feature：仅含 `ffmpeg6`、`ffmpeg7`、`ffmpeg7_1`、`ffmpeg8`。
   - 选型建议：🔴 **与本机 FFmpeg 9.1 不兼容**，现阶段不予采用。
7. **`oo7`**
   - 版本与协议：`0.7.3`（`MIT`，MSRV `1.95`，更新于 `2026-11-21`）。
   - 关键 Feature：`tokio`、`native_crypto`、`openssl_crypto`、`schema`。
   - 选型建议：**主推 Secret Service 客户端**；本机 `rustc 1.100.0` 满足 MSRV 且 `org.freedesktop.secrets` 在线。
8. **`keyring`**
   - 版本与协议：`4.2.0`（`MIT OR Apache-2.0`，MSRV `1.88`，更新于 `2026-08-29`）。
   - 关键 Feature：`default`、`v1`、`cli`。
   - 选型建议：同步跨平台抽象，异步 Tokio 架构下优先 `oo7`，`keyring` 仅作备用。
9. **`tokio`**
   - 版本与协议：`1.54.1`（`MIT`，MSRV `1.85`，更新于 `2026-10-21`）。
   - 关键 Feature：`rt-multi-thread`、`sync`、`net`、`process`、`time`、`io-util`。
   - 选型建议：核心异步运行时，承载网络、Wrapper v2 / `orender` 监管与密钥环 I/O。
10. **`roxmltree`**
    - 版本与协议：`0.21.2`（`MIT OR Apache-2.0`，MSRV `1.60`，更新于 `2026-10-24`）。
    - 关键 Feature：`default`、`positions`、`std`。
    - 选型建议：**首选用于解析 Apple Music TTML 逐字歌词**（零拷贝只读 DOM，轻量高效）。
11. **`quick-xml`**
    - 版本与协议：`0.42.0`（`MIT`，MSRV `1.86`，更新于 `2026-08-22`）。
    - 关键 Feature：`async-tokio`、`encoding`、`serialize`。
    - 选型建议：流式/异步 XML 解析器，按需用于后续 DASH/HLS 清单或 XML 序列化。

---

## 5. 架构落地前置动作清单

1. **UI 编译链决策** `[已核对源码/本机实测]`：确认 M2 是否引入 Blueprint；若使用 `.blp` 须补装 `blueprint-compiler`，否则直接在 Rust 或原生 `.ui` XML 中定义组件以维持零额外构建工具依赖。
2. **PipeWire 动态采样率实机验证** `[仅文档/待验证]`：在 M1 验证前，于 `~/.config/pipewire/pipewire.conf.d/` 显式开启 `default.clock.allowed-rates = [ 44100 48000 88200 96000 176400 192000 ]`，实测外置 USB DAC 无重采样切换通路。
3. **240Hz 合成器模糊与隔离边界验证** `[仅文档/待验证]`：在 Hyprland `0.57.2` + GTK `4.24.2` 下实测 `ext-background-effect-v1` 与 GSK 离屏纹理在 240Hz（4.17ms/帧）下的帧耗时；同时确立 `wrapper-v2` 与 `orender + harletty-bridge` 进程外隔离边界。
4. **外设直通条件补充** `[仅文档/待验证]`：当前本机无活跃 HDMI/DP Sink，后续如要验收 IEC 61937 直通需接入支持 Atmos/AC-3 的 HDMI 功放或启用外置 USB DAC 的 `output:iec958-ac3-surround-51` Profile 进行实机测试。
