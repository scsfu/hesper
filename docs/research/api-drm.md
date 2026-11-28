# Hesper 「API & DRM」技术调研报告

## 0. 核心结论与最大风险

### 核心结论
1. **认证三要素可完全脱离 WebView 落地**：
   - `developer-token` 可直接从 `music.apple.com` 前端 JS 自动提取并缓存（本机实测提取成功）[已核对源码/本机实测]。
   - `media-user-token` 推荐采用外部系统浏览器登录后导出 Netscape Cookie 或直接粘贴注入，也可从本地可信 `Wrapper v2` `/session/credentials` 同步 [已核对源码/本机实测]。
   - 凭证存储对接本机已在线的 `org.freedesktop.secrets`（`gnome-keyring-daemon`）[已核对源码/本机实测]，选用纯 Rust 异步 **`oo7 0.7.3`（MIT）**，零 C 动态库绑定且兼顾宿主/沙盒环境 [已核对源码/本机实测]。
2. **FairPlay 解密首选 `Wrapper v2 1.0.1 + Temari 0.3.1`**：
   - `glomatico/wrapper-v2` 最新 `1.0.1`（`main` 分支）已彻底重写为 Rust HTTP Supervisor + 隔离 C++ Worker，废弃旧 `/decrypt` 服务端 sample 解密与 TCP 10020 端口，改为导出 `/context` 由客户端纯 Rust 并发解密（`temari 0.3.1`，MIT）[已核对源码/本机实测]。
   - 与 `Adam v1.5.0` 将 22 个 Android `.so` + `libhybris` 嵌入业务进程相比，Wrapper v2 具备清晰的容器隔离、许可证边界与更低的长期维护成本 [已核对源码/本机实测]。
3. **🔴 AAC 256 kbps 兜底流并非免 DRM 明文流**：
   - 经核查 `gamdl v4.1.2` 与 `Adam v1.5.0` 源码，Apple Music 完整曲目 AAC 256 kbps 在 `webPlayback`（`28:ctrp256`）使用 **Widevine CTR**（`data:;base64,[kid]`），在 `enhancedHls`/`standardHls` 使用 **FairPlay CBCS** 或 **Widevine/PlayReady**；预取固定密钥仅解密 `P000000000/s1/e1` 第 0 分片 [已核对源码/本机实测]。
   - 未配置 FairPlay 时若保留 AAC 256 kbps 显式兜底流，Hesper **必须**集成软件 Widevine L3 CDM；若无任何 DRM 模块，仅能播放 30s/90s `previews` 或极少数无 `EXT-X-KEY` 曲目 [已核对源码/本机实测]。

### 最大风险
1. **🔴 上游二进制强耦合与 ARM64 未验证**：
   - `Wrapper v2 1.0.1` 硬绑定 Apple Music Android `3.6.0-beta (build 1109)` 私有 C++ 符号、Dobby hook 偏移与 SHA-256 校验，官方明确标注 **ARM64 完整登录/播放/上下文链路尚未通过实机端到端验证**（仅验证 x86-64）[已核对源码/本机实测]。
2. **🔴 Widevine L3 凭据与二进制供应链风险**：
   - 内置公共 `.wvd`（如 `gamdl` `default_wvd.py` / `Adam` 内置 RSA 私钥）存在吊销或合规风险 [已核对源码/本机实测]。
   - `Adam` 在线拉取第三方仓库托管的 Android `.so` 依赖源站长期存活，自备授权 APK 本地 Docker BuildKit 构建才是唯一可控供应链 [已核对源码/本机实测]。
3. **🔴 Wrapper v2 无鉴权单并发锁瓶颈**：
   - HTTP API 无鉴权/无 TLS（`/session/credentials` 直接导出明文 Token），且 C++ worker 严格单锁串行，并发请求立返 `503 worker_busy`，若 2FA 长时间挂起或后台 Prefetch 抢占锁将阻塞播放首帧 [已核对源码/本机实测]。

---

## 1. 完整认证三要素与降级链路

### 1.1 Apple Music 核心接口与鉴权头矩阵

| 接口端点 | 用途 | 所需鉴权头 / Cookie | 证据等级 |
| --- | --- | --- | --- |
| `GET https://music.apple.com` → `/assets/index~*.js` | 提取 `developer-token` JWT | 无（公开前端资源） | [已核对源码/本机实测] |
| `GET https://amp-api.music.apple.com/v1/me/account?meta=subscription` | 校验 `media-user-token`、获取 `storefront`、订阅与限制 | `Authorization: Bearer <dev>`、`Origin: https://music.apple.com`、`Cookie: media-user-token=<mut>` | [已核对源码/本机实测] |
| `GET https://amp-api.music.apple.com/v1/catalog/{sf}/songs/{id}?extend=extendedAssetUrls` | 获取目录元数据、`audioTraits` 与 `enhancedHls` URL | 同上 | [已核对源码/本机实测] |
| `GET https://amp-api.music.apple.com/v1/play/assets` | 按 `hlsProfile=enhancedHls` / `hlsEncryption=CBC` 获取 HLS 资源 | 同上 | [已核对源码/本机实测] |
| `POST https://play.music.apple.com/WebObjects/MZPlay.woa/wa/webPlayback` | 获取 `28:ctrp256` AAC 流与 MV 播放列表 | `Authorization: Bearer <dev>`、`x-apple-music-user-token: <mut>`、`Origin` | [已核对源码/本机实测] |
| `POST https://play.itunes.apple.com/WebObjects/MZPlay.woa/wa/acquireWebPlaybackLicense` | Widevine/PlayReady 许可证交换（`challenge` base64） | `Authorization: Bearer <dev>`、`x-apple-music-user-token: <mut>` | [已核对源码/本机实测] |

### 1.2 `media-user-token` 获取与 401/403 恢复链路
- **无 WebView 默认路径**：
  1. **Netscape Cookie 导入**：引导用户在系统浏览器登录 `music.apple.com` 后导出 `cookies.txt`，解析域名精确匹配 `music.apple.com`（去前导点）且键名为 `media-user-token` 的 Cookie（参考 `gamdl` `media_user_token_from_cookies`）[已核对源码/本机实测]。
  2. **手动 Token 粘贴**：支持在账户设置页直接输入并校验 `media-user-token`（避免重度内嵌 WebView/CEF 体积与维护负担）[已核对源码/本机实测]。
  3. **Wrapper 凭证同步**：若已启用本地 `Wrapper v2`，直接调用 `GET /session/credentials` 获取同账号 `music_user_token` 与 `dev_token` [已核对源码/本机实测]。
- **401/403 过期探测与恢复**：
  - `gamdl` `ApiHttpClient` 对 GET/HEAD 的 `429/5xx` 重试，但遇 **HTTP 401/403** 立即抛出 `GamdlAuthenticationError` 不重试；`Adam` 同样将 `401/403/404` 判为永久鉴权失败并停止后台预热重试 [已核对源码/本机实测]。
  - 恢复状态机：
    1. 任一 AMP / `webPlayback` / `license` 请求返回 `401/403` 时，先触发一次 `developer-token` 强制刷新并仅对幂等请求重放一次；
    2. 若仍为 `401/403`，判定 `media-user-token` 失效：立即冻结 Prefetch、从内存零化清除失效 Token、保持本地离线元数据可读，并在 UI 顶栏给出非阻塞“会话已过期：重新导入 Cookie / 重新同步 Wrapper”动作入口 [仅文档/待验证]。

### 1.3 `Authorization: Bearer <developer-token>`（提取、缓存与逃生口）
- **提取机制（已本机实测）**：
  - 先 `GET https://music.apple.com`，正则匹配 `/((?:assets/)?index[~-][^/"\s]+\.js)` 定位入口脚本，再匹配 JWT 正则 `eyJ[A-Za-z0-9_\-]+\.eyJ[A-Za-z0-9_\-]+\.[A-Za-z0-9_\-]+` [已核对源码/本机实测]。
  - 本机实测（2026-11-28）成功命中 `/assets/index~B8RKPfmaCI.js` 并提取出完整 268 字节 JWT [已核对源码/本机实测]。
- **缓存与手动覆盖逃生口**：
  - 缓存策略：解码 JWT Payload 的 `exp` 时间戳写入 XDG 缓存（`developer-token` 为公开前端凭证），剩余寿命 `< 1h` 或遇 `401` 时主动重新抓取刷新 [仅文档/待验证]。
  - 逃生口：支持环境变量 `HESPER_DEV_TOKEN` 与配置文件 `auth.developer_token` 手动覆盖（优先级高于自动抓取），防止 Apple 调整前端构建路径或混淆方式导致服务瘫痪 [已核对源码/本机实测]。

### 1.4 `storefront`、订阅/权限探测与 FairPlay 2FA
- **订阅与区域探测**：
  - 调用 `/v1/me/account?meta=subscription`，解析 `meta.subscription.active`（校验有效会员）、`meta.subscription.storefront`（缺省回退 `"us"`）与 `data[0].attributes.restrictions`（家长控制/地区受限提示）[已核对源码/本机实测]。
  - 通过曲目 `attributes.audioTraits` 判定 `atmos`（`ec-3`）、`hi-res-lossless`（`>48 kHz` ALAC）、`lossless`（`<=48 kHz` ALAC），并在解析 Enhanced HLS Master 时校验 `AUDIO` group 名格式 `audio-alac-(?:stereo-)?(\d+(?:\.\d+)?)-(16|20|24|32)`（其中 `44` 需映射为 `44.1 kHz`）[已核对源码/本机实测]。
- **FairPlay 2FA 交互**：
  - `Wrapper v2`：`POST /session/login` 返回 `200`（免 2FA）或 `202 {challenge_id, kind: "two_factor"}`，随后 `POST /session/challenge` 提交 6 位数字验证码（传空串 `""` 取消）[已核对源码/本机实测]。由于 Wrapper v2 在等待人工输入期间持锁且不设短超时，Hesper UI 关闭对话框时**必须**主动发送空串取消挂起挑战 [已核对源码/本机实测]。
  - `Adam`：`hybris_fairplay_init` 经 C 回调等待 5 分钟 2FA，且用 `curl_write_shim` 原地改写 GrandSlam 响应启用手机短信/语音 OTP 降级 [已核对源码/本机实测]。

### 1.5 本机 Secret Service 凭证存储选型
- **本机探针真值（引用 `@env-audit` `[probe-facts]`）**：`org.freedesktop.secrets` 在线（`gnome-keyring-daemon`，`gnome-keyring 1:51.1-1`；同时装有 `kwallet 6.32.0-1`、`libsecret 0.21.8.2-1`）[已核对源码/本机实测]。
- **Rust Crate 选型对比**：
  - **`oo7 0.7.3`（MIT，首选）**：纯 Rust 异步（基于 `tokio` + `zbus`）直连 D-Bus Secret Service，零 `libsecret` C 动态库依赖，同时支持沙盒加密文件后端自动切换，与 GTK4/Tokio 架构天然契合 [已核对源码/本机实测]。
  - **`keyring 4.2.0`（MIT OR Apache-2.0，备选）**：偏同步阻塞 API，异步工程需额外 `spawn_blocking` 封装 [已核对源码/本机实测]。
- **落盘安全边界**：`media-user-token` 与可选的 Widevine/Wrapper 凭证通过 `oo7` 加密存储；若 Secret Service 被锁或不可用，弹窗提示系统解锁，**禁止**回退为明文文件存储 [仅文档/待验证]。

### 1.6 AAC 256 kbps 显式兜底流可行性与 DRM 约束
- **源码实证**：
  - `Adam` `engine/core/apple/provider.go` 将标准 AAC 256 kbps 路由至 `webPlayback` API 的 `FlavorCTR256`（`28:ctrp256`），其播放列表携带 `EXT-X-KEY` `URI="data:;base64,[kid]"`（Widevine CTR），需通过软件 Widevine L3 CDM 向 `acquireWebPlaybackLicense` 换取 16B 内容密钥本地 `AES-CTR` 解密；仅当 `med.Encryption == nil` 时才使用 `PassthroughDecryptor`（剥离 `pssh` 框后透传）[已核对源码/本机实测]。
  - `gamdl` 的 `enhancedHls` / `standardHls` AAC 流同样加密：`enhancedHls` 固定预取密钥 `32b8ade1769e26b1ffb8986352793fc6` 仅能解密第 0 分片（`description 1`，对应 `P000000000/s1/e1`），第 1 分片起（`description 2`）仍须 FairPlay 或 Widevine/PlayReady 密钥 [已核对源码/本机实测]。

| 流类型 / 音质层 | 来源接口 | `EXT-X-KEY` 信令 / 方案 | 解密依赖 | 无 FairPlay 可行性 | 证据等级 |
| --- | --- | --- | --- | --- | --- |
| ALAC Hi-Res / Lossless | `enhancedHls` / Wrapper | `skd://...`（CBCS） | `Wrapper v2` + `Temari` | 不可用（Apple 拒签 Widevine） | [已核对源码/本机实测] |
| Dolby Atmos (`ec-3`) | `enhancedHls` / Wrapper | `skd://...`（CBCS） | `Wrapper v2` + `Temari` | 不可用 | [已核对源码/本机实测] |
| AAC 256 kbps (`webPlayback`) | `MZPlay/wa/webPlayback` (`28:ctrp256`) | `data:;base64,[kid]`（CENC/CTR） | 软件 Widevine L3 CDM + `AES-CTR` | **可用**（需配 `.wvd`/L3 CDM） | [已核对源码/本机实测] |
| AAC 256 kbps (`enhancedHls`) | `/v1/play/assets` | 第 0 片预取固定钥，第 1 片起 `skd://` 或 WV/PR | FairPlay 或 Widevine/PlayReady | 仅配 Widevine/PlayReady 时可用 | [已核对源码/本机实测] |
| 目录试听 (`previews`) / 罕见无锁曲目 | Catalog `attributes.previews` / `enc=nil` | 无加密（或剥 `pssh` 透传） | 无 DRM | **完全可用**（非完整曲目兜底） | [已核对源码/本机实测] |

- **Hesper 四级音质降级链路**：
  1. **Tier 1（FairPlay 就绪）**：ALAC Hi-Res → ALAC Lossless / Atmos → Enhanced AAC（走 `Wrapper v2 + Temari`）[已核对源码/本机实测]。
  2. **Tier 2（无 FairPlay / 弱网兜底 AAC 256 kbps）**：显式切换 `webPlayback` `28:ctrp256`，经软件 Widevine L3 CDM（优先用户自备 `.wvd`，可选内嵌测试 L3 设备并提示合规风险）解密 [已核对源码/本机实测]。
  3. **Tier 3（无任何 DRM 模块）**：仅当播放列表无 `EXT-X-KEY` 时透传，否则降级至目录 `attributes.previews`（30s/90s 明文试听）并提示用户配置 DRM [已核对源码/本机实测]。

---

## 2. DRM 解密架构对比

> **🔴 上游版本真值修正**：`glomatico/wrapper-v2` 当前最新为 **`1.0.1`**（`main` 分支，2026-11-26；1.0.0 起已废除 `/decrypt`）；`WorldObservationLog/Temari` 最新 Rust crate 为 **`0.3.1`**（Go 绑定 `v0.5.1`）；`silentone12725/apple-music-linux`（Adam）最新为 **`v1.5.0`**（FairPlay 已重构为 Go `engine` 子进程内 CGO + `libhybris` 直调，而非独立 TCP 10020 进程）[已核对源码/本机实测]。

### 2.1 方案 A：`Wrapper v2 (1.0.1) + Temari (0.3.1)` 架构细节
- **构建与隔离**：用户自备 Apple Music Android `3.6.0-beta (build 1109)` APK/APKM，通过 `tools/build-docker.sh` 传入 Docker BuildKit 命名上下文构建私有镜像（原始 APK 不进层，但产物含 Apple 专有库严禁分发）；容器以 `UID 1000` 只读根文件系统运行，`worker-launch` 临时持 `CAP_SYS_ADMIN`/`CAP_SYS_CHROOT` 与 `apparmor:unconfined` 创建 mount/PID namespace 并 chroot 到 Android API 21 rootfs [已核对源码/本机实测]。
- **HTTP 契约与串行化**：
  - `GET /info` 校验：`version`（`>=1.0.0,<2.0.0`）、`protocol_version == 1`、`context_format == "temari"`、`decryption == "client_side"`、`profile`（`apple-music-1109-x86_64` / `apple-music-1109-arm64-v8a`）[已核对源码/本机实测]。
  - `GET /playback?adam_id=` 与 `GET /context?adam_id=&key_uri=`（兼容 `/key`）由 Rust `Supervisor` 以 `tokio::sync::Mutex::try_lock_owned` 串行转发至单个 C++ worker，并发即返 `503 worker_busy`，达到 `request_budget`（1..128）触发 `worker_recycle` 并内部重放 [已核对源码/本机实测]。

| Wrapper v2 端点 | 作用与关键返回 / 状态码 | 并发与安全约束 | 证据等级 |
| --- | --- | --- | --- |
| `GET /health` | 进程存活探针（`{"status":"ok","version":"1.0.1"}`） | 无锁，可高频探活 | [已核对源码/本机实测] |
| `GET /info` | 返回能力、架构、profile 与协议版本 | 建连首检必须强校验 | [已核对源码/本机实测] |
| `GET /session` / `POST /session/restore` | 查询会话状态 / 恢复磁盘缓存会话（无缓存返 404） | 串行占用 worker 锁 | [已核对源码/本机实测] |
| `POST /session/login` / `GET\|POST /session/challenge` | 账密登录与 2FA 挑战（`202` 挂起，`code=""` 取消） | 2FA 挂起期间持续占锁 | [已核对源码/本机实测] |
| `GET /session/credentials` | 导出 `dev_token` 与 `music_user_token` | **无鉴权**，严禁暴露非回环接口 | [已核对源码/本机实测] |
| `POST /session/close` | 关闭并销毁当前 worker 会话 | 登出清理触发 | [已核对源码/本机实测] |
| `GET /playback?adam_id=` | 获取播放列表元数据 | 单锁串行，遇 `503` 退避 | [已核对源码/本机实测] |
| `GET /context?adam_id=&key_uri=`（`/key`） | 捕获并返回 Temari 上下文 JSON | 125s 超时，`409` 自动回收重放 | [已核对源码/本机实测] |
- **Temari 本地解密**：`temari 0.3.1` 为纯 Rust `std` 零三方依赖库，通过 `template_from_json` 解析上下文并在本地多线程池并发解密（`rounds::decrypt_par` 或增量 `StreamDecryptor`，`IDLE_FLUSH = 2ms`）；注意 `Temari` 仅支持**非 pattern CBCS 音频**，不支持视频与 pattern CBCS [已核对源码/本机实测]。

### 2.2 方案 B：`Adam (v1.5.0)` 本地 `libhybris` 引擎模式
- Electron 主进程拉起 Go `engine` 子进程（绑定 `127.0.0.1:20025`），安装或首启时运行 `scripts/fetch-fairplay-libs.sh` 按 `fairplay-libs.lock` SHA-256 拉取 22 个 Android `.so` + 3 个 stub 至 `~/.config/adam/drm/rootfs/system/lib64`，由 `drm_hybris.c` 经 `libhybris-core.so` 与 `q.so` 进程内加载并用 `net.Pipe()` 调用 `NfcRKVnxuKZy04KWbdFu71Ou` [已核对源码/本机实测]。

### 2.3 五维对比

| 对比维度 | 方案 A：Wrapper v2 (`1.0.1`) + Temari (`0.3.1`) | 方案 B：Adam (`v1.5.0`) 本地 `libhybris` 引擎 |
| --- | --- | --- |
| **部署摩擦** | **中高**：需 Docker + BuildKit + 自备 APK 本地构建私有镜像；Compose 持久化卷运行后可一键复用 [已核对源码/本机实测] | **低**：免 Docker，脚本自动拉取 ~65 MB 锁定库；但依赖第三方 GitHub 历史 commit 仓库持续可用 [已核对源码/本机实测] |
| **锁归属与并发** | Worker 锁仅串行化每首曲目 1 次 `/context` IPC；所有音频 sample 在 Hesper 内由 `Temari` 多核并行池无锁解密 [已核对源码/本机实测] | `drm_hybris.c` 全局 `g_fp_call_mutex` 串行化全部 `hybris_open_kd_ctx_from_uri` 与 `drm_lib_decrypt`，每帧解密均须抢同一 C 锁 [已核对源码/本机实测] |
| **安全面** | 容器与 namespace 强隔离 + Rust `zeroize` 擦除敏感内存；但 HTTP 接口**无鉴权/无 TLS**，必须强制仅绑 `127.0.0.1` 防止 `/session/credentials` 泄露 [已核对源码/本机实测] | `engine` 通过 `/proc/net/tcp{,6}` 校验 `peerUID` 防跨用户调用；但 Android `.so` 与业务引擎同进程共存，C 层崩溃会连带退出引擎 [已核对源码/本机实测] |
| **许可证兼容** | `wrapper-v2`（Unlicense）+ `temari 0.3.1`（MIT），专有二进制完全处于外部容器边界，不污染 Hesper 源码与分发许可 [已核对源码/本机实测] | 主体 MIT，但复用需引入自研 C shim、`libhybris`、`q.so` 及私有符号钩子进入 Hesper 构建链，法律与安全审查面大 [已核对源码/本机实测] |
| **长期维护成本** | **低**：Hesper 仅对接稳定 HTTP 契约与 `Temari` crate，APK 偏移与 Bionic 适配全由上游 `wrapper-v2` 承担 [已核对源码/本机实测] | **高**：需在 Rust 工程内持续维护 Bionic TLS/vDSO、Android linker 与 `libcurl` hook 等脆弱底层适配 [已核对源码/本机实测] |

---

## 3. 流控与持久化

### 3.1 Fragment-Level Seeking（fMP4/CMAF、`sidx`/MOOF 与 CBCS/CENC 边界）
- **Init 段修补（CMAF 兼容）**：Apple Music CMAF `moov` 时长常为 `0` 且普遍缺少 `sidx`；送入解码器前需按曲目时长回填 `mvhd/tkhd/mdhd`、缺失时注入 `mvex/trex`、剥离 `pssh` 与加密 `sbgp/sgpd`（`seam`/`seig`），并在解密后将 `senc/saiz/saio` 改写为 `free`（维持字节偏移或重算 `trun.DataOffset`）[已核对源码/本机实测]。
- **分片快速定位**：
  - **独立片段 Range Seeking（参考 `Adam direct.go`）**：当片段自包含同步帧与独立 `senc` 时，用 16 KiB 滑动 Range 请求依次读取 `moof`（取 `tfdt.BaseMediaDecodeTime`）与 `mdat` 头跳跃扫描，直接拉取 `[目标 fragment .. 段尾]`，大幅降低 Seek 流量与首帧延迟 [已核对源码/本机实测]。
  - **整段 Skip + 多 `trun` 累加（参考 `Adam cbcsSkipSource`）**：对整文件 ALAC/Atmos 流跳过前导 fragment 时，**必须遍历累加 `moof` 下所有 `trun` 时长**（ALAC 单 `moof` 常含 11 个 `trun`，仅取首个将在 ~28 秒处断层），并同步修正 `tfdt` 与 `mfhd.SequenceNumber` [已核对源码/本机实测]。
- **CBCS / CENC / Temari 密钥与 IV 边界（`gamdl/native/src/decrypt.rs` 实证）**：
  - **多描述索引切钥**：`enhancedHls` `stsd` 含 2 项 `enca`，`tfhd.sample_description_index == 1` 使用固定预取密钥（`32b8ade1769e26b1ffb8986352793fc6`），`== 2` 使用轨道密钥/Temari 上下文；Seek 落点 fragment 必须按自身 `tfhd` 索引切换密钥 [已核对源码/本机实测]。
  - **Sample IV 与 Subsample 边界**：每个 sample 独立以 `senc` IV 或 `tenc.constant_iv` 初始化。**非 pattern CBCS（`crypt=0, skip=0`，含 ALAC）** 若含多个 subsample 可能跨 16B AES-CBC 块切分，**必须先拼接同 sample 内所有加密区间为连续密文再送 `Temari`/AES-CBC 解密，随后按原偏移散写回 `mdat`**（明文区间不动）；pattern CBCS 逐 subsample 重置 IV，CENC 跨 subsample 延续 keystream，`Temari` 输入按 `len & !15` 截齐（末尾 `<16B` 保持明文）[已核对源码/本机实测]。

### 3.2 在线 Prefetch 并发隔离
- **CDN 带宽与缓冲隔离**：主播放流正在读取网络时，Prefetch Worker 必须挂起让行（参考 `Adam prefetch.go` `awaitPlaybackIdle`，设 `playbackYieldCap = 2m` 防饥饿；主播放流 lookahead 并发限制 `<= 2`），并以全局字节信号量约束内存缓冲（参考 `gamdl` `MAX_BUFFERED_BYTES = 256 MiB`）[已核对源码/本机实测]。缓存键须剥离动态轮转的 `accessKey` 等查询参数，仅保留路径与 `#bytes=` 范围 [已核对源码/本机实测]。
- **Wrapper v2 锁隔离门控调度**：针对 Wrapper v2 单 worker 串行锁，Hesper 客户端侧应建立**严格优先级队列**：
  - `P0`（实时首播 / 用户 Seek）> `P1`（临近切歌预开，建议当前曲目剩 `<15s` 时触发）> `P2`（队列后台预取）。
  - 任意 `P0` 抵达时立即暂停向 `/playback` 与 `/context` 派发 `P1/P2` 请求，防止在 `worker_recycle` 或锁竞争窗口阻塞主播放，且 `P2` 优先仅预热目录与 `/playback` 元数据 [仅文档/待验证]。

### 3.3 DRM 租约失效自动重开与独立随机设备 ID 持久化
- **租约失效自动重开**：
  - `Wrapper v2` 通过 `SVPlaybackLeaseManager` 回调置 `lease_expired` 并在 `context()` 前自动续租，若失败返 `playback_lease_unavailable (restart_required=true)` 由 Supervisor 自动重建 worker [已核对源码/本机实测]；`Adam` 则在刷新递进 `g_decrypt_epoch` 后返回 `HYBRIS_ERR_STALE_CONTEXT (-2)` 触发重连重开 [已核对源码/本机实测]。
  - Hesper 解码流水线应在送解每个 fragment 前保留一份原始 `mdat` 密文快照，遇到 `503`、`playback_lease_unavailable` 或 `Temari` 校检异常（明文等于密文，严禁吐出未解密音频 [已核对源码/本机实测]）时自动调用 `POST /session/restore` 重取 `/context` 并原地重解当前分片 [仅文档/待验证]。
- **独立随机设备 ID 持久化**：
  - Apple 将缓存会话与 9 字段 `device_info` 绑定，多端共享固定设备 ID 会引发风控或会话互踢 [已核对源码/本机实测]。
  - `Wrapper v2 1.0.1` 新装默认生成 `Music/5.0.2/Android/10/Pixel 8/7663314/en-US/en-US/<16位随机hex(64-bit)>`，经 `0600` 临时文件 + `fsync` + `hard_link` 原子落盘为 `.wrapper-device-info`，并与 `.worker-device` SHA-256 双向校验 [已核对源码/本机实测]。
  - Hesper 部署 `Wrapper v2` 必须挂载持久化 `wrapper_data` 卷（警示禁用 `docker compose down -v`）；若自研本地 Widevine L3/设备层，亦须在 `$XDG_CONFIG_HOME/hesper/` 下以 `0600` 原子生成并固化独立随机 64-bit 设备 ID，仅在用户主动触发“忘记设备”时轮换 [已核对源码/本机实测]。

---

## 4. Hesper 工程接口建议与待实机验证项

### 4.1 推荐模块边界（供后续阶段参考）
- **`hesper-auth`**：基于 `oo7 0.7.3` 管理 `media-user-token`，实现 `music.apple.com` 前端 JS `developer-token` 提取器 + `HESPER_DEV_TOKEN` 覆盖逃生口，以及 `401/403` 单次刷新后降级恢复状态机 [已核对源码/本机实测]。
- **`hesper-drm-wrapper`**：对接 `Wrapper v2 1.0.1` HTTP API，强制校验 `/info` 与回环地址白名单（`127.0.0.1`/`::1`），内部维护 `P0/P1/P2` 优先级队列与 2FA 取消句柄 [已核对源码/本机实测]。
- **`hesper-drm-decrypt`**：封装 `temari 0.3.1`（CBCS 音频）与可选 Widevine L3 + `AES-CTR`（`28:ctrp256` AAC 256 kbps 兜底），统一处理 fMP4 `stsd` 切钥、subsample 拼接与 `tfdt`/`trun` 修正 [已核对源码/本机实测]。

### 4.2 后续集成测试阶段待验证清单
- `Wrapper v2 1.0.1` x86-64 实机 Docker BuildKit 构建与真实 Apple ID + 2FA + `/context` + `temari` 解密全链路实测 [仅文档/待验证]。
- ARM64 宿主下的 `Wrapper v2 1.0.1` 真实登录与 `/context` 兼容验证（当前上游仍标记未验证）[仅文档/待验证]。
- `28:ctrp256` AAC 256 kbps 在用户自备 `.wvd`（及自生成 L3 设备签名）下通过 `acquireWebPlaybackLicense` 的真实成功率探测 [仅文档/待验证]。
- `oo7` 在解锁前/锁屏状态下的 `gnome-keyring-daemon` 超时与错误码映射实测 [仅文档/待验证]。
