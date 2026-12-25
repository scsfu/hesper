//! GTK4 / libadwaita 控件树实时国际化更新器。
//!
//! 通过遍历控件树并匹配 `am_core::i18n` 双向词典，在不改动既有 `.blp` 布局、不重复连接信号、
//! 且不破坏 Phase C 动态顶栏与 240Hz 歌词页动画的前提下，支持启动自动本地化与运行期热切换。

use am_core::{ResolvedLanguage, translate_ui_markup, translate_ui_text};
use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

/// 递归更新以 `root` 为根的整个 GTK4/libadwaita 控件树中的静态界面文案（含 `AdwComboRow` 下拉项与 `GtkMenuButton` 弹出层）。
pub fn apply_widget_tree_translations(root: &impl IsA<gtk::Widget>, lang: ResolvedLanguage) {
    let widget = root.as_ref();
    translate_single_widget(widget, lang);
    if let Some(menu_btn) = widget.downcast_ref::<gtk::MenuButton>()
        && let Some(popover) = menu_btn.popover()
    {
        apply_widget_tree_translations(&popover, lang);
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        // 先读取下一个兄弟节点再递归，避免子树更新期间产生游标失效风险
        let next = current.next_sibling();
        apply_widget_tree_translations(&current, lang);
        child = next;
    }
}

fn translate_single_widget(widget: &gtk::Widget, lang: ResolvedLanguage) {
    if let Some(tooltip) = widget.tooltip_text()
        && let Some(next) = translate_ui_text(tooltip.as_str(), lang)
        && tooltip.as_str() != next
    {
        widget.set_tooltip_text(Some(next));
    }

    if let Some(group) = widget.downcast_ref::<adw::PreferencesGroup>() {
        let title = group.title();
        if let Some(next) = translate_ui_markup(title.as_str(), lang)
            && title.as_str() != next
        {
            group.set_title(&next);
        }
        if let Some(desc) = group.description()
            && let Some(next) = translate_ui_markup(desc.as_str(), lang)
            && desc.as_str() != next
        {
            group.set_description(Some(&next));
        }
    }

    if let Some(page) = widget.downcast_ref::<adw::PreferencesPage>() {
        let title = page.title();
        if let Some(next) = translate_ui_text(title.as_str(), lang)
            && title.as_str() != next
        {
            page.set_title(next);
        }
    }

    if let Some(nav_page) = widget.downcast_ref::<adw::NavigationPage>() {
        let title = nav_page.title();
        if let Some(next) = translate_ui_text(title.as_str(), lang)
            && title.as_str() != next
        {
            nav_page.set_title(next);
        }
    }

    if let Some(status) = widget.downcast_ref::<adw::StatusPage>() {
        let title = status.title();
        if let Some(next) = translate_ui_text(title.as_str(), lang)
            && title.as_str() != next
        {
            status.set_title(next);
        }
        if let Some(desc) = status.description()
            && let Some(next) = translate_ui_markup(desc.as_str(), lang)
            && desc.as_str() != next
        {
            status.set_description(Some(&next));
        }
    }

    if let Some(row) = widget.downcast_ref::<adw::PreferencesRow>() {
        let title = row.title();
        let next = if row.uses_markup() {
            translate_ui_markup(title.as_str(), lang)
        } else {
            translate_ui_text(title.as_str(), lang).map(str::to_string)
        };
        if let Some(next) = next
            && title.as_str() != next
        {
            row.set_title(&next);
        }
    }

    if let Some(row) = widget.downcast_ref::<adw::ActionRow>()
        && let Some(subtitle) = row.subtitle()
    {
        let next = if row.uses_markup() {
            translate_ui_markup(subtitle.as_str(), lang)
        } else {
            translate_ui_text(subtitle.as_str(), lang).map(str::to_string)
        };
        if let Some(next) = next
            && subtitle.as_str() != next
        {
            row.set_subtitle(&next);
        }
    }

    if let Some(row) = widget.downcast_ref::<adw::ExpanderRow>() {
        let subtitle = row.subtitle();
        if !subtitle.is_empty() {
            let next = if row.uses_markup() {
                translate_ui_markup(subtitle.as_str(), lang)
            } else {
                translate_ui_text(subtitle.as_str(), lang).map(str::to_string)
            };
            if let Some(next) = next
                && subtitle.as_str() != next
            {
                row.set_subtitle(&next);
            }
        }
    }

    if let Some(combo) = widget.downcast_ref::<adw::ComboRow>() {
        translate_combo_row_model(combo, lang);
    }

    if let Some(btn) = widget.downcast_ref::<gtk::Button>()
        && let Some(label) = btn.label()
        && let Some(next) = translate_ui_text(label.as_str(), lang)
        && label.as_str() != next
    {
        btn.set_label(next);
    }

    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        // Compact source format names stay consistent with the badge icons.
        // Quality picker options still use the localized names.
        if label.has_css_class("hesper-quality-badge-label") && label.label() == "Lossless" {
            return;
        }
        let col_name = label.widget_name();
        let col_text = crate::window::track_table_header_text(col_name.as_str(), lang);
        if !col_text.is_empty() {
            if label.label().as_str() != col_text {
                label.set_label(col_text);
            }
            return;
        }
        let text = label.label();
        let next = if label.uses_markup() {
            translate_ui_markup(text.as_str(), lang)
        } else {
            translate_ui_text(text.as_str(), lang)
                .map(str::to_string)
                .or_else(|| am_core::translate_count_text(text.as_str(), lang))
        };
        if let Some(next) = next
            && text.as_str() != next
        {
            label.set_label(&next);
        }
    }

    if let Some(entry) = widget.downcast_ref::<gtk::SearchEntry>()
        && let Some(placeholder) = entry.placeholder_text()
        && let Some(next) = translate_ui_text(placeholder.as_str(), lang)
        && placeholder.as_str() != next
    {
        entry.set_placeholder_text(Some(next));
    }
}

fn translate_combo_row_model(combo: &adw::ComboRow, lang: ResolvedLanguage) {
    let Some(model) = combo.model() else {
        return;
    };
    let Some(string_list) = model.downcast_ref::<gtk::StringList>() else {
        return;
    };
    let count = string_list.n_items();
    if count == 0 {
        return;
    }

    let mut translated: Vec<String> = Vec::with_capacity(count as usize);
    let mut changed = false;
    for idx in 0..count {
        let current = string_list
            .string(idx)
            .map(|s| s.to_string())
            .unwrap_or_default();
        if let Some(next) = translate_ui_text(&current, lang)
            && next != current
        {
            translated.push(next.to_string());
            changed = true;
        } else {
            translated.push(current);
        }
    }

    if !changed {
        return;
    }

    let selected = combo.selected();
    let refs: Vec<&str> = translated.iter().map(String::as_str).collect();
    string_list.splice(0, count, &refs);
    if selected < count {
        combo.set_selected(selected);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HesperSettingsPage;
    use gtk::subclass::prelude::ObjectSubclassIsExt;

    #[test]
    fn settings_page_live_language_switch_translates_m3_controls_without_spurious_signals() {
        crate::run_gtk_test(|| {
            crate::init_resources();
            am_core::set_active_language(am_core::AppLanguage::En);
            let (tx, rx) = async_channel::unbounded();
            let page = HesperSettingsPage::new(tx);
            page.set_audio_quality_priority(am_core::AudioQualityPriority::DolbyAtmos);
            page.set_fluid_settings(am_core::FluidSettings {
                render_scale: am_core::FluidRenderScale::ThreeQuarters,
                ..Default::default()
            });
            page.set_atmos_renderer_hint(false);
            page.set_atmos_output_config(am_core::AtmosOutputMode::Binaural, None, None);
            page.set_hdmi_passthrough_enabled(true);
            page.set_hdmi_passthrough_supported(false);
            page.apply_offset_state(&crate::OffsetState::default());
            page.set_language(am_core::AppLanguage::ZhCn);

            // 切到简体中文（外层 suppress_signals 确保 ComboRow splice 不触发误报信号或 RefCell 重入）
            let account_page = page.account_page().expect("account_page").clone();
            account_page.apply_wrapper_health(&crate::WrapperHealth {
                state: crate::WrapperHealthState::SessionExpired,
                ..crate::WrapperHealth::default()
            });
            assert!(account_page.imp().wrapper_restore_btn.is_visible());

            am_core::set_active_language(am_core::AppLanguage::ZhCn);
            page.with_signals_suppressed(|| {
                apply_widget_tree_translations(&page, ResolvedLanguage::ZhCn);
                apply_widget_tree_translations(&account_page, ResolvedLanguage::ZhCn);
                page.refresh_dynamic_translations();
            });
            let imp = page.imp();
            assert_eq!(
                account_page.imp().wrapper_restore_btn.label().as_deref(),
                Some("恢复缓存会话")
            );
            assert_eq!(imp.current_stream_row.title(), "当前音质流");
            assert_eq!(imp.current_output_device_row.title(), "当前输出设备");
            assert_eq!(imp.current_output_status_row.title(), "当前输出状态");
            for row in [
                &*imp.current_stream_row,
                &*imp.current_output_device_row,
                &*imp.current_output_status_row,
            ] {
                assert!(!row.is_activatable());
                assert!(!row.uses_markup());
            }
            assert_eq!(
                imp.current_output_device_row.subtitle(),
                imp.offset_sink_row.subtitle()
            );
            assert_eq!(imp.audio_quality_row.title().as_str(), "音质优先级");
            assert_eq!(imp.fluid_scale_row.title().as_str(), "流光渲染比例");
            assert_eq!(imp.fluid_scale_row.selected(), 1);
            assert_eq!(
                imp.audio_quality_row.subtitle().as_deref(),
                Some("全景声渲染器：5.1 Core PCM 回退（未安装 orender）")
            );
            let atmos_rows: [&adw::ActionRow; 3] = [
                imp.atmos_output_mode_row.upcast_ref(),
                &imp.custom_hrtf_row,
                &imp.custom_speaker_layout_row,
            ];
            for row in atmos_rows {
                assert!(!row.is_sensitive());
                assert_eq!(
                    row.subtitle().as_deref(),
                    Some("未安装 orender，当前使用 5.1 Core PCM 回退")
                );
            }
            assert!(!imp.choose_hrtf_btn.is_sensitive());
            page.set_atmos_renderer_hint(true);
            assert!(atmos_rows.iter().all(|row| row.is_sensitive()));
            assert_eq!(
                imp.atmos_output_mode_row.subtitle().as_deref(),
                Some("选择耳机双耳渲染或 Omniphony 扬声器预设")
            );
            assert_eq!(
                imp.custom_hrtf_row.subtitle().as_deref(),
                Some("默认：orender 内置双耳模式 (KEMAR)")
            );
            page.set_atmos_renderer_hint(false);
            page.set_atmos_output_config(
                am_core::AtmosOutputMode::Speakers7_1_4,
                None,
                Some("living_room.yaml"),
            );
            assert!(!imp.choose_speaker_layout_btn.is_sensitive());
            assert_eq!(
                imp.custom_speaker_layout_row.subtitle().as_deref(),
                Some("未安装 orender，当前使用 5.1 Core PCM 回退")
            );
            assert_eq!(
                imp.hdmi_passthrough_row.title().as_str(),
                "HDMI IEC 61937 直通"
            );
            assert!(!imp.hdmi_passthrough_row.is_sensitive());
            assert_eq!(
                imp.hdmi_passthrough_row.subtitle().as_deref(),
                Some("未检测到支持 IEC 61937 E-AC-3 直通的 HDMI 输出设备")
            );
            assert_eq!(
                imp.offset_sink_row.subtitle().as_deref(),
                Some("默认 PipeWire 输出设备 · PCM 标准")
            );
            assert_eq!(
                imp.audio_quality_row.selected(),
                am_core::AudioQualityPriority::DolbyAtmos.to_index()
            );
            let quality_list = imp
                .audio_quality_row
                .model()
                .and_then(|m| m.downcast::<gtk::StringList>().ok())
                .expect("audio_quality_row StringList");
            assert_eq!(
                quality_list.string(0).as_deref(),
                Some("杜比全景声 (E-AC-3 JOC)")
            );
            assert_eq!(quality_list.string(1).as_deref(), Some("Hi-Res 无损"));
            assert_eq!(quality_list.string(2).as_deref(), Some("无损"));
            assert_eq!(quality_list.string(3).as_deref(), Some("AAC"));
            let atmos_mode_list = imp
                .atmos_output_mode_row
                .model()
                .and_then(|m| m.downcast::<gtk::StringList>().ok())
                .expect("atmos_output_mode_row StringList");
            assert_eq!(atmos_mode_list.n_items(), 13);
            assert_eq!(
                atmos_mode_list.string(0).as_deref(),
                Some("耳机（双耳渲染）")
            );
            assert_eq!(
                atmos_mode_list.string(11).as_deref(),
                Some("7.1.4 全景声音箱")
            );
            assert_eq!(
                atmos_mode_list.string(12).as_deref(),
                Some("9.1.6 全景声音箱")
            );
            let lang_list = imp
                .language_row
                .model()
                .and_then(|m| m.downcast::<gtk::StringList>().ok())
                .expect("language_row StringList");
            assert_eq!(lang_list.string(0).as_deref(), Some("跟随系统"));
            assert_eq!(lang_list.string(1).as_deref(), Some("English"));
            assert_eq!(lang_list.string(2).as_deref(), Some("简体中文"));

            // 切回英文，所有文案与下拉项必须可逆还原
            am_core::set_active_language(am_core::AppLanguage::En);
            page.with_signals_suppressed(|| {
                apply_widget_tree_translations(&page, ResolvedLanguage::En);
                apply_widget_tree_translations(&account_page, ResolvedLanguage::En);
                page.refresh_dynamic_translations();
            });
            assert_eq!(imp.current_stream_row.title(), "Current Audio Stream");
            assert_eq!(
                imp.current_output_status_row.title(),
                "Current Output Status"
            );
            assert_eq!(
                imp.current_output_device_row.subtitle(),
                imp.offset_sink_row.subtitle()
            );
            assert_eq!(
                imp.offset_sink_row.subtitle().as_deref(),
                Some("Default PipeWire Sink · PCM Standard")
            );
            assert_eq!(
                imp.hdmi_passthrough_row.subtitle().as_deref(),
                Some("No IEC 61937 E-AC-3 compatible HDMI output device detected")
            );
            page.set_hdmi_passthrough_supported(true);
            assert!(imp.hdmi_passthrough_row.is_sensitive());
            assert_eq!(
                imp.hdmi_passthrough_row.subtitle().as_deref(),
                Some(
                    "Bitstream E-AC-3 to compatible HDMI sinks when Dolby Atmos priority is selected"
                )
            );
            assert_eq!(
                account_page.imp().wrapper_restore_btn.label().as_deref(),
                Some("Restore Cached Session")
            );
            account_page.apply_wrapper_health(&crate::WrapperHealth {
                state: crate::WrapperHealthState::Online,
                session_authenticated: true,
                ..crate::WrapperHealth::default()
            });
            assert!(!account_page.imp().wrapper_restore_btn.is_visible());
            assert_eq!(
                imp.audio_quality_row.title().as_str(),
                "Audio Quality Priority"
            );
            assert_eq!(imp.fluid_scale_row.title().as_str(), "Flow Render Scale");
            assert_eq!(imp.fluid_scale_row.selected(), 1);
            assert_eq!(
                imp.audio_quality_row.subtitle().as_deref(),
                Some("Atmos renderer: 5.1 Core PCM fallback (orender not installed)")
            );
            for row in atmos_rows {
                assert!(!row.is_sensitive());
                assert_eq!(
                    row.subtitle().as_deref(),
                    Some("orender not installed, using 5.1 Core PCM fallback")
                );
            }
            page.set_atmos_renderer_hint(true);
            assert!(imp.reset_speaker_layout_btn.is_sensitive());
            assert_eq!(
                imp.custom_speaker_layout_row.subtitle().as_deref(),
                Some("Custom: living_room.yaml")
            );
            assert_eq!(
                imp.custom_hrtf_row.subtitle().as_deref(),
                Some("Default: orender built-in binaural (KEMAR)")
            );
            page.set_atmos_output_config(
                am_core::AtmosOutputMode::Binaural,
                Some("custom_hrtf.sofa"),
                None,
            );
            assert_eq!(
                imp.custom_hrtf_row.subtitle().as_deref(),
                Some("Custom: custom_hrtf.sofa")
            );
            assert_eq!(
                quality_list.string(0).as_deref(),
                Some("Dolby Atmos (E-AC-3 JOC)")
            );
            assert_eq!(quality_list.string(1).as_deref(), Some("Hi-Res Lossless"));
            assert_eq!(quality_list.string(2).as_deref(), Some("Lossless"));
            assert_eq!(quality_list.string(3).as_deref(), Some("AAC"));
            assert_eq!(lang_list.string(0).as_deref(), Some("Follow System"));
            assert_eq!(
                imp.audio_quality_row.selected(),
                am_core::AudioQualityPriority::DolbyAtmos.to_index()
            );

            // 验证热切换过程中未产生任何误触发 UiAction
            assert!(
                rx.try_recv().is_err(),
                "live language switch must not emit spurious UiAction events"
            );
            am_core::set_active_language(am_core::AppLanguage::En);
        });
    }
}
