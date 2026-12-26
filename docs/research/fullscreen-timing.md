# 全屏歌词重绘与流光合成实测

## 测量方式

使用 GTK 4.24.2、Wayland、GeForce RTX 2070 Super 和 240 Hz 显示器。全屏逻辑尺寸为 1600×1000，桌面缩放为 1.6，显示器为 2560×1600。三组均使用 Release 构建、同一份逐字 TTML、固定封面、Mesh 60 fps 和 Screen 混合。基线使用原生大小，修复版使用等价的 1.0x。GTK 给 GLArea 分配的实际缓冲区是 3200×2000。

探针在真实的 HesperLyricsPage 中挂载 LyricsView 和流光控件，用单调时间推进视觉时间轴。它仅测量渲染，不访问网络或音频设备。预热 1.5 秒后采集 6 秒，再等 150 ms 收集呈现反馈。绘制耗时来自 GdkFrameClock 的 before-paint 到 after-paint，包含没有新画面的回调。呈现间隔取相邻非零 GdkFrameTimings.presentation_time 之差，能区分帧时钟空转与实际更新。

## 对照结果

下表为同一份 `fullscreen_timing` 探针的连续三次运行，时间单位为 ms。第一行的平均绘制耗时很低，因为 1381 次回调中只有 6 次获得了非零呈现时间。

| 版本和后端 | 绘制均值 | 绘制 P95 | 呈现间隔样本数 | 平均呈现间隔 | 中位数 | P95 | P99 | 最长 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1419ef7，Vulkan | 0.172 | 0.071 | 5 | 1003.402 | 1000.084 | 1016.834 | 1016.834 | 1016.834 |
| 修复版，显式 Vulkan | 15.702 | 17.860 | 238 | 25.036 | 25.001 | 29.176 | 33.335 | 91.665 |
| 修复版，GL | 2.601 | 4.612 | 1350 | 4.438 | 4.167 | 4.248 | 8.351 | 79.175 |

另一次 12 秒测试记录到 720 次背景更新和 2698 个呈现间隔，均值 4.445 ms，中位数 4.167 ms，P95 8.334 ms，最长 12.514 ms。此前一次 6 秒 GL 测试出现过 100.084 ms 的单次长帧，尚未确定该次长帧原因。持续性停顿已消失，不能保证每帧都赶上 240 Hz 的 4.167 ms 预算。

## 定位依据

1. 在 `1419ef7` 上，页面的自定义 snapshot 越过了根 GtkOverlay，直接抓取它的子节点。GtkOverlay 一直处于待重绘状态，后续子节点失效无法逐级传到窗口。单独改用 GL 或关闭 Screen，呈现间隔仍约 1 秒。回归测试直接切换混合开关，不重新分配页面尺寸，旧实现仍保留一个 Screen 节点。让 GtkOverlay 正常绘制，改由背景和前景的直接父控件 HesperLyricsScene 合成后，开关立即生效，子节点也可以独立触发重绘。
2. 恢复重绘传播后，本机 Vulkan 合成 GtkGLArea 的纹理仍走慢路径。在单独开启诊断的对照运行中，220 次 GL 绘制对应 220 次非优化 DMA-BUF 上传，GL 后端该提示为零。GL 上下文使用独显。日志能证实跨后端上传开销，无法单独量出驱动内的同步等待。GUI 启动时默认选择 GL，保留显式 GSK_RENDERER 设置。
3. 正常 snapshot 和 render 中没有递归请求下一帧。流光按 GdkFrameClock 节流，GLArea 关闭自动渲染，背景需要更新时只调用一次 queue_render。歌词可在两次背景更新之间继续显示新帧。切换渲染比例时，GLArea 的 resize 依次报告 3200×2000、1600×1000、2400×1500、3200×2000，歌词与控件保持原尺寸。

诊断日志摘录来自同一台机器上的多次对照运行。

```text
GL_RENDERER=NVIDIA GeForce RTX 2070 Super/PCIe/SSE2
Using renderer 'GskVulkanRenderer' for surface 'GdkWaylandToplevel'
Unoptimized upload for dmabuf AB24:0x300000000e08014
Using renderer 'GskGLRenderer' for surface 'GdkWaylandToplevel'
Viewport 3200x2000
```

## 复测

在仓库根目录执行以下命令。比较旧版本时，将同一个 `crates/am-ui/examples/fullscreen_timing.rs` 放入基线源码的相同位置，使用单独的构建目录。确认输出为 `fullscreen=true`、`lyrics=true`、`blend=true`。若窗口被平铺或遮挡，应重新采样。需要跟踪上传时可另跑一次并设置 `GSK_DEBUG=renderer:fallback`，避免把逐帧日志开销计入对照。

```sh
cargo build --release --locked -p am-ui --example fullscreen_timing
for renderer in vulkan gl
do
  sed -n '/^const SAMPLE_ALL_IN_ONE:/,/^"#;$/p' crates/am-lyrics/examples/demo.rs |
    sed '1d;$d' |
    GSK_RENDERER="$renderer" GSK_DEBUG=renderer target/release/examples/fullscreen_timing
done
```
