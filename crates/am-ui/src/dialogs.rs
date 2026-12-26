//! 认证/Wrapper 2FA 对话框、设置/偏移校准面板与 `ClockMismatch` 错误引导弹窗。

use std::cell::{Cell, OnceCell, RefCell};
use std::net::IpAddr;

use adw::prelude::*;
use adw::subclass::prelude::*;
use am_core::{LyricsOffsetStore, NonBitPerfectReason, OutputRouteMode};
use gtk4 as gtk;
use gtk4::{CompositeTemplate, gdk, gio, glib};
use libadwaita as adw;
use url::{Host, Url};

use crate::badges::{BadgeDetails, describe_clock_mismatch, format_hires_pipewire_guide};
use crate::window::UiAction;

pub const OFFSET_MIN_MS: i32 = -2_000;
pub const OFFSET_MAX_MS: i32 = 2_000;
pub const OFFSET_STEP_MS: i32 = 10;

pub const ALL_OUTPUT_ROUTE_MODES: [OutputRouteMode; 5] = [
    OutputRouteMode::PcmBitPerfect,
    OutputRouteMode::PcmStandard,
    OutputRouteMode::AtmosBinaural,
    OutputRouteMode::AtmosMultichannel,
    OutputRouteMode::HdmiPassthrough,
];

/// UI 交互弹窗类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    CookieImport,
    WrapperTwoFactor,
    OffsetCalibration,
    HiresConfigGuide,
    AccountAuth,
    Settings,
    ClockMismatch,
}

/// Apple Music 会话令牌状态（不含明文凭据）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AuthTokenState {
    #[default]
    Unconfigured,
    Ready,
    ReauthRequired {
        reason: String,
    },
}

/// 供 UI 展示的账号与凭据状态视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthStatus {
    pub storefront: Option<String>,
    pub subscription_active: Option<bool>,
    pub has_developer_token: bool,
    pub has_media_user_token: bool,
    pub token_state: AuthTokenState,
    pub preview_only: bool,
    pub device_id_preview: String,
    pub status_summary: String,
}

impl Default for AuthStatus {
    fn default() -> Self {
        Self {
            storefront: None,
            subscription_active: None,
            has_developer_token: false,
            has_media_user_token: false,
            token_state: AuthTokenState::Unconfigured,
            preview_only: true,
            device_id_preview: "uninitialized".to_string(),
            status_summary: "Not signed in (Preview-only mode)".to_string(),
        }
    }
}

/// Wrapper v2 回环服务健康状态（严格区分「服务未启动/离线」与「在线但未登录/会话过期」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WrapperHealthState {
    #[default]
    Unknown,
    Unconfigured,
    Offline,
    Checking,
    Unauthenticated,
    SessionExpired,
    Online,
    Incompatible,
    Error,
}

impl WrapperHealthState {
    /// 仅当回环 Wrapper 可达且会话处于 `authenticated` 时才允许走 FairPlay 无损直出。
    pub const fn is_authenticated_online(self) -> bool {
        matches!(self, Self::Online)
    }

    /// Wrapper 服务本身可达（`GET /info` 成功），但尚未登录或会话已过期。
    pub const fn is_reachable_unauthenticated(self) -> bool {
        matches!(self, Self::Unauthenticated | Self::SessionExpired)
    }

    /// Account & Wrapper 页面是否展示「Restore Cached Session」快捷恢复按钮。
    pub const fn shows_restore_session_action(self) -> bool {
        matches!(
            self,
            Self::SessionExpired | Self::Unauthenticated | Self::Error
        )
    }

    /// 播放 30s 试听兜底时的明确 Toast 引导文案。
    pub const fn preview_playback_toast(self) -> &'static str {
        if self.is_reachable_unauthenticated() {
            "Wrapper v2 not signed in — playing 30s Preview (sign in under Account & Wrapper)"
        } else {
            "Wrapper v2 offline — playing 30s Preview (see Account & Wrapper)"
        }
    }

    /// 既未解锁无损且曲目无试听链接时的明确 Toast 引导文案。
    pub const fn no_preview_url_toast(self) -> &'static str {
        if self.is_reachable_unauthenticated() {
            "No preview URL available — sign in to Wrapper v2 for full playback"
        } else {
            "No preview URL available — start Wrapper v2 for full playback"
        }
    }

    /// Account & Wrapper 顶部 Preview 横幅副标题文案。
    pub const fn preview_status_banner(self) -> &'static str {
        match self {
            Self::Online => "Full FairPlay lossless streaming enabled via loopback Wrapper v2",
            Self::Unauthenticated => {
                "Wrapper v2 online — sign in under Account & Wrapper for full Lossless/Hi-Res"
            }
            Self::SessionExpired => {
                "Wrapper v2 session expired — sign in again under Account & Wrapper for full Lossless/Hi-Res"
            }
            _ => "Preview-only mode (start Wrapper v2 on 127.0.0.1 for full Lossless/Hi-Res)",
        }
    }
}

/// Wrapper v2 健康与 2FA 挑战视图模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrapperHealth {
    pub url: String,
    pub state: WrapperHealthState,
    pub session_authenticated: bool,
    pub version: Option<String>,
    pub protocol_version: Option<u32>,
    pub profile: Option<String>,
    pub detail: String,
    pub two_factor_active: bool,
    pub challenge_id: Option<String>,
}

impl Default for WrapperHealth {
    fn default() -> Self {
        Self {
            url: "http://127.0.0.1:8080".to_string(),
            state: WrapperHealthState::Unconfigured,
            session_authenticated: false,
            version: None,
            protocol_version: None,
            profile: None,
            detail: "Not checked".to_string(),
            two_factor_active: false,
            challenge_id: None,
        }
    }
}

/// 设备与路由模式维度的歌词偏移视图模型（封装 `am_core::LyricsOffsetStore` 与 `[-2000, 2000] ms` 钳位）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffsetState {
    pub sink_node_name: String,
    pub route_mode: OutputRouteMode,
    pub offset_ms: i32,
    pub store: LyricsOffsetStore,
}

impl Default for OffsetState {
    fn default() -> Self {
        Self {
            sink_node_name: "default".to_string(),
            route_mode: OutputRouteMode::PcmStandard,
            offset_ms: 0,
            store: LyricsOffsetStore::default(),
        }
    }
}

impl OffsetState {
    /// Route notifications carry only device calibration. Song edits are local to the player.
    pub fn for_device(sink: &str, mode: OutputRouteMode, store: &LyricsOffsetStore) -> Self {
        Self::from_store(sink, mode, store.clone())
    }

    pub fn from_store(
        sink_node_name: impl Into<String>,
        route_mode: OutputRouteMode,
        store: LyricsOffsetStore,
    ) -> Self {
        let sink_node_name = sink_node_name.into();
        let offset_ms = clamp_offset_ms(store.resolve_ms(&sink_node_name, route_mode));
        Self {
            sink_node_name,
            route_mode,
            offset_ms,
            store,
        }
    }

    pub fn resolve_active_ms(&self) -> i32 {
        clamp_offset_ms(self.store.resolve_ms(&self.sink_node_name, self.route_mode))
    }

    pub fn set_active_ms(&mut self, offset_ms: i32) -> i32 {
        let clamped = clamp_offset_ms(offset_ms);
        self.store
            .set_ms(&self.sink_node_name, self.route_mode, clamped);
        self.offset_ms = clamped;
        clamped
    }

    pub fn adjust_active_by(&mut self, delta_ms: i32) -> i32 {
        self.set_active_ms(self.offset_ms.saturating_add(delta_ms))
    }

    pub fn reset_active_ms(&mut self) -> i32 {
        self.set_active_ms(0)
    }

    pub fn set_route_mode(&mut self, mode: OutputRouteMode) -> i32 {
        self.route_mode = mode;
        self.offset_ms = self.resolve_active_ms();
        self.offset_ms
    }

    pub fn set_active_sink(&mut self, sink_node_name: impl Into<String>) -> i32 {
        self.sink_node_name = sink_node_name.into();
        self.offset_ms = self.resolve_active_ms();
        self.offset_ms
    }
}

pub fn clamp_offset_ms(ms: i32) -> i32 {
    ms.clamp(OFFSET_MIN_MS, OFFSET_MAX_MS)
}

pub fn route_mode_display_label(mode: OutputRouteMode) -> &'static str {
    route_mode_display_label_for(mode, am_core::active_language())
}

fn route_mode_display_label_for(
    mode: OutputRouteMode,
    lang: am_core::ResolvedLanguage,
) -> &'static str {
    match mode {
        OutputRouteMode::PcmBitPerfect => am_core::tr_for(lang, "PCM Bit-Perfect"),
        OutputRouteMode::PcmStandard => am_core::tr_for(lang, "PCM Standard"),
        OutputRouteMode::AtmosBinaural => am_core::tr_for(lang, "Atmos Binaural"),
        OutputRouteMode::AtmosMultichannel => am_core::tr_for(lang, "Atmos Multichannel"),
        OutputRouteMode::HdmiPassthrough => am_core::tr_for(lang, "HDMI Passthrough"),
    }
}

/// 将账号认证状态与 Wrapper v2 健康状态格式化为自然可读的双语设置页副标题。
pub fn format_settings_account_summary(auth: &AuthStatus, health: &WrapperHealth) -> String {
    format_settings_account_summary_for(auth, health, am_core::active_language())
}

/// 按指定语言将账号认证状态与 Wrapper v2 健康状态格式化为自然可读的设置页副标题。
pub fn format_settings_account_summary_for(
    auth: &AuthStatus,
    health: &WrapperHealth,
    lang: am_core::ResolvedLanguage,
) -> String {
    let zh = lang == am_core::ResolvedLanguage::ZhCn;
    let mut parts: Vec<String> = Vec::new();

    match &auth.token_state {
        AuthTokenState::Ready => {
            if let Some(sf) = auth
                .storefront
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(format_storefront_label(sf, lang));
            }
            let sub_label = match auth.subscription_active {
                Some(true) => {
                    if zh {
                        "已订阅"
                    } else {
                        "Active Subscription"
                    }
                }
                Some(false) => {
                    if zh {
                        "未订阅"
                    } else {
                        "No Subscription"
                    }
                }
                None => {
                    if zh {
                        "已登录"
                    } else {
                        "Signed In"
                    }
                }
            };
            parts.push(sub_label.to_string());
        }
        AuthTokenState::ReauthRequired { .. } => {
            parts.push(if zh {
                "会话已过期，需重新登录".to_string()
            } else {
                "Session expired · Re-sign-in required".to_string()
            });
        }
        AuthTokenState::Unconfigured => {
            parts.push(if zh {
                "未登录（仅试听模式）".to_string()
            } else {
                "Not signed in (Preview only)".to_string()
            });
        }
    }

    let wrapper_label = match (health.state, health.session_authenticated) {
        (WrapperHealthState::Online, _) | (_, true) => Some(if zh {
            "Wrapper v2 已连接"
        } else {
            "Wrapper v2 Connected"
        }),
        (WrapperHealthState::Unauthenticated, false) => Some(if zh {
            "Wrapper v2 未登录"
        } else {
            "Wrapper v2 Not Signed In"
        }),
        (WrapperHealthState::SessionExpired, false) => Some(if zh {
            "Wrapper v2 会话已过期"
        } else {
            "Wrapper v2 Session Expired"
        }),
        (WrapperHealthState::Checking, false) => Some(if zh {
            "Wrapper v2 检测中…"
        } else {
            "Wrapper v2 Checking…"
        }),
        (WrapperHealthState::Incompatible, false) => Some(if zh {
            "Wrapper v2 协议不兼容"
        } else {
            "Wrapper v2 Incompatible"
        }),
        (WrapperHealthState::Offline, false) => Some(if zh {
            "Wrapper v2 离线"
        } else {
            "Wrapper v2 Offline"
        }),
        (WrapperHealthState::Error, false) => Some(if zh {
            "Wrapper v2 连接异常"
        } else {
            "Wrapper v2 Error"
        }),
        (WrapperHealthState::Unconfigured | WrapperHealthState::Unknown, false) => None,
    };
    if let Some(label) = wrapper_label {
        parts.push(label.to_string());
    }

    parts.join(" · ")
}

fn format_storefront_label(code: &str, lang: am_core::ResolvedLanguage) -> String {
    let lower = code.trim().to_ascii_lowercase();
    if lang == am_core::ResolvedLanguage::ZhCn {
        match lower.as_str() {
            "cn" => "中国大陆区".to_string(),
            "us" => "美国区".to_string(),
            "jp" => "日本区".to_string(),
            "hk" => "中国香港区".to_string(),
            "tw" => "中国台湾区".to_string(),
            "gb" | "uk" => "英国区".to_string(),
            "kr" => "韩国区".to_string(),
            "sg" => "新加坡区".to_string(),
            "au" => "澳大利亚区".to_string(),
            "ca" => "加拿大区".to_string(),
            "de" => "德国区".to_string(),
            "fr" => "法国区".to_string(),
            _ => format!("{} 区", code.trim().to_ascii_uppercase()),
        }
    } else {
        match lower.as_str() {
            "cn" => "China Mainland".to_string(),
            "us" => "United States".to_string(),
            "jp" => "Japan".to_string(),
            "hk" => "Hong Kong".to_string(),
            "tw" => "Taiwan".to_string(),
            "gb" | "uk" => "United Kingdom".to_string(),
            "kr" => "South Korea".to_string(),
            "sg" => "Singapore".to_string(),
            "au" => "Australia".to_string(),
            "ca" => "Canada".to_string(),
            "de" => "Germany".to_string(),
            "fr" => "France".to_string(),
            _ => code.trim().to_ascii_uppercase(),
        }
    }
}

pub fn format_offset_sink_subtitle(sink_node_name: &str, mode: OutputRouteMode) -> String {
    format_offset_sink_subtitle_for(sink_node_name, mode, am_core::active_language())
}

fn format_offset_sink_subtitle_for(
    sink_node_name: &str,
    mode: OutputRouteMode,
    lang: am_core::ResolvedLanguage,
) -> String {
    let trimmed = sink_node_name.trim();
    let sink_label = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        am_core::tr_for(lang, "Default PipeWire Sink")
    } else {
        trimmed
    };
    format!(
        "{sink_label} · {}",
        route_mode_display_label_for(mode, lang)
    )
}

/// Wrapper v2 回环 URL 校验错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WrapperUrlError {
    #[error("Wrapper URL cannot be empty")]
    Empty,
    #[error("Invalid URL syntax: {0}")]
    InvalidSyntax(String),
    #[error("Only http:// or https:// schemes are permitted for Wrapper v2")]
    UnsupportedScheme,
    #[error("Credentials in Wrapper URL are not allowed")]
    CredentialsNotAllowed,
    #[error(
        "Security policy rejects non-loopback host `{0}`; only 127.0.0.1, ::1, or localhost are allowed"
    )]
    NonLoopbackHost(String),
}

/// 严格校验 Wrapper v2 地址必须为回环主机（`127.0.0.1`/IPv4 loopback、`::1` 或 `localhost`）。
pub fn validate_wrapper_loopback_url(raw: &str) -> Result<Url, WrapperUrlError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WrapperUrlError::Empty);
    }
    let parsed = Url::parse(trimmed).map_err(|e| WrapperUrlError::InvalidSyntax(e.to_string()))?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err(WrapperUrlError::UnsupportedScheme),
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(WrapperUrlError::CredentialsNotAllowed);
    }

    let is_loopback = match parsed.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    };
    if !is_loopback {
        let host = parsed.host_str().unwrap_or("<missing>").to_string();
        return Err(WrapperUrlError::NonLoopbackHost(host));
    }
    Ok(parsed)
}

pub(crate) mod account_imp {
    use super::*;

    #[derive(Default, CompositeTemplate)]
    #[template(resource = "/io/github/scsfu/Hesper/ui/account_page.ui")]
    pub struct HesperAccountPage {
        #[template_child]
        pub account_scroll: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub account_status_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub preview_banner_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub refresh_account_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub choose_cookie_file_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub cookie_text_view: TemplateChild<gtk::TextView>,
        #[template_child]
        pub import_cookie_text_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub manual_token_entry: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub import_token_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub wrapper_url_entry: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub wrapper_check_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub wrapper_health_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub wrapper_restore_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub wrapper_apple_id_entry: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub wrapper_password_entry: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub wrapper_login_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub wrapper_validation_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub two_factor_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub two_factor_code_entry: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub submit_2fa_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub cancel_2fa_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub wrapper_guide_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub copy_wrapper_cmd_btn: TemplateChild<gtk::Button>,

        pub action_tx: RefCell<Option<async_channel::Sender<UiAction>>>,
        pub suppress_signals: Cell<bool>,
        pub last_wrapper_state: Cell<WrapperHealthState>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperAccountPage {
        const NAME: &'static str = "HesperAccountPage";
        type Type = super::HesperAccountPage;
        type ParentType = adw::NavigationPage;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for HesperAccountPage {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().wire_signals();
        }
    }

    impl WidgetImpl for HesperAccountPage {}
    impl NavigationPageImpl for HesperAccountPage {}
}

glib::wrapper! {
    /// 嵌入设置 `AdwNavigationView` 子页面的账号认证、Cookie/Token 导入与 Wrapper v2 回环/2FA 面板。
    pub struct HesperAccountPage(ObjectSubclass<account_imp::HesperAccountPage>)
        @extends adw::NavigationPage, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl HesperAccountPage {
    pub fn new(action_tx: async_channel::Sender<UiAction>) -> Self {
        let page: Self = glib::Object::new();
        page.set_action_sender(action_tx);
        page
    }

    pub fn set_action_sender(&self, action_tx: async_channel::Sender<UiAction>) {
        *self.imp().action_tx.borrow_mut() = Some(action_tx);
    }

    pub fn scroll_offset(&self) -> f64 {
        self.imp().account_scroll.vadjustment().value().max(0.0)
    }

    pub fn connect_scroll_changed(&self, callback: impl Fn() + 'static) {
        self.imp()
            .account_scroll
            .vadjustment()
            .connect_value_changed(move |_| callback());
    }

    fn emit_action(&self, action: UiAction) {
        if let Some(tx) = self.imp().action_tx.borrow().as_ref() {
            let _ = tx.try_send(action);
        }
    }

    fn wire_signals(&self) {
        let imp = self.imp();

        let page_weak = self.downgrade();
        imp.refresh_account_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::RefreshAccountStatus);
            }
        });

        // 异步文件选择（绝不在 GTK 主线程做同步磁盘读取）
        let page_weak = self.downgrade();
        imp.choose_cookie_file_btn.connect_clicked(move |_| {
            let Some(page) = page_weak.upgrade() else {
                return;
            };
            let file_dialog = gtk::FileDialog::builder()
                .title("Select Netscape cookies.txt")
                .modal(true)
                .build();
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Cookie text files (*.txt)"));
            filter.add_pattern("*.txt");
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            file_dialog.set_filters(Some(&filters));

            let parent_win = page.root().and_then(|r| r.downcast::<gtk::Window>().ok());
            let page_weak_inner = page.downgrade();
            file_dialog.open(parent_win.as_ref(), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                    && let Some(page_inner) = page_weak_inner.upgrade()
                {
                    page_inner.emit_action(UiAction::ImportCookieFile(path));
                }
            });
        });

        let page_weak = self.downgrade();
        imp.import_cookie_text_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                let buf = page.imp().cookie_text_view.buffer();
                let (start, end) = buf.bounds();
                let text = buf.text(&start, &end, false).to_string();
                if !text.trim().is_empty() {
                    buf.set_text("");
                    page.emit_action(UiAction::ImportCookieText(text));
                }
            }
        });

        let page_weak = self.downgrade();
        imp.import_token_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                let entry = &page.imp().manual_token_entry;
                let token = entry.text().trim().to_string();
                if !token.is_empty() {
                    entry.set_text("");
                    page.emit_action(UiAction::ImportManualToken(token));
                }
            }
        });

        let page_weak = self.downgrade();
        imp.wrapper_url_entry.connect_changed(move |_| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                let _ = page.validate_current_wrapper_url();
            }
        });

        let page_weak = self.downgrade();
        imp.wrapper_check_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade()
                && let Ok(valid_url) = page.validate_current_wrapper_url()
            {
                let canonical = valid_url.as_str().trim_end_matches('/').to_string();
                page.emit_action(UiAction::SaveWrapperUrl(canonical.clone()));
                page.emit_action(UiAction::CheckWrapperHealth(canonical));
            }
        });

        let page_weak = self.downgrade();
        imp.wrapper_restore_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade()
                && let Ok(valid_url) = page.validate_current_wrapper_url()
            {
                let canonical = valid_url.as_str().trim_end_matches('/').to_string();
                page.emit_action(UiAction::SaveWrapperUrl(canonical.clone()));
                page.emit_action(UiAction::RestoreWrapperSession(canonical));
            }
        });

        let page_weak = self.downgrade();
        imp.wrapper_login_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade()
                && let Ok(valid_url) = page.validate_current_wrapper_url()
            {
                let apple_id = page.imp().wrapper_apple_id_entry.text().trim().to_string();
                let password = page.imp().wrapper_password_entry.text().to_string();
                if apple_id.is_empty() || password.is_empty() {
                    page.imp()
                        .wrapper_validation_label
                        .set_label("Enter both Apple ID and Password to sign in via Wrapper v2");
                    page.imp().wrapper_validation_label.set_visible(true);
                    return;
                }
                // 立即清空密码输入框避免明文滞留 UI 缓冲
                page.imp().wrapper_password_entry.set_text("");
                page.imp().wrapper_validation_label.set_visible(false);
                let canonical = valid_url.as_str().trim_end_matches('/').to_string();
                page.emit_action(UiAction::WrapperLogin {
                    url: canonical,
                    apple_id,
                    password,
                });
            }
        });

        let page_weak = self.downgrade();
        imp.submit_2fa_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                let code = page.imp().two_factor_code_entry.text().trim().to_string();
                if !code.is_empty() {
                    page.imp().two_factor_code_entry.set_text("");
                    page.emit_action(UiAction::SubmitTwoFactorCode(code));
                }
            }
        });

        let page_weak = self.downgrade();
        imp.cancel_2fa_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.imp().two_factor_code_entry.set_text("");
                page.emit_action(UiAction::CancelTwoFactor);
            }
        });

        let page_weak = self.downgrade();
        imp.copy_wrapper_cmd_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                let text = page.imp().wrapper_guide_label.label().to_string();
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(&text);
                }
                page.emit_action(UiAction::CopyTextToClipboard {
                    label: "Wrapper v2 docker command".to_string(),
                    text,
                });
            }
        });
    }

    /// 校验当前输入框中的 Wrapper URL（仅允许 `127.0.0.1` / `::1` / `localhost`）。
    pub fn validate_current_wrapper_url(&self) -> Result<Url, WrapperUrlError> {
        let imp = self.imp();
        let raw = imp.wrapper_url_entry.text();
        match validate_wrapper_loopback_url(&raw) {
            Ok(url) => {
                imp.wrapper_url_entry.remove_css_class("error");
                imp.wrapper_validation_label.set_visible(false);
                imp.wrapper_validation_label.set_label("");
                Ok(url)
            }
            Err(err) => {
                imp.wrapper_url_entry.add_css_class("error");
                imp.wrapper_validation_label.set_label(&err.to_string());
                imp.wrapper_validation_label.set_visible(true);
                Err(err)
            }
        }
    }

    /// 绑定账号认证状态。
    pub fn apply_auth_status(&self, status: &AuthStatus) {
        let imp = self.imp();
        let subtitle = match &status.token_state {
            AuthTokenState::Ready => {
                let sf = status.storefront.as_deref().unwrap_or("unknown");
                let sub = match status.subscription_active {
                    Some(true) => "Active Subscription",
                    Some(false) => "No Active Subscription",
                    None => "Subscription Unchecked",
                };
                format!("Ready · Storefront: {sf} · {sub}")
            }
            AuthTokenState::ReauthRequired { reason } => {
                format!("Re-authentication required: {reason}")
            }
            AuthTokenState::Unconfigured => status.status_summary.clone(),
        };
        imp.account_status_row.set_subtitle(&subtitle);

        let preview_text = if status.preview_only {
            imp.last_wrapper_state.get().preview_status_banner()
        } else {
            "Full FairPlay lossless streaming enabled via loopback Wrapper v2"
        };
        imp.preview_banner_row.set_subtitle(preview_text);
    }

    /// 绑定 Wrapper v2 健康检查与 2FA 状态。
    pub fn apply_wrapper_health(&self, health: &WrapperHealth) {
        let imp = self.imp();
        imp.last_wrapper_state.set(health.state);
        let prev = imp.suppress_signals.replace(true);
        if !health.url.is_empty() {
            imp.wrapper_url_entry.set_text(&health.url);
        }
        imp.suppress_signals.set(prev);
        let _ = self.validate_current_wrapper_url();

        let detail = if !health.detail.is_empty() {
            health.detail.clone()
        } else {
            match (health.state, health.session_authenticated) {
                (WrapperHealthState::Online, _) | (_, true) => "Online — Authenticated".to_string(),
                (WrapperHealthState::Unauthenticated, false) => {
                    "Online — Not signed in".to_string()
                }
                (WrapperHealthState::SessionExpired, false) => {
                    "Online — Session expired".to_string()
                }
                (WrapperHealthState::Checking, _) => "Checking…".to_string(),
                (WrapperHealthState::Incompatible, _) => "Incompatible Protocol".to_string(),
                (WrapperHealthState::Offline, _) => "Offline".to_string(),
                (WrapperHealthState::Error, _) => "Offline / Error".to_string(),
                (WrapperHealthState::Unconfigured, _) => "Unconfigured".to_string(),
                (WrapperHealthState::Unknown, _) => "Unknown".to_string(),
            }
        };
        let mut parts = vec![detail];
        if let Some(ver) = &health.version {
            parts.push(format!("v{ver}"));
        }
        if let Some(proto) = health.protocol_version {
            parts.push(format!("proto={proto}"));
        }
        imp.wrapper_health_row.set_subtitle(&parts.join(" · "));
        imp.wrapper_restore_btn
            .set_visible(health.state.shows_restore_session_action() && !health.two_factor_active);
        imp.preview_banner_row
            .set_subtitle(health.state.preview_status_banner());
        let was_visible = imp.two_factor_group.is_visible();
        imp.two_factor_group.set_visible(health.two_factor_active);
        if health.two_factor_active && !was_visible {
            imp.two_factor_code_entry.grab_focus();
        }
    }
}

pub(crate) mod settings_imp {
    use super::*;

    #[derive(Default, CompositeTemplate)]
    #[template(resource = "/io/github/scsfu/Hesper/ui/settings_page.ui")]
    pub struct HesperSettingsPage {
        #[template_child]
        pub settings_nav_view: TemplateChild<adw::NavigationView>,
        #[template_child]
        pub settings_page: TemplateChild<adw::PreferencesPage>,
        #[template_child]
        pub settings_heading_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub account_wrapper_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub current_stream_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub current_output_device_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub current_output_status_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub strict_bit_perfect_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub audio_quality_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub atmos_output_mode_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub custom_hrtf_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub choose_hrtf_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub reset_hrtf_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub custom_speaker_layout_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub choose_speaker_layout_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub reset_speaker_layout_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub hdmi_passthrough_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub hires_conf_row: TemplateChild<adw::ExpanderRow>,
        #[template_child]
        pub copy_hires_conf_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub open_hires_guide_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub hires_conf_preview_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub offset_sink_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub offset_spin_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub offset_adjustment: TemplateChild<gtk::Adjustment>,
        #[template_child]
        pub offset_minus_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub offset_reset_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub offset_plus_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub fluid_engine_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub fluid_rate_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub fluid_scale_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub freeze_fluid_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub motion_artwork_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub long_title_scroll_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub blend_mode_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub language_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub idle_inhibit_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub mpris_status_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub cache_usage_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub clear_cache_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub device_id_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub rotate_device_id_btn: TemplateChild<gtk::Button>,

        pub account_page: OnceCell<HesperAccountPage>,
        pub action_tx: RefCell<Option<async_channel::Sender<UiAction>>>,
        pub offset_state: RefCell<OffsetState>,
        // Playback and per-device calibration updates arrive independently.
        pub playback_device: RefCell<Option<(String, OutputRouteMode)>>,
        pub suppress_signals: Cell<bool>,
        pub hdmi_passthrough_supported: Cell<bool>,
        pub orender_ready: Cell<Option<bool>>,
        pub atmos_output_mode: Cell<am_core::AtmosOutputMode>,
        pub custom_hrtf_name: RefCell<Option<String>>,
        pub custom_speaker_layout_name: RefCell<Option<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HesperSettingsPage {
        const NAME: &'static str = "HesperSettingsPage";
        type Type = super::HesperSettingsPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for HesperSettingsPage {
        fn constructed(&self) {
            self.parent_constructed();
            let account_page: HesperAccountPage = glib::Object::new();
            self.settings_nav_view.add(&account_page);
            let _ = self.account_page.set(account_page);

            let guide = format_hires_pipewire_guide();
            self.hires_conf_row.set_subtitle(guide.conf_path);
            self.hires_conf_row.set_expanded(false);
            self.hires_conf_preview_label
                .set_label(guide.conf_content.trim_end());
            if let Some(clamp) = find_descendant_clamp(self.settings_page.upcast_ref()) {
                clamp.set_maximum_size(760);
                clamp.set_tightening_threshold(560);
            }
            self.obj().wire_signals();
            self.obj().refresh_device_rows();
            self.obj().set_output_status(&crate::badges::describe_badge(
                &am_core::BitPerfectBadge::Inactive,
            ));
        }
    }

    impl WidgetImpl for HesperSettingsPage {}
    impl BinImpl for HesperSettingsPage {}
}

glib::wrapper! {
    /// 内嵌于主内容栈的音频、歌词偏移、外观、桌面集成与存储设置页（以 `AdwNavigationView` 承接 Account & Wrapper 子页面，保持 240Hz 无遮罩切换）。
    pub struct HesperSettingsPage(ObjectSubclass<settings_imp::HesperSettingsPage>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl HesperSettingsPage {
    pub fn new(action_tx: async_channel::Sender<UiAction>) -> Self {
        let page: Self = glib::Object::new();
        page.set_action_sender(action_tx);
        page
    }

    pub fn set_action_sender(&self, action_tx: async_channel::Sender<UiAction>) {
        *self.imp().action_tx.borrow_mut() = Some(action_tx.clone());
        if let Some(account_page) = self.imp().account_page.get() {
            account_page.set_action_sender(action_tx);
        }
    }

    pub fn account_page(&self) -> Option<&HesperAccountPage> {
        self.imp().account_page.get()
    }

    pub(crate) fn with_signals_suppressed<F: FnOnce()>(&self, f: F) {
        let prev = self.imp().suppress_signals.replace(true);
        f();
        self.imp().suppress_signals.set(prev);
    }

    pub fn open_account_subpage(&self) {
        let nav = &self.imp().settings_nav_view;
        let visible_tag = nav.visible_page().and_then(|p| p.tag());
        if visible_tag.as_deref() != Some("account") {
            nav.push_by_tag("account");
        }
        self.emit_action(UiAction::OpenAccountPage);
    }

    pub fn pop_to_root(&self) {
        let nav = &self.imp().settings_nav_view;
        let visible_tag = nav.visible_page().and_then(|p| p.tag());
        if visible_tag.as_deref() != Some("root") {
            nav.pop_to_tag("root");
        }
    }

    pub fn is_account_subpage_visible(&self) -> bool {
        self.imp()
            .settings_nav_view
            .visible_page()
            .and_then(|p| p.tag())
            .as_deref()
            == Some("account")
    }

    pub(crate) fn connect_subpage_changed(&self, callback: impl Fn() + 'static) {
        self.imp()
            .settings_nav_view
            .connect_visible_page_notify(move |_| callback());
    }

    fn root_scrolled_window(&self) -> Option<gtk::ScrolledWindow> {
        let mut child = self.imp().settings_page.first_child();
        while let Some(w) = child {
            if let Ok(sw) = w.clone().downcast::<gtk::ScrolledWindow>() {
                return Some(sw);
            }
            child = w.next_sibling();
        }
        None
    }

    pub fn active_scroll_offset(&self) -> f64 {
        if self.is_account_subpage_visible() {
            self.imp()
                .account_page
                .get()
                .map_or(0.0, HesperAccountPage::scroll_offset)
        } else {
            self.root_scrolled_window()
                .map_or(0.0, |sw| sw.vadjustment().value().max(0.0))
        }
    }

    pub(crate) fn connect_scroll_changed(&self, callback: impl Fn() + Clone + 'static) {
        if let Some(sw) = self.root_scrolled_window() {
            let cb = callback.clone();
            sw.vadjustment().connect_value_changed(move |_| cb());
        }
        if let Some(account_page) = self.imp().account_page.get() {
            account_page.connect_scroll_changed(callback);
        }
    }

    pub fn apply_auth_status(&self, status: &AuthStatus) {
        if let Some(account_page) = self.imp().account_page.get() {
            account_page.apply_auth_status(status);
        }
    }

    pub fn apply_wrapper_health(&self, health: &WrapperHealth) {
        if let Some(account_page) = self.imp().account_page.get() {
            account_page.apply_wrapper_health(health);
        }
    }

    fn emit_action(&self, action: UiAction) {
        if let Some(tx) = self.imp().action_tx.borrow().as_ref() {
            let _ = tx.try_send(action);
        }
    }

    fn wire_signals(&self) {
        let imp = self.imp();

        let page_weak = self.downgrade();
        imp.account_wrapper_row.connect_activated(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.open_account_subpage();
            }
        });

        let page_weak = self.downgrade();
        imp.strict_bit_perfect_row
            .connect_active_notify(move |row| {
                if let Some(page) = page_weak.upgrade()
                    && !page.imp().suppress_signals.get()
                {
                    page.emit_action(UiAction::SetStrictBitPerfect(row.is_active()));
                }
            });

        let page_weak = self.downgrade();
        imp.audio_quality_row.connect_selected_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                let priority = am_core::AudioQualityPriority::from_index(row.selected());
                page.emit_action(UiAction::SetAudioQualityPriority(priority));
            }
        });

        let page_weak = self.downgrade();
        imp.atmos_output_mode_row
            .connect_selected_notify(move |row| {
                if let Some(page) = page_weak.upgrade()
                    && !page.imp().suppress_signals.get()
                {
                    let mode = am_core::AtmosOutputMode::from_index(row.selected());
                    page.imp().atmos_output_mode.set(mode);
                    page.sync_atmos_customization_rows();
                    page.emit_action(UiAction::SetAtmosOutputMode(mode));
                }
            });

        let page_weak = self.downgrade();
        imp.choose_hrtf_btn.connect_clicked(move |_| {
            let Some(page) = page_weak.upgrade() else {
                return;
            };
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("SOFA HRTF (*.sofa)"));
            filter.add_pattern("*.sofa");
            filter.add_pattern("*.SOFA");
            let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let dialog = gtk::FileDialog::builder()
                .title(am_core::tr("Custom HRTF (.sofa)"))
                .filters(&filters)
                .default_filter(&filter)
                .modal(true)
                .build();
            let parent = page.root().and_then(|r| r.downcast::<gtk::Window>().ok());
            let page_weak_cb = page.downgrade();
            dialog.open(parent.as_ref(), gtk::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                    && let Some(page) = page_weak_cb.upgrade()
                {
                    page.emit_action(UiAction::ImportCustomHrtf(path));
                }
            });
        });

        let page_weak = self.downgrade();
        imp.reset_hrtf_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::ResetCustomHrtf);
            }
        });

        let page_weak = self.downgrade();
        imp.choose_speaker_layout_btn.connect_clicked(move |_| {
            let Some(page) = page_weak.upgrade() else {
                return;
            };
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Speaker Layout (*.yaml, *.yml)"));
            filter.add_pattern("*.yaml");
            filter.add_pattern("*.yml");
            filter.add_pattern("*.YAML");
            filter.add_pattern("*.YML");
            let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let dialog = gtk::FileDialog::builder()
                .title(am_core::tr("Custom Speaker Layout (.yaml)"))
                .filters(&filters)
                .default_filter(&filter)
                .modal(true)
                .build();
            let parent = page.root().and_then(|r| r.downcast::<gtk::Window>().ok());
            let page_weak_cb = page.downgrade();
            dialog.open(parent.as_ref(), gtk::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                    && let Some(page) = page_weak_cb.upgrade()
                {
                    page.emit_action(UiAction::ImportCustomSpeakerLayout(path));
                }
            });
        });

        let page_weak = self.downgrade();
        imp.reset_speaker_layout_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::ResetCustomSpeakerLayout);
            }
        });

        let page_weak = self.downgrade();
        imp.hdmi_passthrough_row.connect_active_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetHdmiPassthroughEnabled(row.is_active()));
            }
        });

        let page_weak = self.downgrade();
        imp.copy_hires_conf_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                let guide = format_hires_pipewire_guide();
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(guide.conf_content);
                }
                page.emit_action(UiAction::CopyTextToClipboard {
                    label: guide.conf_path.to_string(),
                    text: guide.conf_content.to_string(),
                });
            }
        });

        let page_weak = self.downgrade();
        imp.open_hires_guide_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::OpenHiresGuide);
            }
        });

        let page_weak = self.downgrade();
        for row in [
            &imp.fluid_engine_row,
            &imp.fluid_rate_row,
            &imp.fluid_scale_row,
        ] {
            let weak = self.downgrade();
            row.connect_selected_notify(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.emit_fluid_settings();
                }
            });
        }
        imp.freeze_fluid_row.connect_active_notify(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_fluid_settings();
            }
        });

        let page_weak = self.downgrade();
        imp.motion_artwork_row.connect_active_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetMotionArtwork(row.is_active()));
            }
        });

        let page_weak = self.downgrade();
        imp.long_title_scroll_row.connect_active_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetLongTitleScroll(row.is_active()));
            }
        });

        let page_weak = self.downgrade();
        imp.blend_mode_row.connect_active_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetLyricsBlendPlusLighter(row.is_active()));
            }
        });

        let page_weak = self.downgrade();
        imp.offset_spin_row.connect_value_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                let val = clamp_offset_ms(row.value().round() as i32);
                page.commit_offset_ms(val);
            }
        });

        let page_weak = self.downgrade();
        imp.offset_minus_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                let next = {
                    let mut st = page.imp().offset_state.borrow_mut();
                    st.adjust_active_by(-OFFSET_STEP_MS)
                };
                page.sync_offset_spin_and_emit(next);
            }
        });

        let page_weak = self.downgrade();
        imp.offset_reset_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                let next = {
                    let mut st = page.imp().offset_state.borrow_mut();
                    st.reset_active_ms()
                };
                page.sync_offset_spin_and_emit(next);
            }
        });

        let page_weak = self.downgrade();
        imp.offset_plus_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                let next = {
                    let mut st = page.imp().offset_state.borrow_mut();
                    st.adjust_active_by(OFFSET_STEP_MS)
                };
                page.sync_offset_spin_and_emit(next);
            }
        });

        let page_weak = self.downgrade();
        imp.language_row.connect_selected_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                let lang = am_core::AppLanguage::from_index(row.selected());
                page.emit_action(UiAction::SetLanguage(lang));
            }
        });

        let page_weak = self.downgrade();
        imp.idle_inhibit_row.connect_active_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetIdleInhibitEnabled(row.is_active()));
            }
        });

        let page_weak = self.downgrade();
        imp.clear_cache_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::ClearDiskCache);
            }
        });

        let page_weak = self.downgrade();
        imp.rotate_device_id_btn.connect_clicked(move |_| {
            if let Some(page) = page_weak.upgrade() {
                page.emit_action(UiAction::RotateDeviceId);
            }
        });
    }

    pub fn set_account_summary(&self, summary: &str) {
        let row = &self.imp().account_wrapper_row;
        if row.subtitle().as_deref() != Some(summary) {
            row.set_subtitle(summary);
        }
    }

    pub fn hires_conf_row(&self) -> &adw::ExpanderRow {
        &self.imp().hires_conf_row
    }

    pub fn settings_heading_label(&self) -> &gtk::Label {
        &self.imp().settings_heading_label
    }

    pub fn settings_clamp_max_width(&self) -> Option<i32> {
        find_descendant_clamp(self.imp().settings_page.upcast_ref()).map(|c| c.maximum_size())
    }

    fn commit_offset_ms(&self, offset_ms: i32) {
        let (sink_node_name, mode, clamped) = {
            let mut st = self.imp().offset_state.borrow_mut();
            let clamped = st.set_active_ms(offset_ms);
            (st.sink_node_name.clone(), st.route_mode, clamped)
        };
        self.emit_action(UiAction::SetLyricsOffset {
            sink_node_name,
            mode,
            offset_ms: clamped,
        });
    }

    fn sync_offset_spin_and_emit(&self, offset_ms: i32) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.offset_spin_row.set_value(f64::from(offset_ms));
        imp.suppress_signals.set(prev);

        let (sink_node_name, mode) = {
            let st = imp.offset_state.borrow();
            (st.sink_node_name.clone(), st.route_mode)
        };
        self.emit_action(UiAction::SetLyricsOffset {
            sink_node_name,
            mode,
            offset_ms,
        });
    }

    pub(crate) fn set_current_stream(&self, description: &str) {
        let row = &self.imp().current_stream_row;
        if row.subtitle().as_deref() != Some(description) {
            row.set_subtitle(description);
        }
    }

    pub(crate) fn set_output_status(&self, details: &BadgeDetails) {
        let status = format!("{}\n{}", details.headline, details.explanation);
        let row = &self.imp().current_output_status_row;
        if row.subtitle().as_deref() != Some(status.as_str()) {
            row.set_subtitle(&status);
        }
    }

    pub(crate) fn set_output_device(&self, sink_name: &str, mode: OutputRouteMode) {
        let imp = self.imp();
        if imp
            .playback_device
            .borrow()
            .as_ref()
            .is_some_and(|(name, route)| name == sink_name && *route == mode)
        {
            return;
        }
        imp.playback_device
            .replace(Some((sink_name.to_owned(), mode)));
        self.refresh_device_rows();
    }

    fn refresh_device_rows(&self) {
        let imp = self.imp();
        let state = imp.offset_state.borrow();
        let offset = format_offset_sink_subtitle(&state.sink_node_name, state.route_mode);
        let playback = imp.playback_device.borrow();
        let current = playback
            .as_ref()
            .map(|(name, mode)| format_offset_sink_subtitle(name, *mode));
        for (row, subtitle) in [
            (&*imp.offset_sink_row, offset.as_str()),
            (
                &*imp.current_output_device_row,
                current.as_deref().unwrap_or(&offset),
            ),
        ] {
            if row.subtitle().as_deref() != Some(subtitle) {
                row.set_subtitle(subtitle);
            }
        }
    }

    pub fn set_strict_bit_perfect(&self, strict: bool) {
        let imp = self.imp();
        if imp.strict_bit_perfect_row.is_active() == strict {
            return;
        }
        let prev = imp.suppress_signals.replace(true);
        imp.strict_bit_perfect_row.set_active(strict);
        imp.suppress_signals.set(prev);
    }

    pub fn set_audio_quality_priority(&self, priority: am_core::AudioQualityPriority) {
        let imp = self.imp();
        let target = priority.to_index();
        if imp.audio_quality_row.selected() == target {
            return;
        }
        let prev = imp.suppress_signals.replace(true);
        imp.audio_quality_row.set_selected(target);
        imp.suppress_signals.set(prev);
    }

    pub fn set_atmos_renderer_hint(&self, orender_ready: bool) {
        self.imp().orender_ready.set(Some(orender_ready));
        self.sync_atmos_customization_rows();
    }

    /// 同步杜比全景声输出模式、自定义 `.sofa` HRTF 与自定义 `.yaml` 扬声器布局的可见性、副标题及「恢复默认」常驻按钮敏感态。
    pub fn set_atmos_output_config(
        &self,
        mode: am_core::AtmosOutputMode,
        custom_hrtf_name: Option<&str>,
        custom_speaker_layout_name: Option<&str>,
    ) {
        let imp = self.imp();
        imp.atmos_output_mode.set(mode);
        *imp.custom_hrtf_name.borrow_mut() = custom_hrtf_name.map(str::to_owned);
        *imp.custom_speaker_layout_name.borrow_mut() =
            custom_speaker_layout_name.map(str::to_owned);

        let target = mode.to_index();
        if imp.atmos_output_mode_row.selected() != target {
            let prev = imp.suppress_signals.replace(true);
            imp.atmos_output_mode_row.set_selected(target);
            imp.suppress_signals.set(prev);
        }
        self.sync_atmos_customization_rows();
    }

    fn sync_atmos_customization_rows(&self) {
        let imp = self.imp();
        let mode = imp.atmos_output_mode.get();
        let is_binaural = mode.is_binaural();
        imp.custom_hrtf_row.set_visible(is_binaural);
        imp.custom_speaker_layout_row.set_visible(!is_binaural);

        let ready = imp.orender_ready.get();
        let rows: [&adw::ActionRow; 3] = [
            imp.atmos_output_mode_row.upcast_ref(),
            &imp.custom_hrtf_row,
            &imp.custom_speaker_layout_row,
        ];
        for row in rows {
            row.set_sensitive(ready == Some(true));
        }
        if let Some(ready) = ready {
            imp.audio_quality_row.set_subtitle(if ready {
                am_core::tr(
                    "Atmos renderer: Omniphony orender ready (or HDMI passthrough when enabled)",
                )
            } else {
                am_core::tr("Atmos renderer: 5.1 Core PCM fallback (orender not installed)")
            });
            if !ready {
                let fallback = am_core::tr("orender not installed, using 5.1 Core PCM fallback");
                for row in rows {
                    row.set_subtitle(fallback);
                }
                return;
            }
        }
        imp.atmos_output_mode_row.set_subtitle(am_core::tr(
            "Select headphone binaural rendering or Omniphony speaker preset",
        ));
        let zh = am_core::active_language() == am_core::ResolvedLanguage::ZhCn;

        let hrtf_name = imp.custom_hrtf_name.borrow().clone();
        let has_custom_hrtf = hrtf_name.is_some();
        imp.reset_hrtf_btn.set_visible(true);
        imp.reset_hrtf_btn.set_sensitive(has_custom_hrtf);
        let hrtf_subtitle = match hrtf_name {
            Some(name) => {
                if zh {
                    format!("已导入：{name}")
                } else {
                    format!("Custom: {name}")
                }
            }
            None => am_core::tr("Default: orender built-in binaural (KEMAR)").to_owned(),
        };
        if imp.custom_hrtf_row.subtitle().as_deref() != Some(hrtf_subtitle.as_str()) {
            imp.custom_hrtf_row.set_subtitle(&hrtf_subtitle);
        }

        let layout_name = imp.custom_speaker_layout_name.borrow().clone();
        let has_custom_layout = layout_name.is_some();
        imp.reset_speaker_layout_btn.set_visible(true);
        imp.reset_speaker_layout_btn
            .set_sensitive(has_custom_layout);
        let preset_key = mode.layout_key().unwrap_or("5.1");
        let layout_subtitle = match layout_name {
            Some(name) => {
                if zh {
                    format!("已导入：{name}")
                } else {
                    format!("Custom: {name}")
                }
            }
            None => {
                if zh {
                    format!("默认：{preset_key} 标准预设")
                } else {
                    format!("Default: {preset_key} standard preset")
                }
            }
        };
        if imp.custom_speaker_layout_row.subtitle().as_deref() != Some(layout_subtitle.as_str()) {
            imp.custom_speaker_layout_row.set_subtitle(&layout_subtitle);
        }
    }

    pub fn set_hdmi_passthrough_enabled(&self, enabled: bool) {
        let imp = self.imp();
        if imp.hdmi_passthrough_row.is_active() == enabled {
            return;
        }
        let prev = imp.suppress_signals.replace(true);
        imp.hdmi_passthrough_row.set_active(enabled);
        imp.suppress_signals.set(prev);
    }

    /// 结合实时 PipeWire Sink 探测结果控制 HDMI IEC 61937 直通开关的可用态与副标题。
    pub fn set_hdmi_passthrough_supported(&self, supported: bool) {
        let imp = self.imp();
        imp.hdmi_passthrough_supported.set(supported);
        imp.hdmi_passthrough_row.set_sensitive(supported);
        let subtitle = if supported {
            am_core::tr(
                "Bitstream E-AC-3 to compatible HDMI sinks when Dolby Atmos priority is selected",
            )
        } else {
            am_core::tr("No IEC 61937 E-AC-3 compatible HDMI output device detected")
        };
        if imp.hdmi_passthrough_row.subtitle().as_deref() != Some(subtitle) {
            imp.hdmi_passthrough_row.set_subtitle(subtitle);
        }
    }

    /// 语言热切换后刷新包含动态拼接文案的设置行（当前输出设备 + 自动识别路由、HDMI 直通提示、Atmos 渲染器提示）。
    pub fn refresh_dynamic_translations(&self) {
        let imp = self.imp();
        self.refresh_device_rows();
        self.set_hdmi_passthrough_supported(imp.hdmi_passthrough_supported.get());
        self.sync_atmos_customization_rows();
    }

    fn emit_fluid_settings(&self) {
        use am_core::{FluidEngine, FluidFrameRate, FluidRenderScale, FluidSettings};
        let imp = self.imp();
        if imp.suppress_signals.get() {
            return;
        }
        self.emit_action(UiAction::SetFluidSettings(FluidSettings {
            engine: if imp.fluid_engine_row.selected() == 1 {
                FluidEngine::Isolation
            } else {
                FluidEngine::Mesh
            },
            frame_rate: FluidFrameRate::from_index(imp.fluid_rate_row.selected()),
            render_scale: FluidRenderScale::from_index(imp.fluid_scale_row.selected()),
            freeze_on_pause: imp.freeze_fluid_row.is_active(),
        }));
    }

    pub(crate) fn set_fluid_settings(&self, settings: am_core::FluidSettings) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.fluid_engine_row.set_selected(u32::from(
            settings.engine == am_core::FluidEngine::Isolation,
        ));
        imp.fluid_rate_row
            .set_selected(settings.frame_rate.to_index());
        imp.fluid_scale_row
            .set_selected(settings.render_scale.to_index());
        imp.freeze_fluid_row.set_active(settings.freeze_on_pause);
        imp.suppress_signals.set(prev);
    }

    pub(crate) fn set_motion_artwork(&self, enabled: bool) {
        self.with_signals_suppressed(|| self.imp().motion_artwork_row.set_active(enabled));
    }

    pub(crate) fn set_long_title_scroll(&self, enabled: bool) {
        let imp = self.imp();
        if imp.long_title_scroll_row.is_active() == enabled {
            return;
        }
        let prev = imp.suppress_signals.replace(true);
        imp.long_title_scroll_row.set_active(enabled);
        imp.suppress_signals.set(prev);
    }

    pub(crate) fn set_blend_plus_lighter(&self, enabled: bool) {
        let imp = self.imp();
        let prev = imp.suppress_signals.replace(true);
        imp.blend_mode_row.set_active(enabled);
        imp.suppress_signals.set(prev);
    }

    pub fn set_language(&self, lang: am_core::AppLanguage) {
        let imp = self.imp();
        let target = lang.to_index();
        if imp.language_row.selected() == target {
            return;
        }
        let prev = imp.suppress_signals.replace(true);
        imp.language_row.set_selected(target);
        imp.suppress_signals.set(prev);
    }

    pub fn set_idle_inhibit_enabled(&self, enabled: bool) {
        let imp = self.imp();
        if imp.idle_inhibit_row.is_active() == enabled {
            return;
        }
        let prev = imp.suppress_signals.replace(true);
        imp.idle_inhibit_row.set_active(enabled);
        imp.suppress_signals.set(prev);
    }

    pub fn set_cache_summary(&self, summary: &str, can_clear: bool) {
        let imp = self.imp();
        if imp.cache_usage_row.subtitle().as_deref() != Some(summary) {
            imp.cache_usage_row.set_subtitle(summary);
        }
        if imp.clear_cache_btn.is_sensitive() != can_clear {
            imp.clear_cache_btn.set_sensitive(can_clear);
        }
    }

    pub fn set_device_id(&self, device_id: &str) {
        let label = if device_id.trim().is_empty() {
            "Not initialized"
        } else {
            device_id
        };
        let row = &self.imp().device_id_row;
        if row.subtitle().as_deref() != Some(label) {
            row.set_subtitle(label);
        }
    }

    pub fn apply_offset_state(&self, state: &OffsetState) {
        let imp = self.imp();
        *imp.offset_state.borrow_mut() = state.clone();
        self.refresh_device_rows();

        let prev = imp.suppress_signals.replace(true);
        let target_val = f64::from(clamp_offset_ms(state.offset_ms));
        if (imp.offset_spin_row.value() - target_val).abs() > f64::EPSILON {
            imp.offset_spin_row.set_value(target_val);
        }
        imp.suppress_signals.set(prev);
    }
}

/// 弹出 PipeWire Hi-Res (`99-hesper-hires.conf`) 一键配置引导弹窗。
pub fn present_hires_guide_dialog(
    parent: &impl IsA<gtk::Widget>,
    action_tx: Option<async_channel::Sender<UiAction>>,
) {
    let guide = format_hires_pipewire_guide();
    let details = BadgeDetails {
        tone: crate::badges::BadgeTone::Neutral,
        pill_text: "PipeWire Hi-Res Guide".to_string(),
        headline: "Enable PipeWire Hi-Res Sample Rate Switching".to_string(),
        explanation: format!(
            "Create `{}` with the allowed sample rates below and restart PipeWire/WirePlumber so DAC clocks follow 44.1 / 48 / 88.2 / 96 / 176.4 / 192 kHz natively.",
            guide.conf_path
        ),
        action_hint: Some(
            "After restarting PipeWire, retry playback or enable Strict Bit-Perfect mode."
                .to_string(),
        ),
        recommends_hires_guide: true,
    };
    present_badge_details_alert(parent, &details, action_tx);
}

/// 弹出 Strict `ClockMismatch` 错误及 `99-hesper-hires.conf` 配置引导弹窗。
pub fn present_clock_mismatch_dialog(
    parent: &impl IsA<gtk::Widget>,
    requested_hz: u32,
    actual_hz: u32,
    reason: &NonBitPerfectReason,
    action_tx: Option<async_channel::Sender<UiAction>>,
) {
    let details = describe_clock_mismatch(requested_hz, actual_hz, reason);
    present_badge_details_alert(parent, &details, action_tx);
}

fn present_badge_details_alert(
    parent: &impl IsA<gtk::Widget>,
    details: &BadgeDetails,
    action_tx: Option<async_channel::Sender<UiAction>>,
) {
    let mut body_parts = vec![details.explanation.clone()];
    if let Some(hint) = &details.action_hint {
        body_parts.push(hint.clone());
    }

    let dialog = adw::AlertDialog::builder()
        .heading(&details.headline)
        .body(body_parts.join("\n\n"))
        .close_response("close")
        .default_response("close")
        .build();

    if details.recommends_hires_guide {
        let guide = format_hires_pipewire_guide();
        let extra = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        let path_label = gtk::Label::builder()
            .label(guide.conf_path)
            .xalign(0.0)
            .build();
        path_label.add_css_class("caption-heading");
        let code_label = gtk::Label::builder()
            .label(guide.shell_command.clone())
            .xalign(0.0)
            .selectable(true)
            .wrap(true)
            .build();
        code_label.add_css_class("hesper-code-preview");
        extra.append(&path_label);
        extra.append(&code_label);
        dialog.set_extra_child(Some(&extra));

        dialog.add_response("copy-hires", "Copy 99-hesper-hires.conf");
        dialog.set_response_appearance("copy-hires", adw::ResponseAppearance::Suggested);
    }

    if action_tx.is_some() {
        dialog.add_response("open-settings", "Audio Settings");
    }
    dialog.add_response("close", "Close");

    let guide = format_hires_pipewire_guide();
    dialog.connect_response(None, move |_, response| match response {
        "copy-hires" => {
            if let Some(display) = gdk::Display::default() {
                display.clipboard().set_text(guide.conf_content);
            }
            if let Some(tx) = &action_tx {
                let _ = tx.try_send(UiAction::CopyTextToClipboard {
                    label: guide.conf_path.to_string(),
                    text: guide.conf_content.to_string(),
                });
            }
        }
        "open-settings" => {
            if let Some(tx) = &action_tx {
                let _ = tx.try_send(UiAction::OpenSettings);
            }
        }
        _ => {}
    });

    dialog.present(Some(parent));
}

fn find_descendant_clamp(widget: &gtk::Widget) -> Option<adw::Clamp> {
    if let Some(clamp) = widget.downcast_ref::<adw::Clamp>() {
        return Some(clamp.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = find_descendant_clamp(&current) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combo_popover_keeps_equal_insets_around_the_first_and_last_rows() {
        fn descendant(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.css_name() == name {
                return Some(widget.clone());
            }
            std::iter::successors(widget.first_child(), WidgetExt::next_sibling)
                .find_map(|child| descendant(&child, name))
        }
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let row = adw::ComboRow::builder()
                .title("Flow Render Scale")
                .model(&gtk::StringList::new(&["0.5x", "0.75x", "1.0x"]))
                .selected(2)
                .build();
            let list = gtk::ListBox::new();
            list.add_css_class("boxed-list");
            list.append(&row);
            let host = gtk::Window::builder()
                .child(&list)
                .default_width(480)
                .build();
            host.add_css_class("hesper-window");
            host.present();
            let popover = descendant(row.upcast_ref(), "popover")
                .and_downcast::<gtk::Popover>()
                .unwrap();
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
            popover.popup();
            let contents = descendant(popover.upcast_ref(), "contents").unwrap();
            let view = descendant(&contents, "listview").unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while view.height() == 0 && std::time::Instant::now() < deadline {
                ctx.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let bounds = contents.compute_bounds(&popover).unwrap();
            let first = view
                .first_child()
                .unwrap()
                .compute_bounds(&popover)
                .unwrap();
            let last = view.last_child().unwrap().compute_bounds(&popover).unwrap();
            // 1px border + 6px padding. Measure real row bounds, including
            // any extra spacing GTK may add inside the scroll container.
            assert!(last.y() > first.y());
            assert_eq!(first.x() - bounds.x(), 7.0);
            assert_eq!(first.y() - bounds.y(), 7.0);
            assert_eq!(bounds.bottom_right().x() - last.bottom_right().x(), 7.0);
            assert_eq!(bounds.bottom_right().y() - last.bottom_right().y(), 7.0);
            popover.popdown();
            host.close();
        });
    }

    #[test]
    fn fluid_rows_default_to_mesh_60_full_and_restore_without_emitting_changes() {
        use am_core::{FluidEngine, FluidFrameRate, FluidRenderScale, FluidSettings};
        crate::run_gtk_test(|| {
            let (tx, rx) = async_channel::unbounded();
            let page = HesperSettingsPage::new(tx);
            let imp = page.imp();
            assert_eq!(imp.fluid_engine_row.selected(), 0);
            assert_eq!(imp.fluid_rate_row.selected(), 1);
            assert_eq!(imp.fluid_scale_row.selected(), 2);
            assert!(!imp.freeze_fluid_row.is_active());
            assert!(imp.long_title_scroll_row.is_active());
            let rate_model = imp
                .fluid_rate_row
                .model()
                .and_downcast::<gtk::StringList>()
                .expect("fluid_rate_row StringList");
            assert_eq!(rate_model.n_items(), 5);
            assert_eq!(rate_model.string(0).as_deref(), Some("30 fps"));
            assert_eq!(rate_model.string(1).as_deref(), Some("60 fps"));
            assert_eq!(rate_model.string(2).as_deref(), Some("90 fps"));
            assert_eq!(rate_model.string(3).as_deref(), Some("120 fps"));
            assert_eq!(rate_model.string(4).as_deref(), Some("Follow Display"));
            let scale_model = imp
                .fluid_scale_row
                .model()
                .and_downcast::<gtk::StringList>()
                .expect("fluid_scale_row StringList");
            assert_eq!(scale_model.n_items(), 3);
            assert_eq!(scale_model.string(0).as_deref(), Some("0.5x"));
            assert_eq!(scale_model.string(1).as_deref(), Some("0.75x"));
            assert_eq!(scale_model.string(2).as_deref(), Some("1.0x"));

            for rate in FluidFrameRate::ALL {
                let settings = FluidSettings {
                    engine: FluidEngine::Isolation,
                    frame_rate: rate,
                    render_scale: FluidRenderScale::ThreeQuarters,
                    freeze_on_pause: true,
                };
                page.set_fluid_settings(settings);
                assert_eq!(imp.fluid_rate_row.selected(), rate.to_index());
                assert_eq!(imp.fluid_scale_row.selected(), 1);
                assert!(rx.is_empty());
            }

            let settings = FluidSettings {
                engine: FluidEngine::Isolation,
                frame_rate: FluidFrameRate::Fps30,
                render_scale: FluidRenderScale::Full,
                freeze_on_pause: true,
            };
            page.set_fluid_settings(settings);
            assert!(rx.is_empty());
            for scale in [
                FluidRenderScale::Half,
                FluidRenderScale::ThreeQuarters,
                FluidRenderScale::Full,
            ] {
                imp.fluid_scale_row.set_selected(scale.to_index());
                let Ok(UiAction::SetFluidSettings(actual)) = rx.try_recv() else {
                    panic!("missing scale change");
                };
                assert_eq!(
                    actual,
                    FluidSettings {
                        render_scale: scale,
                        ..settings
                    }
                );
                assert!(rx.is_empty());
            }
            imp.freeze_fluid_row.set_active(false);
            let UiAction::SetFluidSettings(actual) = rx.try_recv().unwrap() else {
                panic!("unexpected action")
            };
            assert_eq!(
                actual,
                FluidSettings {
                    freeze_on_pause: false,
                    ..settings
                }
            );
            for rate in [
                FluidFrameRate::Fps90,
                FluidFrameRate::Fps120,
                FluidFrameRate::Native,
                FluidFrameRate::Fps60,
            ] {
                imp.fluid_rate_row.set_selected(rate.to_index());
                assert!(matches!(
                    rx.try_recv(),
                    Ok(UiAction::SetFluidSettings(FluidSettings {
                        frame_rate,
                        ..
                    })) if frame_rate == rate
                ));
            }
            imp.fluid_engine_row.set_selected(0);
            assert!(
                matches!(rx.try_recv(), Ok(UiAction::SetFluidSettings(s)) if s == FluidSettings::default())
            );

            assert!(imp.motion_artwork_row.is_active());
            page.set_motion_artwork(false);
            assert!(!imp.motion_artwork_row.is_active());
            imp.motion_artwork_row.set_active(true);
            assert!(matches!(
                rx.try_recv(),
                Ok(UiAction::SetMotionArtwork(true))
            ));

            page.set_long_title_scroll(false);
            assert!(!imp.long_title_scroll_row.is_active());
            assert!(rx.is_empty());
            imp.long_title_scroll_row.set_active(true);
            assert!(matches!(
                rx.try_recv(),
                Ok(UiAction::SetLongTitleScroll(true))
            ));
        });
    }

    #[test]
    fn settings_and_account_share_centered_form_edges_at_tile_and_desktop_widths() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let settings: HesperSettingsPage = glib::Object::new();
            let account = settings.account_page().unwrap();
            let root = &*settings.imp().settings_page;
            let subpage = &*account.imp().account_scroll;
            let root_group = settings
                .imp()
                .account_wrapper_row
                .ancestor(adw::PreferencesGroup::static_type())
                .unwrap();
            let account_group = account
                .imp()
                .account_status_row
                .ancestor(adw::PreferencesGroup::static_type())
                .unwrap();
            assert!(settings.measure(gtk::Orientation::Horizontal, -1).0 <= 500);
            assert!(subpage.measure(gtk::Orientation::Horizontal, -1).0 <= 500);
            for width in [500, 870, 1400] {
                root.allocate(width, 740, -1, None);
                subpage.allocate(width, 740, -1, None);
                let a = root_group.compute_bounds(root).unwrap();
                let b = account_group.compute_bounds(subpage).unwrap();
                let title = settings
                    .settings_heading_label()
                    .compute_bounds(root)
                    .unwrap();
                assert_eq!(title.x(), a.x());
                assert_eq!((a.x(), a.width()), (b.x(), b.width()), "width {width}");
                let right = width as f32 - a.x() - a.width();
                assert!(a.x() >= 36.0 && (right - a.x()).abs() <= 1.0, "{a:?}");
                if width == 500 {
                    assert_eq!((a.x(), right), (36.0, 36.0));
                } else if width == 1400 {
                    assert_eq!(a.width(), 760.0);
                }
            }
        });
    }

    #[test]
    fn validates_wrapper_loopback_urls_strictly() {
        // 允许的回环地址
        for valid in [
            "http://127.0.0.1:8080",
            "http://127.0.0.1:10021",
            "https://127.0.0.1:8080/",
            "http://127.0.1.5:8080",
            "http://localhost:8080",
            "http://LOCALHOST:8080",
            "http://[::1]:8080",
        ] {
            assert!(
                validate_wrapper_loopback_url(valid).is_ok(),
                "expected valid loopback url: {valid}"
            );
        }

        // 严禁的非回环/非法地址
        for invalid in [
            "",
            "   ",
            "not a url",
            "ftp://127.0.0.1:10021",
            "ws://localhost:10021",
            "http://user:pass@127.0.0.1:10021",
            "http://0.0.0.0:10021",
            "http://[::]:10021",
            "http://192.168.1.50:10021",
            "http://10.0.0.5:10021",
            "http://172.16.0.10:10021",
            "http://8.8.8.8:10021",
            "http://example.com:10021",
            "http://localhost.evil.com:10021",
            "http://music.local:10021",
        ] {
            assert!(
                validate_wrapper_loopback_url(invalid).is_err(),
                "expected rejection for non-loopback/invalid url: {invalid}"
            );
        }
    }

    #[test]
    fn offset_state_resolves_clamps_and_switches_modes() {
        let mut store = LyricsOffsetStore::default();
        store.set_ms("usb-dac", OutputRouteMode::PcmStandard, -40);
        store.set_ms("usb-dac", OutputRouteMode::PcmBitPerfect, 20);

        let mut state = OffsetState::from_store("usb-dac", OutputRouteMode::PcmBitPerfect, store);
        assert_eq!(state.offset_ms, 20);

        // +10 / -10 微调与清零
        assert_eq!(state.adjust_active_by(10), 30);
        assert_eq!(state.adjust_active_by(-10), 20);
        assert_eq!(state.reset_active_ms(), 0);

        // 钳位在 -2000..=2000 ms
        assert_eq!(state.set_active_ms(9_999), OFFSET_MAX_MS);
        assert_eq!(state.set_active_ms(-9_999), OFFSET_MIN_MS);

        // 切换模式回退至 PcmStandard
        assert_eq!(state.set_route_mode(OutputRouteMode::AtmosBinaural), -40);

        // 未知设备回退 0 ms
        assert_eq!(state.set_active_sink("new-sink"), 0);
    }

    #[test]
    fn offset_sink_subtitle_includes_auto_detected_route_mode() {
        assert_eq!(
            format_offset_sink_subtitle_for(
                "default",
                OutputRouteMode::PcmBitPerfect,
                am_core::ResolvedLanguage::En,
            ),
            "Default PipeWire Sink · PCM Bit-Perfect"
        );
        assert_eq!(
            format_offset_sink_subtitle_for(
                "alsa_output.usb-dac",
                OutputRouteMode::HdmiPassthrough,
                am_core::ResolvedLanguage::En,
            ),
            "alsa_output.usb-dac · HDMI Passthrough"
        );
        assert_eq!(
            format_offset_sink_subtitle_for(
                "",
                OutputRouteMode::PcmStandard,
                am_core::ResolvedLanguage::ZhCn,
            ),
            "默认 PipeWire 输出设备 · PCM 标准"
        );
    }

    #[test]
    fn wrapper_health_state_distinguishes_offline_and_unauthenticated_copy() {
        assert!(WrapperHealthState::Online.is_authenticated_online());
        assert!(!WrapperHealthState::Online.is_reachable_unauthenticated());

        for st in [
            WrapperHealthState::Unauthenticated,
            WrapperHealthState::SessionExpired,
        ] {
            assert!(!st.is_authenticated_online());
            assert!(st.is_reachable_unauthenticated());
            assert_eq!(
                st.preview_playback_toast(),
                "Wrapper v2 not signed in — playing 30s Preview (sign in under Account & Wrapper)"
            );
            assert_eq!(
                st.no_preview_url_toast(),
                "No preview URL available — sign in to Wrapper v2 for full playback"
            );
        }

        for st in [
            WrapperHealthState::Offline,
            WrapperHealthState::Unconfigured,
            WrapperHealthState::Error,
        ] {
            assert!(!st.is_authenticated_online());
            assert!(!st.is_reachable_unauthenticated());
            assert_eq!(
                st.preview_playback_toast(),
                "Wrapper v2 offline — playing 30s Preview (see Account & Wrapper)"
            );
            assert_eq!(
                st.no_preview_url_toast(),
                "No preview URL available — start Wrapper v2 for full playback"
            );
        }

        assert!(
            WrapperHealthState::Unauthenticated
                .preview_status_banner()
                .contains("sign in under Account & Wrapper")
        );
        assert!(
            WrapperHealthState::SessionExpired
                .preview_status_banner()
                .contains("expired")
        );
        assert!(
            WrapperHealthState::Offline
                .preview_status_banner()
                .contains("start Wrapper v2")
        );

        for st in [
            WrapperHealthState::SessionExpired,
            WrapperHealthState::Unauthenticated,
            WrapperHealthState::Error,
        ] {
            assert!(st.shows_restore_session_action());
        }
        for st in [
            WrapperHealthState::Online,
            WrapperHealthState::Offline,
            WrapperHealthState::Checking,
            WrapperHealthState::Incompatible,
            WrapperHealthState::Unconfigured,
            WrapperHealthState::Unknown,
        ] {
            assert!(!st.shows_restore_session_action());
        }
    }

    #[test]
    fn formats_settings_account_summary_in_natural_bilingual_copy() {
        let auth = AuthStatus {
            storefront: Some("cn".to_string()),
            subscription_active: Some(true),
            has_developer_token: true,
            has_media_user_token: true,
            token_state: AuthTokenState::Ready,
            preview_only: false,
            device_id_preview: "dev".to_string(),
            status_summary: "cn · sub=true".to_string(),
        };
        let health = WrapperHealth {
            state: WrapperHealthState::Online,
            session_authenticated: true,
            detail: "Online — Authenticated".to_string(),
            ..Default::default()
        };
        assert_eq!(
            format_settings_account_summary_for(&auth, &health, am_core::ResolvedLanguage::ZhCn),
            "中国大陆区 · 已订阅 · Wrapper v2 已连接"
        );
        assert_eq!(
            format_settings_account_summary_for(&auth, &health, am_core::ResolvedLanguage::En),
            "China Mainland · Active Subscription · Wrapper v2 Connected"
        );

        let offline = WrapperHealth {
            state: WrapperHealthState::Offline,
            session_authenticated: false,
            ..Default::default()
        };
        assert_eq!(
            format_settings_account_summary_for(
                &AuthStatus::default(),
                &offline,
                am_core::ResolvedLanguage::ZhCn,
            ),
            "未登录（仅试听模式） · Wrapper v2 离线"
        );
    }
}
