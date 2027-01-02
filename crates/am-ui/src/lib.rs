//! `am-ui`: Blueprint 视图、动态主题与 Hesper 原生 GTK4/libadwaita 界面层。

pub mod artwork;
mod auto_palette;
pub mod badges;
pub mod dialogs;
pub mod eq_indicator;
pub mod i18n_ui;
mod ink;
pub mod lyrics_page;
pub mod palette;
pub mod player_bar;
mod quality_badge_layout;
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
    WrapperHealthState, WrapperUrlError, clamp_offset_ms, format_offset_sink_subtitle,
    present_clock_mismatch_dialog, present_hires_guide_dialog, route_mode_display_label,
    validate_wrapper_loopback_url,
};
pub use eq_indicator::{HesperEqIndicator, TRACK_PLAYING_EQ_ICON};
pub use i18n_ui::apply_widget_tree_translations;
pub use lyrics_page::{
    CONTROLS_IDLE_HIDE_DELAY_MS, ControlsRevealState, FullscreenLayoutMetrics, HesperLyricsPage,
    RevealTimerAction, STAR_FILLED_BADGE_ICON, STAR_OUTLINE_ICON, TrackMenuAction,
    TrackMenuCapabilities, compute_fullscreen_layout_metrics, compute_lyrics_cover_side,
    compute_poster_cover_side, format_lyrics_badge_label,
};
pub use palette::{
    ArtworkLuminance, DecodedRgbaImage, DynamicCssManager, LANG_CLASS_EN, LANG_CLASS_ZH,
    PaletteError, PalettePair, SurfaceTierColors, THEME_CLASS_DARK, THEME_CLASS_LIGHT,
    compute_surface_tiers, decode_thumbnail_rgba, decode_thumbnail_rgba_with_palette,
    default_palette_for_scheme, extract_palette_from_image_bytes,
    extract_palette_pair_from_image_bytes, generate_palette_css, palette_pair_from_seed,
    sync_window_language_class, sync_window_theme_class,
};
pub use player_bar::{
    HesperPlayerBar, TrackQualityOption, TrackQualityState, format_duration_ms,
    repeat_mode_icon_name, repeat_mode_tooltip, shuffle_tooltip,
};
pub use seek::{
    SEEK_KEYBOARD_DEBOUNCE_MS, SEEK_SETTLE_HOLD_MS, SEEK_SETTLE_TOLERANCE_MS, SeekDebounceState,
    SeekDecision, SmoothClockSampler,
};
pub use window::{
    ARTIST_BLUR_THUMBNAIL_PX, ARTIST_HERO_THUMBNAIL_PX, AlbumDetailViewModel,
    ArtistDetailViewModel, ArtistLatestReleaseViewModel, ArtistLink, BrowseCategoryTargetUi,
    BrowseCategoryViewModel, BrowseDrilldownViewModel, COLLECTION_ARTWORK_PX, CollectionViewModel,
    DiscoveryCardItem, DiscoveryCardKind, DiscoveryShelfViewModel, EntityRatingKind,
    GenreChipViewModel, HesperWindow, HomePageViewModel, LibraryTab, LibraryTrackRowMetadata,
    LibraryViewModel, NewPageViewModel, RadioPageViewModel, SearchLandingViewModel, SearchMedia,
    SearchPage, SearchRequest, SearchResultItem, SearchResultKind, SearchSection, SidebarPage,
    SidebarPlaylistItem, TrackCreditGroup, TrackCredits, TrackListItem, TrackRowMetadata, UiAction,
    build_plain_toast,
};

pub const RESOURCE_PREFIX: &str = "/io/github/scsfu/Hesper";
pub const APP_ID: &str = "io.github.scsfu.Hesper";

static RESOURCE_INIT: Once = Once::new();

/// 注册由 `am-ui/build.rs` 打包生成的内嵌 `.gresource`（幂等）。
pub fn init_resources() {
    RESOURCE_INIT.call_once(|| {
        gio::resources_register_include!("hesper.gresource")
            .expect("注册内置 Hesper GResource 失败");
    });
}

/// 在主实例 `startup` 时注册内置样式、图标和默认窗口图标。
pub fn load_base_stylesheet() {
    init_resources();
    if let Some(display) = gdk::Display::default() {
        let icon_theme = gtk4::IconTheme::for_display(&display);
        icon_theme.add_resource_path("/io/github/scsfu/Hesper/icons");
        gtk4::Window::set_default_icon_name(APP_ID);

        let provider = gtk4::CssProvider::new();
        provider.load_from_resource("/io/github/scsfu/Hesper/style.css");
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
                init_resources();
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
    fn desktop_and_window_share_the_application_icon() {
        let desktop = include_str!("../../../data/io.github.scsfu.Hesper.desktop");
        let icon = desktop.lines().find_map(|line| line.strip_prefix("Icon="));
        assert_eq!(icon, Some(APP_ID));

        init_resources();
        let path = format!("{RESOURCE_PREFIX}/icons/scalable/apps/{APP_ID}.svg");
        let asset = gio::resources_lookup_data(&path, gio::ResourceLookupFlags::NONE).unwrap();
        assert_eq!(
            asset.as_ref(),
            include_bytes!("../../../data/io.github.scsfu.Hesper.svg")
        );

        run_gtk_test(|| {
            load_base_stylesheet();
            let theme = gtk4::IconTheme::for_display(&gdk::Display::default().unwrap());
            assert!(theme.has_icon(APP_ID));
            assert_eq!(gtk4::Window::default_icon_name().as_deref(), Some(APP_ID));
        });
    }

    #[test]
    fn quality_symbols_keep_their_bands_and_center_gap_at_desktop_scales() {
        run_gtk_test(|| {
            use gtk4::{cairo, prelude::*};
            load_base_stylesheet();
            let theme = gtk4::IconTheme::for_display(&gdk::Display::default().unwrap());
            for scale in [1.0_f32, 1.5, 2.0] {
                for (name, width) in [
                    ("hesper-lossless-symbolic", 19),
                    ("hesper-dolby-atmos-symbolic", 17),
                ] {
                    let icon = theme.lookup_icon(
                        name,
                        &[],
                        width,
                        scale.ceil() as i32,
                        gtk4::TextDirection::None,
                        gtk4::IconLookupFlags::FORCE_SYMBOLIC,
                    );
                    let snapshot = gtk4::Snapshot::new();
                    snapshot.scale(scale, scale);
                    icon.snapshot_symbolic(&snapshot, f64::from(width), 12., &[gdk::RGBA::WHITE]);
                    let w = (width as f32 * scale).ceil() as i32;
                    let h = (12. * scale) as i32;
                    let mut surface = cairo::ImageSurface::create(cairo::Format::A8, w, h).unwrap();
                    snapshot
                        .to_node()
                        .unwrap()
                        .draw(&cairo::Context::new(&surface).unwrap());
                    let stride = surface.stride() as usize;
                    let pixels = surface.data().unwrap();
                    let mid = h as usize / 2 * stride;
                    let row = &pixels[mid..mid + w as usize];
                    let sample = |x: f32| row[(x * scale) as usize];
                    if width == 19 {
                        // The thin returns flank three descending ribbons.
                        for x in [7., 9.5, 12.1] {
                            assert!(sample(x) > 205, "faint ribbon at {x} on {scale}×");
                        }
                        for x in [8.25, 10.95] {
                            assert!(sample(x) < 150, "merged ribbons at {x} on {scale}×");
                        }
                        for x in [0.35, 2.94, 5.51, 13.4, 15.93, 18.43] {
                            assert!(sample(x) > 75, "missing return at {x} on {scale}×");
                        }
                        for x in [1.5, 4.5, 14.5, 17.5] {
                            assert!(sample(x) < 48, "filled gap at {x} on {scale}×");
                        }
                    } else {
                        assert!(sample(8.5) < 16, "closed double D at {scale}×");
                        assert!(sample(6.) > 240 && sample(10.) > 240);
                        let ink = row.iter().map(|&a| f32::from(a) / 255.).sum::<f32>();
                        let gap = 1. - ink / (16.98 * scale);
                        assert!((gap - 0.0933).abs() < 0.01, "gap={gap} on {scale}×");
                    }
                }
            }
        });
    }

    #[test]
    fn gresource_bundle_contains_all_blueprint_templates_and_css() {
        init_resources();
        let expected_paths = [
            "/io/github/scsfu/Hesper/ui/window.ui",
            "/io/github/scsfu/Hesper/ui/player_bar.ui",
            "/io/github/scsfu/Hesper/ui/lyrics_page.ui",
            "/io/github/scsfu/Hesper/ui/account_page.ui",
            "/io/github/scsfu/Hesper/ui/settings_page.ui",
            "/io/github/scsfu/Hesper/icons/scalable/apps/io.github.scsfu.Hesper.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-lyrics-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-radio-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-autoplay-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-star-outline-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-star-filled-badge-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-artist-star-outline-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-explicit-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-link-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-station-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-play-next-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-play-last-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-suggest-less-symbolic.svg",
            "/io/github/scsfu/Hesper/style.css",
        ];

        for path in expected_paths {
            let bytes = gio::resources_lookup_data(path, gio::ResourceLookupFlags::NONE)
                .unwrap_or_else(|e| panic!("missing compiled GResource `{path}`: {e}"));
            assert!(!bytes.is_empty(), "resource `{path}` should be non-empty");
        }

        for path in [
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-star-outline-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-star-filled-badge-symbolic.svg",
        ] {
            let svg_bytes = gio::resources_lookup_data(path, gio::ResourceLookupFlags::NONE)
                .expect("lookup star svg");
            let svg = std::str::from_utf8(&svg_bytes).expect("utf-8 star svg");
            assert!(svg.contains("viewBox=\"0 0 32 32\""));
            assert!(svg.contains("fill-rule=\"evenodd\""));
            assert!(svg.contains("fill=\"currentColor\""));
            assert!(!svg.contains("stroke="));
        }

        for path in [
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-explicit-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-lossless-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-dolby-atmos-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-radio-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-link-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-station-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-play-next-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-play-last-symbolic.svg",
            "/io/github/scsfu/Hesper/icons/scalable/actions/hesper-suggest-less-symbolic.svg",
        ] {
            let svg_bytes = gio::resources_lookup_data(path, gio::ResourceLookupFlags::NONE)
                .expect("lookup custom menu/explicit svg");
            let svg = std::str::from_utf8(&svg_bytes).expect("utf-8 svg");
            assert!(svg.contains("fill=\"currentColor\""));
            assert!(svg.contains("fill-rule=\"evenodd\""));
            assert!(!svg.contains("stroke="));
        }

        // 校验 style.css 全站 100% 不透明动态底色且禁用窗口及内部 backdrop-filter 模糊
        let css_bytes = gio::resources_lookup_data(
            "/io/github/scsfu/Hesper/style.css",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("lookup style.css");
        let css = std::str::from_utf8(&css_bytes).expect("utf-8 style.css");
        // GSK rejects negative blur radii when a spring overshoots a zero-blur
        // shadow. Keep the shadow fixed and animate only the artwork transform.
        let rule = |selector: &str| {
            css.split_once(selector)
                .unwrap()
                .1
                .split_once('}')
                .unwrap()
                .0
        };
        let artwork = rule(".hesper-lyrics-artwork-frame {");
        let transition = artwork
            .split_once("transition:")
            .unwrap()
            .1
            .split_once(';')
            .unwrap()
            .0;
        assert!(transition.trim().starts_with("transform "));
        assert!(!transition.contains("box-shadow"));
        assert!(!rule(".hesper-lyrics-artwork-frame.is-paused {").contains("box-shadow"));
        assert!(css.contains(".hesper-window.hesper-dark"));
        assert!(css.contains(".hesper-window.hesper-light"));
        assert!(!css.contains(".hesper-opaque"));
        assert!(!css.contains("--hesper-page-alpha"));
        assert!(!css.contains("backdrop-filter: blur("));
        assert!(css.contains(".hesper-content-surface"));
        assert!(css.contains("--hesper-sidebar-bg"));
        assert!(css.contains("--hesper-playerbar-bg"));
        assert!(css.contains("--hesper-page-glow"));
        assert!(css.contains("button.hesper-quality-option-btn"));
        assert!(css.contains(".hesper-floating-bar"));
        assert!(css.contains("backdrop-filter: none"));
        let search_text = rule("entry.hesper-search-entry > text {");
        assert!(search_text.contains("border-radius: 0px;"));
        assert!(search_text.contains("padding: 0px 2px;"));
        let combo_value = rule("row.combo listview.inline > row {");
        assert!(combo_value.contains("background: transparent;"));
        assert!(combo_value.contains("margin: 0;"));
        let combo_surface = rule(".hesper-window row.combo popover > contents {");
        assert!(combo_surface.contains("--hesper-combo-radius: 15px;"));
        assert!(combo_surface.contains("--hesper-combo-padding: 6px;"));
        assert!(combo_surface.contains("--hesper-combo-border: 1px;"));
        assert!(combo_surface.contains("border: var(--hesper-combo-border) solid"));
        assert!(combo_surface.contains("padding: var(--hesper-combo-padding);"));
        assert!(combo_surface.contains("border-radius: var(--hesper-combo-radius);"));
        for selector in [
            "row.combo popover scrolledwindow,",
            "row.combo popover listview {",
        ] {
            let inner = rule(selector);
            assert!(inner.contains("padding: 0;"));
            assert!(inner.contains("margin: 0;"));
        }
        assert!(rule("row.combo popover listview > row {").contains(
            "border-radius: calc(var(--hesper-combo-radius) - var(--hesper-combo-border) - var(--hesper-combo-padding));"
        ));
        assert!(css.contains(".hesper-nav-icon"));
        assert!(css.contains(".hesper-nav-section-header"));
        assert!(rule(".hesper-nav-footer {").contains("border: none;"));
        assert!(
            rule(".hesper-window switch:checked {")
                .contains("background-color: var(--accent-bg-color);")
        );
        assert!(
            rule(".hesper-window switch:checked > slider {")
                .contains("background-color: var(--accent-fg-color);")
        );
        assert!(css.contains("button.hesper-cover-card"));
        assert!(css.contains(".hesper-detail-artwork"));
        assert!(css.contains("hesper-play-paused"));
        assert!(css.contains(".hesper-queue-drawer"));
        assert!(css.contains(".hesper-drawer-list"));
        assert!(css.contains(".hesper-drawer-mode-pill"));
        assert!(css.contains(".hesper-lyrics-page-fg"));
        assert!(css.contains("menubutton.hesper-lyrics-quality-badge > button"));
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
        let menu_style = css
            .split_once("popover.hesper-context-menu > contents {")
            .and_then(|(_, rule)| rule.split_once('}'))
            .expect("context menu surface")
            .0;
        assert!(menu_style.contains("background: var(--hesper-menu-bg"));
        assert!(menu_style.contains("border: 1px solid rgba(255, 255, 255, 0.08);"));
        assert!(
            menu_style.contains("padding: 6px;") && menu_style.contains("border-radius: 12px;"),
            "context menu popover should use 6px padding + 12px concentric outer radius"
        );
        let menu_item_style = css
            .split_once("button.hesper-context-menu-item {")
            .and_then(|(_, rule)| rule.split_once('}'))
            .expect("context menu item rule")
            .0;
        assert!(
            menu_item_style.contains("border-radius: 6px;")
                && menu_item_style.contains("padding: 4px 8px;")
                && menu_item_style.contains("margin: 0px;")
                && menu_item_style.contains("min-height: 20px;")
                && menu_item_style.contains("font-size: 13px;"),
            "context menu items should use compact 28px total height (20px content + 4px*2 padding) with balanced 8px horiz padding and concentric 6px radius"
        );
        assert!(css.contains("headerbar.hesper-sidebar-header"));
        assert!(css.contains("image.hesper-track-explicit"));
        assert!(css.contains("border-radius: 18px;"));
        assert!(css.contains("border-radius: 20px;"));
        assert!(css.contains("border-radius: 14px;"));
        assert!(css.contains("label.hesper-preview-badge"));
        assert!(css.contains(".hesper-light label.hesper-preview-badge"));
        assert!(
            css.contains("overlay-split-view.hesper-navigation-split > dimming")
                && css.contains("rgba(0, 0, 0, 0.24)"),
            "collapsed overlay split view dimming scrim should be lightened to ~0.24 alpha"
        );
        assert!(css.contains(".hesper-artist-latest-title"));
        assert!(css.contains(".hesper-artist-latest-meta"));
        assert!(
            css.contains("calc(100% - 16px)"),
            "3x3 artist top songs divider must stop at the visual right edge of `⋮` (6px + 10px = 16px)"
        );
        let top_songs_style = css
            .split_once(".hesper-artist-top-songs {")
            .and_then(|(_, rule)| rule.split_once('}'))
            .expect("artist top songs rule")
            .0;
        assert!(
            top_songs_style.contains("margin-left: -6px;")
                && top_songs_style.contains("margin-right: -16px;"),
            "3x3 artist top songs must offset col-3 `⋮` 10px transparent right inset to align symmetrically at 36px"
        );
        let artist_open = css
            .split_once("button.hesper-library-artist-open {")
            .and_then(|(_, rule)| rule.split_once('}'))
            .expect("library artist open link rule")
            .0;
        assert!(
            artist_open.contains("padding: 0px;")
                && artist_open.contains("min-height: 0px;")
                && artist_open.contains("background: transparent;"),
            "library artist open button must be a flat text link with zero hover box padding"
        );
        assert!(
            !css.contains(".hesper-artist-hero-gradient"),
            "artist hero bottom gradient must be rendered in-pass inside HesperArtworkFrame::snapshot(), not as a separate CSS overlay"
        );
        assert!(
            css.contains(
                ".hesper-lang-zh image.hesper-track-explicit.hesper-artist-latest-explicit"
            ) && css.contains(
                ".hesper-lang-en image.hesper-track-explicit.hesper-artist-latest-explicit"
            ),
            "artist latest release explicit badge should adapt 1px baseline nudge to Zh vs En"
        );
        assert!(
            !css.contains(".hesper-quality-label-latin")
                && !css.contains(".hesper-quality-label-cjk"),
            "player bar quality badge must rely on Pango ink_rect dynamic optical centering rather than hardcoded CJK/Latin CSS overrides"
        );
        assert!(
            !css.contains("margin-start") && !css.contains("margin-end"),
            "GTK4 CSS must use physical margin-left/margin-right"
        );

        // 验证 style.css 与动态色板 CSS 在真实 GTK4 CssProvider 中零解析警告/错误
        run_gtk_test(|| {
            init_resources();
            let errors = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
            let provider = gtk4::CssProvider::new();
            let errs_cb = std::rc::Rc::clone(&errors);
            provider.connect_parsing_error(move |_, section, err| {
                errs_cb.borrow_mut().push(format!(
                    "{}:{}: {}",
                    section.start_location().lines(),
                    section.start_location().line_chars(),
                    err
                ));
            });
            provider.load_from_resource("/io/github/scsfu/Hesper/style.css");
            assert!(
                errors.borrow().is_empty(),
                "style.css had GTK4 CSS parse errors/warnings: {:?}",
                errors.borrow()
            );
            let dyn_css = generate_palette_css(&default_palette_for_scheme(true));
            provider.load_from_string(&dyn_css);
            assert!(
                errors.borrow().is_empty(),
                "dynamic palette CSS had GTK4 CSS parse errors/warnings: {:?}",
                errors.borrow()
            );
        });

        // 校验 window.ui 与 lyrics_page.ui 契约：官方三大分组侧边栏 + 零音乐视频 + 艺人详情 + 集合 Shuffle + 严禁外套 GtkScrolledWindow 包裹 lyrics_slot
        let win_ui_bytes = gio::resources_lookup_data(
            "/io/github/scsfu/Hesper/ui/window.ui",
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
        assert!(win_ui.contains("class=\"AdwOverlaySplitView\" id=\"queue_drawer_split\""));
        assert!(win_ui.contains("document-open-recent-symbolic"));
        assert!(win_ui.contains("audio-input-microphone-symbolic"));
        assert!(win_ui.contains("starred-symbolic"));
        assert!(win_ui.contains("class=\"AdwOverlaySplitView\" id=\"split_view\""));
        assert!(win_ui.contains("id=\"content_menu_button\""));
        assert!(win_ui.contains("AdwBreakpoint"));

        let lyrics_ui_bytes = gio::resources_lookup_data(
            "/io/github/scsfu/Hesper/ui/lyrics_page.ui",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("lookup lyrics_page.ui");
        let lyrics_ui = std::str::from_utf8(&lyrics_ui_bytes).expect("utf-8 lyrics_page.ui");
        assert!(lyrics_ui.contains("id=\"lyrics_slot\""));
        assert!(lyrics_ui.contains("id=\"fullscreen_button\""));
        assert!(lyrics_ui.contains("id=\"offset_rail\""));
        assert!(lyrics_ui.contains("id=\"offset_popover\""));
        assert!(lyrics_ui.contains("id=\"offset_entry\""));
        assert!(!lyrics_ui.contains("id=\"lyrics_settings_button\""));
        assert!(!lyrics_ui.contains("id=\"blend_mode_switch\""));
        assert!(!lyrics_ui.contains("id=\"translations_switch\""));
        assert!(lyrics_ui.contains("id=\"title_badge_row\""));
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
            "/io/github/scsfu/Hesper/ui/player_bar.ui",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("lookup player_bar.ui");
        let player_ui = std::str::from_utf8(&player_ui_bytes).expect("utf-8 player_bar.ui");
        for template in [lyrics_ui, player_ui] {
            assert!(template.contains("class=\"GtkStack\" id=\"quality_label_stack\""));
            assert!(!template.contains("class=\"GtkImage\" id=\"quality_icon\""));
        }
        assert!(player_ui.contains("id=\"track_meta_box\""));
        assert!(player_ui.contains("id=\"shuffle_button\""));
        assert!(player_ui.contains("id=\"repeat_button\""));
        assert!(!player_ui.contains("id=\"lyrics_toggle_button\""));
        assert!(!player_ui.contains("id=\"mode_cycle_button\""));
        for id in ["track_title_label", "track_subtitle_label"] {
            let label = player_ui
                .split_once(&format!("id=\"{id}\""))
                .and_then(|(_, object)| object.split_once("</object>"))
                .unwrap_or_else(|| panic!("missing player bar label: {id}"))
                .0;
            assert!(!label.contains("max-width-chars"), "{id} must grow freely");
        }

        let settings_ui_bytes = gio::resources_lookup_data(
            "/io/github/scsfu/Hesper/ui/settings_page.ui",
            gio::ResourceLookupFlags::NONE,
        )
        .expect("lookup settings_page.ui");
        let settings_ui = std::str::from_utf8(&settings_ui_bytes).expect("utf-8 settings_page.ui");
        assert!(settings_ui.contains("AdwNavigationView"));
        assert!(settings_ui.contains("id=\"blend_mode_row\""));
        assert!(win_ui.contains("HesperPlayerBar"));
        assert!(win_ui.contains("HesperLyricsPage"));
        assert!(win_ui.contains("HesperSettingsPage"));
        assert!(win_ui.contains("id=\"settings_page\""));
        assert!(win_ui.contains("folder-music-symbolic"));
        assert!(!win_ui.contains("library-music-symbolic"));
    }
}
