//! 认证/Wrapper 2FA 对话框、设置/偏移校准面板与 `ClockMismatch` 错误引导弹窗。

use std::cell::{Cell, OnceCell, RefCell};
use std::net::IpAddr;

use adw::prelude::*;
use adw::subclass::prelude::*;
use am_core::{
    BitPerfectBadge, LyricsOffsetStore, NonBitPerfectReason, OutputRouteMode, PlaybackError,
};
use gtk4 as gtk;
use gtk4::{CompositeTemplate, gdk, gio, glib};
use libadwaita as adw;
use url::{Host, Url};

use crate::badges::{
    BadgeDetails, describe_badge, describe_clock_mismatch, describe_playback_error,
    format_hires_pipewire_guide,
};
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

pub fn route_mode_to_index(mode: OutputRouteMode) -> u32 {
    ALL_OUTPUT_ROUTE_MODES
        .iter()
        .position(|&m| m == mode)
        .unwrap_or(1) as u32
}

pub fn index_to_route_mode(index: u32) -> OutputRouteMode {
    ALL_OUTPUT_ROUTE_MODES
        .get(index as usize)
        .copied()
        .unwrap_or(OutputRouteMode::PcmStandard)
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

mod account_imp {
    use super::*;

    #[derive(Default, CompositeTemplate)]
    #[template(resource = "/io/github/scsfu/Hesper/ui/account_page.ui")]
    pub struct HesperAccountPage {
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
        pub account_wrapper_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub strict_bit_perfect_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub audio_quality_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub hdmi_passthrough_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub hires_conf_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub copy_hires_conf_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub open_hires_guide_btn: TemplateChild<gtk::Button>,
        #[template_child]
        pub hires_conf_preview_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub offset_sink_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub offset_mode_row: TemplateChild<adw::ComboRow>,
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
        pub language_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub opaque_window_row: TemplateChild<adw::SwitchRow>,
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
        pub suppress_signals: Cell<bool>,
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
            self.hires_conf_preview_label
                .set_label(guide.conf_content.trim_end());
            self.obj().wire_signals();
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
        imp.offset_mode_row.connect_selected_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                let mode = index_to_route_mode(row.selected());
                let (sink_node_name, offset_ms) = {
                    let mut st = page.imp().offset_state.borrow_mut();
                    let resolved = st.set_route_mode(mode);
                    (st.sink_node_name.clone(), resolved)
                };
                let prev = page.imp().suppress_signals.replace(true);
                page.imp().offset_spin_row.set_value(f64::from(offset_ms));
                page.imp().suppress_signals.set(prev);
                page.emit_action(UiAction::SelectOffsetRouteMode { mode });
                page.emit_action(UiAction::SetLyricsOffset {
                    sink_node_name,
                    mode,
                    offset_ms,
                });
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
        imp.opaque_window_row.connect_active_notify(move |row| {
            if let Some(page) = page_weak.upgrade()
                && !page.imp().suppress_signals.get()
            {
                page.emit_action(UiAction::SetWindowOpaque(!row.is_active()));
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
        let subtitle = if orender_ready {
            am_core::tr(
                "Atmos renderer: Omniphony orender ready (or HDMI passthrough when enabled)",
            )
        } else {
            am_core::tr("Atmos renderer: 5.1 Core PCM fallback (orender not installed)")
        };
        self.imp().audio_quality_row.set_subtitle(subtitle);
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

    pub fn set_opaque_window(&self, opaque: bool) {
        let imp = self.imp();
        let target = !opaque;
        if imp.opaque_window_row.is_active() == target {
            return;
        }
        let prev = imp.suppress_signals.replace(true);
        imp.opaque_window_row.set_active(target);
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

        let prev = imp.suppress_signals.replace(true);
        let sink_label = if state.sink_node_name.trim().is_empty() {
            "Default PipeWire Sink"
        } else {
            state.sink_node_name.as_str()
        };
        if imp.offset_sink_row.subtitle().as_deref() != Some(sink_label) {
            imp.offset_sink_row.set_subtitle(sink_label);
        }
        let target_idx = route_mode_to_index(state.route_mode);
        if imp.offset_mode_row.selected() != target_idx {
            imp.offset_mode_row.set_selected(target_idx);
        }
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

/// 点击音质徽章时弹出完整状态说明与 `99-hesper-hires.conf` 指引。
pub fn present_badge_details_dialog(
    parent: &impl IsA<gtk::Widget>,
    badge: &BitPerfectBadge,
    playback_error: Option<&PlaybackError>,
    action_tx: Option<async_channel::Sender<UiAction>>,
) {
    let details = match playback_error {
        Some(err) => describe_playback_error(err),
        None => describe_badge(badge),
    };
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn route_mode_index_roundtrips() {
        for mode in ALL_OUTPUT_ROUTE_MODES {
            let idx = route_mode_to_index(mode);
            assert_eq!(index_to_route_mode(idx), mode);
        }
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
    }
}
