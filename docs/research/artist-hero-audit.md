# 艺人页 Hero 三态审计

[Issue #50](https://github.com/scsfu/hesper/issues/50) · 基线 `c43dd46` · Apple Music 中国区网页、桌面精细指针、页面滚动到顶。本文用 CSS px 和 GTK 逻辑 px。艺人素材会换季，复测时先看资源字段。

## 三态与取图

在未登录的 Chrome 中读取公开艺人页的序列化页面模型，核对页面组件、图片请求和 `ArtistExpressionHeader` 样式。入口脚本 `index~CWTSFbAeD8.js` 提供 AMP 字段到页面模型的映射，样式版本为 `ArtistExpressionHeader~V__01tNlEx.css`。这里列出网页模型可观察到的字段。AMP 原始层用本地 JSON 和请求测试覆盖，未使用个人凭据请求私有数据。

| 中国区样本 | wideArtwork | wideVideoArtwork | 桌面结果 |
| --- | --- | --- | --- |
| [Radiohead](https://music.apple.com/cn/artist/radiohead/657515)、[卡拉扬](https://music.apple.com/cn/artist/herbert-von-karajan/504189) | 无 | 无 | 圆头像 |
| [Adele](https://music.apple.com/cn/artist/adele/262836961)、[Taylor Swift](https://music.apple.com/cn/artist/taylor-swift/159260351) | sr，独立 4320×2160，头像无 vf | 无 | 独立静态 |
| [Led Zeppelin](https://music.apple.com/cn/artist/led-zeppelin/994656)、[Metallica](https://music.apple.com/cn/artist/metallica/3996865) | vf，头像推荐含 vf | 无 | 裁切静态 |
| [Nirvana](https://music.apple.com/cn/artist/nirvana/112018) | sr，头像也有 vf | 无 | 独立静态优先 |
| [Billie Eilish](https://music.apple.com/cn/artist/billie-eilish/1065981054)、[Michael Jackson](https://music.apple.com/cn/artist/michael-jackson/32940) | 无 | Fullscreen、Wide | 动态 |
| [The Beatles](https://music.apple.com/cn/artist/the-beatles/136975)、[Bob Dylan](https://music.apple.com/cn/artist/bob-dylan/462006) | 分别为 sr、vf | Fullscreen、Wide | 动态优先 |

目录请求保留原扩展并追加 `hero,keyColor`。颜色本身不能证明宽图存在。网页组件的 `uberArtwork` 是宽图展示入口，普通推广位不具备这种语义。Hesper 延用封面提色与 M3 页面色，不用 keyColor 覆盖全局主题。

| 顺序 | AMP attributes 取值 | Hesper 处理 | avatar_only / motion_artwork_url |
| --- | --- | --- | --- |
| 1 | editorialVideo 中依次找 motionArtistFullscreen16x9、motionArtistWide16x9、motionArtistSingular16x9 | 跳过空 video，只从所选变体取 previewFrame 和焦点。预览不可用时继续查静态来源 | false / Some |
| 2 | editorialArtwork.centeredFullscreenBackground | 独立静态，sr | false / None |
| 3 | hero[0].content[0].artwork 的 recommendedCropCodes 含 vf | 用 vf 请求宽图，保留裁切码 | false / None |
| 4 | 同一 hero 图，缺失时用 attributes.artwork | 600×600 头像，无图沿用占位 | true / None |

官网实测静态与视频海报为 1200×675 sr，Hesper 按已有 1440 长边桶请求 1440×810。Singular 是旧视频回退，网页模型标记 cc，Hesper 对已选 16:9 预览统一请求 sr。只有方形或竖版视频时继续查宽图。原始 artwork 宽高比、originalFlowcaseBrick、storeFlowcase、staticDetailHero、subscriptionHero、superHeroWide 均不能单独触发静态 Hero。

两个现有字段覆盖三种有效组合，解析器只在无视频且无静态图时设置 avatar_only。独立类型能排除矛盾组合，但需修改冻结契约、API、应用映射、UI 和已有构造点。此次分类只发生在艺人详情解析处，沿用字段即可，播放和缓存接口保持原样。禁用动态或等待首帧时保持视频几何。

## 尺寸与断点

W 为整窗宽，C 为实际内容宽，V 为滚动视口高，H 为 Hero 总高。官网宽窗导航占 260，Hesper 侧栏展开时占 256，收起时使用真实滚动区宽度。断点看 W，只有中小窗视频公式用 C。保持全局侧栏和货架分栏逻辑。下表中 K 为 704.66667，约为 1680 × 151 / 360。

| 项目 | W < 484 | 484 ≤ W < 1000 | 1000 ≤ W < 1260 | W ≥ 1260 |
| --- | --- | --- | --- | --- |
| 头像 H | 400 | 400 | 486 | 486 |
| 头像直径 / 上边距 | 174 / 40 | 174 / 40 | 190 / 94 | 190 / 94 |
| 头像底到单行标题顶 | 41 | 41 | 57 | 57 |
| 静态 H | 470 | 470 | W × 151 / 320 | min(K, W × 151 / 360) |
| 动态 H | 470 | 470 | max(470, C × 0.47188) | min(K, W × 0.4194444) |
| 静态图片高 | H − 20 | H − 20 | H − 20 | H − 20 |
| 视频及海报高 | 470 | 470 | max(470, H − 20) | H − 20 |
| 头像 Logo 上限 | 312×76 | 282×76 | 282×94 | 282×94 |
| 宽图 Logo 上限 | 312×104 | 282×94 | 282×94 | 282×94 |
| 羽化参考框高 | 2.2H | 3H | 3H | 3H |

静态 CSS 两个除数约为 2.119205298 和 2.3841059603。视频在 1260 以下的完整公式为 max(470, C × 0.47188)，官网 1000 以下的实际 C 使它落在下限。GTK 只在末尾四舍五入一次。1260 处两条曲线都会换基准，静态为 528.5，视频约 528.49994，差 1 个逻辑像素符合公式。

### 实测与实现对照

Chrome 视口高 700，读取 `getComputedStyle` 与 `getBoundingClientRect`。按头像 / 静态 / 动态排列。右列用同一组 W、C 代入 GTK 公式，便于隔离导航宽度差异。1259 时若 Hesper 实际 C 为 1003，动态高度为 473。

| W | 官网 C | 官网 H | Hesper 同输入 H |
| ---: | ---: | --- | --- |
| 390 | 390 | 400 / 470 / 470 | 400 / 470 / 470 |
| 483 | 483 | 400 / 470 / 470 | 400 / 470 / 470 |
| 484 | 320 | 400 / 470 / 470 | 400 / 470 / 470 |
| 760 | 502.48 | 400 / 470 / 470 | 400 / 470 / 470 |
| 999 | 739 | 400 / 470 / 470 | 400 / 470 / 470 |
| 1000 | 740 | 486 / 471.88 / 470 | 486 / 472 / 470 |
| 1200 | 940 | 486 / 566.25 / 470 | 486 / 566 / 470 |
| 1259 | 999 | 486 / 594.08 / 471.41 | 486 / 594 / 471 |
| 1260 | 1000 | 486 / 528.50 / 528.48 | 486 / 529 / 528 |
| 1440 | 1180 | 486 / 604 / 603.98 | 486 / 604 / 604 |
| 1680 | 1420 | 486 / 704.66 / 704.66 | 486 / 705 / 705 |
| 1920 | 1660 | 486 / 704.66 / 704.66 | 486 / 705 / 705 |

| 测量项 | 官网桌面 | Hesper 原行为 | 当前实现 |
| --- | --- | --- | --- |
| 首屏高度 | 宽度决定 | 静态 V − 262，动态受 V − 140 或 V − 296 限制 | 按上表。短窗允许首架在折线下 |
| 中文标题 | 42px，600，行高 50，最多两行 | 宽图 44px / 800 | 三态 42px / 600，50px 行，保留单行省略 |
| 标题与 Logo | 内容水平居中，底为 H − 95 | 宽图 Logo 占 84 高 | contain，按解码比例及可用宽度限制。加载失败显示文字 |
| 操作区 | 160×72 含顶部 16，底留 23 | 宽图间隔 14，静态底留 28 | 间隙 16，按钮组 160×56，顶 H − 79 |
| 信息 / 播放 / 收藏 | 36 / 56 / 36 | 宽图 40 / 62 / 40 | 中心横坐标 C/2 − 62、C/2、C/2 + 62，纵坐标 H − 51 |
| 首架起点 | H + 12，即播放底 + 35 | 宽图 H + 18 | 统一 H + 12。宽窗量货架标题，窄窗量首块容器 |
| 裁切 | cover，50% 0% | 静态焦点与额外 38px，视频可放大至 1.3 倍 | 各层顶部居中，静态底留 20，视频底留 min(20, H − 470) |

## 羽化、亮度与复测

官网的 tint 和 blur-frame 共用径向透明度节点，半径 0%、53%、61%、74% 分别为 0、0、0.1、0.92，之后保持末值。参考框向导航方向扩展，转换到内容坐标后圆心横向是 C/2。下表的百分比按参考框计算。

| 层 | 桌面圆心 Y | 横半径 / 纵半径 | 483 及以下 |
| --- | --- | --- | --- |
| tint | −13% | 160% / 65% | Y −3%，112% / 56% |
| blur-frame | −13% | 80% / 60% | Y −3%，112% / 56% |

GTK 用原生 GSK 径向渐变和 Alpha 遮罩。清晰层按 1 − 0.95 × tint 透出背景，柔化层按滚动进度混合径向权重。96px 长边预模糊在后台完成。官网另有底部伪元素椭圆（119% / 74%，Y −24%，67% 至 75%）及侧边实时模糊。Hesper 用末段 10% 的线性收尾，边界外扩 1px，底部提前 2px 归零，避免分数缩放接缝。保留头像的 M3 渐变和滚动淡出。独立抖动留给 #48。

移除对称黑边检测和放大补偿。正确变体与预览拥有一致的 16:9 目标，自动缩放会让片源暗部改变构图。真实编码黑边保留，顶栏亮度按同一顶部裁切及遮罩中心采样，首次分配前使用目标图高。

复测时让窗口跨过 483/484、999/1000、1259/1260 和 1680，再只改高度。检查正文起点、Logo 到达及撤销、视频首帧与暂停回退、奇数宽高下的左右和底部接缝。自动化入口为 `desktop_hero_heights_follow_the_two_distinct_web_curves`、`artist_header_geometry_matches_all_three_states`、`hero_masks_fade_radially_and_clear_the_bottom_edge` 和 `hero_alpha_mask_context_menu_density_and_lyrics_library_toggle`。
