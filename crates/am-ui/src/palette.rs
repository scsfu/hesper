//! M3 动态色板 CSS 生成与窗口 `.hesper-dark`/`.hesper-light` 主题同步。

use am_core::{DynamicPalette, RgbaColor};
use gtk4::prelude::*;

pub const THEME_CLASS_DARK: &str = "hesper-dark";
pub const THEME_CLASS_LIGHT: &str = "hesper-light";

/// 按明暗主题返回默认 M3 基线 [`DynamicPalette`]。
pub fn default_palette_for_scheme(is_dark: bool) -> DynamicPalette {
    if is_dark {
        DynamicPalette::default_dark()
    } else {
        DynamicPalette::default_light()
    }
}

fn format_css_rgba(c: RgbaColor) -> String {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = c.a.clamp(0.0, 1.0);
    format!("rgba({r}, {g}, {b}, {a:.3})")
}

/// 生成用于注入 `GtkCssProvider` 的动态色板 CSS 变量规则。
pub fn generate_palette_css(palette: &DynamicPalette) -> String {
    format!(
        ".hesper-window {{\n  --accent-bg-color: {};\n  --accent-fg-color: {};\n  --hesper-surface-container: {};\n}}\n",
        format_css_rgba(palette.accent),
        format_css_rgba(palette.on_accent),
        format_css_rgba(palette.surface_container),
    )
}

/// 在顶层窗口维护 `.hesper-dark` / `.hesper-light` CSS class（不在 `am-lyrics` 热路径查 CSS）。
pub fn sync_window_theme_class(window: &impl WidgetExt, is_dark: bool) {
    if is_dark {
        window.remove_css_class(THEME_CLASS_LIGHT);
        window.add_css_class(THEME_CLASS_DARK);
    } else {
        window.remove_css_class(THEME_CLASS_DARK);
        window.add_css_class(THEME_CLASS_LIGHT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_css_variables_for_dark_and_light_palettes() {
        let dark = default_palette_for_scheme(true);
        let light = default_palette_for_scheme(false);
        assert!(dark.is_dark);
        assert!(!light.is_dark);

        let css = generate_palette_css(&dark);
        assert!(css.contains(".hesper-window"));
        assert!(css.contains("--accent-bg-color:"));
        assert!(css.contains("--accent-fg-color:"));
        assert!(css.contains("--hesper-surface-container:"));
    }
}
