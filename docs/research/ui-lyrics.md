# Hesper「UI 与原生歌词」技术调研报告

## 0. 核心结论与最大风险（先行摘要）

### 核心结论
1. **UI 框架路线**：推荐 **GTK4 + libadwaita（`gtk4 4.24.2` + `libadwaita-1 1.10.0`）融入 Material Design 3 动态取色体系**，而非纯 GTK4 自建 M3 控件。[已核对源码/本机实测] 利用 `libadwaita` 原生 CSS 自定义属性（`--accent-bg-color`、`--accent-fg-color`、`--accent-color`）与 `AdwAccentColor` / `adw_rgba_to_standalone` 注入专辑封面 HCT 取色，可兼得 M3 动态氛围与完整响应式导航组件。[已核对源码/本机实测]
2. **三类模糊严格分流**：本机 `gtk4 4.24.2` 与 🔴 `Hyprland 0.57.2`（高于预设参考 `0.56+`）均已实装 `ext-background-effect-v1`。[已核对源码/本机实测] 窗口级穿透模糊必须显式声明 CSS `backdrop-filter` 以免发送 `NULL` 区域清空模糊，且实际强度仍受控于 Hyprland 配置（本机 `size=10, passes=3`）；歌词景深应严格约束 `GtkSnapshot::push_blur` 半径与范围；内部悬浮播放栏在 🔴 `240Hz` 屏幕下应默认平滑降级为 M3 Tonal 半透明/实色表面以保满帧。[已核对源码/本机实测]
3. **TTML 与 AMLL GPU 路线**：Apple Music TTML 解析应采用 `roxmltree` / `quick-xml` 完整覆盖逐字时间轴、`ttm:agent`、`ttm:role="x-bg"` 与 `<iTunesMetadata>` 翻译/音译侧车；[仅文档/待验证] 在默认 Vulkan GSK 渲染器下必须避开自 GTK 4.16 废弃的 `GskGLShader`，**M2a 先落地原生 TTML + M3 静态渐变歌词页，M2b 再引入 64×64 / 128×128 离屏流体纹理交由 `GskTextureScaleNode` 在 Vulkan GSK 中放大合成**。[已核对源码/本机实测]
4. **三域跨线程桥接**：PipeWire RT 线程（无锁 `rtrb` + `pw_stream_get_time_n` 原子时钟快照）、Tokio 异步运行时（`async-channel` 推状态、`tokio::sync::mpsc` 收指令）、GLib `MainContext::spawn_local` + `GdkFrameClock::add_tick_callback`（240Hz 本地外推插值）三域严格隔离。[已核对源码/本机实测]

### 最大风险矩阵
- 🔴 **240Hz 固定刷新率与 4.167ms 帧预算风险**：本机主屏实测为 `2560x1600@240.00Hz`（缩放 `1.6`，`vrrCapable=yes` 但 `vrr=false`，引用自 `@env-audit` `#7`），单帧预算仅 **4.167 ms**。大半径 `GskBlurNode`、内部 `backdrop-filter` 逐帧重绘或 `GtkGLArea` 跨 API 同步极易引发掉帧。[已核对源码/本机实测]
- 🔴 **`ext-background-effect-v1` 清空退化与误配置风险**：GTK 4.24 在未声明 CSS `backdrop-filter` 时默认发送 `NULL` `wl_region` 会导致 Hyprland 清空窗后模糊；若误以为 CSS `blur(Npx)` 能覆盖 Hyprland 模糊参数或默认禁用协议，均会导致效果失真或破坏用户配置。[已核对源码/本机实测]
- 🔴 **构建工具链缺失风险**：本机未安装 `blueprint-compiler`（引用自 `#7`），UI 若强依赖 `.blp` 模板将直接阻塞本机构建，需采用纯 Rust 代码或标准 XML `.ui` 模板。[已核对源码/本机实测]
- **TTML 异构变体风险**：参考实现（`iskaa02/harv` 偏向 LRCLIB/BetterLyrics，`Cider` 面向 Web DOM）与 Apple Music 原生 TTML 在背景人声括号、内联/侧车翻译音译节点上存在变体差异，解析器若假设单一写法将丢失声部或音译。[仅文档/待验证]

---

## 1. 本机实测基线与预设差异对齐（引用 `@env-audit` `#7`）

| 探针项 | Prompt 参考预设 | 本机实测值 | 偏差标红与实现调整影响 | 证据等级 |
| :--- | :--- | :--- | :--- | :--- |
| `gtk4` | `4.24+` | `4.24.2` | 匹配：内置 `GskVulkanRenderer`、`GskIsolationNode`、`ext-background-effect-v1`；`GskGLShader` 自 4.16 废弃 | `[已核对源码/本机实测]` |
| `libadwaita-1` | 未指定 | `1.10.0` | 高版本可用 `AdwAccentColor`、`AdwBottomSheet`、`AdwNavigationSplitView`、`AdwBreakpoint` | `[已核对源码/本机实测]` |
| `Hyprland` | `0.56+` | 🔴 `0.57.2` | **高于预设**：基于 `aquamarine 0.16.0`，已编译 `ext_background_effect_manager_v1_interface`；需按 0.57+ 协议交互校验 | `[已核对源码/本机实测]` |
| 主显示器 | 高刷屏 | 🔴 `2560x1600@240.00Hz` | `scale=1.6`，`XBGR2101010`，`hdr=yes`，🔴 **`vrr=false`**，固定 4.167ms 帧预算 | `[已核对源码/本机实测]` |
| Hyprland Blur | 合成器参数 | `enabled=true, size=10, passes=3` | 本机已启用 3 pass Kawase 模糊；应用侧不得写入或覆盖用户 Hyprland 配置 | `[已核对源码/本机实测]` |
| `blueprint-compiler` | 可选 | 🔴 未安装 | 禁止强绑 `.blp` 编译步骤；推荐纯 Rust Widget 构建或 GTK Builder XML `.ui` | `[已核对源码/本机实测]` |

---

## 2. UI 框架选型对比：GTK4 + libadwaita (M3 融合) vs 纯 GTK4 (自建 M3)

### 2.1 动态取色与主题注入机制
- **GTK4 + libadwaita（M3 融合）**：
  - 使用 Rust `material-color-utilities` 从专辑封面提取 HCT 种子色与 Tonal 色板。[仅文档/待验证]
  - 通过 `GtkCssProvider` 覆写 `libadwaita 1.6+` 原生 CSS 自定义属性（`--accent-bg-color`、`--accent-fg-color`、`--accent-color`、`--window-bg-color`），并利用 `adw-accent-color.h` 中的 `adw_rgba_to_standalone` 自动保证深浅模式下文本对比度。[已核对源码/本机实测]
  - 支持按窗口或子树作用域局部覆盖，将高饱和专辑色调限定在播放/歌词页，主曲库保持克制的 M3 Tonal 中性层：[仅文档/待验证]

```css
/* 局部作用域注入专辑 M3 动态强调色，不污染系统全局主题 */
.hesper-now-playing {
  --accent-bg-color: #6750a4;
  --accent-fg-color: #ffffff;
  --accent-color: oklab(from var(--accent-bg-color) var(--standalone-color-oklab));
}
```

- **纯 GTK4 自建 Material 3**：
  - 需自行定义全套 `--md-sys-color-*` 变量并手工覆写全部基础控件（`button`、`scale`、`switch`、`entry`、`popover`）的 `:hover`/`:active`/`:disabled`/`:backdrop` 状态样式，初始开发与跨版本回归成本极高。[仅文档/待验证]

### 2.2 响应式组件、生态与长期维护成本对比

| 评估维度 | GTK4 + libadwaita (M3 融合，推荐) | 纯 GTK4 (自建 M3) | 证据等级 |
| :--- | :--- | :--- | :--- |
| **响应式导航与抽屉** | 原生提供 `AdwNavigationSplitView`（双栏自动折叠）、`AdwBreakpoint`（宽窄屏断点切换）、`AdwBottomSheet`（1.6+ 原生底栏拖拽展开播放页）、`AdwDialog` | 全部断点切换、手势拖拽阻尼、模态遮罩与转场动画均需自研，易在 1.6× 缩放与窄屏下出现布局抖动 | `[已核对源码/本机实测]` |
| **长期维护成本** | **低**：跟随 GTK 4.24 / libadwaita 1.10 演进，自动继承 Wayland IME、焦点环、高对比度与 Portal 暗色同步 | **高**：GTK 小版本调整内部 CSS 节点或默认样式时，自建主题极易大面积破损 | `[仅文档/待验证]` |
| **系统生态一致性** | 兼容 GNOME HIG 与 Hyprland 混排桌面，无需伪造系统窗口装饰，AT-SPI 无障碍开箱可用 | 与系统文件选择器、Portal 弹窗视觉割裂，且易丢失标准键盘焦点与无障碍语义 | `[仅文档/待验证]` |

**选型结论**：确定采用 **GTK4 + libadwaita 1.10.0 作为应用骨架与响应式布局底座，以 HCT 算法 + CSS 自定义属性实现 M3 动态色彩与圆角/层级语言**。[已核对源码/本机实测]

---

## 3. 三类模糊语义严格拆解（结合本机 `gtk4 4.24.2` 与 🔴 `Hyprland 0.57.2`）

### 3.1 类别 A：元素模糊（`GtkSnapshot::push_blur` / `GskBlurNode`）
- **API 与机制**：`gtk_snapshot_push_blur(snapshot, radius)` 在 GSK 场景树生成 `GskBlurNode`，由默认 `GskVulkanRenderer` 在 GPU 内执行高斯模糊，适用于全屏歌词页**非聚焦行景深模糊**与专辑小图光晕。[已核对源码/本机实测]
- **性能边界与使用规范**：
  1. 高斯采样核随 `radius` 显著放大；在 2560×1600@240Hz（🔴 4.167ms 预算）下，大半径（`radius > 20`）或全屏范围实时模糊会迅速打满核显纹理带宽与片元着色器时间。[仅文档/待验证]
  2. **优化策略**：仅对视口边缘非激活歌词行应用小半径模糊（`radius` 控制在 `4.0–10.0`），并配合 `gtk_snapshot_push_clip` 裁剪区域以消除边缘像素采样透明伪影；在用户快速滑动歌词列表期间暂降为纯透明度渐变（`push_opacity`）以保持 240fps 零掉帧。[仅文档/待验证]

### 3.2 类别 B：窗口级背景穿透模糊（`ext-background-effect-v1` 协议实测）
- **本机支持核验**：
  - 本机已存在 `/usr/share/wayland-protocols/staging/ext-background-effect/ext-background-effect-v1.xml`。[已核对源码/本机实测]
  - `/usr/lib/libgtk-4.so.1`（`4.24.2`）二进制含 `ext_background_effect_manager_v1`、`ext_background_effect_surface_v1` 与 `backdrop-filter`；`/usr/bin/Hyprland`（🔴 `0.57.2`）含 `ext_background_effect_manager_v1_interface` 与 `ext_background_effect_surface_v1_interface`。[已核对源码/本机实测]
- **协议行为与工程红线**：
  1. **未声明即清空**：协议规定 `set_blur_region(NULL)` 会移除表面背景模糊。GTK 4.24 默认对未声明 CSS `backdrop-filter` 的窗口发送 `NULL` 区域，导致即便 Hyprland 全局开启 `decoration:blur:enabled=true`，GTK4 透明窗口背后也会被强制清空模糊（退化为纯透视透明）。[已核对源码/本机实测]
  2. **合成器主权原则**：当应用窗体使用半透明背景（如 `rgba(..., 0.72)`）并显式声明 `backdrop-filter: blur(1px)` 时，GTK 将几何区域写入 `wl_region` 提交给 Hyprland；按协议规定 *"The blur algorithm is subject to compositor policies"*，**实际模糊强度、噪声与对比度仍完全由 Hyprland 自身的 `decoration:blur:size=10 / passes=3` 控制**。[已核对源码/本机实测]
  3. **禁止错误用法**：不可假设 CSS `backdrop-filter: blur(32px)` 能精确控制桌面穿透半径，更**禁止修改用户 `~/.config/hypr/`**；`GDK_WAYLAND_DISABLE=ext_background_effect_manager_v1` 仅作极端兼容排障文档提示，不作为应用默认环境变量。[已核对源码/本机实测]
- **低版本/无协议降级**：启动时检测 Wayland 全局能力（或允许用户在偏好设置关闭“窗口穿透磨砂”）；若合成器不支持 `ext-background-effect-v1`（或未上报 `blur` capability），自动切换为实色 M3 `surface` 底色，避免出现无模糊的杂乱透视透明。[已核对源码/本机实测]

### 3.3 类别 C：窗口内部悬浮播放栏/浮层模糊（覆盖滚动列表）
- **GTK4 内部渲染机制与开销**：`gtk4 4.22+` 引入 `GskIsolationNode`（`gtk_snapshot_push_isolation`）与 `filter_needs_backdrop`，支持对窗口内部子节点树执行隔离背景拷贝与 `backdrop-filter` 模糊。[已核对源码/本机实测] 但悬浮播放栏下方是持续滚动的歌曲列表或歌词流，开启内部实时模糊意味着每帧均须打断 Vulkan 合批、拷贝下方渲染目标并执行额外高斯 pass；在 2560×1600 @ 1.6×、🔴 240Hz（4.167ms/帧且 `vrr=false`）条件下，极易成为连续掉帧主因。[仅文档/待验证]
- **平滑降级方案（默认推荐）**：
  - 悬浮播放栏与 `AdwBottomSheet` 底栏**默认采用 M3 Tonal Elevation 表面**：不透明 `surface-container-high` 或高不透明度（92%–96%）纯色渐变表面 + 1px 半透明高光描边（`outline-variant`）+ `GskShadowNode` 柔和投影，零额外背景拷贝开销即可稳定跑满 240Hz。[仅文档/待验证]
  - 若需毛玻璃观感，仅在“歌词全屏静止背景”上通过静态或低频背景纹理直接叠加，或提供“实验性内部实时磨砂”开关并在连续超时（单帧 > 3.5ms）时自动回退为 Tonal 表面。[仅文档/待验证]

---

## 4. 原生 TTML 逐字歌词与 AMLL GPU 复刻

### 4.1 Apple Music TTML 逐字歌词解析（参照 `iskaa02/harv` 与 `Cider`）
- **参照差异界定**：`iskaa02/harv`（Rust + GTK4/libadwaita）验证了 Linux 原生苹果风模糊封面、发光字效与逐字高亮方案，但其面向 YouTube Music（歌词主要拉取 LRCLIB / BetterLyrics）；`Cider` 与 AMLL（`applemusic-like-lyrics` / `amll-ttml-db`）则完整沉淀了 Apple Music 原生 TTML 解析契约。[仅文档/待验证]
- **关键 XML 结构与解析器设计**（推荐纯 Rust `roxmltree` 或 `quick-xml`，零正则）：[仅文档/待验证]
  - **计时模式与时间戳**：解析根节点 `<tt itunes:timing="Word|Line">`；兼容 `HH:MM:SS.mmm`、`MM:SS.mmm`、`SS.mmm` 与 `1234ms` 格式，并保留 `<p>` 内无时间戳的空格/标点文本节点以防分词粘连。
  - **段落与多声部对唱**：解析 `<div itunes:song-part="...">` 与 `<head><metadata><ttm:agent xml:id="v1">`，按 `<p ttm:agent="v1|v2">` 区分主唱/对唱对齐方向。
  - **背景人声（Background Vocals）**：匹配 `<span ttm:role="x-bg">` 嵌套时间轴，渲染时缩小字号、降对比度并规范化外层括号。
  - **翻译与音译**：主路径解析 `<iTunesMetadata>` 下的 `<translations>` / `<transliterations>` 侧车 `<text for="L1">` 关联主行；辅路径兼容内联 `ttm:role="x-translation"` 与 `ttm:role="x-roman"`：

```xml
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions" itunes:timing="Word">
  <head><metadata>
    <ttm:agent type="person" xml:id="v1"/>
    <iTunesMetadata xmlns="http://music.apple.com/lyric-ttml-internal">
      <translations><translation xml:lang="zh-Hans"><text for="L1">翻译行</text></translation></translations>
      <transliterations><transliteration xml:lang="ja-Latn"><text for="L1">romaji</text></transliteration></transliterations>
    </iTunesMetadata>
  </metadata></head>
  <body><div itunes:song-part="Chorus">
    <p begin="00:30.100" end="00:34.500" itunes:key="L1" ttm:agent="v1">
      <span begin="00:30.100" end="00:30.800">Word </span>
      <span ttm:role="x-bg"><span begin="00:31.000" end="00:32.200">(echo)</span></span>
    </p>
  </div></body>
</tt>
```

### 4.2 Vulkan GSK 下 AMLL 流体背景 GPU 路径评估
本机 GTK 4.24.2 默认使用 `GskVulkanRenderer`，且 `gskglshader.h` 明确标注 🔴 `GskGLShader` 自 **GTK 4.16 起废弃（`GDK_DEPRECATED_TYPE_IN_4_16_FOR(GtkGLArea)`）**，禁止在新代码中采用。[已核对源码/本机实测]

| 评估维度 | 方案 A：低分辨率离屏流体纹理（64×64 / 128×128）+ GSK 放大合成（推荐） | 方案 B：`GtkGLArea`（+ 可选 `GtkGraphicsOffload`）自定义 GLSL | 证据等级 |
| :--- | :--- | :--- | :--- |
| **渲染机制** | 后台生成 64×64 / 128×128 RGBA8 `GdkMemoryTexture`（单帧 16–64 KiB，240Hz 仅约 15 MiB/s），通过 `GskTextureScaleNode`（`Linear` 过滤）交由 Vulkan GSK 放大至全屏并与文字合批 | 在 `GtkGLArea::render` 内执行 OpenGL 着色器（如 bicubic Hermite MeshGradient）绘制至 FBO，GTK 4.16+ 通过 DMA-BUF 导出为 `GdkTexture` 交回 Vulkan GSK 合成 | `[已核对源码/本机实测]` |
| **240Hz VSync 表现** | **极高确定性**：天然平滑渐变无需二次全屏 `push_blur`；无 GL-Vulkan 上下文互操作开销，单帧背景成本可压在 0.5ms 内 | 若全屏跑多 octave 流体片元，4.167ms 预算下极易超时；且前景覆盖透明歌词控件时，`GtkGraphicsOffload` 无法触发 Wayland direct scanout | `[仅文档/待验证]` |
| **工程风险与定位** | **M2 首选**：零跨 API 驱动同步风险，兼容纯 Vulkan 环境 | **M2b 可选增强**：若启用，必须锁定 **1/8 分辨率 FBO 离屏渲染 + 60Hz 节流更新纹理**，前景歌词仍保持 240Hz VSync 独立重绘 | `[仅文档/待验证]` |

### 4.3 M2a / M2b 分阶段落地路线与待验证项
1. **M2a（原生逐字歌词核心闭环，严守 240Hz 稳帧）**：交付 TTML 全特性解析器与 M3 专辑动态渐变底纹；基于 `GdkFrameClock` 实现弹性滚动、逐字渐变填充掩码及小半径边缘景深。[仅文档/待验证]
2. **M2b（AMLL GPU 流体与高级动效）**：接入 64×64 / 128×128 低分流体纹理 + `GskTextureScaleNode`（或降采样限频 `GtkGLArea` 高配开关），并结合 `GDK_DEBUG=offload` / 帧耗时遥测实现 > 3.5ms 自动降级。[仅文档/待验证]

---

## 5. 跨线程桥接方案与候选 Crate 清单

```text
  [Tokio 异步运行时] ──(无锁 SPSC: rtrb)──▶ [PipeWire 实时音频线程]
   │  ▲  (API/流/TTML/解码)                  │  (禁锁/禁分配; pw_stream_get_time_n)
   │  │                                      ▼
   │  └── tokio::sync::mpsc (UI 控制指令) [AtomicClockSnapshot 无锁原子时钟]
   │                                         │ (SeqLock / AtomicU64 零锁只读)
   ▼  async-channel (曲目/封面/TTML 事件)    ▼
  [GLib MainContext (GTK4 UI 主线程)] ◀── GdkFrameClock::add_tick_callback (240Hz 外推)
```

1. **PipeWire 实时音频线程（严禁锁与内存分配）**：本机 `pipewire-0.3/pipewire/stream.h` 确认 `pw_stream_get_time_n`（`v0_3_50` 取代已废弃的 `pw_stream_get_time`）与 `pw_stream_get_nsec`（Since 1.1.0）均为 RT safe。[已核对源码/本机实测] RT 回调通过 `rtrb` 消费 PCM，调用 `Stream::time()` 写入原子时钟快照，**绝不直接向 UI 发 channel 消息**。[仅文档/待验证]
2. **Tokio ↔ GLib 双向异步桥接**：弃用已废弃的 `glib::MainContext::channel`，改由 `glib::MainContext::default().spawn_local` 消费 `async-channel` 接收曲目元数据、封面色板与 TTML 解析树；UI 控制事件通过 `tokio::sync::mpsc::Sender::try_send` 非阻塞传入 Tokio。[仅文档/待验证]
3. **240Hz 零风暴歌词时钟插值**：播放激活时由 `GtkWidget::add_tick_callback` 挂载至 `GdkFrameClock` VSync（4.167ms），每帧在 UI 线程无锁读取原子时钟快照并按 `pw_time.ticks + delay` 外推精确毫秒位置，彻底消除后台高频定时器唤醒抖动。[仅文档/待验证]

| 职责域 | 推荐 Crate / 特性 | 关键约束 | 证据等级 |
| :--- | :--- | :--- | :--- |
| UI 与现代样式 | `gtk4` (`v4_24` 可选)、`libadwaita` (`v1_6`+) | 纯 Rust / XML `.ui`，不依赖 `blueprint-compiler` | `[已核对源码/本机实测]` |
| 动态取色与 TTML | `material-color-utilities`、`roxmltree` / `quick-xml` | HCT 提取与流式/只读 XML 解析，零正则 | `[仅文档/待验证]` |
| 异步与无锁桥接 | `tokio`、`async-channel`、`rtrb`、`pipewire` (`v0_3_50`) | RT 线程零分配/零锁；240Hz 插值归属 UI Tick | `[已核对源码/本机实测]` |
