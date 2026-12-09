//! `am-ui`: Blueprint 视图、动态主题与 Hesper 原生 GTK4/libadwaita 界面层。

pub mod artwork;
pub mod badges;
pub mod dialogs;
pub mod i18n_ui;
pub mod lyrics_page;
pub mod palette;
pub mod player_bar;
pub mod seek;
pub mod window;

use std::sync::Once;

use gtk4::gdk;
use gtk4::gio;

pub use artwork::HesperArtworkFrame;
pub use badges::{
    BadgeDetails, BadgeTone, HiresGuidePresentation, describe_badge, describe_clock_mismatch,
    describe_playback_error, format_badge_presentation, format_compact_badge_label,
    format_hires_pipewire_guide,
};
pub use dialogs::{
    ALL_OUTPUT_ROUTE_MODES, AuthStatus, AuthTokenState, DialogKind, HesperAccountPage,
    HesperSettingsPage, OFFSET_MAX_MS, OFFSET_MIN_MS, OFFSET_STEP_MS, OffsetState, WrapperHealth,
    WrapperHealthState, WrapperUrlError, clamp_offset_ms, present_badge_details_dialog,
    present_clock_mismatch_dialog, present_hires_guide_dialog, validate_wrapper_loopback_url,
};
pub use i18n_ui::apply_widget_tree_translations;
pub use lyrics_page::{
    CONTROLS_IDLE_HIDE_DELAY_MS, ControlsRevealState, FullscreenLayoutMetrics, HesperLyricsPage,
    RevealTimerAction, STAR_FILLED_BADGE_ICON, STAR_OUTLINE_ICON, TrackMenuAction,
    TrackMenuCapabilities, compute_fullscreen_layout_metrics, compute_lyrics_cover_side,
    compute_poster_cover_side, format_lyrics_badge_label,
};
pub use palette::{
    ArtworkLuminance, DecodedRgbaImage, DynamicCssManager, PaletteError, PalettePair,
    THEME_CLASS_DARK, THEME_CLASS_LIGHT, THEME_CLASS_OPAQUE, decode_thumbnail_rgba,
    decode_thumbnail_rgba_with_palette, default_palette_for_scheme,
    extract_palette_from_image_bytes, extract_palette_pair_from_image_bytes, generate_palette_css,
    palette_pair_from_seed, sync_window_opaque_class, sync_window_theme_class,
};
pub use player_bar::{
    HesperPlayerBar, format_duration_ms, repeat_mode_icon_name, repeat_mode_tooltip,
    shuffle_tooltip,
};
pub use seek::{
    SEEK_KEYBOARD_DEBOUNCE_MS, SEEK_SETTLE_HOLD_MS, SEEK_SETTLE_TOLERANCE_MS, SeekDebounceState,
    SeekDecision, SmoothClockSampler,
};
pub use window::{
    ARTIST_BLUR_THUMBNAIL_PX, ARTIST_HERO_THUMBNAIL_PX, AlbumDetailViewModel,
    ArtistDetailViewModel, ArtistLatestReleaseViewModel, ArtistLink, BrowseCategoryTargetUi,
    BrowseCategoryViewModel, BrowseDrilldownViewModel, CollectionViewModel, DiscoveryCardItem,
    DiscoveryCardKind, DiscoveryShelfViewModel, GenreChipViewModel, HesperWindow,
    HomePageViewModel, LibraryTab, LibraryTrackRowMetadata, LibraryViewModel, NewPageViewModel,
    RadioPageViewModel, SearchLandingViewModel, SearchResultItem, SearchResultKind, SidebarPage,
    SidebarPlaylistItem, TrackListItem, TrackRowMetadata, UiAction, build_plain_toast,
};

pub const RESOURCE_PREFIX: &str = "/io/github/hesper/Hesper";
pub const APP_ID: &str = "io.github.hesper.Hesper";

static RESOURCE_INIT: Once = Once::new();

/// 注册由 `am-ui/build.rs` 打包生成的内嵌 `.gresource`（幂等）。
pub fn init_resources() {
    RESOURCE_INIT.call_once(|| {
        gio::resources_register_include!("hesper.gresource")
            .expect("注册内置 Hesper GResource 失败");
    });
}

/// 加载 `/io/github/hesper/Hesper/style.css` 与内置符号图标路径到默认显示设备（在 `activate` 阶段调用）。
pub fn load_base_stylesheet() {
    init_resources();
    if let Some(display) = gdk::Display::default() {
        let icon_theme = gtk4::IconTheme::for_display(&display);
        icon_theme.add_resource_path("/io/github/hesper/Hesper/icons");

        let provider = gtk4::CssProvider::new();
        provider.load_from_resource("/io/github/hesper/Hesper/style.css");
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }
}

#[cfg(test)]
fn has_graphical_display_env() -> bool {
    ["WAYLAND_DISPLAY", "DISPLAY", "GDK_BACKEND"]
        .into_iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

#[cfg(test)]
pub(crate) fn run_gtk_test(test: impl FnOnce() + Send + 'static) {
    if !has_graphical_display_env() {
        eprintln!("Skipping GTK test: no graphical display available");
        return;
    }
    // GTK must be initialized and used from the same thread across tests.
    static GTK_TEST_THREAD: std::sync::OnceLock<glib::ThreadPool> = std::sync::OnceLock::new();
    static GTK_AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let thread = GTK_TEST_THREAD.get_or_init(|| glib::ThreadPool::exclusive(1).unwrap());
    let result = thread
        .push(move || {
            if *GTK_AVAILABLE.get_or_init(|| gtk4::init().is_ok()) {
                test();
            } else {
                eprintln!("Skipping GTK test: no graphical display available");
            }
        })
        .unwrap()
        .join();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gresource_bundle_contains_all_blueprint_templates_and_css() {
        init_resources();
        let expected_paths = [
            "/io/github/hesper/Hesper/ui/window.ui",
            "/io/github/hesper/Hesper/ui/player_bar.ui",
            "/io/github/hesper/Hesper/ui/lyrics_page.ui",
            "/io/github/hesper/Hesper/ui/account_page.ui",
            "/io/github/hesper/Hesper/ui/settings_page.ui",
            "/io/github/hesper/Hesper/icons/scalable/actions/hesper-lyrics-symbolic.svg",
            "/io/github/hesper/Hesper/icons/scalable/actions/hesper-autoplay-symbolic.svg",
            "/io/github/hesper/Hesper/icons/scalable/actions/hesper-star-outline-symbolic.svg",
            "/io/github/hesper/Hesper/icons/scalable/actions/hesper-star-filled-badge-symbolic.svg",
            "/io/github/hesper/Hesper/style.css",
        ];

        for path in expected_paths {
            let bytes = gio::resources_lookup_data(path, gio::ResourceLookupFlags::NONE)
                .unwrap_or_else(|e| panic!("missing compiled GResource `{path}`: {e}"));
            assert!(!bytes.is_empty(), "resource `{path}` should be non-empty");
        }

        for path in [
            "/io/github/hesper/Hesper/icons/scalable/actions/hesper-star-outline-symbolic.svg",
            "/io/github/hesper/Hesper/icons/scalable/actions/hesper-star-filled-badge-symbolic.svg",
        ] {
            let svg_bytes = gio::resources_lookup_data(path, gio::ResourceLookupFlags::NONE)
                .expect("lookup star svg");
            let svg = std::str::from_utf8(&svg_bytes).expect("utf-8 star svg");
            assert!(svg.contains("viewBox=\"0 0 32 32\""));
            assert!(svg.contains("fill-rule=\"evenodd\""));
            assert!(svg.contains("fill=\"currentColor\""));
            assert!(!svg.contains("stroke="));
        }

        // 校验 style.css 严守三类模糊边界：窗口级声明 backdrop-filter，内部悬浮栏禁止 backdrop-filter
        let css_bytes = gio::resources_lookup_data(
            "/io/github/hesper/Hesper/style.css",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("lookup style.css");
        let css = std::str::from_utf8(&css_bytes).expect("utf-8 style.css");
        assert!(css.contains(".hesper-window.hesper-dark"));
        assert!(css.contains(".hesper-window.hesper-light"));
        assert!(css.contains(".hesper-window.hesper-opaque"));
        assert!(css.contains(".hesper-floating-bar"));
        assert!(css.contains("backdrop-filter: blur(1px)"));
        assert!(css.contains("backdrop-filter: none"));
        assert!(css.contains("entry.hesper-search-entry"));
        assert!(css.contains("border-radius: 0px;"));
        assert!(css.contains("padding: 1px 2px 0px 2px;"));
        assert!(css.contains(".hesper-nav-icon"));
        assert!(css.contains(".hesper-nav-section-header"));
        assert!(css.contains(".hesper-nav-footer"));
        assert!(css.contains("button.hesper-cover-card"));
        assert!(css.contains(".hesper-detail-artwork"));
        assert!(css.contains("hesper-play-paused"));
        assert!(css.contains(".hesper-queue-drawer"));
        assert!(css.contains(".hesper-drawer-list"));
        assert!(css.contains(".hesper-drawer-mode-pill"));
        assert!(css.contains(".hesper-lyrics-page-fg"));
        assert!(css.contains("button.hesper-lyrics-quality-badge"));
        assert!(css.contains(":focus:not(:focus-visible)"));
        assert!(css.contains("button.favorite-btn"));
        assert!(css.contains("min-width: 32px;"));
        assert!(css.contains("min-height: 32px;"));
        assert!(css.contains("padding: 0px;"));
        assert!(css.contains("background-color: transparent;"));
        assert!(
            !css.contains("background-color: alpha(white, 0.18);"),
            "unfavorited .favorite-btn must not have a permanent gray backdrop"
        );
        assert!(css.contains("button.favorite-btn.is-favorited"));
        assert!(css.contains(".hesper-track-more-menu"));
        assert!(css.contains("label.hesper-preview-badge"));
        assert!(css.contains(".hesper-light label.hesper-preview-badge"));
        assert!(
            !css.contains("margin-start") && !css.contains("margin-end"),
            "GTK4 CSS must use physical margin-left/margin-right"
        );

        // 校验 window.ui 与 lyrics_page.ui 契约：官方三大分组侧边栏 + 零音乐视频 + 艺人详情 + 集合 Shuffle + 严禁外套 GtkScrolledWindow 包裹 lyrics_slot
        let win_ui_bytes = gio::resources_lookup_data(
            "/io/github/hesper/Hesper/ui/window.ui",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("lookup window.ui");
        let win_ui = std::str::from_utf8(&win_ui_bytes).expect("utf-8 window.ui");
        assert!(win_ui.contains("id=\"root_view_stack\""));
        assert!(win_ui.contains("id=\"lyrics_page\""));
        assert!(win_ui.contains("id=\"nav_discovery_list\""));
        assert!(win_ui.contains("id=\"nav_library_list\""));
        assert!(win_ui.contains("id=\"nav_playlists_static_list\""));
        assert!(win_ui.contains("id=\"nav_playlists_user_list\""));
        assert!(win_ui.contains("id=\"nav_footer_list\""));
        assert!(win_ui.contains("id=\"nav_home_row\""));
        assert!(win_ui.contains("id=\"nav_new_row\""));
        assert!(win_ui.contains("id=\"nav_radio_row\""));
        assert!(win_ui.contains("id=\"nav_library_recently_added_row\""));
        assert!(win_ui.contains("id=\"nav_library_artists_row\""));
        assert!(win_ui.contains("id=\"nav_library_made_for_you_row\""));
        assert!(win_ui.contains("id=\"nav_playlists_favorites_row\""));
        assert!(win_ui.contains("id=\"library_tabs_stack\""));
        assert!(win_ui.contains("id=\"collection_shuffle_btn\""));
        assert!(win_ui.contains("id=\"artist_stack\""));
        assert!(win_ui.contains("id=\"drawer_shuffle_btn\""));
        assert!(win_ui.contains("id=\"drawer_repeat_btn\""));
        assert!(win_ui.contains("id=\"drawer_autoplay_btn\""));
        assert!(!win_ui.contains("Music Videos"));
        assert!(!win_ui.contains("音乐视频"));
        assert!(!win_ui.contains("id=\"nav_queue_row\""));
        assert!(!win_ui.contains("id=\"nav_collection_row\""));
        assert!(!win_ui.contains("id=\"nav_account_row\""));
        assert!(!win_ui.contains("id=\"sidebar_status_card\""));
        assert!(!win_ui.contains("AdwBottomSheet"));
        assert!(win_ui.contains("AdwOverlaySplitView"));
        assert!(win_ui.contains("document-open-recent-symbolic"));
        assert!(win_ui.contains("audio-input-microphone-symbolic"));
        assert!(win_ui.contains("starred-symbolic"));
        assert!(win_ui.contains("AdwNavigationSplitView"));
        assert!(win_ui.contains("AdwBreakpoint"));

        let lyrics_ui_bytes = gio::resources_lookup_data(
            "/io/github/hesper/Hesper/ui/lyrics_page.ui",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("lookup lyrics_page.ui");
        let lyrics_ui = std::str::from_utf8(&lyrics_ui_bytes).expect("utf-8 lyrics_page.ui");
        assert!(lyrics_ui.contains("id=\"lyrics_slot\""));
        assert!(lyrics_ui.contains("id=\"lyrics_settings_button\""));
        assert!(lyrics_ui.contains("id=\"blend_mode_switch\""));
        assert!(lyrics_ui.contains("id=\"title_badge_row\""));
        assert!(lyrics_ui.contains("id=\"quality_label_stack\""));
        assert!(lyrics_ui.contains("id=\"shuffle_button\""));
        assert!(lyrics_ui.contains("id=\"repeat_button\""));
        assert!(!lyrics_ui.contains("id=\"mode_cycle_button\""));
        assert!(lyrics_ui.contains("id=\"favorite_button\""));
        assert!(lyrics_ui.contains("id=\"favorite_icon\""));
        assert!(lyrics_ui.contains("id=\"track_more_button\""));
        assert!(lyrics_ui.contains("id=\"track_more_popover\""));
        assert!(lyrics_ui.contains("id=\"menu_add_to_library_btn\""));
        assert!(lyrics_ui.contains("id=\"menu_add_to_playlist_btn\""));
        assert!(lyrics_ui.contains("id=\"menu_copy_link_btn\""));
        assert!(lyrics_ui.contains("id=\"menu_track_info_btn\""));
        assert!(lyrics_ui.contains("id=\"menu_create_station_btn\""));
        assert!(lyrics_ui.contains("id=\"menu_sleep_timer_btn\""));
        assert!(lyrics_ui.contains("id=\"menu_favorite_btn\""));
        assert!(lyrics_ui.contains("id=\"menu_suggest_less_btn\""));
        assert!(lyrics_ui.contains("id=\"lyrics_visibility_toggle\""));
        assert!(lyrics_ui.contains("id=\"volume_menu_button\""));
        assert!(!lyrics_ui.contains("GtkScrolledWindow"));
        assert!(lyrics_ui.contains("HesperArtworkFrame"));

        let player_ui_bytes = gio::resources_lookup_data(
            "/io/github/hesper/Hesper/ui/player_bar.ui",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("lookup player_bar.ui");
        let player_ui = std::str::from_utf8(&player_ui_bytes).expect("utf-8 player_bar.ui");
        assert!(player_ui.contains("id=\"track_meta_box\""));
        assert!(player_ui.contains("id=\"shuffle_button\""));
        assert!(player_ui.contains("id=\"repeat_button\""));
        assert!(!player_ui.contains("id=\"lyrics_toggle_button\""));
        assert!(!player_ui.contains("id=\"mode_cycle_button\""));
        assert!(!player_ui.contains("max-width-chars"));

        let settings_ui_bytes = gio::resources_lookup_data(
            "/io/github/hesper/Hesper/ui/settings_page.ui",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("lookup settings_page.ui");
        let settings_ui = std::str::from_utf8(&settings_ui_bytes).expect("utf-8 settings_page.ui");
        assert!(settings_ui.contains("AdwNavigationView"));
        assert!(win_ui.contains("HesperPlayerBar"));
        assert!(win_ui.contains("HesperLyricsPage"));
        assert!(win_ui.contains("HesperSettingsPage"));
        assert!(win_ui.contains("id=\"settings_page\""));
        assert!(win_ui.contains("folder-music-symbolic"));
        assert!(!win_ui.contains("library-music-symbolic"));
    }
}
