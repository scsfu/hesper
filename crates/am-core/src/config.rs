//! XDG TOML 配置持久化（含首次启动 0600 独立随机 `device_id` 与逃生口）。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

use directories::ProjectDirs;
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::i18n::AppLanguage;
use crate::offset::{LyricsOffsetStore, OutputRouteMode};
use crate::queue::{PlaybackControlState, RepeatMode};

/// 环境变量覆盖 `developer-token` 的逃生口名称。
pub const ENV_HESPER_DEV_TOKEN: &str = "HESPER_DEV_TOKEN";

/// PipeWire Hi-Res 动态采样率配置引导信息。
pub struct HiresPipewireConfigGuide;

impl HiresPipewireConfigGuide {
    pub const RELATIVE_CONF_PATH: &'static str =
        "~/.config/pipewire/pipewire.conf.d/99-hesper-hires.conf";

    pub fn recommended_conf_content() -> &'static str {
        "context.properties = {\n    default.clock.allowed-rates = [ 44100 48000 88200 96000 176400 192000 ]\n}\n"
    }
}

/// 归一化持久化页面键（兼容历史 `"library"` 键，非法值返回 `None`）。
pub fn normalize_persisted_page_key(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "search" => Some("search"),
        "home" => Some("home"),
        "new" => Some("new"),
        "radio" => Some("radio"),
        "library" | "library_songs" => Some("library_songs"),
        "library_recently_added" => Some("library_recently_added"),
        "library_artists" => Some("library_artists"),
        "library_albums" => Some("library_albums"),
        "library_made_for_you" => Some("library_made_for_you"),
        "playlists_all" => Some("playlists_all"),
        "playlists_favorites" => Some("playlists_favorites"),
        "settings" => Some("settings"),
        _ => None,
    }
}

/// 详情歌单（包括旧配置中的喜爱歌曲）统一返回歌单总览。
pub fn normalize_last_page_key(raw: &str) -> Option<&'static str> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("playlist_detail") {
        return Some("playlists_all");
    }
    match normalize_persisted_page_key(raw) {
        Some("playlists_favorites") => Some("playlists_all"),
        page => page,
    }
}

/// 在线流媒体音质优先级（控制 `Wrapper v2` 解密路径下的选流偏好）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioQualityPriority {
    /// 优先最高原生采样率 Hi-Res ALAC（≤192 kHz），无则标准 ALAC，再兜底 AAC 256。
    #[default]
    HiResLossless,
    /// 优先标准无损 ALAC（≤48 kHz），避免频繁切换高采样率硬件时钟。
    Lossless48k,
    /// 优先 Dolby Atmos（E-AC-3 JOC），无 Atmos 时回退 Hi-Res / 标准 ALAC / AAC 256。
    DolbyAtmos,
    /// 优先 AAC 256 kbps（省流/弱网模式）。
    HighQualityAac,
}

impl AudioQualityPriority {
    pub const fn to_index(self) -> u32 {
        match self {
            Self::HiResLossless => 0,
            Self::Lossless48k => 1,
            Self::DolbyAtmos => 2,
            Self::HighQualityAac => 3,
        }
    }

    pub const fn from_index(idx: u32) -> Self {
        match idx {
            1 => Self::Lossless48k,
            2 => Self::DolbyAtmos,
            3 => Self::HighQualityAac,
            _ => Self::HiResLossless,
        }
    }

    pub const fn from_u8(val: u8) -> Self {
        Self::from_index(val as u32)
    }

    pub const fn as_u8(self) -> u8 {
        self.to_index() as u8
    }
}

/// 持久化在 `$XDG_CONFIG_HOME/hesper/config.toml` 的应用配置。
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HesperConfig {
    /// 首次启动生成的独立随机 64-bit 设备 ID（16 位小写十六进制），仅“忘记设备”时轮换。
    pub device_id: String,
    /// Strict Bit-Perfect 开关（默认 false，允许软件音量与占频降级但标黄）。
    pub strict_bit_perfect: bool,
    /// 默认软件音量（0.0..=1.0）。
    pub volume: f32,
    /// `Wrapper v2` 回环基址（默认 `http://127.0.0.1:8080`，仅允许回环）。
    pub wrapper_url: String,
    /// `developer-token` TOML 手动覆盖逃生口（优先级低于 `HESPER_DEV_TOKEN` 环境变量）。
    pub developer_token_override: Option<String>,
    /// 按输出设备与路由模式记忆的毫秒级歌词延迟偏移。
    pub lyrics_offsets: LyricsOffsetStore,
    /// 播放期间启用 Wayland `zwp_idle_inhibit_manager_v1` 防休眠（默认 false，以免意外阻断 `hypridle`）。
    pub idle_inhibit_enabled: bool,
    /// 独立随机播放开关（持久化）。
    pub shuffle: bool,
    /// 独立循环模式（关闭 / 列表循环 / 单曲循环，持久化）。
    pub repeat: RepeatMode,
    /// 独立 `∞` 自动播放开关（持久化）。
    pub autoplay: bool,
    /// 记忆上次关闭前所在的顶层页面（`None` 时已登录默认 `"home"`，未登录默认 `"new"`；兼容历史 `"library"`）。
    pub last_page: Option<String>,
    /// 歌词背景融合（SPlayer-Next `Plus-Lighter` 风格 `Screen` 混合）开关（默认开启）。
    pub lyrics_blend_plus_lighter: bool,
    /// 全屏歌词页是否显示翻译/音译行（默认开启）。
    pub lyrics_show_translations: bool,
    /// 在线流媒体音质优先级（默认 Hi-Res Lossless，选 `DolbyAtmos` 时启用 E-AC-3 JOC）。
    pub audio_quality_priority: AudioQualityPriority,
    /// M3：是否允许在支持的 Sink 上启用 HDMI IEC 61937 E-AC-3 直通（默认关闭）。
    pub hdmi_passthrough_enabled: bool,
    /// M3：Atmos 渲染偏好模式（默认双耳渲染，可切换多声道或直通）。
    pub atmos_route_mode: OutputRouteMode,
    /// 界面语言偏好（默认跟随系统区域设置，可覆盖为英文或简体中文）。
    pub language: AppLanguage,
}

impl std::fmt::Debug for HesperConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HesperConfig")
            .field("device_id", &self.device_id)
            .field("strict_bit_perfect", &self.strict_bit_perfect)
            .field("volume", &self.volume)
            .field("wrapper_url", &self.wrapper_url)
            .field(
                "developer_token_override",
                &self.developer_token_override.as_ref().map(|_| "<redacted>"),
            )
            .field("lyrics_offsets", &self.lyrics_offsets)
            .field("idle_inhibit_enabled", &self.idle_inhibit_enabled)
            .field("shuffle", &self.shuffle)
            .field("repeat", &self.repeat)
            .field("autoplay", &self.autoplay)
            .field("last_page", &self.last_page)
            .field("lyrics_blend_plus_lighter", &self.lyrics_blend_plus_lighter)
            .field("lyrics_show_translations", &self.lyrics_show_translations)
            .field("audio_quality_priority", &self.audio_quality_priority)
            .field("hdmi_passthrough_enabled", &self.hdmi_passthrough_enabled)
            .field("atmos_route_mode", &self.atmos_route_mode)
            .field("language", &self.language)
            .finish()
    }
}

fn default_true() -> bool {
    true
}

impl Default for HesperConfig {
    fn default() -> Self {
        Self {
            device_id: generate_random_device_id(),
            strict_bit_perfect: false,
            volume: 1.0,
            wrapper_url: "http://127.0.0.1:8080".to_string(),
            developer_token_override: None,
            lyrics_offsets: LyricsOffsetStore::default(),
            idle_inhibit_enabled: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            autoplay: false,
            last_page: None,
            lyrics_blend_plus_lighter: default_true(),
            lyrics_show_translations: default_true(),
            audio_quality_priority: AudioQualityPriority::HiResLossless,
            hdmi_passthrough_enabled: false,
            atmos_route_mode: OutputRouteMode::AtmosBinaural,
            language: AppLanguage::System,
        }
    }
}

impl HesperConfig {
    /// 按登录态解析启动页面键：若 `last_page` 为 `None` 或非法，已登录默认 `"home"`，未登录默认 `"new"`。
    pub fn resolve_startup_page_key(&self, signed_in: bool) -> &'static str {
        self.last_page
            .as_deref()
            .and_then(normalize_last_page_key)
            .unwrap_or(if signed_in { "home" } else { "new" })
    }

    /// 读取持久化三独立播控状态。
    pub fn playback_controls(&self) -> PlaybackControlState {
        PlaybackControlState {
            shuffle: self.shuffle,
            repeat: self.repeat,
            autoplay: self.autoplay,
        }
    }

    /// 写入三独立播控状态。
    pub fn set_playback_controls(&mut self, controls: PlaybackControlState) {
        self.shuffle = controls.shuffle;
        self.repeat = controls.repeat;
        self.autoplay = controls.autoplay;
    }
    /// 解析标准 XDG 配置路径：`$XDG_CONFIG_HOME/hesper/config.toml`。
    pub fn default_config_path() -> Result<PathBuf, std::io::Error> {
        let dirs = ProjectDirs::from("io", "hesper", "hesper").ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "无法解析 XDG 配置目录")
        })?;
        Ok(dirs.config_dir().join("config.toml"))
    }

    /// 加载或初始化默认路径配置文件（首次创建以 `0600` 权限落盘并生成随机 `device_id`）。
    pub fn load_or_init() -> Result<(Self, PathBuf), ConfigError> {
        let path = Self::default_config_path()?;
        let cfg = Self::load_or_init_at(&path)?;
        Ok((cfg, path))
    }

    /// 在指定路径加载配置；若不存在则原子创建并赋予 `0600` 权限。
    pub fn load_or_init_at(path: &Path) -> Result<Self, ConfigError> {
        if path.exists() {
            let raw = fs::read_to_string(path)?;
            let mut cfg: Self = toml::from_str(&raw)?;
            if cfg.device_id.trim().is_empty() {
                cfg.device_id = generate_random_device_id();
                cfg.save_at(path)?;
            }
            return Ok(cfg);
        }

        let cfg = Self::default();
        cfg.save_at(path)?;
        Ok(cfg)
    }

    /// 以 `0600` 权限持久化配置至指定路径（先写临时文件再原子重命名）。
    pub fn save_at(&self, path: &Path) -> Result<(), ConfigError> {
        let body = toml::to_string_pretty(self)?;
        save_private_atomically(path, body.as_bytes())?;
        Ok(())
    }

    /// 用户主动触发“忘记设备”时轮换随机 `device_id`。
    pub fn rotate_device_id(&mut self) -> &str {
        self.device_id = generate_random_device_id();
        &self.device_id
    }

    /// 按优先级解析手动覆盖的 `developer-token`：`HESPER_DEV_TOKEN` > TOML 覆盖。
    pub fn resolve_developer_token_override(&self) -> Option<String> {
        if let Ok(env_val) = std::env::var(ENV_HESPER_DEV_TOKEN) {
            let trimmed = env_val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        self.developer_token_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }
}

/// 生成 16 位小写十六进制随机 64-bit `device_id`。
pub fn generate_random_device_id() -> String {
    let mut bytes = [0u8; 8];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub(crate) fn save_private_atomically(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("hesper");
    let tmp = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    if let Err(err) = write_private_file(&tmp, data).and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[cfg(unix)]
fn write_private_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    fs::write(path, data)
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("配置 I/O 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("配置反序列化错误: {0}")]
    TomlDe(#[from] toml::de::Error),
    #[error("配置序列化错误: {0}")]
    TomlSer(#[from] toml::ser::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_page_remembers_playlist_overview_and_exact_top_level_pages() {
        let mut config = HesperConfig::default();
        for detail in ["playlist_detail", " PLAYLISTS_FAVORITES "] {
            assert_eq!(normalize_last_page_key(detail), Some("playlists_all"));
            config.last_page = Some(detail.into());
            assert_eq!(config.resolve_startup_page_key(true), "playlists_all");
            assert_eq!(config.resolve_startup_page_key(false), "playlists_all");
        }
        for page in [
            "search",
            "home",
            "new",
            "radio",
            "library_recently_added",
            "library_artists",
            "library_albums",
            "library_songs",
            "library_made_for_you",
            "playlists_all",
            "settings",
        ] {
            assert_eq!(normalize_last_page_key(page), Some(page));
        }
    }

    #[test]
    fn first_launch_creates_0600_config_with_persistent_random_device_id() {
        let dir = std::env::temp_dir().join(format!(
            "hesper-cfg-test-{}-{}",
            std::process::id(),
            generate_random_device_id()
        ));
        let path = dir.join("config.toml");

        let cfg1 = HesperConfig::load_or_init_at(&path).expect("init config");
        assert_eq!(cfg1.device_id.len(), 16);
        assert!(cfg1.device_id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(cfg1.wrapper_url, "http://127.0.0.1:8080");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let mut cfg2 = HesperConfig::load_or_init_at(&path).expect("reload config");
        assert_eq!(cfg1.device_id, cfg2.device_id);

        let old_id = cfg2.device_id.clone();
        cfg2.rotate_device_id();
        assert_ne!(cfg2.device_id, old_id);
        assert_eq!(cfg2.device_id.len(), 16);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hesper_config_debug_redacts_developer_token_override() {
        let cfg = HesperConfig {
            developer_token_override: Some("eyJ.secret.override".to_string()),
            ..HesperConfig::default()
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("eyJ.secret.override"));
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn toml_override_works_when_env_unset() {
        let cfg = HesperConfig {
            developer_token_override: Some("  toml.jwt.token  ".to_string()),
            ..HesperConfig::default()
        };
        if std::env::var_os(ENV_HESPER_DEV_TOKEN).is_none() {
            assert_eq!(
                cfg.resolve_developer_token_override().as_deref(),
                Some("toml.jwt.token")
            );
        }
    }

    #[test]
    fn idle_inhibit_defaults_false_and_roundtrips_toml() {
        let dir = std::env::temp_dir().join(format!(
            "hesper-cfg-idle-{}-{}",
            std::process::id(),
            generate_random_device_id()
        ));
        let path = dir.join("config.toml");

        let mut cfg = HesperConfig::load_or_init_at(&path).expect("init");
        assert!(!cfg.idle_inhibit_enabled);

        cfg.idle_inhibit_enabled = true;
        cfg.save_at(&path).expect("save");
        let reloaded = HesperConfig::load_or_init_at(&path).expect("reload");
        assert!(reloaded.idle_inhibit_enabled);

        // 向后兼容包含旧 `playback_mode` 字段的配置文件（必须无损反序列化并使用独立开关默认值）
        fs::write(
            &path,
            "device_id = \"0123456789abcdef\"\nplayback_mode = \"autoplay\"\n",
        )
        .expect("write legacy");
        let legacy = HesperConfig::load_or_init_at(&path).expect("legacy");
        assert!(!legacy.idle_inhibit_enabled);
        assert_eq!(legacy.playback_controls(), PlaybackControlState::default());
        assert_eq!(legacy.last_page, None);
        assert_eq!(legacy.resolve_startup_page_key(true), "home");
        assert_eq!(legacy.resolve_startup_page_key(false), "new");
        assert!(legacy.lyrics_blend_plus_lighter);
        assert!(legacy.lyrics_show_translations);

        // 兼容历史 `last_page = "library"` 配置（自动映射至 `library_songs`）
        fs::write(
            &path,
            "device_id = \"0123456789abcdef\"\nlast_page = \"library\"\n",
        )
        .expect("write legacy library");
        let legacy_lib = HesperConfig::load_or_init_at(&path).expect("legacy library");
        assert_eq!(legacy_lib.last_page.as_deref(), Some("library"));
        assert_eq!(legacy_lib.resolve_startup_page_key(true), "library_songs");
        assert_eq!(legacy_lib.resolve_startup_page_key(false), "library_songs");

        cfg.set_playback_controls(PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::All,
            autoplay: true,
        });
        cfg.last_page = Some("radio".to_string());
        cfg.lyrics_blend_plus_lighter = false;
        cfg.lyrics_show_translations = false;
        cfg.save_at(&path).expect("save b2 fields");
        let reloaded_mode = HesperConfig::load_or_init_at(&path).expect("reload b2 fields");
        assert_eq!(
            reloaded_mode.playback_controls(),
            PlaybackControlState {
                shuffle: true,
                repeat: RepeatMode::All,
                autoplay: true,
            }
        );
        assert_eq!(reloaded_mode.last_page.as_deref(), Some("radio"));
        assert_eq!(reloaded_mode.resolve_startup_page_key(true), "radio");
        assert_eq!(reloaded_mode.resolve_startup_page_key(false), "radio");
        assert!(!reloaded_mode.lyrics_blend_plus_lighter);
        assert!(!reloaded_mode.lyrics_show_translations);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_at_creates_nested_parent_dirs_with_0600_and_survives_concurrency() {
        let base = std::env::temp_dir().join(format!(
            "hesper-cfg-conc-{}-{}",
            std::process::id(),
            generate_random_device_id()
        ));
        let path = base.join("nested").join("deep").join("config.toml");

        let initial = HesperConfig {
            volume: 0.42,
            ..HesperConfig::default()
        };
        initial
            .save_at(&path)
            .expect("save into nested missing dir");
        assert!(path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let mut handles = Vec::new();
        for t in 0..8usize {
            let p = path.clone();
            handles.push(std::thread::spawn(move || {
                for step in 0..10usize {
                    let cfg = HesperConfig {
                        volume: ((t * 10 + step) as f32) / 100.0,
                        last_page: Some(if (t + step) % 2 == 0 {
                            "search".to_string()
                        } else {
                            "library".to_string()
                        }),
                        ..HesperConfig::default()
                    };
                    cfg.save_at(&p).expect("concurrent save_at must not ENOENT");
                }
            }));
        }
        for h in handles {
            h.join().expect("thread join");
        }

        let reloaded =
            HesperConfig::load_or_init_at(&path).expect("valid TOML after concurrent saves");
        assert!(reloaded.volume >= 0.0 && reloaded.volume <= 1.0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let parent = path.parent().expect("parent");
        let leftovers: Vec<_> = fs::read_dir(parent)
            .expect("read parent")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_toml_without_m3_fields_deserializes_with_safe_defaults() {
        let legacy = r#"
device_id = "0123456789abcdef"
strict_bit_perfect = true
volume = 0.85
"#;
        let cfg: HesperConfig = toml::from_str(legacy).expect("legacy config must deserialize");
        assert_eq!(
            cfg.audio_quality_priority,
            AudioQualityPriority::HiResLossless
        );
        assert!(!cfg.hdmi_passthrough_enabled);
        assert_eq!(cfg.atmos_route_mode, OutputRouteMode::AtmosBinaural);
        assert_eq!(cfg.language, AppLanguage::System);
    }
}
