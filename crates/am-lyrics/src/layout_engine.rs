//! AMLL 前缀和排版引擎、两级 Pango 缓存（L1 整行 + L2 懒构建逐词/逐字单元）与点击命中检测。
//!
//! 1:1 对齐 `/tmp/amll-ref/packages/core/src/lyric-player/base/layout.ts`：
//! - 全程禁用整数像素舍入（`pango_context.set_round_glyph_positions(false)`）；
//! - `WordUnit` 与 `CharUnit` 严格保留词间空白步进，并按 Pango `baseline` 对齐，确保英文单词不粘连、
//!   CJK/拉丁混排及强调缩放时基线稳定。

use std::sync::Arc;

use gtk4::gdk;
use gtk4::graphene;
use gtk4::pango;

use crate::spring::{POS_Y_DEFAULT, SCALE_BG_DEFAULT, SCALE_MAIN_DEFAULT, Spring};
use crate::timeline::{FocalTarget, ProcessedLyrics};
use crate::ttml::ParsedLyrics;
use crate::word_anim::{
    EmphasizeCharRuntime, EmphasizeParams, FloatRuntime, LinePlaybackAnim, WaveWordSpan,
    split_syllables_for_line,
};

// FullPlayer Classic aligns the top of the active group inside the wide viewport.
pub const ALIGN_POSITION: f64 = 0.35;
pub const NARROW_FULLSCREEN_LYRICS_INSET_PX: i32 = 34;
/// Window and lyric column widths at the switch to the two-column layout.
pub const FULLSCREEN_SPLIT_WIDTH: i32 = 840;
pub const FULLSCREEN_SPLIT_LYRICS_WIDTH: i32 = 382;
const UNSYNCED_FONT_SCALE: f32 = 0.75;
const NARROW_FONT_CAP_PX: f32 = 34.0;
const MAIN_LINE_HEIGHT_EM: f32 = 1.2;
// SPlayer-Next 4f6dab8e public/fonts/font.css. Pango accepts an ordered,
// comma-separated family list and selects the first installed face per script.
const LYRIC_FAMILIES: &str = concat!(
    "-apple-system,BlinkMacSystemFont,Segoe UI Variable,Segoe UI,Roboto,Ubuntu,",
    "Cantarell,Noto Sans,Helvetica Neue,Arial,PingFang SC,Microsoft YaHei UI,",
    "Microsoft YaHei,Source Han Sans CN,Noto Sans CJK SC,WenQuanYi Micro Hei,",
    "sans-serif,Apple Color Emoji,Segoe UI Emoji,Noto Color Emoji"
);
pub(crate) const LINE_PAD_EM: f32 = 0.40;
pub const OVERSCAN_PX: f64 = 300.0;
pub const UNSYNCED_TOP_PAD_PX: f64 = 32.0;
pub const UNSYNCED_BOTTOM_PAD_PX: f64 = 48.0;

// The stacked viewport starts below the full header, including its gap.
pub(crate) fn narrow_edge_fade_px(height: f64) -> f64 {
    (height * 0.08).clamp(24.0, 80.0)
}

#[derive(Debug, Clone, Copy)]
pub struct VisualLineMetrics {
    pub x_left: f32,
    pub y_top: f32,
    pub width: f32,
    pub height: f32,
    pub baseline_y: f32,
    pub byte_start: usize,
    pub byte_end: usize,
}

#[derive(Debug, Clone)]
pub struct GlyphTexture {
    pub texture: gdk::Texture,
    /// 逻辑坐标下相对 layout 原点 `(0, 0)` 的绘制矩形（含四边 `>= 2px` 透明防裁切边距）。
    pub logical_rect: graphene::Rect,
    pub scale_factor: i32,
}

#[derive(Debug, Clone)]
pub struct CharUnit {
    pub layout: pango::Layout,
    pub glyph_tex: Option<GlyphTexture>,
    pub x_left: f32,
    pub y_top: f32,
    pub width: f32,
    pub height: f32,
    pub baseline_local: f32,
    pub width_before: f32,
    pub begin_ms: u64,
    pub end_ms: u64,
    pub emp_runtime_idx: usize,
}

#[derive(Debug, Clone)]
pub struct WordUnit {
    pub layout: pango::Layout,
    pub glyph_tex: Option<GlyphTexture>,
    pub x_left: f32,
    pub y_top: f32,
    pub width: f32,
    pub height: f32,
    pub baseline_local: f32,
    pub width_before: f32,
    pub begin_ms: u64,
    pub end_ms: u64,
    pub float_runtime_idx: Option<usize>,
    pub emp_chars: Vec<CharUnit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlurCacheKey {
    pub blur_q: u16,
    pub color_hash: u64,
    pub show_translations: bool,
    pub scale_q: u16,
}

impl BlurCacheKey {
    /// 切句期间仅 `blur_q` 发生变化时，允许短暂沿用同配色/缩放/翻译配置的上一帧模糊纹理，
    /// 由渲染预算在后续帧逐行平滑替换，杜绝切句瞬间全屏闪烁变清。
    #[inline]
    #[must_use]
    pub fn is_compatible_stale(&self, target: &Self) -> bool {
        self.blur_q > 0
            && self.color_hash == target.color_hash
            && self.show_translations == target.show_translations
            && self.scale_q == target.scale_q
    }
}

#[derive(Debug, Clone)]
pub struct CachedLineVisuals {
    pub main_layout: pango::Layout,
    pub(crate) line_x: f32,
    pub(crate) main_ink_offset_x: f32,
    pub main_height: f32,
    pub main_ink_y: (f32, f32),
    /// Line-group-relative horizontal glyph ink bounds `(min_x, max_x)` for the
    /// base block (`main` + shown `trans` + shown `roman`), excluding halo padding.
    pub(crate) visual_ink_x: (f32, f32),
    /// Line-group-relative horizontal glyph ink bounds for the background vocal line.
    pub(crate) bg_ink_x: Option<(f32, f32)>,
    pub main_words: Vec<WordUnit>,
    pub main_wave_spans: Vec<WaveWordSpan>,
    pub main_words_built: bool,

    pub bg_layout: Option<pango::Layout>,
    pub bg_height: f32,
    pub(crate) bg_padding: f32,
    pub bg_ink_y: Option<(f32, f32)>,
    pub bg_words: Vec<WordUnit>,
    pub bg_wave_spans: Vec<WaveWordSpan>,
    pub bg_words_built: bool,

    pub trans_layout: Option<pango::Layout>,
    pub trans_height: f32,
    pub trans_ink_y: Option<(f32, f32)>,
    pub roman_layout: Option<pango::Layout>,
    pub roman_height: f32,
    pub roman_ink_y: Option<(f32, f32)>,

    pub base_height: f32,
    pub bg_extra_height: f32,
    pub ink_bounds: graphene::Rect,
    pub blurred_cache: Option<(BlurCacheKey, gdk::Texture, graphene::Rect)>,
}

impl CachedLineVisuals {
    pub(crate) fn main_center(&self, font_px: f32) -> f32 {
        font_px * LINE_PAD_EM + self.main_height * 0.5
    }
}

#[derive(Debug, Clone)]
pub struct LineAnimEntry {
    pub pos_y: Spring,
    pub bg_slide_y: Spring,
    pub main_scale: Spring,
    pub bg_scale: Spring,
    pub main_anim: LinePlaybackAnim,
    pub bg_anim: LinePlaybackAnim,
    pub hover_alpha: f32,
    pub is_active: bool,
    pub blur_px: f32,
    pub in_brightness_window: bool,
    pub current_height: f32,
}

impl LineAnimEntry {
    fn new(initial_y: f64, is_bg_first: bool) -> Self {
        let init_slide = if is_bg_first { 80.0 } else { -80.0 };
        Self {
            pos_y: Spring::new(initial_y, POS_Y_DEFAULT),
            bg_slide_y: Spring::new(init_slide, POS_Y_DEFAULT),
            main_scale: Spring::new(100.0, SCALE_MAIN_DEFAULT),
            bg_scale: Spring::new(100.0, SCALE_BG_DEFAULT),
            main_anim: LinePlaybackAnim::default(),
            bg_anim: LinePlaybackAnim::default(),
            hover_alpha: 0.0,
            is_active: false,
            blur_px: 0.0,
            in_brightness_window: false,
            current_height: 0.0,
        }
    }
}

/// 每行渲染布局指令（由 `LayoutCalculator` 复用输出）。
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderInstruction {
    pub y: f64,
    pub height: f64,
    pub is_in_viewport: bool,
}

/// AMLL 前缀和排版计算器（`lyric-player/base/layout.ts`）。
#[derive(Debug, Default)]
pub struct LayoutCalculator {
    narrow_fullscreen_layout: bool,
    unsynced_top_padding: Option<f64>,
    first_ink_offset: f64,
    heights: Vec<f64>,
    prefix_sums: Vec<f64>,
    total_height: f64,
    dirty: bool,
    instructions: Vec<RenderInstruction>,
}

impl LayoutCalculator {
    // The cover aligns with the ink, not the invisible leading in the first line box.
    fn unsynced_start_y(&self) -> f64 {
        self.unsynced_top_padding.unwrap_or(UNSYNCED_TOP_PAD_PX) - self.first_ink_offset
    }

    pub(crate) fn set_unsynced_top_padding(&mut self, padding: f64) -> bool {
        let padding = padding.max(0.0);
        self.unsynced_top_padding.replace(padding) != Some(padding)
    }

    fn focus_y(&self, height: f64, half_line: f64) -> f64 {
        if !self.narrow_fullscreen_layout {
            return height * ALIGN_POSITION;
        }
        // Leave room for the previous line in the top fade. Keep even a
        // wrapped active group below the feathered edge.
        (height * 0.20)
            .max(52.0)
            .max(half_line + narrow_edge_fade_px(height))
    }

    pub fn set_heights(&mut self, heights: &[f64]) {
        self.heights.clear();
        self.heights.extend_from_slice(heights);
        self.instructions
            .resize(heights.len(), RenderInstruction::default());
        self.dirty = true;
    }

    pub fn set_line_height(&mut self, index: usize, height: f64) {
        if let Some(slot) = self.heights.get_mut(index)
            && (*slot - height).abs() > 0.01
        {
            *slot = height;
            self.dirty = true;
        }
    }

    fn ensure_prefix_sums(&mut self) {
        if !self.dirty {
            return;
        }
        self.prefix_sums.clear();
        self.prefix_sums.reserve(self.heights.len() + 1);
        let mut sum = 0.0;
        self.prefix_sums.push(0.0);
        for &h in &self.heights {
            sum += h.max(0.0);
            self.prefix_sums.push(sum);
        }
        self.total_height = sum;
        self.dirty = false;
    }

    #[must_use]
    pub fn total_height(&mut self) -> f64 {
        self.ensure_prefix_sums();
        self.total_height
    }

    pub fn scroll_bounds(
        &mut self,
        container_height: f64,
        target: FocalTarget,
        interlude: Option<(isize, f64)>,
        is_unsynced: bool,
    ) -> (f64, f64, f64, f64) {
        self.ensure_prefix_sums();
        let n = self.heights.len();
        if n == 0 || container_height <= 0.0 {
            return (0.0, 0.0, 0.0, 0.0);
        }

        if is_unsynced {
            let content_h = self.total_height + self.unsynced_start_y() + UNSYNCED_BOTTOM_PAD_PX;
            let max_scroll = (content_h - container_height).max(0.0);
            return (0.0, max_scroll, 0.0, 0.0);
        }

        let (inter_anchor, inter_h) = match interlude {
            Some((a, h)) => (Some(a), h),
            None => (None, 0.0),
        };

        let (focal_top_y, anchor_offset) = match target {
            FocalTarget::Line(idx) => {
                let idx = idx.min(n - 1);
                let mut top = self.prefix_sums[idx];
                if let Some(anchor) = inter_anchor
                    && (idx as isize) > anchor
                {
                    top += inter_h;
                }
                let anchor = if self.narrow_fullscreen_layout {
                    self.heights[idx] * 0.5
                } else {
                    0.0
                };
                (top, anchor)
            }
            FocalTarget::Interlude { anchor_index } => {
                let next_idx = ((anchor_index + 1).max(0) as usize).min(n);
                let top = self.prefix_sums[next_idx];
                (top, inter_h * 0.5)
            }
            FocalTarget::Bottom => {
                let mut top = self.total_height;
                if inter_anchor.is_some() {
                    top += inter_h;
                }
                (top, 0.0)
            }
        };

        let min_offset = (-focal_top_y).min(0.0);
        let base_pos = -focal_top_y + self.focus_y(container_height, anchor_offset) - anchor_offset;
        let mut total_content = self.total_height;
        if inter_anchor.is_some() {
            total_content += inter_h;
        }
        let max_offset = (base_pos + total_content - container_height * 0.5).max(0.0);
        (min_offset, max_offset, focal_top_y, anchor_offset)
    }

    pub fn commit(
        &mut self,
        container_height: f64,
        scroll_offset: f64,
        focal_top_y: f64,
        anchor_offset: f64,
        interlude: Option<(isize, f64)>,
        is_unsynced: bool,
    ) -> (&[RenderInstruction], Option<f64>) {
        self.ensure_prefix_sums();
        let n = self.heights.len();
        if n == 0 {
            return (&[], None);
        }

        if is_unsynced {
            let top_bound = -OVERSCAN_PX;
            let bot_bound = container_height + OVERSCAN_PX;
            let start_y = self.unsynced_start_y() - scroll_offset;
            for i in 0..n {
                let y = start_y + self.prefix_sums[i];
                let h = self.prefix_sums[i + 1] - self.prefix_sums[i];
                self.instructions[i] = RenderInstruction {
                    y,
                    height: h,
                    is_in_viewport: y <= bot_bound && y + h >= top_bound,
                };
            }
            return (&self.instructions[..n], None);
        }

        let viewport_start_y = self.focus_y(container_height, anchor_offset)
            - anchor_offset
            - scroll_offset
            - focal_top_y;
        let motion_buffer = container_height * 0.4;
        let top_bound = -OVERSCAN_PX - motion_buffer;
        let bot_bound = container_height + OVERSCAN_PX + motion_buffer;

        let (inter_anchor, inter_h) = match interlude {
            Some((a, h)) => (Some(a), h),
            None => (None, 0.0),
        };

        for i in 0..n {
            let mut y = viewport_start_y + self.prefix_sums[i];
            let h = self.prefix_sums[i + 1] - self.prefix_sums[i];
            if let Some(anchor) = inter_anchor
                && (i as isize) > anchor
            {
                y += inter_h;
            }
            self.instructions[i] = RenderInstruction {
                y,
                height: h,
                is_in_viewport: y <= bot_bound && y + h >= top_bound,
            };
        }

        let interlude_y = inter_anchor.map(|anchor| {
            let idx = ((anchor + 1).max(0) as usize).min(n);
            viewport_start_y + self.prefix_sums[idx]
        });

        (&self.instructions[..n], interlude_y)
    }
}

/// 全生命周期歌词排版与两级缓存仓库。
pub struct LyricsLayoutEngine {
    pub processed: Option<ProcessedLyrics>,
    pub cached_lines: Vec<CachedLineVisuals>,
    pub anims: Vec<LineAnimEntry>,
    pub calculator: LayoutCalculator,
    pub placeholder_layout: Option<pango::Layout>,
    pub placeholder_size: (f32, f32),
    pub main_font_px: f32,
    pub bg_font_px: f32,
    pub sub_font_px: f32,
    pub horizontal_padding: f32,
    pub content_width: f32,
    pub interlude_box_height: f32,
    pub interlude_margin: f32,
    pub interlude_total_height: f32,
    pub interlude_dots_width: f32,
    fullscreen_size: Option<(i32, i32)>,
    last_width: i32,
    last_height: i32,
    last_immersive: bool,
    last_show_translations: bool,
    last_lyrics_ptr: usize,
    dirty: bool,
}

impl Default for LyricsLayoutEngine {
    fn default() -> Self {
        Self {
            processed: None,
            cached_lines: Vec::new(),
            anims: Vec::new(),
            calculator: LayoutCalculator::default(),
            placeholder_layout: None,
            placeholder_size: (0.0, 0.0),
            main_font_px: 36.0,
            bg_font_px: 25.0,
            sub_font_px: 18.0,
            horizontal_padding: 36.0,
            content_width: 400.0,
            interlude_box_height: 24.0,
            interlude_margin: 14.0,
            interlude_total_height: 52.0,
            interlude_dots_width: 48.0,
            fullscreen_size: None,
            last_width: 0,
            last_height: 0,
            last_immersive: true,
            last_show_translations: true,
            last_lyrics_ptr: 0,
            dirty: true,
        }
    }
}

impl LyricsLayoutEngine {
    pub(crate) fn is_narrow_fullscreen(&self) -> bool {
        self.calculator.narrow_fullscreen_layout
    }

    pub fn invalidate_lyrics(&mut self) {
        self.processed = None;
        self.cached_lines.clear();
        self.anims.clear();
        self.last_lyrics_ptr = 0;
        self.dirty = true;
    }

    pub fn invalidate_layout(&mut self) {
        // A frame tick may run before the pending allocation. Keep the old
        // line measurements and their animations valid until they are rebuilt.
        self.dirty = true;
    }

    pub(crate) fn set_fullscreen_size(&mut self, width: i32, height: i32) -> bool {
        let size = (width > 0 && height > 0).then_some((width, height));
        if self.fullscreen_size == size {
            return false;
        }
        self.fullscreen_size = size;
        self.invalidate_layout();
        true
    }

    pub(crate) fn set_narrow_fullscreen_layout(&mut self, enabled: bool) -> bool {
        if self.calculator.narrow_fullscreen_layout == enabled {
            return false;
        }
        self.calculator.narrow_fullscreen_layout = enabled;
        self.invalidate_layout();
        true
    }

    #[must_use]
    pub fn font_desc(px: f32, weight: pango::Weight) -> pango::FontDescription {
        let mut desc = pango::FontDescription::new();
        desc.set_family(LYRIC_FAMILIES);
        desc.set_weight(weight);
        desc.set_absolute_size(f64::from(px) * f64::from(pango::SCALE));
        desc
    }

    pub fn ensure_placeholder(&mut self, pango_ctx: &pango::Context, width: i32, height: i32) {
        pango_ctx.set_round_glyph_positions(false);
        let max_w = ((width as f32) - 48.0).max(160.0);
        if self.placeholder_layout.is_some()
            && self.last_width == width
            && self.last_height == height
        {
            return;
        }
        let font_px = if width <= 500 {
            ((width as f32) * 0.055).clamp(18.0, 26.0)
        } else {
            ((height as f32) * 0.036).clamp(20.0, 30.0)
        };
        let layout = pango::Layout::new(pango_ctx);
        layout.set_font_description(Some(&Self::font_desc(font_px, pango::Weight::Semibold)));
        layout.set_alignment(pango::Alignment::Center);
        layout.set_width((max_w * (pango::SCALE as f32)).round() as i32);
        layout.set_text("No Lyrics / Instrumental");
        let (_, logical) = layout.pixel_extents();
        self.placeholder_size = (logical.width() as f32, logical.height() as f32);
        self.placeholder_layout = Some(layout);
    }

    pub fn ensure_measured(
        &mut self,
        pango_ctx: &pango::Context,
        width: i32,
        height: i32,
        lyrics: Option<&Arc<ParsedLyrics>>,
        immersive_style: bool,
        show_translations: bool,
    ) -> bool {
        pango_ctx.set_round_glyph_positions(false);
        let ptr = lyrics.map(|arc| Arc::as_ptr(arc) as usize).unwrap_or(0);
        let size_changed = self.last_width != width || self.last_height != height;
        let style_changed = self.last_immersive != immersive_style
            || self.last_show_translations != show_translations;
        let lyrics_changed = self.last_lyrics_ptr != ptr;

        if !self.dirty && !size_changed && !style_changed && !lyrics_changed {
            return false;
        }

        self.last_width = width;
        self.last_height = height;
        self.last_immersive = immersive_style;
        self.last_show_translations = show_translations;
        self.last_lyrics_ptr = ptr;
        self.dirty = false;

        let w_f = (width.max(1)) as f32;
        let h_f = (height.max(1)) as f32;

        self.main_font_px = if immersive_style {
            // FullPlayer uses the entire page height, including both control bars.
            let (vw, vh) = self
                .fullscreen_size
                .unwrap_or((width.max(1), height.max(1)));
            if self.is_narrow_fullscreen() {
                (vh as f32 * 0.05)
                    .max(vw as f32 * 0.025)
                    .clamp(14.0, NARROW_FONT_CAP_PX)
            } else {
                48.0 * vh as f32 / 1080.0
            }
        } else {
            (h_f * 0.036).clamp(18.0, 28.0)
        };
        let min_wide_pad = (self.main_font_px * LINE_PAD_EM + 4.0).max(20.0);
        self.horizontal_padding = if self.calculator.narrow_fullscreen_layout {
            NARROW_FULLSCREEN_LYRICS_INSET_PX as f32
        } else if immersive_style {
            // Match AMLL's `--lyric-line-padding-x: 1em` (`lyric-player.module.css:296`)
            // inside `lyrics_slot` (`SPlayer-Next` `ClassicLayout.vue:76` `pr-20` = 80px),
            // giving total right outer margin = `80px + 1em`.
            self.main_font_px.max(min_wide_pad)
        } else if width <= 500 {
            20.0
        } else {
            self.main_font_px.clamp(24.0, 48.0)
        };
        let max_pad = ((w_f - 80.0) * 0.5).max(0.0);
        if !self.calculator.narrow_fullscreen_layout && self.horizontal_padding > max_pad {
            self.horizontal_padding = max_pad;
        }
        self.content_width = (w_f - self.horizontal_padding * 2.0).max(1.0);

        if lyrics_changed || self.processed.is_none() {
            self.processed = lyrics.map(|p| ProcessedLyrics::from_parsed(p));
        }
        let main_weight = if self.processed.as_ref().is_some_and(|p| p.is_unsynced) {
            self.main_font_px *= UNSYNCED_FONT_SCALE;
            pango::Weight::Medium
        } else {
            pango::Weight::Bold
        };
        self.bg_font_px = (self.main_font_px * 0.7).max(10.0);
        self.sub_font_px = (self.main_font_px * 0.5).max(10.0);

        let dot_d = self.main_font_px * 0.3;
        let dot_gap = self.main_font_px * 0.18;
        self.interlude_dots_width = dot_d * 3.0 + dot_gap * 2.0;
        self.interlude_box_height = (self.main_font_px * 0.65).max(16.0);
        self.interlude_margin = self.main_font_px * 0.4;
        self.interlude_total_height = self.interlude_box_height + self.interlude_margin * 2.0;

        let Some(ref proc_lyrics) = self.processed else {
            self.cached_lines.clear();
            self.anims.clear();
            self.calculator.set_heights(&[]);
            return true;
        };

        let main_desc = Self::font_desc(self.main_font_px, main_weight);
        let (bg_weight, sub_weight) = if immersive_style && !proc_lyrics.is_unsynced {
            (main_weight, main_weight)
        } else {
            (pango::Weight::Semibold, pango::Weight::Medium)
        };
        let bg_desc = Self::font_desc(self.bg_font_px, bg_weight);
        let sub_desc = Self::font_desc(self.sub_font_px, sub_weight);
        let line_spacing_pad = self.main_font_px * LINE_PAD_EM;
        // An absolute line height also positions each wrapped baseline. Merely
        // shrinking the group's height would leave the glyphs at Pango's spacing.
        let line_height = |px: f32| {
            (immersive_style && !proc_lyrics.is_unsynced).then(|| {
                let attrs = pango::AttrList::new();
                let height = px * pango::SCALE as f32;
                attrs.insert(pango::AttrInt::new_line_height_absolute(
                    height.round() as i32
                ));
                attrs
            })
        };
        let main_attrs = line_height(self.main_font_px * MAIN_LINE_HEIGHT_EM);
        // AMLL's .lyricSubLine follows the main line directly. The 0.3em
        // wrapper gap separates vocals, not translation and romanization.
        let sub_attrs = line_height(self.sub_font_px * 1.5);
        let bg_attrs = line_height(self.bg_font_px * MAIN_LINE_HEIGHT_EM);
        let has_duet = proc_lyrics.has_duet_line;
        // AMLL 0.7.2 .lyricLine uses border-box sizing inside the 1em
        // wrapper. In duets the far 0.2em padding is replaced by 15%.
        // Negative margins preserve the near edge for either singer.
        let inset = if immersive_style
            && !self.calculator.narrow_fullscreen_layout
            && !proc_lyrics.is_unsynced
        {
            self.main_font_px * 0.2
        } else {
            0.0
        };
        let far_inset = if has_duet {
            self.content_width * 0.15
        } else {
            inset
        };
        let max_w = (self.content_width - inset - far_inset).max(1.0);

        self.cached_lines.clear();
        self.cached_lines.reserve(proc_lyrics.lines.len());
        let mut heights = Vec::with_capacity(proc_lyrics.lines.len());

        let init_y = (h_f as f64) * 1.5;
        let rebuild_anims = self.anims.len() != proc_lyrics.lines.len() || lyrics_changed;
        if rebuild_anims {
            self.anims.clear();
            self.anims.reserve(proc_lyrics.lines.len());
        }

        for (idx, line) in proc_lyrics.lines.iter().enumerate() {
            let x_off = if line.is_duet_right {
                self.content_width - max_w
            } else {
                0.0
            };
            let align = if line.is_duet_right {
                pango::Alignment::Right
            } else {
                pango::Alignment::Left
            };

            let main_layout = pango::Layout::new(pango_ctx);
            main_layout.set_font_description(Some(&main_desc));
            main_layout.set_attributes(main_attrs.as_ref());
            main_layout.set_alignment(align);
            main_layout.set_wrap(pango::WrapMode::WordChar);
            main_layout.set_width((max_w * (pango::SCALE as f32)).floor() as i32);
            main_layout.set_text(&line.main_text);
            if immersive_style && !proc_lyrics.is_unsynced {
                crate::line_break::balance(
                    &main_layout,
                    &line.main_syllables,
                    proc_lyrics.is_non_dynamic,
                );
                normalize_row_heights(&main_layout, self.main_font_px * MAIN_LINE_HEIGHT_EM);
            }
            let (mx0, mx1, main_h, main_ink_y) =
                measure_layout_bounds(&main_layout, self.main_font_px * 1.15);
            let main_ink_offset_x =
                if self.calculator.narrow_fullscreen_layout && align == pango::Alignment::Left {
                    // Align the visible glyph edge with the cover, accounting for
                    // the first glyph's side bearing in the Pango layout.
                    let (ink, _) = main_layout.extents();
                    -(ink.x() as f32 / pango::SCALE as f32)
                } else {
                    0.0
                };
            let mut raw_min_x = mx0 + main_ink_offset_x;
            let mut raw_max_x = mx1 + main_ink_offset_x;
            let mut base_ink_x: Option<(f32, f32)> = measure_layout_ink_x(&main_layout)
                .map(|(x0, x1)| (x0 + main_ink_offset_x, x1 + main_ink_offset_x));

            let (trans_layout, trans_h, trans_ink_y) =
                if show_translations && let Some(ref tr) = line.translation {
                    let l = pango::Layout::new(pango_ctx);
                    l.set_font_description(Some(&sub_desc));
                    l.set_attributes(sub_attrs.as_ref());
                    l.set_alignment(align);
                    l.set_wrap(pango::WrapMode::WordChar);
                    l.set_width((max_w * (pango::SCALE as f32)).floor() as i32);
                    l.set_text(tr);
                    if sub_attrs.is_some() {
                        normalize_row_heights(&l, self.sub_font_px * 1.5);
                    }
                    let (tx0, tx1, th, ty) = measure_layout_bounds(&l, self.sub_font_px * 1.15);
                    raw_min_x = raw_min_x.min(tx0);
                    raw_max_x = raw_max_x.max(tx1);
                    base_ink_x = union_span(base_ink_x, measure_layout_ink_x(&l));
                    (Some(l), th, Some(ty))
                } else {
                    (None, 0.0, None)
                };

            let (roman_layout, roman_h, roman_ink_y) =
                if show_translations && let Some(ref rm) = line.transliteration {
                    let l = pango::Layout::new(pango_ctx);
                    l.set_font_description(Some(&sub_desc));
                    l.set_attributes(sub_attrs.as_ref());
                    l.set_alignment(align);
                    l.set_wrap(pango::WrapMode::WordChar);
                    l.set_width((max_w * (pango::SCALE as f32)).floor() as i32);
                    l.set_text(rm);
                    if sub_attrs.is_some() {
                        normalize_row_heights(&l, self.sub_font_px * 1.5);
                    }
                    let (rx0, rx1, rh, ry) = measure_layout_bounds(&l, self.sub_font_px * 1.15);
                    raw_min_x = raw_min_x.min(rx0);
                    raw_max_x = raw_max_x.max(rx1);
                    base_ink_x = union_span(base_ink_x, measure_layout_ink_x(&l));
                    (Some(l), rh, Some(ry))
                } else {
                    (None, 0.0, None)
                };

            let (bg_layout, bg_h, bg_ink_y, bg_local_ink_x) = if let Some(ref bt) = line.bg_text {
                let l = pango::Layout::new(pango_ctx);
                l.set_font_description(Some(&bg_desc));
                l.set_attributes(bg_attrs.as_ref());
                l.set_alignment(align);
                l.set_wrap(pango::WrapMode::WordChar);
                l.set_width((max_w * (pango::SCALE as f32)).floor() as i32);
                l.set_text(bt);
                if immersive_style && !proc_lyrics.is_unsynced {
                    crate::line_break::balance(&l, &line.bg_syllables, proc_lyrics.is_non_dynamic);
                    normalize_row_heights(&l, self.bg_font_px * MAIN_LINE_HEIGHT_EM);
                }
                let (bx0, bx1, bh, by) = measure_layout_bounds(&l, self.bg_font_px * 1.15);
                raw_min_x = raw_min_x.min(bx0);
                raw_max_x = raw_max_x.max(bx1);
                let bx = measure_layout_ink_x(&l);
                (Some(l), bh, Some(by), bx)
            } else {
                (None, 0.0, None, None)
            };

            let base_h = main_h + trans_h + roman_h + line_spacing_pad * 2.0;
            // AMLL's background main line uses 1.2em vertical padding
            // against -1em margins, in addition to the wrapper gap.
            let bg_padding = if bg_layout.is_some() && bg_attrs.is_some() {
                self.bg_font_px * 0.2
            } else {
                0.0
            };
            let bg_h = bg_h + 2.0 * bg_padding;
            let bg_gap = self.main_font_px * 0.3;
            let bg_extra_height = if bg_layout.is_some() {
                bg_h + bg_gap
            } else {
                0.0
            };

            let visual_ink_x = base_ink_x
                .map(|(x0, x1)| (x_off + x0, x_off + x1))
                .unwrap_or((x_off, x_off + max_w));
            let bg_ink_x = bg_local_ink_x.map(|(x0, x1)| (x_off + x0, x_off + x1));
            let min_x = x_off + raw_min_x.max(-16.0);
            let max_x = x_off + raw_max_x.min(max_w + 16.0);
            let raw_w = (max_x - min_x).max(0.0);
            let extra = (40.0 - raw_w).max(0.0) * 0.5;
            let ink_bounds = graphene::Rect::new(
                min_x - extra - 12.0,
                -10.0,
                raw_w + extra * 2.0 + 24.0,
                base_h + bg_extra_height + 20.0,
            );

            self.cached_lines.push(CachedLineVisuals {
                main_layout,
                line_x: x_off,
                main_ink_offset_x,
                main_height: main_h,
                main_ink_y,
                visual_ink_x,
                bg_ink_x,
                main_words: Vec::new(),
                main_wave_spans: Vec::new(),
                main_words_built: false,
                bg_layout,
                bg_height: bg_h,
                bg_padding,
                bg_ink_y,
                bg_words: Vec::new(),
                bg_wave_spans: Vec::new(),
                bg_words_built: false,
                trans_layout,
                trans_height: trans_h,
                trans_ink_y,
                roman_layout,
                roman_height: roman_h,
                roman_ink_y,
                base_height: base_h,
                bg_extra_height,
                ink_bounds,
                blurred_cache: None,
            });

            if rebuild_anims {
                let mut entry = LineAnimEntry::new(init_y, line.is_bg_first);
                entry.current_height = base_h;
                self.anims.push(entry);
            } else if let Some(entry) = self.anims.get_mut(idx) {
                entry.current_height = base_h;
            }
            heights.push(f64::from(base_h));
        }

        self.calculator.set_heights(&heights);
        self.calculator.first_ink_offset = self
            .cached_lines
            .first()
            .map_or(0.0, |line| f64::from(line_spacing_pad + line.main_ink_y.0));
        true
    }

    /// 懒构建第 `line_idx` 行的逐词/逐字素簇 `WordUnit` 与 `CharUnit` 缓存（L2）。
    pub fn ensure_line_words(&mut self, pango_ctx: &pango::Context, line_idx: usize) {
        pango_ctx.set_round_glyph_positions(false);
        let Some(ref proc_lyrics) = self.processed else {
            return;
        };
        if proc_lyrics.is_non_dynamic || proc_lyrics.is_unsynced {
            return;
        }
        let Some(line) = proc_lyrics.lines.get(line_idx) else {
            return;
        };
        let Some(cached) = self.cached_lines.get_mut(line_idx) else {
            return;
        };
        let Some(anim) = self.anims.get_mut(line_idx) else {
            return;
        };

        if !cached.main_words_built {
            let main_desc = cached.main_layout.font_description().unwrap();
            let (words, spans, floats, emp_chars) = build_word_units(
                pango_ctx,
                &cached.main_layout,
                &line.main_text,
                &line.main_syllables,
                &main_desc,
                false,
            );
            cached.main_words = words;
            cached.main_wave_spans = spans;
            cached.main_words_built = true;
            anim.main_anim.floats = floats;
            anim.main_anim.emp_chars = emp_chars;
            anim.main_anim
                .sync_words_active(anim.main_anim.frozen_wave_ms);
        }

        if !cached.bg_words_built
            && let (Some(bg_layout), Some(bg_text)) = (&cached.bg_layout, &line.bg_text)
        {
            let bg_desc = bg_layout.font_description().unwrap();
            let (words, spans, floats, emp_chars) = build_word_units(
                pango_ctx,
                bg_layout,
                bg_text,
                &line.bg_syllables,
                &bg_desc,
                true,
            );
            cached.bg_words = words;
            cached.bg_wave_spans = spans;
            cached.bg_words_built = true;
            anim.bg_anim.floats = floats;
            anim.bg_anim.emp_chars = emp_chars;
            anim.bg_anim.sync_words_active(anim.bg_anim.frozen_wave_ms);
        }
    }

    /// 回收超出亮度活跃窗口且淡出完成的 L2 逐词缓存与远离视口的模糊贴图缓存，保持大长歌词低内存占用。
    pub fn trim_far_word_caches(&mut self, keep_from: usize, keep_to: usize) {
        let blur_keep_from = keep_from.saturating_sub(10);
        let blur_keep_to = keep_to.saturating_add(10);
        for (idx, (cached, anim)) in self
            .cached_lines
            .iter_mut()
            .zip(self.anims.iter_mut())
            .enumerate()
        {
            if idx < blur_keep_from || idx > blur_keep_to {
                cached.blurred_cache = None;
            }
            if (idx < keep_from || idx > keep_to)
                && !anim.main_anim.is_active
                && anim.main_anim.bright_mix <= 0.001
                && !anim.main_anim.is_animating()
                && cached.main_words_built
            {
                cached.main_words.clear();
                cached.main_wave_spans.clear();
                cached.main_words_built = false;
                anim.main_anim.floats.clear();
                anim.main_anim.emp_chars.clear();
            }
            if (idx < keep_from || idx > keep_to)
                && !anim.bg_anim.is_active
                && anim.bg_anim.bright_mix <= 0.001
                && !anim.bg_anim.is_animating()
                && cached.bg_words_built
            {
                cached.bg_words.clear();
                cached.bg_wave_spans.clear();
                cached.bg_words_built = false;
                anim.bg_anim.floats.clear();
                anim.bg_anim.emp_chars.clear();
            }
        }
    }

    #[must_use]
    pub fn hit_test(&self, viewport_y: f64) -> Option<(usize, u64)> {
        let proc_lyrics = self.processed.as_ref()?;
        if proc_lyrics.is_unsynced {
            return None;
        }
        for (idx, (anim, line)) in self.anims.iter().zip(proc_lyrics.lines.iter()).enumerate() {
            let y0 = anim.pos_y.position();
            let y1 = y0 + f64::from(anim.current_height);
            if viewport_y >= y0 && viewport_y <= y1 {
                return Some((idx, line.raw_start_ms));
            }
        }
        None
    }
}

fn glyph_ink_y(ink: &pango::Rectangle) -> (f32, f32) {
    let scale = pango::SCALE as f32;
    (
        ink.y() as f32 / scale,
        (ink.y() + ink.height()) as f32 / scale,
    )
}

fn union_span(a: Option<(f32, f32)>, b: Option<(f32, f32)>) -> Option<(f32, f32)> {
    match (a, b) {
        (Some((a0, a1)), Some((b0, b1))) => Some((a0.min(b0), a1.max(b1))),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn measure_layout_ink_x(layout: &pango::Layout) -> Option<(f32, f32)> {
    let scale = pango::SCALE as f32;
    let (ink, log) = layout.extents();
    if ink.width() > 0 {
        Some((
            (ink.x() as f32) / scale,
            ((ink.x() + ink.width()) as f32) / scale,
        ))
    } else if log.width() > 0 {
        Some((
            (log.x() as f32) / scale,
            ((log.x() + log.width()) as f32) / scale,
        ))
    } else {
        None
    }
}

fn measure_layout_bounds(layout: &pango::Layout, min_h: f32) -> (f32, f32, f32, (f32, f32)) {
    let scale = pango::SCALE as f32;
    let (ink, log) = layout.extents();
    let mut min_x = (log.x() as f32) / scale;
    let mut max_x = ((log.x() + log.width()) as f32) / scale;
    if ink.width() > 0 {
        min_x = min_x.min((ink.x() as f32) / scale);
        max_x = max_x.max(((ink.x() + ink.width()) as f32) / scale);
    }
    let h = ((log.height() as f32) / scale).max(min_h);
    let ink_y = if ink.height() > 0 {
        glyph_ink_y(&ink)
    } else if log.height() > 0 {
        glyph_ink_y(&log)
    } else {
        (0.0, h)
    };
    (min_x, max_x, h, ink_y)
}

// Pango applies absolute leading per font run. A row containing Latin and
// CJK faces can therefore grow by their baseline difference. Compensate
// only affected rows, without changing the font or the word byte ranges.
fn normalize_row_heights(layout: &pango::Layout, px: f32) {
    let target = (px * pango::SCALE as f32).round() as i32;
    if layout.size().1 == layout.line_count() * target {
        return;
    }
    let attrs = layout
        .attributes()
        .and_then(|list| list.copy())
        .unwrap_or_default();
    for line in layout.lines_readonly() {
        let (_, logical) = line.extents();
        let height = (2 * target - logical.height()).max(1);
        let mut attr = pango::AttrInt::new_line_height_absolute(height);
        attr.set_start_index(line.start_index() as u32);
        attr.set_end_index((line.start_index() + line.length()) as u32);
        attrs.change(attr);
    }
    layout.set_attributes(Some(&attrs));
}

fn extract_visual_lines(layout: &pango::Layout) -> Vec<VisualLineMetrics> {
    let mut out = Vec::new();
    let mut iter = layout.iter();
    let scale = pango::SCALE as f32;
    loop {
        let Some(line) = iter.line_readonly() else {
            break;
        };
        let (_, logical) = iter.line_extents();
        let baseline_y = (iter.baseline() as f32) / scale;
        let start = line.start_index().max(0) as usize;
        let len = line.length().max(0) as usize;
        out.push(VisualLineMetrics {
            x_left: (logical.x() as f32) / scale,
            y_top: (logical.y() as f32) / scale,
            width: ((logical.width() as f32) / scale).max(1.0),
            height: ((logical.height() as f32) / scale).max(1.0),
            baseline_y,
            byte_start: start,
            byte_end: start + len,
        });
        if !iter.next_line() {
            break;
        }
    }
    out
}

/// 按字素簇边界拆分文本（保留 Unicode 组合音标、变体选择符与 ZWJ 序列），返回 UTF-8 字节区间。
fn segment_grapheme_byte_ranges(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut chars = s.char_indices().peekable();
    while let Some((start, _)) = chars.next() {
        let mut end = s.len();
        while let Some(&(next_idx, next_ch)) = chars.peek() {
            if is_grapheme_extend(next_ch) {
                chars.next();
                continue;
            }
            if next_ch == '\u{200D}' {
                // ZWJ joins following char
                chars.next();
                if chars.next().is_some() {
                    continue;
                }
            }
            end = next_idx;
            break;
        }
        if end == s.len() && chars.peek().is_none() {
            end = s.len();
        }
        if end > start {
            out.push((start, end));
        }
    }
    out
}

#[inline]
fn is_grapheme_extend(ch: char) -> bool {
    let cp = ch as u32;
    (0x0300..=0x036F).contains(&cp)
        || (0x1AB0..=0x1AFF).contains(&cp)
        || (0x1DC0..=0x1DFF).contains(&cp)
        || (0x20D0..=0x20FF).contains(&cp)
        || (0xFE00..=0xFE0F).contains(&cp)
        || (0xFE20..=0xFE2F).contains(&cp)
        || (0xE0100..=0xE01EF).contains(&cp)
        || (0x1F3FB..=0x1F3FF).contains(&cp)
}

fn build_word_units(
    pango_ctx: &pango::Context,
    full_layout: &pango::Layout,
    expected_text: &str,
    syllables: &[crate::ttml::LyricSyllable],
    font_desc: &pango::FontDescription,
    is_bg: bool,
) -> (
    Vec<WordUnit>,
    Vec<WaveWordSpan>,
    Vec<FloatRuntime>,
    Vec<EmphasizeCharRuntime>,
) {
    let layout_text = full_layout.text();
    let full_text = layout_text.as_str();
    let (split_text, tokens) = split_syllables_for_line(syllables);
    if split_text != full_text || tokens.is_empty() {
        // Fallback single-token safety if text diverges unexpectedly
        let _ = expected_text;
        return (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    }

    let visual_lines = extract_visual_lines(full_layout);
    let pango_lines = full_layout.lines_readonly();
    let scale = pango::SCALE as f32;

    let mut words = Vec::new();
    let mut wave_spans = Vec::new();
    let mut floats = Vec::new();
    let mut emp_chars = Vec::new();
    let mut width_before = 0.0f32;

    // 预计算每个 chunk_id 的总字素数（用于强调字符错峰 stagger）
    let mut chunk_char_counts = std::collections::HashMap::<usize, usize>::new();
    for tok in &tokens {
        if tok.is_whitespace || !tok.should_emphasize {
            continue;
        }
        let slice = &full_text[tok.byte_start..tok.byte_end];
        let count = segment_grapheme_byte_ranges(slice).len();
        *chunk_char_counts.entry(tok.chunk_id).or_insert(0) += count;
    }
    let mut chunk_char_cursor = std::collections::HashMap::<usize, usize>::new();

    for tok in &tokens {
        if tok.is_whitespace || tok.byte_end <= tok.byte_start {
            continue;
        }
        for vline in &visual_lines {
            if tok.byte_end <= vline.byte_start || tok.byte_start >= vline.byte_end {
                continue;
            }
            let c_start = tok.byte_start.max(vline.byte_start);
            let c_end = tok.byte_end.min(vline.byte_end);
            if c_end <= c_start
                || !full_text.is_char_boundary(c_start)
                || !full_text.is_char_boundary(c_end)
            {
                continue;
            }
            let Some(p_line) = pango_lines.iter().find(|pl| {
                let s = pl.start_index().max(0) as usize;
                let e = s + pl.length().max(0) as usize;
                s == vline.byte_start && e == vline.byte_end
            }) else {
                continue;
            };

            let x0 = vline.x_left + (p_line.index_to_x(c_start as i32, false) as f32) / scale;
            let x1 = vline.x_left + (p_line.index_to_x(c_end as i32, false) as f32) / scale;
            let x_left = x0.min(x1);
            let word_width = (x1 - x0).abs().max(1.0);

            let word_layout = pango::Layout::new(pango_ctx);
            word_layout.set_font_description(Some(font_desc));
            word_layout.set_width(-1);
            word_layout.set_text(&full_text[c_start..c_end]);
            let (_w_ink, w_log) = word_layout.extents();
            let word_baseline = (word_layout.iter().baseline() as f32) / scale;
            let word_height = ((w_log.height() as f32) / scale).max(1.0);
            let word_y_top = vline.baseline_y - word_baseline;

            let mut unit_emp_chars = Vec::new();
            let float_runtime_idx = if tok.should_emphasize {
                let total_chars = chunk_char_counts
                    .get(&tok.chunk_id)
                    .copied()
                    .unwrap_or(1)
                    .max(1);
                let emp_params = EmphasizeParams::compute(
                    tok.chunk_begin_ms,
                    tok.chunk_end_ms,
                    total_chars,
                    is_bg,
                    tok.is_last_word,
                );

                let sub_slice = &full_text[c_start..c_end];
                let ranges = segment_grapheme_byte_ranges(sub_slice);
                let mut local_width_before = width_before;
                let char_dur = tok.end_ms.saturating_sub(tok.begin_ms) as f64;
                let n_ranges = ranges.len().max(1);

                for (r_idx, (rs, re)) in ranges.into_iter().enumerate() {
                    let abs_s = c_start + rs;
                    let abs_e = c_start + re;
                    let cx0 =
                        vline.x_left + (p_line.index_to_x(abs_s as i32, false) as f32) / scale;
                    let cx1 =
                        vline.x_left + (p_line.index_to_x(abs_e as i32, false) as f32) / scale;
                    let cx_left = cx0.min(cx1);
                    let c_width = (cx1 - cx0).abs().max(1.0);

                    let char_layout = pango::Layout::new(pango_ctx);
                    char_layout.set_font_description(Some(font_desc));
                    char_layout.set_width(-1);
                    char_layout.set_text(&full_text[abs_s..abs_e]);
                    let (_c_ink, c_log) = char_layout.extents();
                    let char_baseline = (char_layout.iter().baseline() as f32) / scale;
                    let char_height = ((c_log.height() as f32) / scale).max(1.0);
                    let char_y_top = vline.baseline_y - char_baseline;

                    let global_char_idx = {
                        let entry = chunk_char_cursor.entry(tok.chunk_id).or_insert(0);
                        let v = *entry;
                        *entry += 1;
                        v
                    };
                    let runtime_idx = emp_chars.len();
                    emp_chars.push(EmphasizeCharRuntime::new(
                        global_char_idx,
                        total_chars,
                        emp_params,
                    ));

                    let cb = tok.begin_ms
                        + ((char_dur * (r_idx as f64)) / (n_ranges as f64)).round() as u64;
                    let ce = tok.begin_ms
                        + ((char_dur * ((r_idx + 1) as f64)) / (n_ranges as f64)).round() as u64;

                    unit_emp_chars.push(CharUnit {
                        layout: char_layout,
                        glyph_tex: None,
                        x_left: cx_left,
                        y_top: char_y_top,
                        width: c_width,
                        height: char_height,
                        baseline_local: char_baseline,
                        width_before: local_width_before,
                        begin_ms: cb,
                        end_ms: ce.max(cb),
                        emp_runtime_idx: runtime_idx,
                    });
                    local_width_before += c_width;
                }
                None
            } else {
                let idx = floats.len();
                floats.push(FloatRuntime::new(
                    tok.chunk_begin_ms,
                    tok.chunk_end_ms,
                    is_bg,
                ));
                Some(idx)
            };

            words.push(WordUnit {
                layout: word_layout,
                glyph_tex: None,
                x_left,
                y_top: word_y_top,
                width: word_width,
                height: word_height,
                baseline_local: word_baseline,
                width_before,
                begin_ms: tok.begin_ms,
                end_ms: tok.end_ms,
                float_runtime_idx,
                emp_chars: unit_emp_chars,
            });
            wave_spans.push(WaveWordSpan {
                width: word_width,
                begin_ms: tok.begin_ms,
                end_ms: tok.end_ms,
            });
            width_before += word_width;
        }
    }

    (words, wave_spans, floats, emp_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grapheme_segmentation_keeps_combining_marks_and_splits_cjk_latin() {
        let ranges = segment_grapheme_byte_ranges("e\u{0301}好A");
        assert_eq!(ranges.len(), 3);
        assert_eq!(&"e\u{0301}好A"[ranges[0].0..ranges[0].1], "e\u{0301}");
        assert_eq!(&"e\u{0301}好A"[ranges[1].0..ranges[1].1], "好");
        assert_eq!(&"e\u{0301}好A"[ranges[2].0..ranges[2].1], "A");
    }

    #[test]
    fn layout_calculator_pushes_lines_after_active_interlude() {
        let mut calc = LayoutCalculator::default();
        calc.set_heights(&[60.0, 60.0, 60.0]);
        let (min_off, max_off, focal_top, anchor_off) = calc.scroll_bounds(
            800.0,
            FocalTarget::Interlude { anchor_index: 0 },
            Some((0, 50.0)),
            false,
        );
        assert!(min_off <= 0.0);
        assert!(max_off >= 0.0);
        let (inst, inter_y) =
            calc.commit(800.0, 0.0, focal_top, anchor_off, Some((0, 50.0)), false);
        assert_eq!(inst.len(), 3);
        let iy = inter_y.expect("interlude y");
        assert!((inst[0].y + 60.0 - iy).abs() < 1e-6);
        assert!((inst[1].y - (iy + 50.0)).abs() < 1e-6);
    }

    #[test]
    fn static_padding_tracks_first_ink_and_scrolls_away_with_the_content() {
        let mut calc = LayoutCalculator::default();
        calc.set_heights(&[60.0; 12]);
        calc.first_ink_offset = 12.5;
        for padding in [140.0, 0.0, 72.0] {
            calc.set_unsynced_top_padding(padding);
            let (_, max, _, _) = calc.scroll_bounds(480.0, FocalTarget::Line(0), None, true);
            let (start, _) = calc.commit(480.0, 0.0, 0.0, 0.0, None, true);
            assert_eq!(start[0].y + 12.5, padding);
            let (end, _) = calc.commit(480.0, max, 0.0, 0.0, None, true);
            assert!(end[0].y < 0.0);
            assert_eq!(end[11].y + end[11].height, 480.0 - UNSYNCED_BOTTOM_PAD_PX);
        }
    }

    #[test]
    fn static_type_is_lighter_and_smaller_with_the_same_column_inset() {
        crate::run_gtk_test(|| {
            use gtk4::prelude::WidgetExt;
            let context = gtk4::Label::new(None).pango_context();
            let mut engine = LyricsLayoutEngine::default();
            let timed = Arc::new(crate::parse_ttml(
                r#"<tt xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions" itunes:timing="Line"><body><p begin="2s">One</p></body></tt>"#,
            ).unwrap());
            let plain = Arc::new(
                crate::parse_ttml(
                    "<tt><body><div><p>One</p></div><div><p>Two</p></div></body></tt>",
                )
                .unwrap(),
            );
            for narrow in [false, true] {
                engine.set_narrow_fullscreen_layout(narrow);
                engine.ensure_measured(&context, 600, 800, Some(&timed), true, true);
                let bold_px = engine.main_font_px;
                let inset = engine.horizontal_padding;
                assert_eq!(
                    engine.cached_lines[0]
                        .main_layout
                        .font_description()
                        .unwrap()
                        .weight(),
                    pango::Weight::Bold
                );
                engine.ensure_measured(&context, 600, 800, Some(&plain), true, true);
                assert_eq!(engine.main_font_px, bold_px * 0.75);
                assert_eq!(engine.horizontal_padding, inset);
                assert_eq!(
                    engine.cached_lines[0]
                        .main_layout
                        .font_description()
                        .unwrap()
                        .weight(),
                    pango::Weight::Medium
                );
                assert_eq!(engine.cached_lines.len(), 3);
                assert!(engine.cached_lines[1].base_height > engine.main_font_px);
                assert_eq!(engine.cached_lines[1].main_layout.text(), "");
            }
        });
    }

    #[test]
    fn narrow_fullscreen_aligns_intro_and_first_line_higher() {
        let mut engine = LyricsLayoutEngine::default();
        engine.calculator.set_heights(&[60.0; 10]);

        for (narrow, focus_y, max_scroll) in [
            (false, 280.0, 505.0),
            (true, 160.0, 385.0),
            (false, 280.0, 505.0),
        ] {
            engine.set_narrow_fullscreen_layout(narrow);
            let calc = &mut engine.calculator;
            let intro = Some((-1, 50.0));
            let (_, max, top, anchor_offset) = calc.scroll_bounds(
                800.0,
                FocalTarget::Interlude { anchor_index: -1 },
                intro,
                false,
            );
            let (lines, intro_y) = calc.commit(800.0, 0.0, top, anchor_offset, intro, false);
            assert!((max - max_scroll).abs() < 1e-6);
            assert!((intro_y.unwrap() + 25.0 - focus_y).abs() < 1e-6);
            assert!((lines[0].y - (focus_y + 25.0)).abs() < 1e-6);

            let (_, _, top, anchor_offset) =
                calc.scroll_bounds(800.0, FocalTarget::Line(0), None, false);
            let (lines, _) = calc.commit(800.0, 0.0, top, anchor_offset, None, false);
            let expected_top = if narrow { focus_y - 30.0 } else { focus_y };
            assert!((lines[0].y - expected_top).abs() < 1e-6);
        }
    }

    #[test]
    fn narrow_focus_keeps_wrapped_lines_below_the_top_fade() {
        let mut engine = LyricsLayoutEngine::default();
        engine.set_narrow_fullscreen_layout(true);
        let calc = &mut engine.calculator;
        for (height, expected_center, fade) in [
            (320.0, 64.0, 25.6),
            (646.0, 129.2, 51.68),
            (926.0, 185.2, 74.08),
            (1286.0, 257.2, 80.0),
        ] {
            for line_h in [60.0, 150.0] {
                calc.set_heights(&[60.0, line_h, 60.0]);
                let (_, _, top, anchor) =
                    calc.scroll_bounds(height, FocalTarget::Line(1), None, false);
                let (lines, _) = calc.commit(height, 0.0, top, anchor, None, false);
                assert!(lines[1].y >= fade - 1e-6);
                if line_h == 60.0 {
                    assert!((lines[1].y + anchor - expected_center).abs() < 1e-6);
                }
            }
        }
    }

    #[test]
    fn narrow_focus_preserves_previous_line_and_capped_type_on_tall_windows() {
        crate::run_gtk_test(|| {
            use gtk4::prelude::WidgetExt;
            let context = gtk4::Label::new(None).pango_context();
            let lyrics = Arc::new(crate::parse_ttml(
                "<tt><body><div><p begin='0s' end='4s'>更早一句</p><p begin='4s' end='8s'>上一句</p><p begin='8s' end='12s'>正在播放</p></div></body></tt>",
            ).unwrap());
            let mut engine = LyricsLayoutEngine::default();
            engine.set_narrow_fullscreen_layout(true);
            for (width, height) in [(500, 600), (500, 800), (740, 900), (839, 1080)] {
                let viewport = height - 154;
                engine.set_fullscreen_size(width, height);
                engine.ensure_measured(&context, width, viewport, Some(&lyrics), true, true);
                let h = f64::from(viewport);
                let fade = narrow_edge_fade_px(h);
                let calc = &mut engine.calculator;
                let (_, _, top, anchor) = calc.scroll_bounds(h, FocalTarget::Line(2), None, false);
                let (lines, _) = calc.commit(h, 0.0, top, anchor, None, false);
                let center = |i: usize| lines[i].y + lines[i].height * 0.5;
                // Tall windows can now fit more than one preceding line.
                let pitch = 2.0 * f64::from(engine.main_font_px);
                assert!((center(1) - center(0) - pitch).abs() < 0.002);
                assert!(center(1) > fade * 0.5, "{width}×{height}: {lines:?}");
                assert!((center(2) - h * 0.20).abs() < 0.001);
            }
        });
    }

    #[test]
    fn narrow_fullscreen_uses_same_inset_at_each_width() {
        let mut engine = LyricsLayoutEngine::default();
        let context = pango::Context::new();
        let inset = NARROW_FULLSCREEN_LYRICS_INSET_PX as f32;
        engine.set_narrow_fullscreen_layout(true);
        for width in [500, 768, 839] {
            assert!(engine.ensure_measured(&context, width, 600, None, true, true));
            assert!((engine.horizontal_padding - inset).abs() < f32::EPSILON);
            assert!((engine.content_width - (width as f32 - inset * 2.0)).abs() < f32::EPSILON);
        }
        engine.set_narrow_fullscreen_layout(false);
        assert!(engine.ensure_measured(&context, 839, 600, None, true, true));
        // Wide immersive mode uses AMLL's `1em` horizontal padding (`48 * 600 / 1080`).
        let expected_em = 48.0 * 600.0 / 1080.0;
        assert!((engine.horizontal_padding - expected_em).abs() < 0.001);
    }

    #[test]
    fn classic_type_follows_full_page_height_and_preserves_stacked_limits() {
        let context = pango::Context::new();
        let mut engine = LyricsLayoutEngine::default();
        for (width, height, column, px) in [
            (1600, 1000, 800, 44.444_443),
            (2560, 1000, 1328, 44.444_443),
            (1920, 1080, 976, 48.0),
            (840, 800, FULLSCREEN_SPLIT_LYRICS_WIDTH, 35.555_557),
            (839, 800, 839, 34.0),
            (500, 600, 500, 30.0),
            (500, 260, 500, 14.0),
        ] {
            let narrow = width < FULLSCREEN_SPLIT_WIDTH;
            engine.set_narrow_fullscreen_layout(narrow);
            assert!(engine.set_fullscreen_size(width, height));
            let viewport = height - if narrow { 154 } else { 136 };
            assert!(engine.ensure_measured(&context, column, viewport, None, true, true));
            assert_eq!(engine.main_font_px, px);
            assert_eq!(engine.sub_font_px, (px * 0.5).max(10.0));
            assert_eq!(engine.bg_font_px, (px * 0.7).max(10.0));
            assert!(!engine.set_fullscreen_size(width, height));
            assert!(!engine.ensure_measured(&context, column, viewport, None, true, true));
        }
    }

    #[test]
    fn classic_solo_and_duet_use_amll_border_box_widths_and_balanced_rows() {
        crate::run_gtk_test(|| {
            use gtk4::prelude::WidgetExt;
            let context = gtk4::Label::new(None).pango_context();
            let mut engine = LyricsLayoutEngine::default();
            for duet in [false, true] {
                let singer = if duet { "v2" } else { "v1" };
                let lyrics = Arc::new(crate::parse_ttml(&format!(
                    "<tt xmlns:ttm='http://www.w3.org/ns/ttml#metadata'><body><div>\
                    <p begin='0s' end='4s' ttm:agent='v1'>中文 Test</p>\
                    <p begin='4s' end='8s' ttm:agent='{singer}'>应答</p>\
                    <p begin='8s' end='12s' ttm:agent='{singer}'>中文中文中文中文中文中文中文中文中文中文</p>\
                    </div></body></tt>"
                )).unwrap());
                // Match LyricsView::set_lyrics. A new fixture can reuse the
                // previous allocation, which is also the layout cache key.
                engine.invalidate_lyrics();
                for (width, height, column, solo_w, duet_w) in [
                    (1600, 1000, 800, 693.333, 595.556),
                    (1280, 800, 624, 538.667, 462.844),
                ] {
                    engine.set_fullscreen_size(width, height);
                    engine.ensure_measured(
                        &context,
                        column,
                        height - 136,
                        Some(&lyrics),
                        true,
                        true,
                    );
                    let expected = if duet { duet_w } else { solo_w };
                    let measure = |line: &CachedLineVisuals| {
                        line.main_layout.width() as f32 / pango::SCALE as f32
                    };
                    let lines = &engine.cached_lines;
                    assert_eq!(lines[0].line_x, 0.0);
                    assert_eq!(
                        lines[0].main_layout.font_description().unwrap().weight(),
                        pango::Weight::Bold
                    );
                    assert!((lines[0].main_height - engine.main_font_px * 1.2).abs() < 0.002);
                    for line in &lines[..2] {
                        assert!((measure(line) - expected).abs() < 0.002);
                    }
                    let rows = extract_visual_lines(&lines[2].main_layout);
                    assert_eq!(rows.len(), 2);
                    assert!((rows[0].width - rows[1].width).abs() < 1.0, "{rows:?}");
                    assert_eq!(rows[0].byte_end, rows[1].byte_start);
                    assert_eq!(rows[1].byte_end, 60);
                    for line in &lines[1..] {
                        let x = line.line_x + line.main_ink_offset_x;
                        if duet {
                            assert!((x + measure(line) - engine.content_width).abs() < 0.002);
                        } else {
                            assert_eq!(x, 0.0);
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn balanced_punctuation_preserves_timed_words_and_alignment() {
        crate::run_gtk_test(|| {
            use gtk4::prelude::WidgetExt;
            let context = gtk4::Label::new(None).pango_context();
            let desc = LyricsLayoutEngine::font_desc(32.0, pango::Weight::Bold);
            let text = "春天，山川河海";
            let syllables: Vec<_> = text
                .chars()
                .enumerate()
                .map(|(i, ch)| crate::LyricSyllable {
                    text: ch.to_string(),
                    begin_ms: i as u64 * 200,
                    end_ms: (i as u64 + 1) * 200,
                    is_background: false,
                })
                .collect();
            let layout = pango::Layout::new(&context);
            layout.set_font_description(Some(&desc));
            layout.set_text(text);
            layout.set_alignment(pango::Alignment::Right);
            layout.set_wrap(pango::WrapMode::WordChar);
            layout.set_width(5 * 32 * pango::SCALE);
            crate::line_break::balance(&layout, &syllables, false);
            normalize_row_heights(&layout, 38.4);
            let rows = extract_visual_lines(&layout);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].byte_end, "春天，".len());
            assert_eq!(rows[1].byte_start, rows[0].byte_end);
            assert_eq!(layout.text(), text);
            for row in rows {
                assert!((row.x_left + row.width - 160.0).abs() < 0.01);
            }
            let (words, spans, _, _) =
                build_word_units(&context, &layout, text, &syllables, &desc, false);
            assert_eq!(spans.len(), syllables.len());
            assert!(words[3].y_top > words[2].y_top);
            for (span, syllable) in spans.iter().zip(&syllables) {
                assert_eq!(
                    (span.begin_ms, span.end_ms),
                    (syllable.begin_ms, syllable.end_ms)
                );
            }
        });
    }

    #[test]
    fn wrapped_main_lines_obey_absolute_leading_and_symmetric_group_padding() {
        crate::run_gtk_test(|| {
            use gtk4::prelude::WidgetExt;
            let context = gtk4::Label::new(None).pango_context();
            let lyrics = Arc::new(crate::parse_ttml(
                "<tt><body><div><p begin='0s' end='4s'>中文</p><p begin='4s' end='8s'>中文歌词 Chinese 歌词换行测试</p></div></body></tt>",
            ).unwrap());
            let mut engine = LyricsLayoutEngine::default();
            engine.set_fullscreen_size(1600, 900);
            engine.ensure_measured(&context, 240, 764, Some(&lyrics), true, true);
            assert_eq!(engine.cached_lines[0].base_height, 80.0);
            let wrapped = &engine.cached_lines[1];
            let lines = extract_visual_lines(&wrapped.main_layout);
            assert!(lines.len() > 1);
            for (i, line) in lines.iter().enumerate() {
                assert_eq!(line.y_top, i as f32 * 48.0);
                assert_eq!(line.height, 48.0);
            }
            assert_eq!(wrapped.main_height, lines.len() as f32 * 48.0);
            assert_eq!(wrapped.base_height, wrapped.main_height + 32.0);
        });
    }

    #[test]
    fn narrow_layout_change_keeps_previous_line_measurements_until_allocation() {
        crate::run_gtk_test(|| {
            use gtk4::prelude::WidgetExt;

            let mut engine = LyricsLayoutEngine::default();
            let context = gtk4::Label::new(None).pango_context();
            let lyrics = Arc::new(
                crate::parse_ttml(
                    "<tt><body><div><p begin='8s' end='12s'>First line</p></div></body></tt>",
                )
                .unwrap(),
            );
            assert!(engine.ensure_measured(&context, 600, 600, Some(&lyrics), true, true));
            assert_eq!(engine.anims.len(), 1);
            engine.set_narrow_fullscreen_layout(true);
            assert_eq!(engine.cached_lines.len(), engine.anims.len());
            assert!(engine.ensure_measured(&context, 800, 600, Some(&lyrics), true, true));
            assert_eq!(engine.cached_lines.len(), engine.anims.len());
        });
    }

    #[test]
    fn wide_content_width_uses_symmetric_padding_without_double_margin() {
        let context = pango::Context::new();
        let mut engine = LyricsLayoutEngine::default();
        for (col_w, page_w, page_h) in [(382, 840, 800), (624, 1280, 800), (976, 1920, 1080)] {
            engine.set_narrow_fullscreen_layout(false);
            engine.set_fullscreen_size(page_w, page_h);
            engine.ensure_measured(&context, col_w, page_h - 136, None, true, true);
            let h_pad = engine.horizontal_padding;
            let right_edge = h_pad + engine.content_width;
            let right_margin = col_w as f32 - right_edge;
            assert!(
                (h_pad - right_margin).abs() < 0.01,
                "col_w={col_w}: left_pad={h_pad} must equal right_margin={right_margin}"
            );
            let min_pill_pad = engine.main_font_px * LINE_PAD_EM;
            assert!(
                (h_pad - engine.main_font_px).abs() < 0.001,
                "col_w={col_w}: h_pad={h_pad} must match AMLL 1em={}",
                engine.main_font_px
            );
            assert!(
                h_pad >= min_pill_pad + 3.9,
                "col_w={col_w}: h_pad={h_pad} must fit hover pill pad {min_pill_pad}"
            );
        }
    }
}
