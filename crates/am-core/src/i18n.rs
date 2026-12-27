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
/// 对于未收录的动态内容（曲目名、艺人名、播放列表名、路径等）返回 `None`，确保永不误改用户数据。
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

/// 通用可数对象的本地化计量单位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountUnit {
    Songs,
    Artists,
    Albums,
    Playlists,
    Mixes,
    Items,
    Stations,
    Shelves,
}

/// 按当前生效语言格式化简洁计数文案（如 `350 位艺人`、`728 张专辑`、`24 首歌曲`）。
pub fn format_count(unit: CountUnit, count: usize) -> String {
    format_count_for(unit, count, active_language())
}

/// 按指定语言格式化简洁计数文案。
pub fn format_count_for(unit: CountUnit, count: usize, lang: ResolvedLanguage) -> String {
    match (unit, lang) {
        (CountUnit::Songs, ResolvedLanguage::En) => {
            if count == 1 {
                "1 song".to_owned()
            } else {
                format!("{count} songs")
            }
        }
        (CountUnit::Songs, ResolvedLanguage::ZhCn) => format!("{count} 首歌曲"),
        (CountUnit::Artists, ResolvedLanguage::En) => {
            if count == 1 {
                "1 artist".to_owned()
            } else {
                format!("{count} artists")
            }
        }
        (CountUnit::Artists, ResolvedLanguage::ZhCn) => format!("{count} 位艺人"),
        (CountUnit::Albums, ResolvedLanguage::En) => {
            if count == 1 {
                "1 album".to_owned()
            } else {
                format!("{count} albums")
            }
        }
        (CountUnit::Albums, ResolvedLanguage::ZhCn) => format!("{count} 张专辑"),
        (CountUnit::Playlists, ResolvedLanguage::En) => {
            if count == 1 {
                "1 playlist".to_owned()
            } else {
                format!("{count} playlists")
            }
        }
        (CountUnit::Playlists, ResolvedLanguage::ZhCn) => format!("{count} 个播放列表"),
        (CountUnit::Mixes, ResolvedLanguage::En) => {
            if count == 1 {
                "1 mix".to_owned()
            } else {
                format!("{count} mixes")
            }
        }
        (CountUnit::Mixes, ResolvedLanguage::ZhCn) => format!("{count} 个专属播放列表"),
        (CountUnit::Items, ResolvedLanguage::En) => {
            if count == 1 {
                "1 item".to_owned()
            } else {
                format!("{count} items")
            }
        }
        (CountUnit::Items, ResolvedLanguage::ZhCn) => format!("{count} 项内容"),
        (CountUnit::Stations, ResolvedLanguage::En) => {
            if count == 1 {
                "1 station".to_owned()
            } else {
                format!("{count} stations")
            }
        }
        (CountUnit::Stations, ResolvedLanguage::ZhCn) => format!("{count} 个电台"),
        (CountUnit::Shelves, ResolvedLanguage::En) => {
            if count == 1 {
                "1 section".to_owned()
            } else {
                format!("{count} sections")
            }
        }
        (CountUnit::Shelves, ResolvedLanguage::ZhCn) => format!("{count} 个栏目"),
    }
}

/// 按当前生效语言格式化曲目数文案（`1 song` / `24 songs` ↔ `1 首歌曲` / `24 首歌曲`）。
pub fn format_song_count(count: usize) -> String {
    format_count(CountUnit::Songs, count)
}

/// 按指定语言格式化曲目数文案。
pub fn format_song_count_for(count: usize, lang: ResolvedLanguage) -> String {
    format_count_for(CountUnit::Songs, count, lang)
}

/// 双向翻译动态计数摘要（支持歌曲、艺人、专辑、播放列表、电台、栏目及带 ` · 时长` 后缀的摘要）。
pub fn translate_count_text(current: &str, target: ResolvedLanguage) -> Option<String> {
    let (prefix, suffix) = match current.split_once(" · ") {
        Some((head, tail)) => (head, Some(tail)),
        None => (current, None),
    };
    const UNITS: &[(CountUnit, &[&str])] = &[
        (CountUnit::Songs, &[" songs", " song", " 首歌曲"]),
        (CountUnit::Artists, &[" artists", " artist", " 位艺人"]),
        (CountUnit::Albums, &[" albums", " album", " 张专辑"]),
        (
            CountUnit::Playlists,
            &[" playlists", " playlist", " 个播放列表"],
        ),
        (CountUnit::Mixes, &[" mixes", " mix", " 个专属播放列表"]),
        (CountUnit::Items, &[" items", " item", " 项内容"]),
        (CountUnit::Stations, &[" stations", " station", " 个电台"]),
        (CountUnit::Shelves, &[" sections", " section", " 个栏目"]),
    ];
    let (unit, count_str) = UNITS.iter().find_map(|&(unit, suffixes)| {
        suffixes
            .iter()
            .find_map(|suf| prefix.strip_suffix(suf).map(|num| (unit, num)))
    })?;
    let count = count_str.parse::<usize>().ok()?;
    let mut translated = format_count_for(unit, count, target);
    if let Some(tail) = suffix {
        translated.push_str(" · ");
        translated.push_str(tail);
    }
    Some(translated)
}

/// 双向翻译动态曲目数摘要（保留既有公开契约，委托至 [`translate_count_text`]）。
pub fn translate_song_count_text(current: &str, target: ResolvedLanguage) -> Option<String> {
    translate_count_text(current, target)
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
    ("Show Sidebar", "显示侧边栏"),
    ("Back", "返回"),
    ("Back to Settings", "返回设置"),
    ("Personal Library", "个人资料库"),
    ("All Genres", "全部流派"),
    ("Featured", "精选"),
    ("On-Demand Radio", "点播电台"),
    ("Live Radio", "直播电台"),
    ("Library Playlist", "资料库播放列表"),
    ("Retry Loading", "重新加载"),
    ("Preview", "试听"),
    ("Remove from Up Next", "从待播清单移除"),
    ("Add to Up Next", "加入待播清单"),
    ("Remove from History", "从播放历史移除"),
    ("No Favorite Songs", "暂无喜爱的歌曲"),
    (
        "Mark songs with ★ to create and populate your Favorite Songs playlist.",
        "点击 ★，歌曲会自动加入“喜爱的歌曲”。",
    ),
    (
        "Sign in required to load personal library",
        "登录后即可加载个人资料库",
    ),
    ("Could not load library", "无法加载个人资料库"),
    // Search / Browse / Empty States
    (
        "Search Apple Music catalog (songs, albums, playlists, artists)...",
        "搜索 Apple Music 曲库（歌曲、专辑、播放列表、艺人）…",
    ),
    ("Loading browse categories...", "正在加载浏览分类…"),
    ("Browse Categories", "浏览分类"),
    ("Your Library", "你的资料库"),
    ("Search Your Library", "搜索你的资料库"),
    ("Top Results", "最佳结果"),
    ("Radio Episodes", "广播单集"),
    ("Radio Shows", "广播节目"),
    ("Stations", "电台"),
    ("Curators", "音乐向导"),
    ("Categories", "类别"),
    ("Record Labels", "唱片公司"),
    ("Music Videos", "音乐视频"),
    ("Show More Results", "显示更多结果"),
    ("Searching…", "搜索中…"),
    ("Search failed", "搜索失败"),
    ("Press Enter to try again.", "按回车键重试。"),
    (
        "Hesper can’t play this DRM-protected radio episode.",
        "Hesper 暂不支持播放此受 DRM 保护的广播单集。",
    ),
    ("Open in Apple Music", "在 Apple Music 中打开"),
    ("No Results Found", "未找到匹配结果"),
    (
        "Try another artist, album, playlist, or song query.",
        "尝试更换艺人、专辑、播放列表或歌曲关键词。",
    ),
    ("Sign In for Personalized Home", "登录以查看个性化主页"),
    (
        "Open Account & Wrapper to access personalized picks, recently played items, and personal mixes.",
        "登录后可查看个性化推荐、最近播放和专属歌单。",
    ),
    ("Account & Wrapper", "账号与 Wrapper"),
    ("Personalized Home Unavailable", "个性化主页暂不可用"),
    (
        "Personalized recommendations could not be loaded right now.",
        "暂时无法加载个性化推荐。",
    ),
    ("Refresh", "刷新"),
    ("Loading Home recommendations...", "正在加载主页推荐…"),
    ("Refresh Home", "刷新主页"),
    ("Nothing to Browse Yet", "暂无可浏览内容"),
    (
        "Charts, Genres, and Editorial Picks could not be loaded right now.",
        "暂时无法加载排行榜、流派与编辑精选。",
    ),
    ("Loading New music & charts...", "正在加载新歌与排行榜…"),
    ("Refresh New", "刷新新发现"),
    ("Top Songs", "歌曲排行"),
    ("Loading top songs…", "正在加载歌曲排行…"),
    ("Top songs could not be loaded.", "无法加载歌曲排行。"),
    ("No top songs available.", "暂无歌曲排行。"),
    ("Top Albums", "热门专辑"),
    ("Top Playlists", "热门播放列表"),
    ("Radio Unavailable", "电台暂不可用"),
    (
        "No radio stations were returned right now.",
        "暂时未获取到电台列表。",
    ),
    ("Loading radio stations...", "正在加载电台…"),
    ("Refresh Radio", "刷新广播"),
    (
        "Encrypted Apple Music live radio stations are not supported yet.",
        "暂不支持 Apple Music 加密的第一方直播电台。",
    ),
    (
        "Browse public radio stations below. Sign in via Account & Wrapper to listen.",
        "可在下方浏览公开电台。通过“账号与 Wrapper”登录后即可收听电台曲目。",
    ),
    ("Refresh Library", "刷新资料库"),
    ("Sign In to Browse Your Library", "登录以浏览你的资料库"),
    (
        "Import Apple Music cookies or sign in via Account & Wrapper to access saved music.",
        "登录或导入 Cookie，查看已保存的音乐。",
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
    ("Unfavorite Artist", "取消喜爱艺人"),
    ("Loading track…", "正在缓冲曲目…"),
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
    ("No Made For You Mixes", "暂无专属推荐播放列表"),
    (
        "Personal mix playlists will appear here when available.",
        "专属推荐播放列表可用后将显示在这里。",
    ),
    ("No Saved Playlists", "暂无已保存播放列表"),
    (
        "No playlists were returned for your library.",
        "你的资料库中暂未返回播放列表。",
    ),
    ("Sign In to Open Favorite Songs", "登录以查看喜爱的歌曲"),
    (
        "Import Apple Music cookies or sign in via Account & Wrapper to view your Favorite Songs and personal playlists.",
        "登录或导入 Cookie，查看喜爱的歌曲和个人歌单。",
    ),
    ("Empty Playlist", "空播放列表"),
    (
        "Right-click a song or album and choose “Add to Playlist”.",
        "右键点按歌曲或专辑，然后选择「添加到歌单」。",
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
    ("Play Top Songs", "播放歌曲排行"),
    ("Latest Release", "最新发布"),
    ("Explicit", "儿童不宜"),
    ("In Your Library", "资料库中"),
    ("Singles & EPs", "单曲与 EP"),
    ("Appears On", "参与作品"),
    ("No Content Found", "未找到内容"),
    (
        "No albums or top songs were returned for this artist.",
        "暂未获取到该艺人的专辑或歌曲排行。",
    ),
    ("Nothing Here", "此处暂无内容"),
    (
        "No collections or songs were returned for this category.",
        "该分类下暂未返回合集或歌曲。",
    ),
    // Queue Drawer & Player Bar & Lyrics Page
    ("Up Next", "待播清单"),
    ("History", "播放历史"),
    ("Drag to reorder Up Next", "拖动以调整待播顺序"),
    ("Continue Playing Similar Music", "正在自动播放类似音乐"),
    ("Clear current list", "清空当前列表"),
    ("Clear Up Next", "清空待播清单"),
    ("Clear History", "清空播放历史"),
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
        "播放过的歌曲可在这里一键重播。",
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
    (
        "PipeWire driver clock matches the track sample rate with zero resampling and 100% unity software volume.",
        "PipeWire 硬件驱动时钟与曲目采样率完全匹配，零重采样且软件音量锁定 100%。",
    ),
    (
        "Encoded bitstream is passed directly to the AVR over IEC 61937 at unity volume.",
        "编码码流以 100% 音量经 IEC 61937 直接直通输出至功放设备。",
    ),
    (
        "Dolby Atmos E-AC-3 JOC stream is decoded and rendered through the isolated spatial subprocess.",
        "杜比全景声 E-AC-3 JOC 音频流正通过独立隔离的空间音频子进程解码渲染。",
    ),
    ("Mismatch", "不匹配"),
    ("Error", "错误"),
    ("Vol", "音量"),
    ("Auth Expired", "认证已过期"),
    ("Apple Music Session Expired", "Apple Music 会话已过期"),
    (
        "Open Account & Wrapper settings to re-import cookies.txt or media-user-token.",
        "请前往“账号与 Wrapper”重新导入 cookies.txt 或 media-user-token。",
    ),
    ("DRM / Wrapper Error", "DRM / Wrapper 错误"),
    (
        "FairPlay Decryption or Wrapper Error",
        "FairPlay 解密或 Wrapper 错误",
    ),
    (
        "Verify Wrapper v2 is running on 127.0.0.1 and complete any pending 2FA challenge.",
        "请确认本地 127.0.0.1 上的 Wrapper v2 正常运行，并完成待处理的双重认证。",
    ),
    ("Audio Error", "音频错误"),
    ("Audio Device or Decoder Error", "音频设备或解码器错误"),
    (
        "Check the active PipeWire output sink and retry playback.",
        "请检查当前 PipeWire 输出设备后重试播放。",
    ),
    (
        "Software volume is below 100%, so PipeWire/Hesper applies floating-point gain scaling.",
        "软件音量低于 100%，PipeWire / Hesper 正在执行浮点增益缩放。",
    ),
    (
        "Raise software volume to 100% or enable Strict Bit-Perfect mode to lock unity gain.",
        "将软件音量调至 100%，或开启“严格位精确”模式以锁定单位增益。",
    ),
    (
        "Pause or close other applications outputting to the same DAC so PipeWire can switch clock rates.",
        "请暂停或关闭占用同一 DAC 的其他音频应用，以便 PipeWire 切换硬件时钟采样率。",
    ),
    (
        "Select a Hi-Res capable USB/optical/HDMI DAC sink or disable Strict mode to allow resampling.",
        "请选择支持 Hi-Res 的 USB / 光纤 / HDMI DAC 输出设备，或关闭严格模式以允许重采样。",
    ),
    (
        "Dolby Atmos E-AC-3 JOC fell back to 5.1 Core / stereo PCM downmix.",
        "杜比全景声 E-AC-3 JOC 已回退为 5.1 Core / 立体声 PCM 下混输出。",
    ),
    (
        "Check spatial renderer configuration or disable Strict Bit-Perfect for Atmos fallback.",
        "请检查空间音频渲染器配置，或关闭严格位精确模式以允许全景声回退输出。",
    ),
    ("Shuffle: On", "随机播放：开"),
    (
        "Repeat: All (click for Repeat One)",
        "循环播放：列表循环（点击切换单曲循环）",
    ),
    (
        "Repeat: One (click to turn Off)",
        "循环播放：单曲循环（点击关闭循环）",
    ),
    (
        "Volume locked at 100% (Strict Bit-Perfect)",
        "音量已锁定为 100%（严格位精确模式）",
    ),
    ("Strict Bit-Perfect", "严格位精确"),
    (
        "100% volume, stop on mismatch",
        "音量锁定 100%，时钟不符即停",
    ),
    ("Bit-Perfect Direct Output", "位精确直出"),
    ("Non-Bit-Perfect Output", "非位精确输出"),
    ("Strict Bit-Perfect Halted", "严格位精确已停止"),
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
    ("Enter Fullscreen", "进入全屏"),
    ("Exit Fullscreen (Esc)", "退出全屏（Esc）"),
    (
        "Positive values advance lyrics, in milliseconds",
        "正值为歌词提前，单位毫秒",
    ),
    ("Advance lyrics by 500ms", "将歌词提前 500ms"),
    ("Delay lyrics by 500ms", "将歌词延后 500ms"),
    ("Advance lyrics by 100ms", "将歌词提前 100ms"),
    ("Delay lyrics by 100ms", "将歌词延后 100ms"),
    ("Lyrics Offset", "歌词偏移"),
    ("Delay lyrics by 10ms", "将歌词延后 10ms"),
    ("Reset", "重置"),
    ("Reset lyrics offset to 0ms", "将歌词偏移重置为 0ms"),
    ("Advance lyrics by 10ms", "将歌词提前 10ms"),
    ("Flow Background Engine", "流光背景引擎"),
    ("Mesh (Gradient Mesh)", "Mesh（网格流光）"),
    ("Isolation (Four Colors)", "Isolation（四色流动）"),
    ("Flow Background Frame Rate", "流光背景帧率"),
    ("Flow Render Scale", "流光渲染比例"),
    ("Follow Display", "跟随刷新率"),
    ("Freeze Background When Paused", "暂停时冻结流光背景"),
    ("Animated Album and Artist Artwork", "动态专辑与艺人封面"),
    ("Scroll Long Track Titles", "过长歌名横向滚动"),
    (
        "Horizontally scroll track titles that exceed the display width",
        "歌名超出显示宽度时自动横向滚动",
    ),
    ("Background Blend", "背景融合"),
    (
        "Blend fullscreen lyrics with the album artwork",
        "让全屏歌词与封面流光背景融合",
    ),
    ("Show Translations", "显示翻译"),
    (
        "Display translated & romanized lines",
        "显示歌词翻译与音译行",
    ),
    ("More Track Actions", "更多曲目操作"),
    ("More track actions", "更多操作"),
    ("More Actions", "更多操作项"),
    ("Play Next", "插播"),
    ("Play Last", "最后播放"),
    ("Play Later", "稍后播放"),
    ("Add to Playlist", "添加到歌单"),
    ("Choose a playlist for", "选择要加入歌单的曲目："),
    ("No playlists available", "暂无可用歌单"),
    ("‹  Track Actions", "‹  曲目操作"),
    ("‹  Back", "‹  返回"),
    ("Undo Favorite", "取消收藏"),
    ("Remove from Library", "从资料库中删除"),
    ("Go to Artist", "前往艺人"),
    ("Go to Album", "前往专辑"),
    ("Show Album", "显示专辑"),
    ("Open Playlist", "打开播放列表"),
    ("Edit", "编辑"),
    ("Edit Playlist", "编辑播放列表"),
    ("Delete Playlist", "删除播放列表"),
    ("Remove Playlist", "移除播放列表"),
    ("Removed playlist from Library", "已从资料库中移除播放列表"),
    ("Playlist updated", "播放列表已更新"),
    ("Playlist deleted", "播放列表已删除"),
    ("Name", "名称"),
    ("Description", "描述"),
    ("More", "更多"),
    ("New Playlist", "新歌单"),
    ("Playlist Name", "歌单名称"),
    ("Create", "创建"),
    (
        "Delete playlist from your library?",
        "确定从资料库中删除此播放列表吗？",
    ),
    (
        "Remove playlist from your library?",
        "确定从资料库中移除此播放列表吗？",
    ),
    ("Delete", "删除"),
    ("Pin Playlist", "置顶播放列表"),
    ("Unpin Playlist", "取消置顶播放列表"),
    ("Add to Library", "添加到资料库"),
    ("Add to Playlist…", "添加到歌单…"),
    ("Remove from Playlist", "从播放列表移除"),
    ("Copy Embed Code", "拷贝嵌入代码"),
    ("Copy Link", "拷贝链接"),
    ("Track Info", "歌曲信息"),
    ("View Credits", "查看制作人员"),
    ("Credits", "制作人员"),
    ("Lyrics", "歌词"),
    ("View Full Lyrics", "查看完整歌词"),
    ("Create Station", "创建电台"),
    ("Sleep Timer", "定时关闭"),
    ("Favorite", "个人收藏"),
    ("Favorite Track", "个人收藏此歌曲"),
    ("Suggest Less", "减少推荐"),
    ("Undo Suggest Less", "取消减少推荐"),
    ("Idle", "空闲"),
    ("Pinned playlist", "已置顶播放列表"),
    ("Unpinned playlist", "已取消置顶播放列表"),
    ("Pin Artist", "置顶艺人"),
    ("Unpin Artist", "取消置顶艺人"),
    ("Pinned artist", "已置顶艺人"),
    ("Unpinned artist", "已取消置顶艺人"),
    ("Pin Album", "置顶专辑"),
    ("Unpin Album", "取消置顶专辑"),
    ("Updating playlist…", "正在更新播放列表…"),
    ("Pin Song", "置顶歌曲"),
    ("Unpin Song", "取消置顶歌曲"),
    ("Pinned song", "已置顶歌曲"),
    ("Unpinned song", "已取消置顶歌曲"),
    ("Pinned album", "已置顶专辑"),
    ("Unpinned album", "已取消置顶专辑"),
    ("Added to Favorites", "已添加到喜爱"),
    ("Removed from Favorites", "已取消喜爱"),
    ("We’ll suggest less like this", "将会减少类似推荐"),
    ("Sign in to rate items", "请先登录 Apple Music 账号后再评分"),
    ("More Artist Actions", "更多艺人操作"),
    ("Creating artist station…", "正在创建艺人电台…"),
    ("Artist Station", "艺人电台"),
    (
        "Sign in to create stations",
        "请先登录 Apple Music 账号后再创建电台",
    ),
    (
        "No playable tracks found for this artist",
        "未找到该艺人的可播放曲目",
    ),
    (
        "Catalog artist unavailable for favorite",
        "该艺人暂无曲库信息，无法收藏",
    ),
    (
        "Sign in to favorite artists",
        "请先登录 Apple Music 账号后再收藏艺人",
    ),
    (
        "No public Apple Music artist link available",
        "该艺人暂无可公开分享的 Apple Music 链接",
    ),
    (
        "No public Apple Music station link available",
        "该电台暂无可公开分享的 Apple Music 链接",
    ),
    ("No saved albums for this artist", "该艺人暂无已保存的专辑"),
    ("Add to Queue", "加入待播队列"),
    ("Close", "关闭"),
    ("Added playlist to Library", "已将播放列表添加到资料库"),
    ("Added album to Library", "已将专辑添加到资料库"),
    ("Removed album from Library", "已从资料库中移除专辑"),
    ("Copied Apple Music link", "已复制 Apple Music 链接"),
    (
        "This personal playlist has no public shareable Apple Music link",
        "该个人播放列表暂无可公开分享的 Apple Music 链接",
    ),
    ("Queued tracks to play next", "已加入下一首播放"),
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
    ("Current Audio Stream", "当前音质流"),
    ("Current Output Status", "当前输出状态"),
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
        "orender not installed, using 5.1 Core PCM fallback",
        "未安装 orender，当前使用 5.1 Core PCM 回退",
    ),
    (
        "Default: orender built-in binaural (KEMAR)",
        "默认：orender 内置双耳模式 (KEMAR)",
    ),
    (
        "Hi-Res Lossless (ALAC ≤192 kHz)",
        "高解析度无损（ALAC ≤192 kHz）",
    ),
    ("Lossless (ALAC ≤48 kHz)", "无损（ALAC ≤48 kHz）"),
    ("Dolby Atmos (E-AC-3 JOC)", "杜比全景声 (E-AC-3 JOC)"),
    ("High Quality (AAC 256 kbps)", "高品质（AAC 256 kbps）"),
    ("Hi-Res Lossless", "Hi-Res 无损"),
    ("Lossless", "无损"),
    ("Dolby Atmos", "杜比全景声"),
    ("Current Track Quality", "当前曲目音质"),
    ("Unavailable", "不可用"),
    ("Switching…", "切换中…"),
    ("Dolby Atmos Output Mode", "杜比全景声输出模式"),
    (
        "Select headphone binaural rendering or Omniphony speaker preset",
        "选择耳机双耳渲染或 Omniphony 扬声器预设",
    ),
    ("Headphones (Binaural)", "耳机（双耳渲染）"),
    ("2.0 Stereo Speakers", "2.0 立体声音箱"),
    ("2.1 Stereo + Subwoofer", "2.1 立体声 + 低音炮"),
    ("4.0 Quad Speakers", "4.0 四声道"),
    ("4.1 Quad + Subwoofer", "4.1 四声道 + 低音炮"),
    ("5.0 Surround Speakers", "5.0 环绕音箱"),
    ("5.1 Surround Speakers", "5.1 环绕音箱"),
    ("6.1 Surround Speakers", "6.1 环绕音箱"),
    ("7.1 Surround Speakers", "7.1 环绕音箱"),
    ("5.1.2 Atmos Speakers", "5.1.2 全景声音箱"),
    ("7.1.2 Atmos Speakers", "7.1.2 全景声音箱"),
    ("7.1.4 Atmos Speakers", "7.1.4 全景声音箱"),
    ("9.1.6 Atmos Speakers", "9.1.6 全景声音箱"),
    ("Custom HRTF (.sofa)", "自定义 HRTF (.sofa)"),
    ("Custom Speaker Layout (.yaml)", "自定义扬声器布局 (.yaml)"),
    ("Choose…", "选择…"),
    ("Reset Default", "恢复默认"),
    ("HDMI IEC 61937 Passthrough", "HDMI IEC 61937 直通"),
    (
        "Bitstream E-AC-3 to compatible HDMI sinks when Dolby Atmos priority is selected",
        "选择杜比全景声优先级时，将 E-AC-3 源码直通至兼容的 HDMI 输出设备",
    ),
    (
        "No IEC 61937 E-AC-3 compatible HDMI output device detected",
        "未检测到支持 IEC 61937 E-AC-3 直通的 HDMI 输出设备",
    ),
    ("PipeWire Hi-Res Config", "PipeWire Hi-Res 配置"),
    ("Copy Config", "复制配置"),
    ("Guide", "指南"),
    ("Lyrics Offset Calibration", "歌词延迟校准"),
    (
        "Stored per active output sink and route mode (-2000 to +2000 ms; positive advances lyrics).",
        "按当前输出设备与自动识别的音频路由分别保存（-2000 至 +2000 ms；正值提前歌词）。",
    ),
    ("Active Output Sink", "当前输出设备"),
    ("Default PipeWire Sink", "默认 PipeWire 输出设备"),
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
    ("Appearance", "外观"),
    (
        "Interface language and dynamic color scheme.",
        "界面语言与动态专辑主题配色。",
    ),
    ("Language", "界面语言"),
    (
        "Follow system locale (LANG / LC_ALL) or override interface language",
        "跟随系统区域设置（LANG / LC_ALL）或手动指定界面语言",
    ),
    ("Follow System", "跟随系统"),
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
    ("Restore Cached Session", "恢复缓存会话"),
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
            "Hi-Res Lossless",
            "Lossless",
            "Dolby Atmos",
            "Current Track Quality",
            "Unavailable",
            "Dolby Atmos Output Mode",
            "Headphones (Binaural)",
            "2.0 Stereo Speakers",
            "2.1 Stereo + Subwoofer",
            "4.0 Quad Speakers",
            "4.1 Quad + Subwoofer",
            "5.0 Surround Speakers",
            "5.1 Surround Speakers",
            "6.1 Surround Speakers",
            "7.1 Surround Speakers",
            "5.1.2 Atmos Speakers",
            "7.1.2 Atmos Speakers",
            "7.1.4 Atmos Speakers",
            "9.1.6 Atmos Speakers",
            "Custom HRTF (.sofa)",
            "Custom Speaker Layout (.yaml)",
            "Choose…",
            "Reset Default",
            "High Quality (AAC 256 kbps)",
            "HDMI IEC 61937 Passthrough",
            "Bitstream E-AC-3 to compatible HDMI sinks when Dolby Atmos priority is selected",
            "No IEC 61937 E-AC-3 compatible HDMI output device detected",
            "PCM Bit-Perfect",
            "PCM Standard",
            "Atmos Binaural",
            "Atmos Multichannel",
            "HDMI Passthrough",
            "Follow System",
            "Follow Display",
            "Animated Album and Artist Artwork",
            "Scroll Long Track Titles",
            "Horizontally scroll track titles that exceed the display width",
            "Restore Cached Session",
        ] {
            let zh = translate_ui_text(m3_key, ResolvedLanguage::ZhCn).unwrap_or_else(|| {
                panic!("missing zh_CN translation for M3/settings key `{m3_key}`")
            });
            assert_ne!(zh, m3_key);
            assert_eq!(translate_ui_text(zh, ResolvedLanguage::En), Some(m3_key));
        }

        for menu_key in [
            "Play",
            "Shuffle",
            "Play Next",
            "Play Last",
            "Add to Playlist",
            "Create Station",
            "Favorite",
            "Undo Favorite",
            "Suggest Less",
            "Add to Library",
            "Remove from Library",
            "Pin Playlist",
            "Unpin Playlist",
            "Pin Artist",
            "Unpin Artist",
            "Pin Album",
            "Unpin Album",
            "Pinned album",
            "Unpinned album",
            "Added to Favorites",
            "Removed from Favorites",
            "We’ll suggest less like this",
            "Sign in to rate items",
            "Go to Artist",
            "Go to Album",
            "Open Playlist",
            "Edit Playlist",
            "Delete Playlist",
            "Remove Playlist",
            "Removed playlist from Library",
            "Playlist updated",
            "Playlist deleted",
            "Delete playlist from your library?",
            "Remove playlist from your library?",
            "Delete",
            "Name",
            "Description",
            "New Playlist",
            "Playlist Name",
            "Create",
            "Save",
            "Track Info",
            "Copy Link",
            "Copy Embed Code",
            "Remove from Playlist",
            "More Artist Actions",
            "Explicit",
            "No public Apple Music station link available",
        ] {
            let zh = translate_ui_text(menu_key, ResolvedLanguage::ZhCn)
                .unwrap_or_else(|| panic!("missing zh_CN translation for menu key `{menu_key}`"));
            assert_ne!(zh, menu_key);
            assert_eq!(translate_ui_text(zh, ResolvedLanguage::En), Some(menu_key));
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
    fn formats_and_translates_song_counts_bidirectionally() {
        assert_eq!(format_song_count_for(1, ResolvedLanguage::En), "1 song");
        assert_eq!(format_song_count_for(24, ResolvedLanguage::En), "24 songs");
        assert_eq!(format_song_count_for(1, ResolvedLanguage::ZhCn), "1 首歌曲");
        assert_eq!(
            format_song_count_for(24, ResolvedLanguage::ZhCn),
            "24 首歌曲"
        );
        assert_eq!(
            translate_song_count_text("24 songs", ResolvedLanguage::ZhCn).as_deref(),
            Some("24 首歌曲")
        );
        assert_eq!(
            translate_song_count_text("1 song", ResolvedLanguage::ZhCn).as_deref(),
            Some("1 首歌曲")
        );
        assert_eq!(
            translate_song_count_text("1 首歌曲", ResolvedLanguage::En).as_deref(),
            Some("1 song")
        );
        assert_eq!(
            translate_song_count_text("24 首歌曲 · 1:18:32", ResolvedLanguage::En).as_deref(),
            Some("24 songs · 1:18:32")
        );
        assert_eq!(
            translate_song_count_text("24 songs · 1:18:32", ResolvedLanguage::ZhCn).as_deref(),
            Some("24 首歌曲 · 1:18:32")
        );
        assert_eq!(
            translate_song_count_text("Not a song count", ResolvedLanguage::ZhCn),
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
