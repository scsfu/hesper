//! GTK4 / libadwaita 控件树实时国际化更新器。
//!
//! 通过遍历控件树并匹配 `am_core::i18n` 双向词典，在不改动既有 `.blp` 布局的前提下，
//! 支持启动自动本地化与运行期“跟随系统 / English / 简体中文”无缝热切换。

use am_core::{ResolvedLanguage, translate_ui_markup, translate_ui_text};
use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

/// 递归更新以 `root` 为根的整个 GTK4/libadwaita 控件树中的静态界面文案。
pub fn apply_widget_tree_translations(root: &impl IsA<gtk::Widget>, lang: ResolvedLanguage) {
    translate_single_widget(root.as_ref(), lang);
    let mut child = root.first_child();
    while let Some(widget) = child {
        apply_widget_tree_translations(&widget, lang);
        child = widget.next_sibling();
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
