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
