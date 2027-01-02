//! AMLL Core 0.7.2 lyric-line-break.ts. Positions outside ICU are UTF-8 bytes.

use crate::ttml::LyricSyllable;
use crate::word_anim::{is_cjk_char, split_syllables_for_line};
use gtk4::pango;

mod icu {
    use std::ffi::{c_char, c_void};

    #[link(name = "icuuc")]
    unsafe extern "C" {
        #[link_name = concat!("ubrk_open_", env!("ICU_MAJOR"))]
        fn open(
            kind: i32,
            locale: *const c_char,
            text: *const u16,
            len: i32,
            status: *mut i32,
        ) -> *mut c_void;
        #[link_name = concat!("ubrk_next_", env!("ICU_MAJOR"))]
        fn next(iter: *mut c_void) -> i32;
        #[link_name = concat!("ubrk_getRuleStatus_", env!("ICU_MAJOR"))]
        fn rule_status(iter: *mut c_void) -> i32;
        #[link_name = concat!("ubrk_close_", env!("ICU_MAJOR"))]
        fn close(iter: *mut c_void);
    }

    struct Words(*mut c_void);

    impl Drop for Words {
        fn drop(&mut self) {
            // SAFETY: this guard exclusively owns a successful ubrk_open result.
            unsafe { close(self.0) }
        }
    }

    // Dictionary word boundaries as in Intl.Segmenter, including CJK.
    pub(super) fn segments(text: &str) -> Vec<(usize, bool)> {
        const UBRK_WORD: i32 = 1;
        const UBRK_WORD_NONE_LIMIT: i32 = 100;
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut error = 0;
        // SAFETY: length is in UTF-16 units. The immutable buffer outlives
        // the iterator, which is closed on this thread.
        let ptr = unsafe {
            open(
                UBRK_WORD,
                std::ptr::null(),
                units.as_ptr(),
                units.len() as i32,
                &mut error,
            )
        };
        if ptr.is_null() || error > 0 {
            tracing::warn!(error, "ICU word segmentation failed, using Pango wrapping");
            return Vec::new();
        }
        let words = Words(ptr);
        let mut result = Vec::new();
        let mut offset = 0;
        let mut chars = text.char_indices().peekable();
        // SAFETY: both calls use the live, uniquely owned iterator above.
        while let end @ 0.. = unsafe { next(words.0) } {
            while offset < end {
                offset += chars.next().unwrap().1.len_utf16() as i32;
            }
            let byte = chars.peek().map_or(text.len(), |&(i, _)| i);
            let word_like = unsafe { rule_status(words.0) } >= UBRK_WORD_NONE_LIMIT;
            result.push((byte, word_like));
        }
        result
    }
}

struct Unit {
    end: usize,
    width: f64,
    penalty: f64,
}

fn penalty(text: &str, before_cjk_word: bool, width: f64) -> f64 {
    const PUNCTUATION: &str = ",;:!?，。；：！？、）】》」』’”)[]}>~…";
    if text.ends_with(|c: char| PUNCTUATION.contains(c)) {
        -(0.6 * width).powi(2)
    } else if text.trim().is_empty() {
        -(0.4 * width).powi(2)
    } else if before_cjk_word {
        (0.15 * width).powi(2)
    } else {
        (0.5 * width).powi(2)
    }
}

// Minimize the entire suffix cost, including the final row's slack.
// Score a boundary only when another row follows it.
fn balanced_breaks(units: &[Unit], width: f64) -> Vec<usize> {
    let n = units.len();
    let mut cost = vec![f64::INFINITY; n + 1];
    let mut next = vec![n; n];
    cost[n] = 0.0;
    for start in (0..n).rev() {
        let mut used = 0.0;
        for end in start..n {
            used += units[end].width;
            if used > width && end > start {
                break;
            }
            let slack = (width - used).powi(2);
            let mut total = if used > width { 1000.0 * slack } else { slack };
            if end + 1 < n {
                total += units[end].penalty + cost[end + 1];
            }
            if total < cost[start] {
                cost[start] = total;
                next[start] = end + 1;
            }
        }
    }
    let mut breaks = Vec::new();
    let mut start = 0;
    while start < n && next[start] < n {
        start = next[start];
        breaks.push(units[start - 1].end);
    }
    breaks
}

pub(super) fn balance(layout: &pango::Layout, syllables: &[LyricSyllable], non_dynamic: bool) {
    if !layout.is_wrapped() || layout.width() <= 0 {
        return;
    }
    let measure = layout.copy();
    measure.set_width(-1);
    if measure.line_count() != 1 || measure.size().0 <= layout.width() {
        return;
    }
    let text = layout.text();
    let segments = icu::segments(&text);
    if segments.is_empty() {
        return;
    }
    let mut cjk_starts = Vec::new();
    let mut start = 0;
    for &(end, word_like) in &segments {
        if word_like && text[start..end].chars().any(is_cjk_char) {
            cjk_starts.push(start);
        }
        start = end;
    }

    // Timed DOM children correspond to the sweep's syllable tokens.
    // Line-timed lyrics use dictionary segments directly.
    let ends: Vec<usize> = if non_dynamic || syllables.is_empty() {
        segments.iter().map(|&(end, _)| end).collect()
    } else {
        let (joined, tokens) = split_syllables_for_line(syllables);
        if joined != text.as_str() {
            return;
        }
        tokens.iter().map(|token| token.byte_end).collect()
    };

    let width = f64::from(layout.width());
    let line = measure.line_readonly(0).unwrap();
    let mut units = Vec::with_capacity(ends.len());
    let mut start = 0;
    for end in ends {
        // Sum visual ranges so a bidi boundary cannot invert a word's width.
        let advance = line
            .x_ranges(start as i32, end as i32)
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| f64::from(pair[1].abs_diff(pair[0])))
            .sum();
        units.push(Unit {
            end,
            width: advance,
            penalty: penalty(
                &text[start..end],
                cjk_starts.binary_search(&end).is_ok(),
                width,
            ),
        });
        start = end;
    }
    let breaks = balanced_breaks(&units, width);
    if breaks.is_empty() {
        return;
    }

    // Mark each planned row as one Pango word. WordChar can still split
    // oversized tokens. Keeping the original bytes preserves TTML indices,
    // and the full width keeps right-aligned duet responses anchored.
    let attrs = layout
        .attributes()
        .and_then(|list| list.copy())
        .unwrap_or_default();
    let mut start = 0;
    for end in breaks.into_iter().chain([text.len()]) {
        let mut word = pango::AttrInt::new_word();
        word.set_start_index(start);
        word.set_end_index(end as u32);
        attrs.insert(word);
        start = end as u32;
    }
    layout.set_attributes(Some(&attrs));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewards_and_penalties_choose_global_breaks_in_utf8_bytes() {
        let split = |parts: &[(&str, f64)]| {
            let mut end = 0;
            let units: Vec<_> = parts
                .iter()
                .map(|&(part, width)| {
                    end += part.len();
                    Unit {
                        end,
                        width,
                        penalty: penalty(part, false, 100.0),
                    }
                })
                .collect();
            balanced_breaks(&units, 100.0)
        };
        assert_eq!(penalty("，", true, 100.0), -3600.0);
        assert_eq!(penalty(" ", true, 100.0), -1600.0);
        assert_eq!(penalty("中", true, 100.0), 225.0);
        assert_eq!(penalty("word", false, 100.0), 2500.0);
        assert_eq!(split(&[("啊，", 55.), (" ", 10.), ("b", 90.)]), [6]);
        assert_eq!(
            split(&[("a", 60.), (" ", 10.), ("b", 30.), ("c", 50.)]),
            [2]
        );
        assert_eq!(
            split(&[("a", 60.), ("b", 30.), ("c", 30.), ("d", 60.)]),
            [2]
        );
        assert_eq!(split(&[("a", 40.), ("long", 130.), ("b", 40.)]), [1, 5]);
    }

    #[test]
    fn dictionary_offsets_preserve_emoji_and_combining_marks() {
        let text = "🎵 cafe\u{301}，中文";
        let mut start = 0;
        let parts: Vec<_> = icu::segments(text)
            .into_iter()
            .map(|(end, _)| {
                let part = &text[start..end];
                start = end;
                part
            })
            .collect();
        assert_eq!(&parts[..4], ["🎵", " ", "cafe\u{301}", "，"]);
        assert_eq!(start, text.len());
    }
}
