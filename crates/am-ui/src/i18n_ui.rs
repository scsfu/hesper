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
        let text = label.label();
        let next = if label.uses_markup() {
            translate_ui_markup(text.as_str(), lang)
        } else {
            translate_ui_text(text.as_str(), lang).map(str::to_string)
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
            page.set_atmos_renderer_hint(false);
            page.set_hdmi_passthrough_enabled(true);
            page.set_language(am_core::AppLanguage::ZhCn);

            // 切到简体中文（外层 suppress_signals 确保 ComboRow splice 不触发误报信号或 RefCell 重入）
            page.with_signals_suppressed(|| {
                apply_widget_tree_translations(&page, ResolvedLanguage::ZhCn);
            });
            let imp = page.imp();
            assert_eq!(imp.audio_quality_row.title().as_str(), "音质优先级");
            assert_eq!(
                imp.audio_quality_row.subtitle().as_deref(),
                Some("全景声渲染器：5.1 Core PCM 回退（未安装 orender）")
            );
            assert_eq!(
                imp.hdmi_passthrough_row.title().as_str(),
                "HDMI IEC 61937 直通"
            );
            assert_eq!(imp.offset_mode_row.title().as_str(), "校准路由模式");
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
                quality_list.string(2).as_deref(),
                Some("杜比全景声（E-AC-3 JOC）")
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
            page.with_signals_suppressed(|| {
                apply_widget_tree_translations(&page, ResolvedLanguage::En);
            });
            assert_eq!(
                imp.audio_quality_row.title().as_str(),
                "Audio Quality Priority"
            );
            assert_eq!(
                imp.audio_quality_row.subtitle().as_deref(),
                Some("Atmos renderer: 5.1 Core PCM fallback (orender not installed)")
            );
            assert_eq!(
                quality_list.string(2).as_deref(),
                Some("Dolby Atmos (E-AC-3 JOC)")
            );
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
