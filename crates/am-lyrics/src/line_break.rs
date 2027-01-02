//! Balance Pango rows without changing UTF-8 offsets used by timed sweeps.

use crate::ttml::LyricSyllable;
use crate::word_anim::{is_cjk_char, split_syllables_for_line};
use gtk4::pango;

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
    let text = layout.text();
    if text.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return;
    }
    let rows = layout.lines_readonly();
    let breaks = if non_dynamic || syllables.is_empty() {
        // Let Pango choose legal boundaries at the average row width. Keep
        // its original wrapping when that narrower measure adds a row.
        let total: i64 = rows
            .iter()
            .map(|row| i64::from(row.extents().1.width()))
            .sum();
        let target = ((total / rows.len() as i64) as i32).saturating_add(pango::SCALE);
        if target >= layout.width() {
            return;
        }
        let balanced = layout.copy();
        balanced.set_wrap(pango::WrapMode::Word);
        balanced.set_width(target);
        if balanced.line_count() != rows.len() as i32 || balanced.size().0 > target {
            return;
        }
        balanced
            .lines_readonly()
            .iter()
            .skip(1)
            .map(|row| row.start_index() as usize)
            .collect()
    } else {
        let (joined, tokens) = split_syllables_for_line(syllables);
        if joined != text.as_str() {
            return;
        }
        // Accumulate the existing shaped clusters in logical byte order.
        // Visual order can reverse within a bidi row. Never split a cluster.
        let mut advances = vec![0.0; text.len() + 1];
        let mut iter = layout.iter();
        loop {
            let index = iter.index() as usize;
            advances[index] += f64::from(iter.cluster_extents().1.width());
            if !iter.next_cluster() {
                break;
            }
        }
        let width = f64::from(layout.width());
        let mut start = 0;
        let mut units = Vec::with_capacity(tokens.len());
        for token in tokens {
            let end = token.byte_end;
            if end != text.len() && advances[end] == 0.0 {
                continue;
            }
            units.push(Unit {
                end,
                width: advances[start..end].iter().sum(),
                penalty: penalty(
                    &text[start..end],
                    text[end..].starts_with(is_cjk_char),
                    width,
                ),
            });
            start = end;
        }
        balanced_breaks(&units, width)
    };
    if breaks.is_empty()
        || breaks
            .iter()
            .copied()
            .eq(rows.iter().skip(1).map(|row| row.start_index() as usize))
    {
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
    fn native_wrap_preserves_clusters_and_explicit_breaks() {
        crate::run_gtk_test(|| {
            use gtk4::prelude::WidgetExt;
            let view = gtk4::Label::new(None);
            for text in [
                "🎵 cafe\u{301}，中文测试 hello world",
                "one\ntwo three four",
            ] {
                let layout = view.create_pango_layout(Some(text));
                layout.set_width(75 * pango::SCALE);
                layout.set_wrap(pango::WrapMode::WordChar);
                let count = layout.line_count();
                assert!(count > 1);
                balance(&layout, &[], true);
                assert_eq!(layout.text(), text);
                assert_eq!(layout.line_count(), count);
                for row in layout.lines_readonly() {
                    assert!(!text[row.start_index() as usize..].starts_with('\u{301}'));
                }
            }
        });
    }
}
