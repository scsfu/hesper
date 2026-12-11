//! 轻量级零外部依赖国际化（i18n）模块。
//!
//! - 支持跟随系统区域设置（`LC_ALL` / `LC_MESSAGES` / `LANG`）或用户显式覆盖（英文 / 简体中文）；
//! - 提供双向词典查找，支持运行期切换语言时实时更新 GTK4/libadwaita 界面文本而无需重启。

use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

/// 持久化在 `config.toml` 中的应用语言偏好。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppLanguage {
    /// 跟随系统环境变量（`LC_ALL` -> `LC_MESSAGES` -> `LANG`）。
    #[default]
    System,
    /// 强制英文界面。
    En,
    /// 强制简体中文界面。
    ZhCn,
}

/// 实际生效的界面语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ResolvedLanguage {
    En = 0,
    ZhCn = 1,
}

impl AppLanguage {
    pub const fn to_index(self) -> u32 {
        match self {
            Self::System => 0,
            Self::En => 1,
            Self::ZhCn => 2,
        }
    }

    pub const fn from_index(idx: u32) -> Self {
        match idx {
            1 => Self::En,
            2 => Self::ZhCn,
            _ => Self::System,
        }
    }

    /// 结合当前进程环境变量解析最终生效语言。
    pub fn resolve(self) -> ResolvedLanguage {
        match self {
            Self::En => ResolvedLanguage::En,
            Self::ZhCn => ResolvedLanguage::ZhCn,
            Self::System => {
                let lc_all = std::env::var("LC_ALL").ok();
                let lc_messages = std::env::var("LC_MESSAGES").ok();
                let lang = std::env::var("LANG").ok();
                resolve_from_env(lc_all.as_deref(), lc_messages.as_deref(), lang.as_deref())
            }
        }
    }
}

/// 按 POSIX 优先级（`LC_ALL` > `LC_MESSAGES` > `LANG`）解析系统语言。
///
/// 空值或纯空白将被跳过继续检查下一优先级；`C` / `C.UTF-8` / `POSIX` 及其他非中文或非常规标签一律回退至英文。
pub fn resolve_from_env(
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> ResolvedLanguage {
    let raw = [lc_all, lc_messages, lang]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|v| !v.is_empty());

    match raw {
        Some(v) if is_chinese_locale_tag(v) => ResolvedLanguage::ZhCn,
        _ => ResolvedLanguage::En,
    }
}

fn is_chinese_locale_tag(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower == "zh"
        || lower.starts_with("zh_")
        || lower.starts_with("zh-")
        || lower.starts_with("zh.")
        || lower.starts_with("zh@")
}

static ACTIVE_LANG: AtomicU8 = AtomicU8::new(ResolvedLanguage::En as u8);

/// 设置全局生效语言（启动时与设置页切换时调用）。
pub fn set_active_language(pref: AppLanguage) -> ResolvedLanguage {
    let resolved = pref.resolve();
    ACTIVE_LANG.store(resolved as u8, Ordering::Release);
    resolved
}

/// 读取当前全局生效语言。
pub fn active_language() -> ResolvedLanguage {
    match ACTIVE_LANG.load(Ordering::Acquire) {
        1 => ResolvedLanguage::ZhCn,
        _ => ResolvedLanguage::En,
    }
}

/// 按当前生效语言翻译静态英文 `msgid`。
pub fn tr(msgid: &'static str) -> &'static str {
    tr_for(active_language(), msgid)
}

/// 按指定语言翻译静态英文 `msgid`。
pub fn tr_for(lang: ResolvedLanguage, msgid: &'static str) -> &'static str {
    match lang {
        ResolvedLanguage::En => msgid,
        ResolvedLanguage::ZhCn => CATALOG
            .iter()
            .find_map(|&(en, zh)| (en == msgid).then_some(zh))
            .unwrap_or(msgid),
    }
}

/// 双向 UI 文本翻译：若 `current` 命中中英词典中的任一侧，则返回目标语言文案。
///
/// 对于未收录的动态内容（曲目名、艺人名、歌单名、路径等）返回 `None`，确保永不误改用户数据。
pub fn translate_ui_text(current: &str, target: ResolvedLanguage) -> Option<&'static str> {
    if current.is_empty() {
        return None;
    }
    let normalized;
    let lookup = if current.contains("&amp;") {
        normalized = current.replace("&amp;", "&");
        normalized.as_str()
    } else {
        current
    };

    CATALOG.iter().find_map(|&(en, zh)| {
        if lookup == en || lookup == zh {
            Some(match target {
                ResolvedLanguage::En => en,
                ResolvedLanguage::ZhCn => zh,
            })
        } else {
            None
        }
    })
}

/// Pango Markup 场景下的双向翻译（返回文本已按需转义 `&` 为 `&amp;`）。
pub fn translate_ui_markup(current: &str, target: ResolvedLanguage) -> Option<String> {
    translate_ui_text(current, target).map(|s| s.replace('&', "&amp;"))
}

/// 静态中英界面词典（覆盖主窗口、侧边栏、设置页、账号页、播放条与全屏歌词页）。
pub const CATALOG: &[(&str, &str)] = &[
    // Navigation & Sidebar
    ("Search", "搜索"),
    ("Home", "主页"),
    ("New", "新发现"),
    ("Radio", "广播"),
    ("Library", "资料库"),
    ("Recently Added", "最近添加"),
    ("Artists", "艺人"),
    ("Albums", "专辑"),
    ("Songs", "歌曲"),
    ("Made For You", "为你推荐"),
    ("Playlists", "播放列表"),
    ("All Playlists", "全部播放列表"),
    ("Favorite Songs", "喜爱的歌曲"),
    ("Settings", "设置"),
    ("Preferences", "偏好设置"),
    ("Back to Sidebar", "返回侧边栏"),
    ("Personal Library", "个人资料库"),
    // Search / Browse / Empty States
    (
        "Search Apple Music catalog (songs, albums, playlists, artists)...",
        "搜索 Apple Music 曲库（歌曲、专辑、播放列表、艺人）…",
    ),
    ("Loading browse categories...", "正在加载浏览分类…"),
    ("Browse Categories", "浏览分类"),
    ("No Results Found", "未找到匹配结果"),
    (
        "Try another artist, album, playlist, or song query.",
        "尝试更换艺人、专辑、播放列表或歌曲关键词。",
    ),
    ("Sign In for Personalized Home", "登录以查看个性化主页"),
    (
        "Open Account & Wrapper to access personalized picks, recently played items, and personal mixes, or browse New and Search.",
        "打开“账号与 Wrapper”登录后可查看个性化推荐、最近播放与专属歌单，也可先浏览“新发现”与“搜索”。",
    ),
    ("Account & Wrapper", "账号与 Wrapper"),
    ("Explore New", "探索新发现"),
    ("Personalized Home Unavailable", "个性化主页暂不可用"),
    (
        "No personalized shelves were returned yet. Try refreshing or jump to Recently Added or Search.",
        "暂未获取到个性化推荐栏目。请尝试刷新，或前往“最近添加”与“搜索”。",
    ),
    ("Refresh", "刷新"),
    ("Search Catalog", "搜索曲库"),
    ("Loading Home recommendations...", "正在加载主页推荐…"),
    ("Refresh Home", "刷新主页"),
    ("Nothing to Browse Yet", "暂无可浏览内容"),
    (
        "Charts, Genres, and Editorial Picks could not be loaded right now.",
        "暂时无法加载排行榜、流派与编辑精选。",
    ),
    ("Loading New music & charts...", "正在加载新歌与排行榜…"),
    ("Refresh New", "刷新新发现"),
    ("Top Songs", "热门歌曲"),
    ("Top Albums", "热门专辑"),
    ("Top Playlists", "热门播放列表"),
    ("On-Demand Radio Unavailable", "点播电台暂不可用"),
    (
        "No on-demand track stations were returned right now.",
        "暂时未获取到点播电台列表。",
    ),
    ("Loading on-demand stations...", "正在加载点播电台…"),
    ("Refresh Radio", "刷新广播"),
    (
        "Browse public on-demand stations below. Sign in via Account & Wrapper to stream radio tracks.",
        "可在下方浏览公开点播电台。通过“账号与 Wrapper”登录后即可收听电台曲目。",
    ),
    ("Refresh Library", "刷新资料库"),
    ("Sign In to Browse Your Library", "登录以浏览你的资料库"),
    (
        "Import Apple Music cookies or sign in via Account & Wrapper to access saved music, or explore New and Search.",
        "在“账号与 Wrapper”中导入 Apple Music Cookie 或登录账号即可访问已保存的音乐，也可先探索“新发现”和“搜索”。",
    ),
    ("No Recently Added Items", "暂无最近添加内容"),
    (
        "Albums and playlists added to your library will appear here.",
        "添加到资料库的专辑和播放列表将显示在这里。",
    ),
    ("No Library Artists", "资料库中暂无艺人"),
    (
        "No artists were returned for your library.",
        "你的资料库中暂未返回任何艺人。",
    ),
    ("Play Saved Albums", "播放已保存专辑"),
    ("Shuffle Saved Albums", "随机播放已保存专辑"),
    ("Favorite Artist", "喜爱艺人"),
    ("No Saved Albums", "暂无已保存专辑"),
    (
        "No saved albums were returned for your library.",
        "你的资料库中暂未返回已保存的专辑。",
    ),
    ("No Saved Songs", "暂无已保存歌曲"),
    (
        "No saved songs were returned for your library.",
        "你的资料库中暂未返回已保存的歌曲。",
    ),
    ("No Made For You Mixes", "暂无专属推荐歌单"),
    (
        "Personal mix playlists will appear here when available.",
        "专属推荐歌单可用后将显示在这里。",
    ),
    ("No Saved Playlists", "暂无已保存播放列表"),
    (
        "No playlists were returned for your library.",
        "你的资料库中暂未返回播放列表。",
    ),
    ("Sign In to Open Favorite Songs", "登录以查看喜爱的歌曲"),
    (
        "Import Apple Music cookies or sign in via Account & Wrapper to view your Favorite Songs and personal playlists.",
        "在“账号与 Wrapper”中导入 Cookie 或登录账号以查看喜爱的歌曲与个人播放列表。",
    ),
    ("No Collection Selected", "未选择专辑或播放列表"),
    (
        "Select an album or playlist to view tracks.",
        "请选择一张专辑或一个播放列表以查看曲目。",
    ),
    ("Shuffle", "随机播放"),
    ("Play", "播放"),
    ("Add Album to Library", "将专辑添加到资料库"),
    ("Queue All", "全部加入待播队列"),
    ("Show Complete Album", "查看完整专辑"),
    ("No Artist Selected", "未选择艺人"),
    (
        "Select an artist from your Library or Search results.",
        "请从资料库或搜索结果中选择一位艺人。",
    ),
    ("About the Artist", "关于艺人"),
    ("Play Top Songs", "播放热门歌曲"),
    ("Latest Release", "最新发布"),
    ("Explicit", "儿童不宜"),
    ("In Your Library", "资料库中"),
    ("Singles & EPs", "单曲与 EP"),
    ("Appears On", "参与作品"),
    ("No Content Found", "未找到内容"),
    (
        "No albums or top songs were returned for this artist.",
        "暂未获取到该艺人的专辑或热门歌曲。",
    ),
    ("Nothing Here", "此处暂无内容"),
    (
        "No collections or songs were returned for this category.",
        "该分类下暂未返回合集或歌曲。",
    ),
    // Queue Drawer & Player Bar & Lyrics Page
    ("Up Next", "待播清单"),
    ("History", "播放历史"),
    ("Clear current list", "清空当前列表"),
    ("Close Playlist Drawer (Esc)", "关闭待播抽屉（Esc）"),
    ("Shuffle: Off", "随机播放：关"),
    ("Repeat: Off", "循环播放：关"),
    (
        "Repeat: Off (click for Repeat All)",
        "循环播放：关（点击切换列表循环）",
    ),
    ("Repeat", "循环"),
    ("∞ Autoplay: Off", "∞ 自动播放：关"),
    ("Autoplay", "自动播放"),
    ("0 tracks", "0 首歌曲"),
    ("Up Next is Empty", "待播清单为空"),
    (
        "Play or queue tracks to build your Up Next list.",
        "播放或添加曲目以构建你的待播清单。",
    ),
    ("No Playback History", "暂无播放历史"),
    (
        "Played tracks will appear here for one-click replay.",
        "播放过的歌曲会显示在这里，方便一键重播。",
    ),
    ("Open / Close Fullscreen Lyrics", "打开 / 关闭全屏歌词"),
    ("Not Playing", "未在播放"),
    (
        "Select a track or import cookies",
        "选择一首歌曲或导入 Cookie",
    ),
    ("Select a track to play", "选择一首歌曲开始播放"),
    ("Previous Track", "上一首"),
    ("Play / Pause", "播放 / 暂停"),
    ("Next Track", "下一首"),
    ("Audio Quality & Bit-Perfect Controls", "音质与位精确控制"),
    ("Audio Quality & Bit-Perfect Details", "音质与位精确详情"),
    ("Audio", "音频"),
    ("Audio Output Idle", "音频输出空闲"),
    (
        "No active PipeWire stream is currently playing.",
        "当前没有正在播放的 PipeWire 音频流。",
    ),
    ("Strict Bit-Perfect", "严格位精确"),
    (
        "Lock 100% volume & halt on clock mismatch",
        "锁定 100% 软件音量，时钟不匹配时立即停止",
    ),
    (
        "PipeWire Clock & Hi-Res Guide…",
        "PipeWire 时钟与 Hi-Res 配置指南…",
    ),
    ("Volume 100% (scroll to adjust)", "音量 100%（滚轮调节）"),
    (
        "Volume 100% (click for slider, scroll to adjust)",
        "音量 100%（点击展开滑块，滚轮调节）",
    ),
    ("Mute / Unmute", "静音 / 取消静音"),
    (
        "Software Volume (scroll to adjust; locked to 100% in Strict Bit-Perfect mode)",
        "软件音量（滚轮调节；严格位精确模式下锁定 100%）",
    ),
    ("Up Next & Playback History", "待播清单与播放历史"),
    ("No lyrics available for this track", "当前曲目暂无歌词"),
    ("Close Fullscreen Lyrics", "关闭全屏歌词"),
    ("Exit Fullscreen Lyrics (Esc)", "退出全屏歌词（Esc）"),
    ("Lyrics Settings & Offset Calibration", "歌词设置与延迟校准"),
    ("Lyrics Offset", "歌词偏移"),
    ("Delay lyrics by 10ms", "将歌词延后 10ms"),
    ("Reset", "重置"),
    ("Reset lyrics offset to 0ms", "将歌词偏移重置为 0ms"),
    ("Advance lyrics by 10ms", "将歌词提前 10ms"),
    ("Background Blend", "背景融合"),
    (
        "Plus-Lighter style over fluid canvas",
        "流光背景叠加 Plus-Lighter 混合效果",
    ),
    ("Show Translations", "显示翻译"),
    (
        "Display translated & romanized lines",
        "显示歌词翻译与音译行",
    ),
    ("More Track Actions", "更多曲目操作"),
    ("Add to Library", "添加到资料库"),
    ("Add to Playlist…", "添加到播放列表…"),
    ("Copy Link", "复制链接"),
    ("Track Info", "歌曲信息"),
    ("Create Station", "创建电台"),
    ("Sleep Timer", "定时关闭"),
    ("Favorite", "喜爱"),
    ("Favorite Track", "喜爱此歌曲"),
    ("Suggest Less", "减少推荐"),
    ("Idle", "空闲"),
    // Settings Page
    (
        "Apple Music credentials and loopback Wrapper v2 FairPlay session.",
        "Apple Music 凭据与本地回环 Wrapper v2 FairPlay 会话。",
    ),
    ("Account & Wrapper v2", "账号与 Wrapper v2"),
    (
        "Manage cookies, media-user-token, and loopback Wrapper v2 login",
        "管理 Cookie、media-user-token 与本地回环 Wrapper v2 登录",
    ),
    ("Audio & Bit-Perfect", "音频与位精确"),
    (
        "PipeWire clock verification and Strict hardware rate matching.",
        "PipeWire 时钟校验与严格硬件采样率匹配。",
    ),
    ("Strict Bit-Perfect Mode", "严格位精确模式"),
    (
        "Lock software volume to 100% and stop immediately on clock mismatch",
        "锁定软件音量为 100%，硬件时钟不匹配时立即停止播放",
    ),
    ("Audio Quality Priority", "音质优先级"),
    (
        "Select preferred streaming codec and sample-rate ceiling",
        "选择优先使用的流媒体编码与采样率上限",
    ),
    (
        "Atmos renderer: Omniphony orender ready (or HDMI passthrough when enabled)",
        "全景声渲染器：Omniphony orender 已就绪（启用时也可走 HDMI 直通）",
    ),
    (
        "Atmos renderer: 5.1 Core PCM fallback (orender not installed)",
        "全景声渲染器：5.1 Core PCM 回退（未安装 orender）",
    ),
    (
        "Hi-Res Lossless (ALAC ≤192 kHz)",
        "高解析度无损（ALAC ≤192 kHz）",
    ),
    ("Lossless (ALAC ≤48 kHz)", "无损（ALAC ≤48 kHz）"),
    ("Dolby Atmos (E-AC-3 JOC)", "杜比全景声（E-AC-3 JOC）"),
    ("High Quality (AAC 256 kbps)", "高品质（AAC 256 kbps）"),
    ("HDMI IEC 61937 Passthrough", "HDMI IEC 61937 直通"),
    (
        "Bitstream E-AC-3 to compatible HDMI sinks when Dolby Atmos priority is selected",
        "选择杜比全景声优先级时，将 E-AC-3 源码直通至兼容的 HDMI 输出设备",
    ),
    ("PipeWire Hi-Res Config", "PipeWire Hi-Res 配置"),
    ("Copy Config", "复制配置"),
    ("Guide", "指南"),
    ("Lyrics Offset Calibration", "歌词延迟校准"),
    (
        "Stored per active output sink and route mode (-2000 to +2000 ms; positive advances lyrics).",
        "按当前输出设备与路由模式分别保存（-2000 至 +2000 ms；正值提前歌词）。",
    ),
    ("Active Output Sink", "当前输出设备"),
    ("Default PipeWire Sink", "默认 PipeWire 输出设备"),
    ("Output Route Mode", "输出路由模式"),
    ("Calibration Route Mode", "校准路由模式"),
    (
        "Select which output route's lyrics sync offset to edit",
        "选择要编辑歌词同步偏移的输出路由",
    ),
    ("PCM Bit-Perfect", "PCM 位精确"),
    ("PCM Standard", "PCM 标准"),
    ("Atmos Binaural", "全景声双耳渲染"),
    ("Atmos Multichannel", "全景声多声道"),
    ("HDMI Passthrough", "HDMI 直通"),
    ("Calibration Offset (ms)", "校准偏移（ms）"),
    (
        "Adjust synchronization between audio output and TTML lyrics",
        "微调音频输出与 TTML 歌词的同步时间差",
    ),
    ("Quick Fine-Tuning", "快捷微调"),
    ("Appearance & Compositor Blur", "外观与合成器模糊"),
    (
        "Window-level ext-background-effect-v1 region declaration respects Hyprland blur settings.",
        "窗口级 ext-background-effect-v1 区域声明与界面语言设置，遵循 Hyprland 模糊配置。",
    ),
    ("Language", "界面语言"),
    (
        "Follow system locale (LANG / LC_ALL) or override interface language",
        "跟随系统区域设置（LANG / LC_ALL）或手动指定界面语言",
    ),
    ("Follow System", "跟随系统"),
    (
        "Translucent Window & Compositor Blur",
        "半透明窗口与合成器模糊",
    ),
    (
        "Enable translucent surface and Wayland/Hyprland ext-background-effect-v1 blur (off by default)",
        "启用半透明表面及 Wayland/Hyprland 背景模糊（默认关闭）",
    ),
    ("Desktop Integration", "桌面集成"),
    (
        "MPRIS2 media controls and Wayland idle inhibition for hypridle.",
        "MPRIS2 媒体控制与适配 hypridle 的 Wayland 防休眠。",
    ),
    ("Prevent Idle Sleep While Playing", "播放时阻止系统空闲休眠"),
    (
        "Acquire zwp_idle_inhibit_manager_v1 only during active playback (off by default to respect hypridle)",
        "仅在播放期间申请防休眠锁（默认关闭以遵循 hypridle 配置）",
    ),
    ("MPRIS2 Media Controls", "MPRIS2 媒体控制"),
    ("Storage & Cache", "存储与缓存"),
    (
        "Cached artwork and TTML lyrics under $XDG_CACHE_HOME/hesper/ (auth tokens preserved).",
        "位于 $XDG_CACHE_HOME/hesper/ 的封面与 TTML 歌词缓存（保留登录凭据）。",
    ),
    ("Artwork & Lyrics Disk Cache", "封面与歌词磁盘缓存"),
    ("Calculating…", "正在计算…"),
    ("Clear Cache", "清理缓存"),
    ("Device Identity", "设备标识"),
    (
        "Persistent random 64-bit device_id stored with 0600 permissions.",
        "以 0600 权限持久化保存的随机 64 位设备 ID。",
    ),
    ("Device ID", "设备 ID"),
    ("Not initialized", "未初始化"),
    ("Forget Device", "忘记设备"),
    // Account & Wrapper Page
    ("Apple Music Account", "Apple Music 账号"),
    ("Session Status", "会话状态"),
    ("Not signed in", "未登录"),
    ("Playback Mode", "播放模式"),
    (
        "Preview-only until Wrapper v2 (127.0.0.1) is connected",
        "在连接本地 Wrapper v2（127.0.0.1）前仅支持试听模式",
    ),
    (
        "Credentials Import (Stored via Secret Service)",
        "凭据导入（经系统密钥环加密保存）",
    ),
    (
        "Tokens and cookies are stored encrypted in the system keyring and are never logged.",
        "令牌与 Cookie 均加密保存在系统密钥环中，绝不写入日志。",
    ),
    ("Netscape cookies.txt", "Netscape cookies.txt 文件"),
    (
        "Import music.apple.com cookies exported from your browser",
        "导入从浏览器导出的 music.apple.com Cookie 文件",
    ),
    ("Choose File…", "选择文件…"),
    ("Paste Netscape Cookie Text", "粘贴 Netscape Cookie 文本"),
    (
        "Paste cookies.txt contents directly",
        "直接粘贴 cookies.txt 内容",
    ),
    ("Import Cookie Text", "导入 Cookie 文本"),
    ("Manual media-user-token", "手动输入 media-user-token"),
    ("Save", "保存"),
    (
        "Wrapper v2 (Loopback FairPlay Bridge)",
        "Wrapper v2（本地回环 FairPlay 桥接）",
    ),
    (
        "Only loopback hosts (127.0.0.1, ::1, localhost) are accepted.",
        "仅允许连接本机回环地址（127.0.0.1、::1、localhost）。",
    ),
    ("Wrapper v2 URL", "Wrapper v2 地址"),
    ("Save & Check", "保存并检测"),
    ("Health & Protocol", "健康状态与协议"),
    ("Not checked", "尚未检测"),
    ("Apple ID", "Apple ID"),
    ("Password", "密码"),
    ("Wrapper v2 Session", "Wrapper v2 会话"),
    (
        "Sign in via loopback Wrapper v2 (credentials are never saved or logged)",
        "通过本地回环 Wrapper v2 登录（账密绝不落盘或记入日志）",
    ),
    ("Sign In", "登录"),
    ("Two-Factor Authentication", "双重认证"),
    (
        "Enter the 6-digit Apple 2FA verification code requested by Wrapper v2, or cancel to release the worker lock.",
        "请输入 Wrapper v2 请求的 6 位 Apple 双重认证验证码，或点击取消以释放工作锁。",
    ),
    ("6-Digit 2FA Code", "6 位双重认证验证码"),
    ("Challenge Actions", "验证操作"),
    ("Cancel", "取消"),
    ("Submit 2FA", "提交验证码"),
    (
        "Preview-Only & Wrapper v2 Setup Guide",
        "试听模式与 Wrapper v2 配置指南",
    ),
    (
        "How to enable full Lossless & Hi-Res playback",
        "如何启用完整无损与 Hi-Res 播放",
    ),
    (
        "Run Wrapper v2 bound strictly to 127.0.0.1",
        "请将 Wrapper v2 严格绑定在 127.0.0.1 上运行",
    ),
    ("Copy Docker Command", "复制 Docker 命令"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_system_locale_with_posix_precedence() {
        assert_eq!(
            resolve_from_env(
                Some("zh_CN.UTF-8"),
                Some("en_US.UTF-8"),
                Some("en_US.UTF-8")
            ),
            ResolvedLanguage::ZhCn
        );
        assert_eq!(
            resolve_from_env(None, Some("zh_TW.UTF-8"), Some("en_US.UTF-8")),
            ResolvedLanguage::ZhCn
        );
        assert_eq!(
            resolve_from_env(Some(""), None, Some("zh-Hans")),
            ResolvedLanguage::ZhCn
        );
        assert_eq!(
            resolve_from_env(Some("   "), Some(""), Some("ZH.UTF-8")),
            ResolvedLanguage::ZhCn
        );
        assert_eq!(
            resolve_from_env(None, None, Some("zh")),
            ResolvedLanguage::ZhCn
        );
        assert_eq!(
            resolve_from_env(None, None, Some("zh@pinyin")),
            ResolvedLanguage::ZhCn
        );
        assert_eq!(
            resolve_from_env(
                Some("en_US.UTF-8"),
                Some("zh_CN.UTF-8"),
                Some("zh_CN.UTF-8")
            ),
            ResolvedLanguage::En
        );
        // C.UTF-8 / C / POSIX 必须覆盖更低优先级的 LANG=zh_CN.UTF-8 并回退英文
        assert_eq!(
            resolve_from_env(Some("C.UTF-8"), None, Some("zh_CN.UTF-8")),
            ResolvedLanguage::En
        );
        assert_eq!(
            resolve_from_env(None, Some("C"), Some("zh_CN.UTF-8")),
            ResolvedLanguage::En
        );
        assert_eq!(
            resolve_from_env(None, None, Some("POSIX")),
            ResolvedLanguage::En
        );
        // 空值、纯空白、非常规值与非合法 zh 前缀均安全回退英文
        assert_eq!(resolve_from_env(None, None, None), ResolvedLanguage::En);
        assert_eq!(
            resolve_from_env(Some(""), Some("  "), Some("")),
            ResolvedLanguage::En
        );
        assert_eq!(
            resolve_from_env(None, None, Some("zhao_US.UTF-8")),
            ResolvedLanguage::En
        );
        assert_eq!(
            resolve_from_env(None, None, Some("invalid???locale")),
            ResolvedLanguage::En
        );
    }

    #[test]
    fn catalog_has_unique_bidirectional_entries_including_m3_settings() {
        let mut seen_en = std::collections::HashSet::new();
        let mut seen_zh = std::collections::HashSet::new();
        for &(en, zh) in CATALOG {
            assert!(!en.is_empty(), "empty English key in CATALOG");
            assert!(!zh.is_empty(), "empty Chinese value in CATALOG for `{en}`");
            assert!(
                seen_en.insert(en),
                "duplicate English key `{en}` in CATALOG"
            );
            assert!(
                seen_zh.insert(zh),
                "duplicate Chinese value `{zh}` in CATALOG (key `{en}`)"
            );
            assert_eq!(
                translate_ui_text(en, ResolvedLanguage::ZhCn),
                Some(zh),
                "en -> zh lookup failed for `{en}`"
            );
            assert_eq!(
                translate_ui_text(zh, ResolvedLanguage::En),
                Some(en),
                "zh -> en lookup failed for `{zh}`"
            );
        }

        for m3_key in [
            "Audio Quality Priority",
            "Select preferred streaming codec and sample-rate ceiling",
            "Atmos renderer: Omniphony orender ready (or HDMI passthrough when enabled)",
            "Atmos renderer: 5.1 Core PCM fallback (orender not installed)",
            "Hi-Res Lossless (ALAC ≤192 kHz)",
            "Lossless (ALAC ≤48 kHz)",
            "Dolby Atmos (E-AC-3 JOC)",
            "High Quality (AAC 256 kbps)",
            "HDMI IEC 61937 Passthrough",
            "Bitstream E-AC-3 to compatible HDMI sinks when Dolby Atmos priority is selected",
            "Calibration Route Mode",
            "Select which output route's lyrics sync offset to edit",
            "PCM Bit-Perfect",
            "PCM Standard",
            "Atmos Binaural",
            "Atmos Multichannel",
            "HDMI Passthrough",
            "Follow System",
        ] {
            let zh = translate_ui_text(m3_key, ResolvedLanguage::ZhCn).unwrap_or_else(|| {
                panic!("missing zh_CN translation for M3/settings key `{m3_key}`")
            });
            assert_ne!(zh, m3_key);
            assert_eq!(translate_ui_text(zh, ResolvedLanguage::En), Some(m3_key));
        }
    }

    #[test]
    fn translates_bidirectionally_and_preserves_unknown_strings() {
        assert_eq!(
            translate_ui_text("Settings", ResolvedLanguage::ZhCn),
            Some("设置")
        );
        assert_eq!(
            translate_ui_text("设置", ResolvedLanguage::En),
            Some("Settings")
        );
        assert_eq!(
            translate_ui_markup("Account &amp; Wrapper", ResolvedLanguage::ZhCn),
            Some("账号与 Wrapper".to_string())
        );
        assert_eq!(
            translate_ui_markup("账号与 Wrapper", ResolvedLanguage::En),
            Some("Account &amp; Wrapper".to_string())
        );
        assert_eq!(
            translate_ui_text("Bohemian Rhapsody - Queen", ResolvedLanguage::ZhCn),
            None
        );
    }

    #[test]
    fn language_index_roundtrips() {
        for lang in [AppLanguage::System, AppLanguage::En, AppLanguage::ZhCn] {
            assert_eq!(AppLanguage::from_index(lang.to_index()), lang);
        }
    }
}
