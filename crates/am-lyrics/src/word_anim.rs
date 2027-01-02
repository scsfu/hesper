//! AMLL 逐词/逐音节动效引擎：连续扫光波前、常规上浮、强调辉光/推挤与双层亮度交叉淡出。
//!
//! 1:1 对齐 `/tmp/amll-ref/packages/core/src/utils/{lyric-split-words.ts,is-cjk.ts}`、
//! `lyric-player/dom/animation/{mask/animator-web.ts,float/index.ts,emphasize/index.ts}`
//! 及 `dom/{line-brightness.ts,lyric-line.ts}`。

use crate::interlude::cubic_bezier;
use crate::ttml::LyricSyllable;

/// AMLL 默认扫光渐变带宽系数（`wordFadeWidth = 0.5`，即半个词高）。
pub const DEFAULT_WORD_FADE_WIDTH: f32 = 0.5;
/// 亮层激活交叉淡入时长（`dom/line-brightness.ts:128`）。
pub const BRIGHTNESS_ENTER_MS: f64 = 300.0;
/// 亮层退出交叉淡出时长（`lyric-player.module.css:155`）。
pub const BRIGHTNESS_EXIT_MS: f64 = 450.0;
/// 强调动效在行禁用后的最长单调回落时长（`dom/lyric-line.ts:20`）。
pub const EMPHASIZE_SETTLE_MS: f64 = 250.0;

#[inline]
fn css_ease_out(t: f64) -> f64 {
    cubic_bezier(0.0, 0.0, 0.58, 1.0, t)
}

#[inline]
fn emp_bez_in(t: f64) -> f64 {
    cubic_bezier(0.2, 0.4, 0.58, 1.0, t)
}

#[inline]
fn emp_bez_out(t: f64) -> f64 {
    cubic_bezier(0.3, 0.0, 0.58, 1.0, t)
}

#[inline]
fn emp_easing(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    if x < 0.5 {
        emp_bez_in(x * 2.0)
    } else {
        1.0 - emp_bez_out((x - 0.5) * 2.0)
    }
}

/// CJK 字符判定（等价 `/tmp/amll-ref/packages/core/src/utils/is-cjk.ts`）。
#[must_use]
pub fn is_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    (0x0800..=0x9FFC).contains(&cp)
        || (0x4E00..=0x9FFF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp)
        || (0x20000..=0x2A6DF).contains(&cp)
        || (0x2A700..=0x2B73F).contains(&cp)
        || (0x2B740..=0x2B81F).contains(&cp)
        || (0x2B820..=0x2CEAF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0x2F800..=0x2FA1F).contains(&cp)
}

#[must_use]
pub fn is_cjk_str(s: &str) -> bool {
    let mut has_char = false;
    for ch in s.chars() {
        has_char = true;
        if !is_cjk_char(ch) {
            return false;
        }
    }
    has_char
}

/// 强调判定（`base/line.ts:80-88`）：CJK 时长 `>= 1000ms`；非 CJK 时长 `>= 1000ms` 且 `1 < trim.chars().count() <= 7`。
#[must_use]
pub fn should_emphasize(word: &str, dur_ms: u64) -> bool {
    if dur_ms < 1_000 {
        return false;
    }
    if is_cjk_str(word) {
        return true;
    }
    let len = word.trim().chars().count();
    len > 1 && len <= 7
}

/// 经 AMLL `chunkAndSplitLyricWords` 拆分后的最小音节单元及其字节范围（严格保留空白步进）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitWordToken {
    pub byte_start: usize,
    pub byte_end: usize,
    pub is_whitespace: bool,
    pub begin_ms: u64,
    pub end_ms: u64,
    /// 同一无空白拉丁合并块共享 `chunk_id`（用于整词 `should_emphasize` 与 `floatWord` 对齐）。
    pub chunk_id: usize,
    pub chunk_begin_ms: u64,
    pub chunk_end_ms: u64,
    pub should_emphasize: bool,
    pub is_last_word: bool,
}

/// 按 AMLL `chunkAndSplitLyricWords` 语义将行内 `LyricSyllable` 拆分为字节切片与合并块。
///
/// 严格保留所有词间空格，确保构造出的 `full_text` 经 Pango 排版后词间间距 100% 忠实于原句。
#[must_use]
pub fn split_syllables_for_line(syllables: &[LyricSyllable]) -> (String, Vec<SplitWordToken>) {
    #[derive(Clone)]
    struct Atom {
        text: String,
        is_ws: bool,
        begin_ms: u64,
        end_ms: u64,
        mergeable: bool,
    }

    let mut atoms: Vec<Atom> = Vec::new();
    for syl in syllables {
        if syl.text.is_empty() {
            continue;
        }
        if syl.text.trim().is_empty() {
            atoms.push(Atom {
                text: syl.text.clone(),
                is_ws: true,
                begin_ms: syl.begin_ms,
                end_ms: syl.end_ms.max(syl.begin_ms),
                mergeable: false,
            });
            continue;
        }

        let total_non_ws = syl
            .text
            .chars()
            .filter(|c| !c.is_whitespace())
            .count()
            .max(1);
        let span = syl.end_ms.saturating_sub(syl.begin_ms) as f64;
        let time_per_unit = span / (total_non_ws as f64);

        let mut parts: Vec<(&str, bool)> = Vec::new();
        let mut last_idx = 0usize;
        let mut in_ws = syl.text.chars().next().is_some_and(char::is_whitespace);
        for (idx, ch) in syl.text.char_indices() {
            let ws = ch.is_whitespace();
            if ws != in_ws && idx > last_idx {
                parts.push((&syl.text[last_idx..idx], in_ws));
                last_idx = idx;
                in_ws = ws;
            }
        }
        if last_idx < syl.text.len() {
            parts.push((&syl.text[last_idx..], in_ws));
        }

        let mut offset_units = 0usize;
        for (part, ws) in parts {
            if ws {
                let st = syl.begin_ms + ((offset_units as f64) * time_per_unit).round() as u64;
                atoms.push(Atom {
                    text: part.to_string(),
                    is_ws: true,
                    begin_ms: st,
                    end_ms: st,
                    mergeable: false,
                });
                continue;
            }

            let part_chars = part.chars().count();
            if is_cjk_str(part) && part_chars > 1 {
                for ch in part.chars() {
                    let st = syl.begin_ms + ((offset_units as f64) * time_per_unit).round() as u64;
                    let en =
                        syl.begin_ms + (((offset_units + 1) as f64) * time_per_unit).round() as u64;
                    atoms.push(Atom {
                        text: ch.to_string(),
                        is_ws: false,
                        begin_ms: st,
                        end_ms: en.max(st),
                        mergeable: false,
                    });
                    offset_units += 1;
                }
            } else {
                let st = syl.begin_ms + ((offset_units as f64) * time_per_unit).round() as u64;
                let en = syl.begin_ms
                    + (((offset_units + part_chars) as f64) * time_per_unit).round() as u64;
                let cjk = is_cjk_str(part);
                atoms.push(Atom {
                    text: part.to_string(),
                    is_ws: false,
                    begin_ms: st,
                    end_ms: en.max(st),
                    mergeable: !cjk,
                });
                offset_units += part_chars;
            }
        }
    }

    // 合并相邻无空白拉丁词块（对应 chunkAndSplitLyricWords）
    let mut full_text = String::new();
    let mut tokens: Vec<SplitWordToken> = Vec::with_capacity(atoms.len());
    let mut chunk_id = 0usize;
    let mut i = 0usize;
    while i < atoms.len() {
        if !atoms[i].mergeable {
            let start = full_text.len();
            full_text.push_str(&atoms[i].text);
            let end = full_text.len();
            let emp = !atoms[i].is_ws
                && should_emphasize(
                    &atoms[i].text,
                    atoms[i].end_ms.saturating_sub(atoms[i].begin_ms),
                );
            tokens.push(SplitWordToken {
                byte_start: start,
                byte_end: end,
                is_whitespace: atoms[i].is_ws,
                begin_ms: atoms[i].begin_ms,
                end_ms: atoms[i].end_ms,
                chunk_id,
                chunk_begin_ms: atoms[i].begin_ms,
                chunk_end_ms: atoms[i].end_ms,
                should_emphasize: emp,
                is_last_word: false,
            });
            chunk_id += 1;
            i += 1;
            continue;
        }

        let mut j = i;
        let mut merged_word = String::new();
        let mut min_start = u64::MAX;
        let mut max_end = 0u64;
        while j < atoms.len() && atoms[j].mergeable {
            merged_word.push_str(&atoms[j].text);
            min_start = min_start.min(atoms[j].begin_ms);
            max_end = max_end.max(atoms[j].end_ms);
            j += 1;
        }

        let emp = if is_cjk_str(&merged_word) {
            atoms[i..j]
                .iter()
                .any(|a| should_emphasize(&a.text, a.end_ms.saturating_sub(a.begin_ms)))
        } else {
            should_emphasize(&merged_word, max_end.saturating_sub(min_start))
        };

        for a in &atoms[i..j] {
            let start = full_text.len();
            full_text.push_str(&a.text);
            let end = full_text.len();
            tokens.push(SplitWordToken {
                byte_start: start,
                byte_end: end,
                is_whitespace: false,
                begin_ms: a.begin_ms,
                end_ms: a.end_ms,
                chunk_id,
                chunk_begin_ms: min_start,
                chunk_end_ms: max_end,
                should_emphasize: emp,
                is_last_word: false,
            });
        }
        chunk_id += 1;
        i = j;
    }

    if let Some(last_chunk) = tokens
        .iter()
        .rfind(|t| !t.is_whitespace)
        .map(|t| t.chunk_id)
    {
        for t in &mut tokens {
            if !t.is_whitespace && t.chunk_id == last_chunk {
                t.is_last_word = true;
            }
        }
    }

    (full_text, tokens)
}

/// 单帧连续扫光波前计算所需的轻量单词时间-宽度段。
#[derive(Debug, Clone, Copy)]
pub struct WaveWordSpan {
    pub width: f32,
    pub begin_ms: u64,
    pub end_ms: u64,
}

/// AMLL `WebMaskAnimator` 连续扫光波前位置计算（`dom/animation/mask/animator-web.ts:123-279`）。
///
/// 返回当前行时间 `now_ms` 下波前已推进的总像素距离（坐标起点 `0.0` 为首词左缘再往左 `fade_width` 处，
/// 即未开始时 `wave_pos == 0.0`，全部扫完时 `wave_pos == sum(widths) + 2.0 * fade_width`）。
#[must_use]
pub fn compute_line_wave_pos(spans: &[WaveWordSpan], fade_width: f32, now_ms: f64) -> f32 {
    if spans.is_empty() {
        return 0.0;
    }
    let last_idx = spans.len() - 1;
    let mut wave_pos = 0.0f32;

    for (idx, span) in spans.iter().enumerate() {
        let mut move_px = span.width.max(0.0);
        if idx == 0 {
            move_px += fade_width * 1.5;
        }
        if idx == last_idx {
            move_px += fade_width * 0.5;
        }

        let start = span.begin_ms as f64;
        let end = span.end_ms.max(span.begin_ms) as f64;
        if now_ms <= start {
            break;
        }
        if now_ms >= end || end <= start {
            wave_pos += move_px;
        } else {
            let frac = ((now_ms - start) / (end - start)).clamp(0.0, 1.0) as f32;
            wave_pos += move_px * frac;
            break;
        }
    }
    wave_pos
}

/// AMLL 强调词预计算参数（`dom/animation/emphasize/index.ts:105-145`）。
#[derive(Debug, Clone, Copy)]
pub struct EmphasizeParams {
    pub amount: f64,
    pub blur: f64,
    pub du_ms: f64,
    pub start_ms: f64,
    pub anchor_char_count: f64,
    pub is_bg: bool,
}

impl EmphasizeParams {
    #[must_use]
    pub fn compute(
        start_ms: u64,
        end_ms: u64,
        char_count: usize,
        is_bg: bool,
        is_last_word: bool,
    ) -> Self {
        let mut du = (end_ms.saturating_sub(start_ms) as f64).max(1_000.0);
        let mut amount = du / 2_000.0;
        amount = if amount > 1.0 {
            amount.sqrt()
        } else {
            amount.powi(3)
        };
        let blur_norm = du / 3_000.0;
        let mut blur = 0.5
            * if blur_norm > 1.0 {
                blur_norm.sqrt()
            } else {
                blur_norm.powi(3)
            };

        amount *= 0.6;

        if is_last_word {
            amount *= 1.6;
            blur *= 1.5;
            du *= 1.2;
        }

        Self {
            amount: amount.min(1.2),
            blur: blur.min(0.80),
            du_ms: du,
            start_ms: start_ms as f64,
            anchor_char_count: (char_count.max(1)) as f64,
            is_bg,
        }
    }
}

/// 单个字符或常规词的逐帧视觉变换（所有偏移单位为 `em`，渲染时乘以 `font_px` 并保持 `f32` 亚像素精度）。
#[derive(Debug, Clone, Copy, Default)]
pub struct WordCharTransform {
    pub offset_x_em: f32,
    pub offset_y_em: f32,
    pub scale: f32,
    pub glow_alpha: f32,
    pub glow_radius_em: f32,
}

impl WordCharTransform {
    pub const IDENTITY: Self = Self {
        offset_x_em: 0.0,
        offset_y_em: 0.0,
        scale: 1.0,
        glow_alpha: 0.0,
        glow_radius_em: 0.0,
    };
}

/// 常规词上浮运行时状态（`dom/animation/float/index.ts` + `dom/lyric-line.ts:169-173`）。
#[derive(Debug, Clone, Copy)]
pub struct FloatRuntime {
    pub start_ms: f64,
    pub duration_ms: f64,
    pub up_em: f64,
    /// 当前局部时间 `[0.0, duration_ms]`（激活时跟踪 `now_ms - start_ms`，禁用后以 `-1x` 回落至 `0`）。
    pub local_ms: f64,
}

impl FloatRuntime {
    #[must_use]
    pub fn new(start_ms: u64, end_ms: u64, is_bg: bool) -> Self {
        Self {
            start_ms: start_ms as f64,
            duration_ms: (end_ms.saturating_sub(start_ms) as f64).max(1_000.0),
            up_em: if is_bg { 0.10 } else { 0.05 },
            local_ms: 0.0,
        }
    }

    pub fn sync_active(&mut self, now_ms: f64) {
        self.local_ms = (now_ms - self.start_ms).clamp(0.0, self.duration_ms);
    }

    pub fn step_disabled(&mut self, dt_ms: f64) -> bool {
        if self.local_ms <= 0.0 {
            return false;
        }
        self.local_ms = (self.local_ms - dt_ms).max(0.0);
        self.local_ms > 0.0
    }

    #[must_use]
    pub fn offset_y_em(&self) -> f32 {
        if self.local_ms <= 0.0 || self.duration_ms <= 0.0 {
            return 0.0;
        }
        let p = (self.local_ms / self.duration_ms).clamp(0.0, 1.0);
        (-css_ease_out(p) * self.up_em) as f32
    }
}

/// 强调字符（`glow` + `float`）运行时状态（`dom/animation/emphasize/index.ts` + `dom/lyric-line.ts:155-184`）。
#[derive(Debug, Clone, Copy)]
pub struct EmphasizeCharRuntime {
    pub char_index: usize,
    pub total_chars: usize,
    pub params: EmphasizeParams,
    pub start_ms: f64,
    /// `glow` 局部时间 `[0.0, params.du_ms]`；禁用时单调收尾（`<= 250ms`）。
    pub glow_local_ms: f64,
    pub glow_settle_rate: f64,
    /// `float` 局部时间 `[0.0, params.du_ms * 1.4]`；禁用时 `-1x` 回落至 `0`。
    pub float_local_ms: f64,
}

impl EmphasizeCharRuntime {
    #[must_use]
    pub fn new(char_index: usize, total_chars: usize, params: EmphasizeParams) -> Self {
        let stagger = (params.du_ms / 2.5 / params.anchor_char_count) * (char_index as f64);
        Self {
            char_index,
            total_chars,
            params,
            start_ms: params.start_ms + stagger,
            glow_local_ms: 0.0,
            glow_settle_rate: 0.0,
            float_local_ms: 0.0,
        }
    }

    pub fn sync_active(&mut self, now_ms: f64) {
        let float_dur = self.params.du_ms * 1.4;
        self.glow_local_ms = (now_ms - self.start_ms).clamp(0.0, self.params.du_ms);
        self.float_local_ms = (now_ms - self.start_ms).clamp(0.0, float_dur);
        self.glow_settle_rate = 0.0;
    }

    pub fn begin_disable(&mut self) {
        if self.glow_local_ms <= 0.0 || self.glow_local_ms >= self.params.du_ms {
            self.glow_local_ms = 0.0;
            self.glow_settle_rate = 0.0;
        } else {
            let mid = self.params.du_ms * 0.5;
            let forward = self.glow_local_ms > mid;
            let remaining = if forward {
                self.params.du_ms - self.glow_local_ms
            } else {
                self.glow_local_ms
            };
            let mag = (remaining / EMPHASIZE_SETTLE_MS).max(1.0);
            self.glow_settle_rate = if forward { mag } else { -mag };
        }
    }

    pub fn step_disabled(&mut self, dt_ms: f64) -> bool {
        let mut active = false;
        if self.float_local_ms > 0.0 {
            self.float_local_ms = (self.float_local_ms - dt_ms).max(0.0);
            if self.float_local_ms > 0.0 {
                active = true;
            }
        }
        if self.glow_settle_rate != 0.0 {
            self.glow_local_ms += self.glow_settle_rate * dt_ms;
            if self.glow_local_ms <= 0.0 || self.glow_local_ms >= self.params.du_ms {
                self.glow_local_ms = 0.0;
                self.glow_settle_rate = 0.0;
            } else {
                active = true;
            }
        }
        active
    }

    #[must_use]
    pub fn transform(&self) -> WordCharTransform {
        let du = self.params.du_ms.max(1.0);
        let float_dur = du * 1.4;
        let gx = (self.glow_local_ms / du).clamp(0.0, 1.0);
        let fx = (self.float_local_ms / float_dur).clamp(0.0, 1.0);

        let trans_x = if gx > 0.0 && gx < 1.0 {
            emp_easing(gx)
        } else {
            0.0
        };
        let amount = self.params.amount;
        let blur = self.params.blur;
        let glow_level = trans_x * blur;

        let scale = (1.0 + trans_x * 0.1 * amount) as f32;
        let half_n = (self.total_chars as f64) * 0.5;
        let offset_x_em = (-trans_x * 0.03 * amount * (half_n - (self.char_index as f64))) as f32;
        let glow_offset_y_em = -trans_x * 0.025 * amount;

        let float_offset_y_em = if fx > 0.0 {
            let mut y = (fx * std::f64::consts::PI).sin();
            let mut up = 0.05;
            if self.params.is_bg {
                y *= 2.0;
                up *= 2.0;
            }
            -(y * 0.05 + fx * up)
        } else {
            0.0
        };

        WordCharTransform {
            offset_x_em,
            offset_y_em: (glow_offset_y_em + float_offset_y_em) as f32,
            scale,
            glow_alpha: glow_level.clamp(0.0, 0.80) as f32,
            glow_radius_em: (blur * 0.30).min(0.30) as f32,
        }
    }
}

/// 单行亮度层交叉淡入/淡出与内部词动效协调器（`dom/line-brightness.ts` + `dom/lyric-line.ts`）。
#[derive(Debug, Clone)]
pub struct LinePlaybackAnim {
    pub is_active: bool,
    pub bright_mix: f64,
    pub frozen_wave_ms: f64,
    pub floats: Vec<FloatRuntime>,
    pub emp_chars: Vec<EmphasizeCharRuntime>,
    pub settling_words: bool,
    bright_anim_from: f64,
    bright_anim_to: f64,
    bright_anim_elapsed_ms: f64,
    bright_anim_duration_ms: f64,
}

impl Default for LinePlaybackAnim {
    fn default() -> Self {
        Self {
            is_active: false,
            bright_mix: 0.0,
            frozen_wave_ms: 0.0,
            floats: Vec::new(),
            emp_chars: Vec::new(),
            settling_words: false,
            bright_anim_from: 0.0,
            bright_anim_to: 0.0,
            bright_anim_elapsed_ms: 0.0,
            bright_anim_duration_ms: 0.0,
        }
    }
}

impl LinePlaybackAnim {
    pub fn set_active(&mut self, active: bool, now_ms: f64, immediate: bool) {
        if self.is_active == active && !immediate {
            return;
        }
        self.is_active = active;
        if active {
            self.settling_words = false;
            self.frozen_wave_ms = now_ms;
            self.sync_words_active(now_ms);
        } else {
            self.frozen_wave_ms = now_ms;
            self.begin_disable_words();
        }

        if immediate {
            self.bright_mix = if active { 1.0 } else { 0.0 };
            self.bright_anim_duration_ms = 0.0;
            if !active {
                for f in &mut self.floats {
                    f.local_ms = 0.0;
                }
                for e in &mut self.emp_chars {
                    e.glow_local_ms = 0.0;
                    e.glow_settle_rate = 0.0;
                    e.float_local_ms = 0.0;
                }
                self.settling_words = false;
            }
            return;
        }

        let target = if active { 1.0 } else { 0.0 };
        if (self.bright_mix - target).abs() < 1e-4 {
            self.bright_mix = target;
            self.bright_anim_duration_ms = 0.0;
        } else {
            self.bright_anim_from = self.bright_mix;
            self.bright_anim_to = target;
            self.bright_anim_elapsed_ms = 0.0;
            self.bright_anim_duration_ms = if active {
                BRIGHTNESS_ENTER_MS
            } else {
                BRIGHTNESS_EXIT_MS
            };
        }
    }

    pub fn sync_words_active(&mut self, now_ms: f64) {
        if !self.is_active {
            return;
        }
        self.frozen_wave_ms = now_ms;
        for f in &mut self.floats {
            f.sync_active(now_ms);
        }
        for e in &mut self.emp_chars {
            e.sync_active(now_ms);
        }
    }

    fn begin_disable_words(&mut self) {
        let mut any = false;
        for f in &mut self.floats {
            if f.local_ms > 0.0 {
                any = true;
            }
        }
        for e in &mut self.emp_chars {
            e.begin_disable();
            if e.float_local_ms > 0.0 || e.glow_settle_rate != 0.0 {
                any = true;
            }
        }
        self.settling_words = any;
    }

    pub fn step(&mut self, dt_secs: f64) -> bool {
        let dt_ms = dt_secs * 1_000.0;
        let mut animating = false;

        if self.bright_anim_duration_ms > 0.0 {
            self.bright_anim_elapsed_ms += dt_ms;
            let p = (self.bright_anim_elapsed_ms / self.bright_anim_duration_ms).clamp(0.0, 1.0);
            let e = css_ease_out(p);
            self.bright_mix =
                self.bright_anim_from + (self.bright_anim_to - self.bright_anim_from) * e;
            if p >= 1.0 {
                self.bright_mix = self.bright_anim_to;
                self.bright_anim_duration_ms = 0.0;
            } else {
                animating = true;
            }
        }

        if !self.is_active && self.settling_words {
            let mut still = false;
            for f in &mut self.floats {
                if f.step_disabled(dt_ms) {
                    still = true;
                }
            }
            for e in &mut self.emp_chars {
                if e.step_disabled(dt_ms) {
                    still = true;
                }
            }
            self.settling_words = still;
            if still {
                animating = true;
            }
        }

        animating
    }

    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.bright_anim_duration_ms > 0.0 || (!self.is_active && self.settling_words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_syllables_preserves_inter_word_spaces_and_groups_chunks() {
        let syls = vec![
            LyricSyllable {
                text: "Life".into(),
                begin_ms: 100,
                end_ms: 400,
                is_background: false,
            },
            LyricSyllable {
                text: " ".into(),
                begin_ms: 400,
                end_ms: 400,
                is_background: false,
            },
            LyricSyllable {
                text: "su".into(),
                begin_ms: 400,
                end_ms: 900,
                is_background: false,
            },
            LyricSyllable {
                text: "gar ".into(),
                begin_ms: 900,
                end_ms: 1_500,
                is_background: false,
            },
            LyricSyllable {
                text: "甜".into(),
                begin_ms: 1_500,
                end_ms: 2_600,
                is_background: false,
            },
        ];
        let (full, tokens) = split_syllables_for_line(&syls);
        assert_eq!(full, "Life sugar 甜");
        assert_eq!(tokens.len(), 6);
        assert_eq!(&full[tokens[0].byte_start..tokens[0].byte_end], "Life");
        assert_eq!(&full[tokens[1].byte_start..tokens[1].byte_end], " ");
        assert!(tokens[1].is_whitespace);
        assert_eq!(&full[tokens[2].byte_start..tokens[2].byte_end], "su");
        assert_eq!(&full[tokens[3].byte_start..tokens[3].byte_end], "gar");
        // "su" + "gar" share chunk_id and total dur 1100ms >= 1000ms -> emphasized!
        assert_eq!(tokens[2].chunk_id, tokens[3].chunk_id);
        assert!(tokens[2].should_emphasize);
        assert!(tokens[3].should_emphasize);
        assert_eq!(&full[tokens[4].byte_start..tokens[4].byte_end], " ");
        assert_eq!(&full[tokens[5].byte_start..tokens[5].byte_end], "甜");
        assert!(tokens[5].should_emphasize);
        assert!(tokens[5].is_last_word);
    }

    #[test]
    fn continuous_wave_front_is_monotonic_and_seamless() {
        let spans = [
            WaveWordSpan {
                width: 40.0,
                begin_ms: 1000,
                end_ms: 1500,
            },
            WaveWordSpan {
                width: 60.0,
                begin_ms: 1500,
                end_ms: 2100,
            },
        ];
        let fade = 20.0;
        let w0 = compute_line_wave_pos(&spans, fade, 1000.0);
        let w_mid = compute_line_wave_pos(&spans, fade, 1500.0);
        let w_end = compute_line_wave_pos(&spans, fade, 2100.0);

        assert_eq!(w0, 0.0);
        // After word 0 finishes: width(40) + 1.5 * fade(20) = 70
        assert!((w_mid - 70.0).abs() < 1e-4);
        // After word 1 finishes: 70 + width(60) + 0.5 * fade(20) = 140 = sum(widths) + 2*fade
        assert!((w_end - 140.0).abs() < 1e-4);
    }

    #[test]
    fn emphasize_settles_monotonically_within_250ms_on_disable() {
        let params = EmphasizeParams::compute(0, 2_000, 2, false, true);
        let mut ch = EmphasizeCharRuntime::new(0, 2, params);
        // Stop at 25% of duration (before peak at 50%) -> should reverse monotonically to 0
        ch.sync_active(500.0);
        let t_before = ch.transform();
        assert!(t_before.glow_alpha > 0.05);
        assert!(t_before.scale > 1.0);

        ch.begin_disable();
        let mut prev_glow = t_before.glow_alpha;
        for _ in 0..25 {
            ch.step_disabled(10.0);
            let cur = ch.transform().glow_alpha;
            assert!(cur <= prev_glow + 1e-5);
            prev_glow = cur;
        }
        assert_eq!(ch.transform().glow_alpha, 0.0);
    }

    #[test]
    fn line_brightness_crossfades_300ms_in_and_450ms_out() {
        let mut anim = LinePlaybackAnim::default();
        anim.set_active(true, 1_000.0, false);
        for _ in 0..30 {
            anim.step(0.01);
        }
        assert!((anim.bright_mix - 1.0).abs() < 1e-4);

        anim.set_active(false, 2_000.0, false);
        assert_eq!(anim.frozen_wave_ms, 2_000.0);
        anim.step(0.225);
        assert!(anim.bright_mix > 0.05 && anim.bright_mix < 0.95);
        anim.step(0.25);
        assert_eq!(anim.bright_mix, 0.0);
    }

    #[test]
    fn emphasize_glow_matches_amll_duration_curve_and_last_word_cap() {
        for (ms, last, expected) in [
            (500, false, 1.0 / 54.0),
            (1000, false, 1.0 / 54.0),
            (1500, false, 0.0625),
            (3000, false, 0.5),
            (3000, true, 0.75),
            (4320, false, 0.60),
            (4320, true, 0.80),
            (12000, false, 0.80),
        ] {
            let p = EmphasizeParams::compute(0, ms, 2, false, last);
            assert!((p.blur - expected).abs() < 1e-9);
            let mut ch = EmphasizeCharRuntime::new(0, 2, p);
            for progress in [0.25, 0.5, 0.75] {
                ch.sync_active(p.du_ms * progress);
                let t = ch.transform();
                assert!((t.glow_alpha - (expected * emp_easing(progress)) as f32).abs() < 1e-6);
                assert!((t.glow_radius_em - (expected * 0.3) as f32).abs() < 1e-6);
            }
        }

        let p = EmphasizeParams::compute(0, 1_500, 1, false, false);
        let mut ch = EmphasizeCharRuntime::new(0, 1, p);
        ch.sync_active(0.0);
        assert_eq!(ch.transform().glow_alpha, 0.0);
        ch.sync_active(p.du_ms);
        assert_eq!(ch.transform().glow_alpha, 0.0);
    }
}
