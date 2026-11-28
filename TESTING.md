# Hesper 测试与实机验证指南

## M1a：本地无损 PipeWire 动态切率与 Driver 真实时钟校验

> **本机基线环境**：Arch Linux (`rustc 1.100.0`, `ffmpeg 2:9.1-1` / `libavcodec 63.24.100`, `pipewire 1.6.12`, `wireplumber 0.5.19`)，默认输出设备 `alsa_output.usb-Generic_USB_DAC-00.analog-stereo`（硬件支持 PCM `44.1k–768kHz`）。

---

### 1. 自动化质量门禁（全离线合成夹具，无需外置文件）

在仓库根目录执行：

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
```

覆盖核心单测：
- `am-core`（13 项）：`PlaybackController` 通道、`BitPerfectBadge`（明确不将 `pw_buffered_frames == 0` 作为硬条件）、`Strict` 模式下 `ClockMismatch` 拦截、`AudioClockSnapshot`（`pw_base_ticks`、`i128` 外推、`delta_ns` `[0, 200ms]` 钳位、扣除延迟并钳位 `>= 0`、暂停冻结与恢复重锚定）、`AtomicClockStore` 并发一致性、`LyricsOffsetStore` 设备/模式回退、`AudioFallbackState` 分流隔离、首次启动 `0600` 随机 `device_id` 持久化。
- `am-audio`（6 项）：离线代码合成 96kHz/24-bit WAV 解码与 Seek、阻塞 `BlockingStreamAdapter` 开流阶段与解码中途取消令牌中断、`RateSwitchPlanner` 同率 Gapless 复用与跨率 `DrainingForRateSwitch`、Driver 真实时钟裁决、PipeWire 元数据解析。

---

### 2. 启用 PipeWire 多采样率（`99-hesper-hires.conf`）

本机出厂默认 `pw-metadata -n settings` 仅开放单一 `clock.allowed-rates = [ 48000 ]`，会导致 44.1 / 96 / 192 kHz 音频全部被重采样至 48 kHz。要开启真实无损直出，写入用户级配置：

```bash
mkdir -p ~/.config/pipewire/pipewire.conf.d
cat <<'EOF' > ~/.config/pipewire/pipewire.conf.d/99-hesper-hires.conf
context.properties = {
    default.clock.allowed-rates = [ 44100 48000 88200 96000 176400 192000 ]
}
EOF
systemctl --user restart pipewire wireplumber
```

核验配置已生效：

```bash
pw-metadata -n settings | grep -E "clock.rate|clock.allowed-rates"
# 预期输出包含：
# update: id:0 key:'clock.allowed-rates' value:'[ 44100 48000 88200 96000 176400 192000 ]' type:''
```

---

### 3. 合成临时无损 ALAC 测试夹具（不入库）

在 `/tmp/hesper-m1a-smoke/` 下用系统 `ffmpeg` 合成 44.1 / 48 / 96 / 192 kHz 立体声 ALAC `.m4a` 测试音频（已降音量至 `0.05` 防止刺耳）：

```bash
mkdir -p /tmp/hesper-m1a-smoke
ffmpeg -y -v error -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=6"  -af "volume=0.05" -ac 2 -c:a alac /tmp/hesper-m1a-smoke/t44k.m4a
ffmpeg -y -v error -f lavfi -i "sine=frequency=523:sample_rate=48000:duration=6"  -af "volume=0.05" -ac 2 -c:a alac /tmp/hesper-m1a-smoke/t48k_a.m4a
ffmpeg -y -v error -f lavfi -i "sine=frequency=659:sample_rate=48000:duration=6"  -af "volume=0.05" -ac 2 -c:a alac /tmp/hesper-m1a-smoke/t48k_b.m4a
ffmpeg -y -v error -f lavfi -i "sine=frequency=784:sample_rate=96000:duration=6"  -af "volume=0.05" -ac 2 -c:a alac -sample_fmt s32p /tmp/hesper-m1a-smoke/t96k.m4a
ffmpeg -y -v error -f lavfi -i "sine=frequency=880:sample_rate=192000:duration=6" -af "volume=0.05" -ac 2 -c:a alac -sample_fmt s32p /tmp/hesper-m1a-smoke/t192k.m4a
```

---

### 4. `hesper smoke play-local` 与 `pw-top` 并行实机验证

#### 场景 A：跨率动态切换（44.1 kHz → 96 kHz → 192 kHz）+ `pw-top` 对照

终端 1 运行实时 PipeWire 节点监控：

```bash
pw-top
```

终端 2 执行严格直出序列测试：

```bash
cargo run -- smoke play-local --strict \
  /tmp/hesper-m1a-smoke/t44k.m4a \
  /tmp/hesper-m1a-smoke/t96k.m4a \
  /tmp/hesper-m1a-smoke/t192k.m4a
```

**预期输出（已配置 `99-hesper-hires.conf` 且无浏览器等程序锁定 48 kHz 时）**：
- `pw-top` 中 `hesper-audio` 与 `alsa_output.usb-Generic_USB_DAC-00.analog-stereo` 的 `FORMAT/RATE` 同步依次跳变为：
  `S32LE 2 44100` → `S32LE 2 96000` → `S32LE 2 192000`；
- CLI 实时日志与汇总打印：

```text
[progress] track="t44k.m4a (alac 2ch 24bit/44100Hz)" driver_hz=44100 allowed=[44100, 48000, 88200, 96000, 176400, 192000] badge=GREEN:BitPerfect(44100Hz/24bit) pos_ms=... gen=1 buffered_frames=...
...
=== M1a PlayLocal 汇总 (3 首) ===
  * t44k.m4a  | alac 24bit/44100Hz  | action=CreateFreshStream                      | ... | driver=44100Hz  | badge=GREEN:BitPerfect(44100Hz/24bit)
  * t96k.m4a  | alac 24bit/96000Hz  | action=DrainingForRateSwitch(44100->96000)  | ... | driver=96000Hz  | badge=GREEN:BitPerfect(96000Hz/24bit)
  * t192k.m4a | alac 24bit/192000Hz | action=DrainingForRateSwitch(96000->192000) | ... | driver=192000Hz | badge=GREEN:BitPerfect(192000Hz/24bit)
```

#### 场景 B：同率 Gapless 节点复用（48 kHz → 48 kHz）

```bash
cargo run -- smoke play-local /tmp/hesper-m1a-smoke/t48k_a.m4a /tmp/hesper-m1a-smoke/t48k_b.m4a
```

- 预期第二首 `t48k_b.m4a` 的 `action=ReuseGapless`（不销毁重建 PipeWire 流），本机默认 48kHz 下稳定判定 `GREEN:BitPerfect(48000Hz/24bit)`。

#### 场景 C：非 Strict 黄标降级 vs Strict 拦截验证

```bash
# 1. 软件音量 < 100% 时标黄（不静默欺骗）
cargo run -- smoke play-local --volume 0.5 /tmp/hesper-m1a-smoke/t48k_a.m4a
# 预期: badge=YELLOW:NonBitPerfect(track=48000Hz->out=48000Hz,SoftwareVolumeActive)

# 2. Strict + 软件音量 < 100%（或未配置 allowed-rates 播放 96kHz）立即报错停播
cargo run -- smoke play-local --strict --volume 0.5 /tmp/hesper-m1a-smoke/t48k_a.m4a
# 预期退出码非 0，返回 ClockMismatch 并输出 99-hesper-hires.conf 配置提示
```

测试完成后清理临时夹具：

```bash
rm -rf /tmp/hesper-m1a-smoke
```

---

## M1b：在线认证、HLS 与 FairPlay 无损流控闭环

### 1. 离线质量门禁与扩展集成测试

常规离线门禁（覆盖 `developer-token` 提取/覆盖、Netscape Cookie 解析、`401/403` 单次刷新恢复状态机、Enhanced HLS Master 解析与无 ALAC 时回退 AAC 256、`Wrapper v2` 回环白名单、`/info` 校验、`P0 > P1 > P2` 调度、2FA 取消句柄、CMAF Init 修补、11-`trun` 多 `trun` 累加、非 pattern CBCS subsample 拼接、`256 MiB` 预算缓存与 `playback_lease_unavailable` 自动恢复）：

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
```

联网 / 需实机回环 Wrapper v2 的扩展验证（默认 `#[ignore]`）：

```bash
cargo test -p am-api -- --ignored --nocapture
```

---

### 2. Checkpoint 1：无 WebView 认证、密钥环与明文 `previews` 试听

#### 2.1 `developer-token` 提取与逃生口

默认首次运行会自动抓取 `https://music.apple.com` 的 `/assets/index~*.js` 并提取 JWT 缓存至 `$XDG_CACHE_HOME/hesper/developer_token.json`。若前端变更需要紧急覆盖，支持两种逃生口（优先级：`HESPER_DEV_TOKEN` > TOML）：

```bash
export HESPER_DEV_TOKEN="eyJ..."
# 或写入 ~/.config/hesper/config.toml 中的 developer_token_override = "eyJ..."
```

#### 2.2 `auth-check`、`import-cookie` 与 `preview`

```bash
# 1. 检查 developer-token、oo7 密钥环 (gnome-keyring) 与账号订阅探测
cargo run -- smoke auth-check

# 2. 导入外部系统浏览器导出的 Netscape cookies.txt（或通过 --token 直接导入）至 oo7
cargo run -- smoke import-cookie ~/Downloads/music.apple.com_cookies.txt
# 脱敏预期输出：
# [keyring] 已写入并核验 oo7 密钥环 token=<redacted len=...>
# [account] 验证通过 storefront=jp subscription_active=true restrictions=[]

# 3. 无 Wrapper v2 时播放在线试听并显示引导（以曲目 6814997425 为例）
cargo run -- smoke preview --max-secs 5 --volume 0.5 6814997425
```

**脱敏预期输出**：

```text
[config] path=/home/<user>/.config/hesper/config.toml device_id=<16-hex> wrapper_url=http://127.0.0.1:10021
[auth] developer-token source=WebJsExtracted token=<redacted len=268> exp_unix=Some(...)
...
[catalog] id=6814997425 title="Patient Zero" artist="Taylor Swift" album="The Life of a Showgirl: The Encore" traits=["atmos", "lossless", "lossy-stereo", "spatial"]
[preview] 下载完成 (3090 KiB)，送入 am-audio PipeWire 引擎播放...
=== M1b Preview 汇总 ===
  * Patient Zero [Preview] | aac 24bit/44100Hz | driver=48000Hz | badge=YELLOW:NonBitPerfect(...)
```

---

### 3. Checkpoint 2：外部 `Wrapper v2 1.0.1` 启动与 `play-online` 闭环

#### 3.1 安全启动外部 `Wrapper v2 1.0.1`（仅回环映射）

- **严禁将 `Wrapper v2` 绑定公网/局域网接口**（`/session/credentials` 无 HTTP 鉴权且 Hesper 客户端强制拒绝非 `127.0.0.1`/`::1`/`localhost` 地址）；
- **务必挂载持久化 `wrapper_data` 卷**（禁止使用 `docker compose down -v` 清空随机会话设备 ID）：

```bash
# 使用用户在私有环境构建好的 wrapper-v2:1.0.1 镜像（Docker / rootless Podman 兼容）：
docker run -d --name hesper-wrapper \
  -p 127.0.0.1:10021:10021 \
  -v wrapper_data:/app/data \
  wrapper-v2:1.0.1

# 启动后确认 /health 与 /info：
curl -s http://127.0.0.1:10021/health
curl -s http://127.0.0.1:10021/info
```

#### 3.2 在线 Hi-Res ALAC / AAC 256 播放、Fragment Seek 与 Prefetch 验证

```bash
# 1. Strict Hi-Res ALAC 播放 + Fragment-Level Seek（如从第 45 秒直跳目标片段起播）+ 下一首预取
cargo run -- smoke play-online --strict --seek 45 <alac_adam_id> <next_adam_id>

# 2. 验证无 ALAC 资源的旧曲目自动回退至 Enhanced HLS AAC 256 kbps（仍走 FairPlay 解密）
cargo run -- smoke play-online --max-secs 10 <aac_only_adam_id>
```

**脱敏预期日志**：

```text
[wrapper] health=ok version=1.0.1 protocol_version=1 context_format=temari decryption=client_side profile=Some("apple-music-1109-x86_64")
[account] storefront=jp subscription_active=true
[plan] track="<song_title>" id=<adam_id> tier="Hi-Res ALAC 24bit/96000Hz" segments=... seek_seg=7 seg_start_ms=42000ms
[progress] track="<song_title>" driver_hz=96000 badge=GREEN:BitPerfect(96000Hz/24bit) pos_ms=45210 gen=1 buffered_frames=48

=== M1b PlayOnline 汇总 (2 首) ===
  * <song_1> | alac 24bit/96000Hz | action=CreateFreshStream | ... | driver=96000Hz | badge=GREEN:BitPerfect(96000Hz/24bit)
  * <song_2> | alac 24bit/44100Hz | action=DrainingForRateSwitch(96000->44100) | ... | driver=44100Hz | badge=GREEN:BitPerfect(44100Hz/24bit)
```

---

## M2 骨架锁定（Blueprint 构建链、契约校验与 GTK4 冒烟窗口）

### 1. 工作区全量门禁与 `--locked` 冻结校验

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo check --workspace --all-features --locked
# 无头 CLI feature 回归门禁：
cargo check --no-default-features --locked
cargo check --no-default-features --features online --locked
```

### 2. Blueprint 构建产物与冒烟窗口实机启动

```bash
# 1. 交互式弹出 Hesper GTK4 + libadwaita + Blueprint 冒烟窗口（Hyprland 0.57.2）
cargo run --locked

# 2. 自动化定时关闭冒烟校验（800ms 后优雅退出，零 GTK critical 警告）
HESPER_SMOKE_EXIT_MS=800 cargo run --locked

# 3. 独立运行 am-lyrics 240Hz 压测二进制占位入口（禁止外套 GtkScrolledWindow）
HESPER_SMOKE_EXIT_MS=800 cargo run --locked -p am-lyrics --example demo

# 4. 确认 M1a/M1b 无头验收子命令零破坏
cargo run --locked -- smoke play-local --help
cargo run --locked -- smoke play-online --help
```

**本机（Hyprland 0.57.2 / GTK 4.24.2 / libadwaita 1.10.0）预期表现**：
- `am-ui/build.rs` 自动调用 `blueprint-compiler 0.22.2 batch-compile` 生成 `ui/window.ui`，并由 `glib-compile-resources 2.90.2` 打包为内嵌 `hesper.gresource`；
- 冒烟窗口带 `.hesper-window` + `.hesper-dark`/`.hesper-light` 类并随系统 `AdwStyleManager` 自动切换，窗口通过 `backdrop-filter: blur(1px)` 申报 Hyprland `ext-background-effect-v1` 背景模糊区域且不修改合成器强度；
- 底部状态栏采用 M3 Tonal 半透明表面（无内部 `backdrop-filter`），中央 `LyricsView` 默认启用 `hexpand`/`vexpand` 与 `Overflow::Hidden`。

---

## M2a：240Hz 原生 GTK4 界面、TTML 逐字歌词与三域闭环实机验证

> **实测环境**：Hyprland 0.57.2 / Wayland (`eDP-1 2560x1600@240.00Hz`, `vrr=false`, 硬预算 `4.167 ms/帧`)、GTK 4.24.2、libadwaita 1.10.0。

### 1. 全工作区 `--locked` 质量门禁与 Feature 矩阵回归

```bash
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --no-default-features --features gui --all-targets -- -D warnings
cargo test --locked --workspace --all-features
cargo check --no-default-features --locked
cargo check --no-default-features --features online --locked
cargo run --locked -- smoke play-local --help
cargo run --locked -- smoke play-online --help
cargo run --locked -- smoke auth-check --help
```

- **实测覆盖**：共 **67 项测试通过，0 失败**（`am-core` 13、`am-audio` 6、`am-api` 22 + 2 `#[ignore]`、`am-lyrics` 11 单元 + 1 `widget_contract`、`am-ui` 14），`Cargo.toml` 无未使用依赖警告。

### 2. 启动完整 GTK4 + M3 桌面主窗口（`src/app.rs` 三域闭环）

```bash
# 交互式启动完整桌面客户端（Tokio ↔ GLib async-channel ↔ PipeWire RT）
cargo run --locked

# 自动化定时退出冒烟（1500ms 后优雅退出，验证零 Gtk-CRITICAL）
HESPER_SMOKE_EXIT_MS=1500 cargo run --locked
```

**交互核验要点**：
- **搜索 / 专辑与歌单点播 / 队列**：在侧边栏进入 **Search**，搜索曲目/专辑/歌单；点击曲目直接播放或加入队列，点击专辑/歌单加载完整曲目表；点击底部播放栏进度条与歌词行均可触发 `SeekMs`。
- **封面 `material-colors` 动态取色**：切歌后后台线程解码专辑封面并通过 `material-colors 0.5.0` 提取暗/亮双色板，原地更新单一 `GtkCssProvider` 变量并推送 `LyricsView::set_palette`，随系统明暗模式切换即时同步且不产生重复 Provider。
- **认证与回环 Wrapper v2**：点击 **Account & Wrapper** 打开认证弹窗，可通过异步 `Gtk.FileDialog` 导入 Netscape `cookies.txt` 或裸 `media-user-token` 写入 `oo7` 密钥环；输入非回环地址时立即拦截并红字提示，仅允许 `127.0.0.1` / `::1` / `localhost`；无 Wrapper 时显式 Toast 提示走 `previews` 试听。
- **Bit-Perfect 徽章与 Strict 引导**：点击底部徽章查看实时 PipeWire 时钟与重采样状态；开启 **Strict** 时音量自动锁定 100%，遇到时钟不匹配立即停流弹出 `ClockMismatch` 弹窗并提供一键复制 `99-hesper-hires.conf`。

### 3. `am-lyrics` 240Hz 帧预算实测（独立压测二进制）

```bash
# 使用内置丰富 Apple Music Word/Duet/x-bg/翻译/音译示例 TTML 压测 2.5 秒
HESPER_SMOKE_EXIT_MS=2500 cargo run --locked -p am-lyrics --example demo

# 加载自定义本地 TTML 与封面图长期压测
cargo run --locked -p am-lyrics --example demo -- /path/to/lyrics.ttml /path/to/cover.jpg
```

**本机 2560x1600@240Hz 实测预期统计**：
```text
[demo-final] frames=588 avg=0.166ms p95=0.164ms p99=0.225ms max=13.246ms (target<2.500ms, budget<4.167ms) over_target=2 over_budget=2 blur_downgraded=false
```
- 除首两帧冷启动 Pango 字体塑形外，稳态 `avg` / `p95` / `p99` 均稳定在 **< 0.25 ms**（远低于 `< 2.5 ms` 目标与 `4.167 ms` 硬预算），且静止/暂停时自动注销 `GdkFrameClock` Tick。

### 4. Hyprland 窗后模糊与多设备/模式歌词偏移持久化验证

1. **Hyprland 模糊边界检查**：在 Hyprland 桌面下对比默认透明模式与 **Settings → Appearance → Opaque Window Surface**（`.hesper-opaque`）：默认通过窗口级 `backdrop-filter: blur(1px)` 声明区域、模糊强度由 Hyprland 合成器全权接管，底部悬浮播放栏与抽屉栏采用 M3 Tonal 表面（无内部 `backdrop-filter`），拖动/滚动不掉帧。
2. **多设备/模式毫秒级偏移持久化验证**：
   - 在 **Settings → Lyrics Offset Calibration** 或歌词面板顶部 `-10ms` / `+10ms` 调整偏移（范围 `-2000..=2000 ms`），切换输出设备（Sink）或路由模式（`PCM Standard` / `PCM Bit-Perfect`）；
   - 核对 `$XDG_CONFIG_HOME/hesper/config.toml`（权限 `0600`）的 `[lyrics_offsets.entries]` 自动写入 `"<sink_node_name>::<mode>" = <offset_ms>`，重启 `cargo run --locked` 后自动恢复对应偏移并同步推送 `LyricsView::set_offset_ms`。

---

## M2b：个人资料库、XDG 磁盘缓存、MPRIS2、`hypridle` 防休眠、热插拔重连与 240Hz 流体背景

> **实测环境**：Hyprland 0.57.2 / Wayland (`eDP-1 2560x1600@240.00Hz`, `vrr=false`, 硬预算 `4.167 ms/帧`)、`playerctl`、PipeWire 1.6.12。

### 1. 全工作区 `--locked` 质量门禁与 Feature 矩阵回归

```bash
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --no-default-features --features gui --all-targets -- -D warnings
cargo check --no-default-features --locked
cargo check --no-default-features --features online --locked
cargo test --locked --workspace --all-features
```

- **实测覆盖**：共 **76 项测试通过，0 失败**（`am-core` 16、`am-audio` 7、`am-api` 23 + 2 `#[ignore]`、`am-lyrics` 12 单元 + 1 `widget_contract`、`am-ui` 15、`hesper` 2），覆盖 XDG 缓存隔离统计/清理、个人资料库三类分页解析、PipeWire 热插拔与 Strict 重验、64×64 流体纹理收敛、MPRIS2 路径净化与 `IdleInhibitPolicy`。

### 2. 个人资料库浏览、分页与 `$XDG_CACHE_HOME/hesper/` 磁盘缓存

1. **个人资料库（Library）**：
   - 未导入 `media-user-token` 时，侧边栏点击 **Library** 展示明确未登录引导（**Sign In & Manage Account** 一键跳转认证弹窗）；
   - 登录后切换 **Songs / Albums / Playlists** 分栏，每页 25 条，点击列表底部 **Load More** 触发 `offset` 增量分页；点击歌曲直接入队起播，点击资料库专辑/歌单拉取 `/v1/me/library/{albums|playlists}/{id}?include=tracks` 曲目列表。
2. **XDG 磁盘缓存与设置页一键清理**：
   - 播放带封面与歌词的曲目后，检查 `$XDG_CACHE_HOME/hesper/artwork/` 与 `$XDG_CACHE_HOME/hesper/lyrics/` 自动原子落盘（封面按魔数保留 `.jpg`/`.png`/`.webp` 扩展名供 MPRIS2 本地 `file://` 读取）；
   - 打开 **Settings → Storage & Cache** 核对当前缓存体积与文件数，点击 **Clear Cache** 一键清空封面与歌词缓存并保留根目录 `developer_token.json`：

```bash
ls -la "${XDG_CACHE_HOME:-$HOME/.cache}/hesper/" \
       "${XDG_CACHE_HOME:-$HOME/.cache}/hesper/artwork/" \
       "${XDG_CACHE_HOME:-$HOME/.cache}/hesper/lyrics/"
```

### 3. MPRIS2 媒体控制验证（`playerctl` & Waybar）

启动桌面客户端并在另一终端运行 `playerctl` 验证（实机冒烟可直接用 `HESPER_SMOKE_EXIT_MS=3000`）：

```bash
# 1. 启动 Hesper 并在退出前探测 MPRIS2 总线暴露
HESPER_SMOKE_EXIT_MS=3000 cargo run --locked &
sleep 1.5
playerctl -l
# 预期包含: hesper
playerctl -p hesper status
# 空闲预期: Stopped；播放中预期: Playing / Paused
playerctl -p hesper volume
# Strict 未生效且满音量时预期: 1.000000

# 2. 交互播放期间控制与元数据/封面检查
playerctl -p hesper metadata --format '{{status}} | {{artist}} - {{title}} ({{album}}) | art={{mpris:artUrl}}'
playerctl -p hesper play-pause
playerctl -p hesper next
playerctl -p hesper position 30+
```

- Waybar `mpris` 模块无需额外配置，可自动拾取 `org.mpris.MediaPlayer2.hesper` 状态、曲目与本地缓存封面 `file://` URI。

### 4. `hypridle` 与 Wayland `zwp_idle_inhibit_manager_v1` 防休眠开关验证

- **默认安全策略**：`idle_inhibit_enabled` 默认 `false`（`$XDG_CONFIG_HOME/hesper/config.toml`），绝不在打开应用但未允许时异常阻断 `hypridle` 息屏或锁屏；
- 打开 **Settings → Desktop Integration → Prevent Idle Sleep While Playing**：
  - 仅在活跃播放（`PlaybackState::Playing`）期间通过独立 `wl_event_queue` 持锁 `zwp_idle_inhibitor_v1`；
  - 暂停（`Paused`）、停播（`Idle`/`Stopped`）、关闭该开关或关闭主窗口瞬间立即 `destroy()` 并刷新 Wayland 连接。

### 5. PipeWire 音频设备热插拔重连验证

1. 在播放音频期间拔出 USB DAC（或通过 `wpctl set-default <sink_id>` 切换默认输出设备）；
2. Hesper PipeWire 引擎经 `120 ms` 防抖后自动放弃旧流、保持逻辑播放位置重建流并重新运行 `verify_driver_clock`：
   - **非 Strict 模式**：若回退设备仅支持 `48 kHz` 而曲目为 `96 kHz`，顶部状态与徽章实时翻黄（`NonBitPerfect`）并自动刷新新设备的 `LyricsOffsetStore` 偏移；
   - **Strict 模式**：若回退设备时钟不匹配，立即停播并弹出 `ClockMismatch` 引导，绝不静默重采样。

### 6. 240Hz AMLL 离屏流体背景（64×64）与景深模糊压测

```bash
# 2560x1600@240Hz 下实测 64x64 离屏 GdkMemoryTexture + GskTextureScaleNode + 分级裁剪 push_blur
HESPER_SMOKE_EXIT_MS=2500 cargo run --locked -p am-lyrics --example demo

# 主窗口桌面闭环冒烟（验证搜索框 1px 顶部微调、Library 页、MPRIS2 上线及零 Gtk-CRITICAL）
HESPER_SMOKE_EXIT_MS=3000 cargo run --locked
```

**本机 `2560x1600@240Hz`（`vrr=false`）实测结果（Debug 未开 `--release`）**：

```text
[demo-final] fluid=64x64 frames=443 avg=0.262ms p95=0.364ms p99=0.501ms max=16.312ms (target<2.500ms, budget<4.167ms) over_target=2 over_budget=2 blur_downgraded=false
```

- 离屏 `64×64` RGBA8 流体纹理以 `~30 Hz` 节流合成并通过 Vulkan GSK `GskTextureScaleNode` 线性放大合成，零 `GskGLShader`、零热路径 CSS 解析；稳态 `avg = 0.262 ms`、`p95 = 0.364 ms`、`p99 = 0.501 ms` 远低于 `2.5 ms` 目标与 `4.167 ms` 硬预算；
- 仅在首两帧 Pango 字体塑形冷启动触发超时，稳态连续 `> 3.5 ms` 自动降级（`blur_downgraded`）机制保持 `false`，距离焦点 2 / 3 / 4+ 行的分级裁剪 `push_blur` 景深流畅生效。


