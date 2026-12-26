//! Apple Music TTML 歌词全特性解析器（Word/Line/Unsynced、`ttm:agent`、`x-bg`、`iTunesMetadata` 翻译/音译）。

use std::collections::HashMap;

use roxmltree::Node;
use thiserror::Error;

/// TTML 计时粒度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LyricsTimingMode {
    /// 逐字卡拉OK同步 (`itunes:timing="Word"`)。
    Word,
    /// 逐行同步 (`itunes:timing="Line"`)。
    Line,
    /// 无时间戳纯文本歌词。
    #[default]
    Unsynced,
}

/// 声部角色（区分主唱与对唱/合唱对齐方向）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AgentRole {
    #[default]
    Primary,
    Secondary,
    Other(String),
}

/// 逐字时间切片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricSyllable {
    pub text: String,
    pub begin_ms: u64,
    pub end_ms: u64,
    pub is_background: bool,
}

/// 单行歌词（含主唱词、背景人声及翻译/音译侧车）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LyricLine {
    pub key: Option<String>,
    pub begin_ms: u64,
    pub end_ms: u64,
    pub agent_id: Option<String>,
    pub agent_role: AgentRole,
    pub song_part: Option<String>,
    pub text: String,
    pub syllables: Vec<LyricSyllable>,
    pub background_text: Option<String>,
    pub background_syllables: Vec<LyricSyllable>,
    pub translations: Vec<(String, String)>,
    pub transliterations: Vec<(String, String)>,
}

impl LyricLine {
    fn is_blank(&self) -> bool {
        self.text.is_empty() && self.background_text.is_none()
    }
}

/// 解析后的结构化歌词。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedLyrics {
    pub timing_mode: LyricsTimingMode,
    pub language: Option<String>,
    pub lines: Vec<LyricLine>,
}

impl ParsedLyrics {
    /// 是否不包含任何歌词行。
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// 歌词覆盖的最大结束毫秒数。
    pub fn duration_ms(&self) -> u64 {
        self.lines.iter().map(|l| l.end_ms).max().unwrap_or(0)
    }
}

/// TTML 解析错误。
#[derive(Debug, Error)]
pub enum TtmlError {
    #[error("XML 解析失败: {0}")]
    Xml(#[from] roxmltree::Error),
    #[error("无效的 TTML 文档：缺少根元素 <tt>")]
    MissingRootTt,
}

#[derive(Debug, Default)]
struct SidecarMap {
    translations: HashMap<String, Vec<(String, String)>>,
    transliterations: HashMap<String, Vec<(String, String)>>,
}

/// 解析 Apple Music TTML 时间戳为毫秒。
///
/// 支持 `HH:MM:SS.mmm`、`MM:SS.mmm`、`SS.mmm`（小数部分可为任意位数）、
/// 无小数秒以及 `1234ms` / `12.5s` / `1.5m` / `1h` 偏移时间格式。
pub fn parse_ttml_timestamp(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    if let Some(ms_part) = s.strip_suffix("ms") {
        let val: f64 = ms_part.trim().parse().ok()?;
        return (val >= 0.0 && val.is_finite()).then_some(val.round() as u64);
    }
    if let Some(sec_part) = s.strip_suffix('s') {
        let val: f64 = sec_part.trim().parse().ok()?;
        return (val >= 0.0 && val.is_finite()).then_some((val * 1000.0).round() as u64);
    }
    if let Some(min_part) = s.strip_suffix('m') {
        let val: f64 = min_part.trim().parse().ok()?;
        return (val >= 0.0 && val.is_finite()).then_some((val * 60_000.0).round() as u64);
    }
    if let Some(hr_part) = s.strip_suffix('h') {
        let val: f64 = hr_part.trim().parse().ok()?;
        return (val >= 0.0 && val.is_finite()).then_some((val * 3_600_000.0).round() as u64);
    }

    let parts: Vec<&str> = s.split(':').collect();
    let (hours, minutes, sec_str) = match parts.as_slice() {
        [sec] => (0u64, 0u64, *sec),
        [min, sec] => (0u64, min.trim().parse().ok()?, *sec),
        [hr, min, sec] => (hr.trim().parse().ok()?, min.trim().parse().ok()?, *sec),
        _ => return None,
    };

    let (whole_sec, millis) = parse_seconds_and_millis(sec_str.trim())?;
    let total_ms = hours
        .checked_mul(3_600_000)?
        .checked_add(minutes.checked_mul(60_000)?)?
        .checked_add(whole_sec.checked_mul(1_000)?)?
        .checked_add(millis)?;
    Some(total_ms)
}

fn parse_seconds_and_millis(s: &str) -> Option<(u64, u64)> {
    if let Some((sec_part, frac_part)) = s.split_once('.') {
        let secs: u64 = if sec_part.is_empty() {
            0
        } else {
            sec_part.parse().ok()?
        };
        if frac_part.is_empty() || !frac_part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut ms_digits = [b'0'; 3];
        for (idx, b) in frac_part.bytes().take(3).enumerate() {
            ms_digits[idx] = b;
        }
        let mut millis: u64 = std::str::from_utf8(&ms_digits).ok()?.parse().ok()?;
        if let Some(&fourth) = frac_part.as_bytes().get(3)
            && fourth >= b'5'
        {
            millis += 1;
        }
        if millis >= 1_000 {
            Some((secs.checked_add(1)?, millis - 1_000))
        } else {
            Some((secs, millis))
        }
    } else {
        Some((s.parse().ok()?, 0))
    }
}

fn attr_value<'a>(node: Node<'a, 'a>, local_name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attr| attr.name() == local_name)
        .map(|attr| attr.value())
}

fn attr_value_ns_preferred<'a>(
    node: Node<'a, 'a>,
    local_name: &str,
    ns_hint: &str,
) -> Option<&'a str> {
    node.attributes()
        .find(|attr| {
            attr.name() == local_name && attr.namespace().is_some_and(|ns| ns.contains(ns_hint))
        })
        .or_else(|| node.attributes().find(|attr| attr.name() == local_name))
        .map(|attr| attr.value())
}

fn collect_agents(root: Node<'_, '_>) -> HashMap<String, AgentRole> {
    let mut roles = HashMap::new();
    let Some(head) = root
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "head")
    else {
        return roles;
    };

    let mut person_idx = 0usize;
    for node in head.descendants() {
        if !node.is_element() || node.tag_name().name() != "agent" {
            continue;
        }
        let Some(id) = attr_value(node, "id") else {
            continue;
        };
        let agent_type = attr_value(node, "type");
        let role = match agent_type {
            Some("group") | Some("other") | Some("character") => AgentRole::Other(id.to_string()),
            _ => {
                let assigned = match id {
                    "v1" => AgentRole::Primary,
                    "v2" => AgentRole::Secondary,
                    _ => match person_idx {
                        0 => AgentRole::Primary,
                        1 => AgentRole::Secondary,
                        _ => AgentRole::Other(id.to_string()),
                    },
                };
                person_idx += 1;
                assigned
            }
        };
        roles.insert(id.to_string(), role);
    }
    roles
}

fn resolve_agent_role(agent_id: Option<&str>, agents: &HashMap<String, AgentRole>) -> AgentRole {
    let Some(id) = agent_id else {
        return AgentRole::Primary;
    };
    if let Some(role) = agents.get(id) {
        return role.clone();
    }
    match id {
        "v1" => AgentRole::Primary,
        "v2" => AgentRole::Secondary,
        other => AgentRole::Other(other.to_string()),
    }
}

fn collect_plain_text(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    append_plain_text_rec(node, &mut out);
    normalize_line_text(&out)
}

fn append_plain_text_rec(node: Node<'_, '_>, out: &mut String) {
    for child in node.children() {
        if child.is_text() {
            if let Some(t) = child.text() {
                append_normalized_chunk(out, t);
            }
        } else if child.is_element() {
            let name = child.tag_name().name();
            if name == "br" {
                if !out.ends_with(char::is_whitespace) && !out.is_empty() {
                    out.push(' ');
                }
            } else {
                append_plain_text_rec(child, out);
            }
        }
    }
}

fn append_normalized_chunk(out: &mut String, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    let has_newline = chunk.contains(['\n', '\r']);
    if !has_newline {
        out.push_str(chunk);
        return;
    }

    // Collapse XML indentation newlines while keeping semantic inter-word separation.
    let trimmed = chunk.trim_matches(['\r', '\n', '\t', ' ']);
    if trimmed.is_empty() {
        if !out.is_empty() && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
    } else {
        if chunk.starts_with(char::is_whitespace)
            && !out.is_empty()
            && !out.ends_with(char::is_whitespace)
        {
            out.push(' ');
        }
        let mut prev_ws = false;
        for ch in trimmed.chars() {
            if ch.is_whitespace() {
                if !prev_ws {
                    out.push(' ');
                    prev_ws = true;
                }
            } else {
                out.push(ch);
                prev_ws = false;
            }
        }
        if chunk.ends_with(char::is_whitespace) && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
    }
}

fn normalize_line_text(raw: &str) -> String {
    raw.trim().to_string()
}

fn collect_sidecar_metadata(root: Node<'_, '_>) -> SidecarMap {
    let mut map = SidecarMap::default();
    let Some(head) = root
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "head")
    else {
        return map;
    };

    for meta in head
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "iTunesMetadata")
    {
        for group in meta.children().filter(|n| n.is_element()) {
            match group.tag_name().name() {
                "translations" => {
                    for entry in group
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "translation")
                    {
                        let group_lang = attr_value(entry, "lang").unwrap_or("").to_string();
                        for text_node in entry
                            .children()
                            .filter(|n| n.is_element() && n.tag_name().name() == "text")
                        {
                            let Some(for_key) = attr_value(text_node, "for") else {
                                continue;
                            };
                            let lang = attr_value(text_node, "lang")
                                .map(str::to_string)
                                .unwrap_or_else(|| group_lang.clone());
                            let value = collect_plain_text(text_node);
                            if !value.is_empty() {
                                map.translations
                                    .entry(for_key.to_string())
                                    .or_default()
                                    .push((lang, value));
                            }
                        }
                    }
                }
                "transliterations" => {
                    for entry in group
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "transliteration")
                    {
                        let group_lang = attr_value(entry, "lang").unwrap_or("").to_string();
                        for text_node in entry
                            .children()
                            .filter(|n| n.is_element() && n.tag_name().name() == "text")
                        {
                            let Some(for_key) = attr_value(text_node, "for") else {
                                continue;
                            };
                            let lang = attr_value(text_node, "lang")
                                .map(str::to_string)
                                .unwrap_or_else(|| group_lang.clone());
                            let value = collect_plain_text(text_node);
                            if !value.is_empty() {
                                map.transliterations
                                    .entry(for_key.to_string())
                                    .or_default()
                                    .push((lang, value));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    map
}

#[derive(Default)]
struct InlineStream {
    text: String,
    syllables: Vec<LyricSyllable>,
    pending_prefix: String,
}

impl InlineStream {
    fn push_text(&mut self, raw: &str) {
        let mut chunk = String::new();
        append_normalized_chunk(&mut chunk, raw);
        if chunk.is_empty() {
            return;
        }
        // Ignore leading whitespace before any syllable/text has appeared.
        if self.text.is_empty() && self.syllables.is_empty() && chunk.trim().is_empty() {
            return;
        }
        // Avoid doubling whitespace across formatting newlines.
        if chunk.trim().is_empty() && self.text.ends_with(char::is_whitespace) {
            return;
        }
        if chunk.starts_with(char::is_whitespace) && self.text.ends_with(char::is_whitespace) {
            let trimmed_start = chunk.trim_start();
            if trimmed_start.is_empty() {
                return;
            }
            chunk = trimmed_start.to_string();
        }

        self.text.push_str(&chunk);
        if let Some(last) = self.syllables.last_mut() {
            last.text.push_str(&chunk);
        } else {
            self.pending_prefix.push_str(&chunk);
        }
    }

    fn push_syllable(&mut self, text: String, begin_ms: u64, end_ms: u64, is_background: bool) {
        if text.is_empty() && self.pending_prefix.is_empty() {
            return;
        }
        let mut combined = String::new();
        if !self.pending_prefix.is_empty() {
            combined.push_str(&self.pending_prefix);
            self.pending_prefix.clear();
        }
        combined.push_str(&text);
        self.text.push_str(&text);
        self.syllables.push(LyricSyllable {
            text: combined,
            begin_ms,
            end_ms: end_ms.max(begin_ms),
            is_background,
        });
    }

    fn finalize(mut self) -> (String, Vec<LyricSyllable>) {
        let trimmed_len = self.text.trim_end().len();
        if trimmed_len < self.text.len() {
            self.text.truncate(trimmed_len);
            if let Some(last) = self.syllables.last_mut() {
                let last_trimmed = last.text.trim_end().len();
                last.text.truncate(last_trimmed);
            }
        }
        let trimmed_start = self.text.trim_start();
        if trimmed_start.len() < self.text.len() {
            let leading = self.text.len() - trimmed_start.len();
            self.text = trimmed_start.to_string();
            if let Some(first) = self.syllables.first_mut()
                && first.text.len() >= leading
            {
                first.text = first.text.trim_start().to_string();
            }
        }
        self.syllables.retain(|s| !s.text.is_empty());
        (self.text, self.syllables)
    }
}

fn parse_span_times(node: Node<'_, '_>, fallback_begin: u64) -> Option<(u64, u64)> {
    let begin = attr_value(node, "begin").and_then(parse_ttml_timestamp);
    let end = attr_value(node, "end").and_then(parse_ttml_timestamp);
    let dur = attr_value(node, "dur").and_then(parse_ttml_timestamp);
    match (begin, end, dur) {
        (Some(b), Some(e), _) => Some((b, e.max(b))),
        (Some(b), None, Some(d)) => Some((b, b.saturating_add(d))),
        (Some(b), None, None) => Some((b, b)),
        (None, Some(e), _) => Some((fallback_begin.min(e), e)),
        (None, None, _) => None,
    }
}

#[derive(Default)]
struct LineParseAcc<'a> {
    line_begin_ms: u64,
    doc_lang: Option<&'a str>,
    main: InlineStream,
    bg: InlineStream,
    inline_translations: Vec<(String, String)>,
    inline_transliterations: Vec<(String, String)>,
}

fn process_inline_node(node: Node<'_, '_>, in_background: bool, acc: &mut LineParseAcc<'_>) {
    for child in node.children() {
        if child.is_text() {
            if let Some(t) = child.text() {
                if in_background {
                    acc.bg.push_text(t);
                } else {
                    acc.main.push_text(t);
                }
            }
            continue;
        }
        if !child.is_element() {
            continue;
        }
        let tag = child.tag_name().name();
        if tag == "br" {
            if in_background {
                acc.bg.push_text(" ");
            } else {
                // Keep word separation for timed spans and a hard break for plain text.
                acc.main.push_text(" ");
                acc.main.text.push('\n');
            }
            continue;
        }
        if tag != "span" {
            process_inline_node(child, in_background, acc);
            continue;
        }

        let role = attr_value_ns_preferred(child, "role", "metadata");
        match role {
            Some("x-bg") => {
                // Background vocal span: may have timed child spans, or direct timing on itself.
                let has_timed_children = child.children().any(|c| {
                    c.is_element()
                        && c.tag_name().name() == "span"
                        && parse_span_times(c, acc.line_begin_ms).is_some()
                });
                if has_timed_children {
                    process_inline_node(child, true, acc);
                } else if let Some((b, e)) = parse_span_times(child, acc.line_begin_ms) {
                    let span_text = collect_plain_text(child);
                    acc.bg.push_syllable(span_text, b, e, true);
                } else {
                    process_inline_node(child, true, acc);
                }
            }
            Some("x-translation") => {
                let lang = attr_value(child, "lang")
                    .or(acc.doc_lang)
                    .unwrap_or("")
                    .to_string();
                let value = collect_plain_text(child);
                if !value.is_empty() {
                    acc.inline_translations.push((lang, value));
                }
            }
            Some("x-roman") | Some("x-transliteration") => {
                let lang = attr_value(child, "lang")
                    .or(acc.doc_lang)
                    .unwrap_or("")
                    .to_string();
                let value = collect_plain_text(child);
                if !value.is_empty() {
                    acc.inline_transliterations.push((lang, value));
                }
            }
            _ => {
                let has_child_elements = child.children().any(|c| c.is_element());
                if !has_child_elements {
                    if let Some((b, e)) = parse_span_times(child, acc.line_begin_ms) {
                        let span_text = collect_plain_text_raw_spaces(child);
                        if in_background {
                            acc.bg.push_syllable(span_text, b, e, true);
                        } else {
                            acc.main.push_syllable(span_text, b, e, false);
                        }
                    } else if let Some(t) = child.text() {
                        if in_background {
                            acc.bg.push_text(t);
                        } else {
                            acc.main.push_text(t);
                        }
                    }
                } else if let Some((b, e)) = parse_span_times(child, acc.line_begin_ms) {
                    // Timed span with nested inline formatting (without nested timed spans).
                    let nested_timed = child.descendants().skip(1).any(|d| {
                        d.is_element()
                            && d.tag_name().name() == "span"
                            && (attr_value(d, "begin").is_some()
                                || attr_value_ns_preferred(d, "role", "metadata").is_some())
                    });
                    if nested_timed {
                        process_inline_node(child, in_background, acc);
                    } else {
                        let span_text = collect_plain_text_raw_spaces(child);
                        if in_background {
                            acc.bg.push_syllable(span_text, b, e, true);
                        } else {
                            acc.main.push_syllable(span_text, b, e, false);
                        }
                    }
                } else {
                    process_inline_node(child, in_background, acc);
                }
            }
        }
    }
}

fn collect_plain_text_raw_spaces(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    append_plain_text_rec(node, &mut out);
    out
}

fn parse_p_node(
    p: Node<'_, '_>,
    song_part: Option<&str>,
    doc_lang: Option<&str>,
    agents: &HashMap<String, AgentRole>,
    sidecar: &SidecarMap,
) -> Option<LyricLine> {
    let explicit_begin = attr_value(p, "begin").and_then(parse_ttml_timestamp);
    let explicit_end = attr_value(p, "end").and_then(parse_ttml_timestamp);
    let explicit_dur = attr_value(p, "dur").and_then(parse_ttml_timestamp);

    let key = attr_value_ns_preferred(p, "key", "itunes")
        .or_else(|| attr_value(p, "id"))
        .map(str::to_string);

    let agent_id = attr_value_ns_preferred(p, "agent", "metadata").map(str::to_string);
    let agent_role = resolve_agent_role(agent_id.as_deref(), agents);

    let mut acc = LineParseAcc {
        line_begin_ms: explicit_begin.unwrap_or(0),
        doc_lang,
        ..Default::default()
    };

    // Preserve hard line breaks inside a plain text paragraph. In mixed markup,
    // newlines between spans are XML indentation and must not split a lyric.
    if let Some(text) = p.text()
        && text.trim().contains('\n')
        && p.children().count() == 1
    {
        acc.main.text.push_str(text.trim());
    } else {
        process_inline_node(p, false, &mut acc);
    }

    let (text, syllables) = acc.main.finalize();
    let (bg_text, bg_syllables) = acc.bg.finalize();
    let inline_translations = acc.inline_translations;
    let inline_transliterations = acc.inline_transliterations;
    let background_text = if bg_text.is_empty() {
        None
    } else {
        Some(bg_text)
    };

    if text.is_empty() && background_text.is_none() {
        return None;
    }

    let inferred_begin = syllables
        .iter()
        .chain(bg_syllables.iter())
        .map(|s| s.begin_ms)
        .min()
        .unwrap_or(0);
    let inferred_end = syllables
        .iter()
        .chain(bg_syllables.iter())
        .map(|s| s.end_ms)
        .max()
        .unwrap_or(inferred_begin);

    let begin_ms = explicit_begin.unwrap_or(inferred_begin);
    let end_ms = match (explicit_end, explicit_dur) {
        (Some(e), _) => e.max(begin_ms),
        (None, Some(d)) => begin_ms.saturating_add(d),
        (None, None) => inferred_end.max(begin_ms),
    };

    let mut translations = key
        .as_deref()
        .and_then(|k| sidecar.translations.get(k))
        .cloned()
        .unwrap_or_default();
    for item in inline_translations {
        if !translations.contains(&item) {
            translations.push(item);
        }
    }

    let mut transliterations = key
        .as_deref()
        .and_then(|k| sidecar.transliterations.get(k))
        .cloned()
        .unwrap_or_default();
    for item in inline_transliterations {
        if !transliterations.contains(&item) {
            transliterations.push(item);
        }
    }

    Some(LyricLine {
        key,
        begin_ms,
        end_ms,
        agent_id,
        agent_role,
        song_part: song_part.map(str::to_string),
        text,
        syllables,
        background_text,
        background_syllables: bg_syllables,
        translations,
        transliterations,
    })
}

fn walk_body_node(
    node: Node<'_, '_>,
    current_song_part: Option<&str>,
    doc_lang: Option<&str>,
    agents: &HashMap<String, AgentRole>,
    sidecar: &SidecarMap,
    out_lines: &mut Vec<LyricLine>,
) {
    for child in node.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "div" => {
                let part =
                    attr_value_ns_preferred(child, "song-part", "itunes").or(current_song_part);
                // Apple groups untimed stanzas into sibling divs, often without empty p tags.
                if out_lines.last().is_some_and(|l| !l.is_blank()) {
                    out_lines.push(LyricLine::default());
                }
                walk_body_node(child, part, doc_lang, agents, sidecar, out_lines);
            }
            "p" => {
                let line = parse_p_node(child, current_song_part, doc_lang, agents, sidecar)
                    .unwrap_or_default();
                if !line.is_blank() || out_lines.last().is_some_and(|l| !l.is_blank()) {
                    out_lines.push(line);
                }
            }
            _ => {
                walk_body_node(
                    child,
                    current_song_part,
                    doc_lang,
                    agents,
                    sidecar,
                    out_lines,
                );
            }
        }
    }
}

/// 解析 Apple Music TTML 文档。
///
/// 支持 `itunes:timing="Word"|"Line"|Unsynced`、多种 TTML 时间戳格式、
/// `<div itunes:song-part="...">`、`<ttm:agent>` 对唱对齐、
/// `<span ttm:role="x-bg">` 背景人声，以及 `<iTunesMetadata>` 翻译/音译侧车与内联回退。
pub fn parse_ttml(xml: &str) -> Result<ParsedLyrics, TtmlError> {
    let doc = roxmltree::Document::parse(xml)?;
    let root = doc.root_element();
    if root.tag_name().name() != "tt" {
        return Err(TtmlError::MissingRootTt);
    }

    let language = attr_value(root, "lang").map(str::to_string);
    let agents = collect_agents(root);
    let sidecar = collect_sidecar_metadata(root);

    let mut lines = Vec::new();
    if let Some(body) = root
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "body")
    {
        walk_body_node(
            body,
            None,
            language.as_deref(),
            &agents,
            &sidecar,
            &mut lines,
        );
    }

    if lines.last().is_some_and(LyricLine::is_blank) {
        lines.pop();
    }
    let timing_mode = match attr_value_ns_preferred(root, "timing", "itunes") {
        Some(v) if v.eq_ignore_ascii_case("Word") => LyricsTimingMode::Word,
        Some(v) if v.eq_ignore_ascii_case("Line") => LyricsTimingMode::Line,
        Some(v) if v.eq_ignore_ascii_case("None") || v.eq_ignore_ascii_case("Unsynced") => {
            LyricsTimingMode::Unsynced
        }
        _ => infer_timing_mode(&lines),
    };
    let mut parsed = ParsedLyrics {
        timing_mode,
        language,
        lines,
    };
    normalize_duet_agent_roles(&mut parsed.lines);
    clean_lyrics_timeline(&mut parsed);
    Ok(parsed)
}

fn infer_timing_mode(lines: &[LyricLine]) -> LyricsTimingMode {
    let mut mode = LyricsTimingMode::Unsynced;
    for line in lines {
        if line
            .syllables
            .iter()
            .chain(&line.background_syllables)
            .any(|s| s.begin_ms > 0 || s.end_ms > 0)
        {
            return LyricsTimingMode::Word;
        }
        if line.begin_ms > 0 || line.end_ms > 0 {
            mode = LyricsTimingMode::Line;
        }
    }
    mode
}

fn split_static_breaks(lines: Vec<LyricLine>) -> Vec<LyricLine> {
    let mut result = Vec::with_capacity(lines.len());
    for mut line in lines {
        if !line.text.contains('\n') {
            result.push(line);
            continue;
        }
        let text = std::mem::take(&mut line.text);
        let mut parts = text.split('\n');
        // Zero-timestamp word spans would otherwise render the unsplit text again.
        line.syllables.clear();
        line.text = parts.next().unwrap_or_default().trim().to_owned();
        let first = result.len();
        result.push(line);
        for part in parts {
            result.push(LyricLine {
                text: part.trim().to_owned(),
                agent_id: result[first].agent_id.clone(),
                agent_role: result[first].agent_role.clone(),
                song_part: result[first].song_part.clone(),
                ..LyricLine::default()
            });
        }
    }
    result
}

/// 依据实际出场演唱声部数量规范化左右对齐：
/// - `<ttm:agent type="group|other|character">` 映射的 `Other(_)` 保持原样（左对齐合唱/旁白）；
/// - 若实际仅有一名（或零名）非群体声部演唱，强制全部非 `Other` 行为 `Primary`（左对齐），
///   防止单人演唱歌曲因头声明冗余 `v1`/`v2` 或单标 `v2` 而被误右对齐；
/// - 仅当存在 >= 2 个实际发声的非群体声部时，主声部 (`__default__` / `"v1"` / 首个出场) 保持 `Primary`，其余对唱副声部设为 `Secondary`。
fn normalize_duet_agent_roles(lines: &mut [LyricLine]) {
    let mut person_vocalists: Vec<String> = Vec::new();
    for line in lines.iter() {
        if line.is_blank() || matches!(line.agent_role, AgentRole::Other(_)) {
            continue;
        }
        let id = line.agent_id.as_deref().unwrap_or("__default__");
        if !person_vocalists.iter().any(|existing| existing == id) {
            person_vocalists.push(id.to_string());
        }
    }

    if person_vocalists.len() <= 1 {
        for line in lines.iter_mut() {
            if !matches!(line.agent_role, AgentRole::Other(_)) {
                line.agent_role = AgentRole::Primary;
            }
        }
        return;
    }

    let primary_id: String = if person_vocalists.iter().any(|s| s == "__default__") {
        "__default__".to_string()
    } else if person_vocalists.iter().any(|s| s == "v1") {
        "v1".to_string()
    } else {
        person_vocalists[0].clone()
    };

    for line in lines.iter_mut() {
        if line.is_blank() || matches!(line.agent_role, AgentRole::Other(_)) {
            continue;
        }
        let id = line.agent_id.as_deref().unwrap_or("__default__");
        line.agent_role = if id == primary_id {
            AgentRole::Primary
        } else {
            AgentRole::Secondary
        };
    }
}

fn collapse_spaces_preserving_ends(raw: &str) -> String {
    let lead_space = raw.starts_with(char::is_whitespace);
    let trail_space = raw.ends_with(char::is_whitespace);
    let mut inner = String::with_capacity(raw.len());
    let mut prev_ws = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !inner.is_empty() {
                inner.push(' ');
                prev_ws = true;
            }
        } else {
            inner.push(ch);
            prev_ws = false;
        }
    }
    if inner.ends_with(' ') {
        inner.pop();
    }
    if inner.is_empty() {
        return if lead_space || trail_space {
            " ".to_string()
        } else {
            String::new()
        };
    }
    let mut out = String::with_capacity(inner.len() + 2);
    if lead_space {
        out.push(' ');
    }
    out.push_str(&inner);
    if trail_space {
        out.push(' ');
    }
    out
}

/// 清洗解析后的 TTML 歌词时间轴与空格排版：
/// 1. 规范化文本与音节内部多余连续空白（保留词间单个分隔空格）；
/// 2. 同步 `x-bg` 背景人声时间范围至所属主行（无时间戳背景行继承主行范围）；
/// 3. 消除同声部相邻行 `<= 600ms` 的微小时间重叠（保留男女对唱重叠）。
pub fn clean_lyrics_timeline(parsed: &mut ParsedLyrics) {
    if parsed.timing_mode != LyricsTimingMode::Unsynced
        && !parsed.lines.is_empty()
        && infer_timing_mode(&parsed.lines) == LyricsTimingMode::Unsynced
    {
        parsed.timing_mode = LyricsTimingMode::Unsynced;
    }
    if parsed.timing_mode == LyricsTimingMode::Unsynced {
        if parsed.lines.iter().any(|line| line.text.contains('\n')) {
            parsed.lines = split_static_breaks(std::mem::take(&mut parsed.lines));
        }
    } else {
        parsed.lines.retain(|line| !line.is_blank());
    }

    for line in &mut parsed.lines {
        line.text = collapse_spaces_preserving_ends(line.text.trim());
        for syl in &mut line.syllables {
            syl.text = collapse_spaces_preserving_ends(&syl.text);
            if syl.end_ms < syl.begin_ms {
                syl.end_ms = syl.begin_ms;
            }
        }
        if let Some(bg) = &mut line.background_text {
            *bg = collapse_spaces_preserving_ends(bg.trim());
        }
        for syl in &mut line.background_syllables {
            syl.text = collapse_spaces_preserving_ends(&syl.text);
            if syl.end_ms < syl.begin_ms {
                syl.end_ms = syl.begin_ms;
            }
        }
        for (_, t) in &mut line.translations {
            *t = collapse_spaces_preserving_ends(t.trim());
        }
        for (_, r) in &mut line.transliterations {
            *r = collapse_spaces_preserving_ends(r.trim());
        }

        if line.end_ms < line.begin_ms {
            line.end_ms = line.begin_ms;
        }

        // 同步背景人声 (x-bg) 时间
        if let Some(bg_text) = line.background_text.as_deref()
            && !bg_text.is_empty()
            && parsed.timing_mode != LyricsTimingMode::Unsynced
        {
            if line.background_syllables.is_empty() {
                line.background_syllables.push(LyricSyllable {
                    text: bg_text.to_string(),
                    begin_ms: line.begin_ms,
                    end_ms: line.end_ms,
                    is_background: true,
                });
            } else {
                let bg_min = line
                    .background_syllables
                    .iter()
                    .map(|s| s.begin_ms)
                    .min()
                    .unwrap_or(line.begin_ms);
                let bg_max = line
                    .background_syllables
                    .iter()
                    .map(|s| s.end_ms)
                    .max()
                    .unwrap_or(line.end_ms);
                if bg_min < line.begin_ms && line.begin_ms.saturating_sub(bg_min) <= 1_000 {
                    line.begin_ms = bg_min;
                }
                line.end_ms = line.end_ms.max(bg_max);
            }
        }
    }

    if parsed.timing_mode == LyricsTimingMode::Unsynced {
        return;
    }

    // 消除同声部相邻行微小重叠 (<= 600ms)，保留男女对唱交叠
    const MAX_OVERLAP_CLEAN_MS: u64 = 600;
    for i in 0..parsed.lines.len().saturating_sub(1) {
        if parsed.lines[i].agent_role != parsed.lines[i + 1].agent_role {
            continue;
        }
        let next_begin = parsed.lines[i + 1].begin_ms;
        let cur = &mut parsed.lines[i];
        if cur.end_ms > next_begin && cur.end_ms - next_begin <= MAX_OVERLAP_CLEAN_MS {
            let clamped_end = next_begin.max(cur.begin_ms);
            cur.end_ms = clamped_end;
            for syl in &mut cur.syllables {
                if syl.end_ms > clamped_end {
                    syl.end_ms = clamped_end.max(syl.begin_ms);
                }
            }
            for syl in &mut cur.background_syllables {
                if syl.end_ms > clamped_end {
                    syl.end_ms = clamped_end.max(syl.begin_ms);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_ttml_root_header() {
        let xml = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    xml:lang="en"
    itunes:timing="Word">
  <body><div/></body>
</tt>
"#;
        let parsed = parse_ttml(xml).expect("valid tt root");
        assert_eq!(parsed.timing_mode, LyricsTimingMode::Word);
        assert_eq!(parsed.language.as_deref(), Some("en"));
        assert!(parsed.is_empty());
        assert_eq!(parsed.duration_ms(), 0);
    }

    #[test]
    fn rejects_non_tt_root_and_malformed_xml() {
        assert!(matches!(
            parse_ttml("<html/>"),
            Err(TtmlError::MissingRootTt)
        ));
        assert!(matches!(
            parse_ttml("<tt><unclosed></tt>"),
            Err(TtmlError::Xml(_))
        ));
    }

    #[test]
    fn parses_all_ttml_timestamp_formats() {
        assert_eq!(parse_ttml_timestamp("01:02:03.456"), Some(3_723_456));
        assert_eq!(parse_ttml_timestamp("02:15.500"), Some(135_500));
        assert_eq!(parse_ttml_timestamp("02:15.5"), Some(135_500));
        assert_eq!(parse_ttml_timestamp("45.12"), Some(45_120));
        assert_eq!(parse_ttml_timestamp("1234ms"), Some(1_234));
        assert_eq!(parse_ttml_timestamp("12.5s"), Some(12_500));
        assert_eq!(parse_ttml_timestamp("00:30"), Some(30_000));
        assert_eq!(parse_ttml_timestamp(""), None);
        assert_eq!(parse_ttml_timestamp("-5s"), None);
    }

    #[test]
    fn parses_word_duet_xbg_and_itunes_metadata_sidecar() {
        let xml = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    xml:lang="en"
    itunes:timing="Word">
  <head>
    <metadata>
      <ttm:agent type="person" xml:id="v1"/>
      <ttm:agent type="person" xml:id="v2"/>
      <ttm:agent type="group" xml:id="v1000"/>
      <iTunesMetadata xmlns="http://music.apple.com/lyric-ttml-internal">
        <translations>
          <translation xml:lang="zh-Hans">
            <text for="L1">在夜色中闪烁</text>
            <text for="L2">一起唱吧</text>
          </translation>
        </translations>
        <transliterations>
          <transliteration xml:lang="en-Latn">
            <text for="L1"><span>Shi</span><span>ning</span></text>
          </transliteration>
        </transliterations>
      </iTunesMetadata>
    </metadata>
  </head>
  <body>
    <div itunes:song-part="Chorus">
      <p begin="00:10.000" end="00:14.200" itunes:key="L1" ttm:agent="v1">
        <span begin="00:10.000" end="00:10.600">Shi</span><span begin="00:10.600" end="00:11.200">ning</span> <span begin="00:11.200" end="00:12.000">bright</span>, <span begin="00:12.100" end="00:12.800">tonight</span>!
        <span ttm:role="x-bg"><span begin="00:12.900" end="00:13.500">(oh </span><span begin="00:13.500" end="00:14.100">yeah)</span></span>
      </p>
      <p begin="15.0s" end="18500ms" itunes:key="L2" ttm:agent="v2">
        <span begin="15.0s" end="16.0s">Sing </span>
        <span begin="16.0s" end="18.0s">along</span>
        <span ttm:role="x-translation" xml:lang="ja">一緒に歌おう</span>
        <span ttm:role="x-roman" xml:lang="en-Latn">shing arong</span>
      </p>
      <p begin="00:00:20.000" end="00:00:22.000" ttm:agent="v1000">
        <span begin="00:00:20.000" end="00:00:22.000">Everybody</span>
      </p>
    </div>
  </body>
</tt>
"#;
        let parsed = parse_ttml(xml).expect("parse full ttml");
        assert_eq!(parsed.timing_mode, LyricsTimingMode::Word);
        assert_eq!(parsed.lines.len(), 3);
        assert_eq!(parsed.duration_ms(), 22_000);

        let l1 = &parsed.lines[0];
        assert_eq!(l1.key.as_deref(), Some("L1"));
        assert_eq!(l1.song_part.as_deref(), Some("Chorus"));
        assert_eq!(l1.agent_role, AgentRole::Primary);
        assert_eq!(l1.begin_ms, 10_000);
        assert_eq!(l1.end_ms, 14_200);
        assert_eq!(l1.text, "Shining bright, tonight!");
        assert_eq!(l1.syllables.len(), 4);
        assert_eq!(l1.syllables[0].text, "Shi");
        assert_eq!(l1.syllables[1].text, "ning ");
        assert_eq!(l1.syllables[2].text, "bright, ");
        assert_eq!(l1.syllables[3].text, "tonight!");
        assert!(l1.syllables.iter().all(|s| !s.is_background));

        assert_eq!(l1.background_text.as_deref(), Some("(oh yeah)"));
        assert_eq!(l1.background_syllables.len(), 2);
        assert!(l1.background_syllables.iter().all(|s| s.is_background));
        assert_eq!(l1.background_syllables[0].text, "(oh ");
        assert_eq!(l1.background_syllables[1].text, "yeah)");

        assert_eq!(
            l1.translations,
            vec![("zh-Hans".to_string(), "在夜色中闪烁".to_string())]
        );
        assert_eq!(
            l1.transliterations,
            vec![("en-Latn".to_string(), "Shining".to_string())]
        );

        let l2 = &parsed.lines[1];
        assert_eq!(l2.agent_role, AgentRole::Secondary);
        assert_eq!(l2.begin_ms, 15_000);
        assert_eq!(l2.end_ms, 18_500);
        assert_eq!(l2.text, "Sing along");
        assert_eq!(
            l2.translations,
            vec![
                ("zh-Hans".to_string(), "一起唱吧".to_string()),
                ("ja".to_string(), "一緒に歌おう".to_string()),
            ]
        );
        assert_eq!(
            l2.transliterations,
            vec![("en-Latn".to_string(), "shing arong".to_string())]
        );

        let l3 = &parsed.lines[2];
        assert_eq!(l3.agent_role, AgentRole::Other("v1000".to_string()));
        assert_eq!(l3.begin_ms, 20_000);
        assert_eq!(l3.end_ms, 22_000);
    }

    #[test]
    fn parses_line_and_unsynced_modes_with_inline_xbg() {
        let line_xml = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    itunes:timing="Line">
  <body>
    <div itunes:song-part="Verse">
      <p begin="00:05.000" end="00:08.000">
        Line one
        <span ttm:role="x-bg" begin="00:07.000" end="00:08.000">(bg line)</span>
      </p>
    </div>
  </body>
</tt>
"#;
        let parsed_line = parse_ttml(line_xml).expect("line mode");
        assert_eq!(parsed_line.timing_mode, LyricsTimingMode::Line);
        assert_eq!(parsed_line.lines.len(), 1);
        assert_eq!(parsed_line.lines[0].text, "Line one");
        assert!(parsed_line.lines[0].syllables.is_empty());
        assert_eq!(
            parsed_line.lines[0].background_text.as_deref(),
            Some("(bg line)")
        );
        assert_eq!(parsed_line.lines[0].background_syllables.len(), 1);
        assert!(parsed_line.lines[0].background_syllables[0].is_background);

        let unsynced_xml = r#"
<tt xmlns="http://www.w3.org/ns/ttml">
  <body>
    <div>
      <p>Plain verse line</p>
    </div>
  </body>
</tt>
"#;
        let parsed_unsynced = parse_ttml(unsynced_xml).expect("unsynced");
        assert_eq!(parsed_unsynced.timing_mode, LyricsTimingMode::Unsynced);
        assert_eq!(parsed_unsynced.lines.len(), 1);
        assert_eq!(parsed_unsynced.lines[0].text, "Plain verse line");
        assert_eq!(parsed_unsynced.lines[0].begin_ms, 0);
    }

    #[test]
    fn missing_timing_is_inferred_from_real_line_or_word_timestamps() {
        let line =
            parse_ttml("<tt><body><p begin='0s'>Intro</p><p begin='2s'>Verse</p></body></tt>")
                .unwrap();
        assert_eq!(line.timing_mode, LyricsTimingMode::Line);
        let word = parse_ttml("<tt><body><p begin='2s'><span begin='2s'>One</span><span begin='3s'>Two</span></p></body></tt>").unwrap();
        assert_eq!(word.timing_mode, LyricsTimingMode::Word);
        let explicit_none =
            parse_ttml("<tt timing='None'><body><p begin='2s'>Verse</p></body></tt>").unwrap();
        assert_eq!(explicit_none.timing_mode, LyricsTimingMode::Unsynced);
        let zero = parse_ttml(
            "<tt timing='Word'><body><p><span begin='0s' end='0s'>Verse</span></p></body></tt>",
        )
        .unwrap();
        assert_eq!(zero.timing_mode, LyricsTimingMode::Unsynced);
    }

    #[test]
    fn static_stanzas_keep_separators_without_introducing_a_second_vocalist() {
        for timing in ["None", "Line"] {
            let xml = format!(
                r#"<tt xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
                xmlns:ttm="http://www.w3.org/ns/ttml#metadata" itunes:timing="{timing}">
                <body><div><p/><p ttm:agent="v2">First</p><p ttm:agent="v2">Second</p></div>
                <div><p ttm:agent="v2">Third</p><p> </p>
                <p ttm:agent="v2">Fourth<br/><br/>Fifth</p><p/></div></body></tt>"#
            );
            let parsed = parse_ttml(&xml).unwrap();
            assert_eq!(parsed.timing_mode, LyricsTimingMode::Unsynced);
            let texts: Vec<_> = parsed.lines.iter().map(|line| line.text.as_str()).collect();
            assert_eq!(
                texts,
                ["First", "Second", "", "Third", "", "Fourth", "", "Fifth"]
            );
            assert!(
                parsed
                    .lines
                    .iter()
                    .all(|l| l.agent_role == AgentRole::Primary)
            );
        }
        let paragraph = parse_ttml("<tt><body><p>\n  One\n\n  Two\n</p></body></tt>").unwrap();
        assert_eq!(paragraph.lines.len(), 3);
        assert!(paragraph.lines[1].is_blank());
        assert_eq!(paragraph.lines[2].text, "Two");
        assert!(
            parse_ttml("<tt><body><div><p/></div><div><p> </p></div></body></tt>")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn timed_stanzas_do_not_add_phantom_timeline_entries() {
        let parsed = parse_ttml(r#"<tt xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions" itunes:timing="Line">
            <body><div><p begin="2s">One</p><p/></div>
            <div><p begin="5s">Two<br/>Three</p></div></body></tt>"#).unwrap();
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[1].text, "Two Three");
        assert_eq!(parsed.lines[1].begin_ms, 5000);
    }

    #[test]
    fn cleans_small_overlaps_syncs_xbg_and_normalizes_whitespace() {
        let xml = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    itunes:timing="Word">
  <head><metadata><ttm:agent type="person" xml:id="v1"/><ttm:agent type="person" xml:id="v2"/></metadata></head>
  <body>
    <div>
      <p begin="00:01.000" end="00:04.250" ttm:agent="v1">
        <span begin="00:01.000" end="00:02.000">Hello   </span><span begin="00:02.000" end="00:04.250">world</span>
        <span ttm:role="x-bg"><span>(echo   bg)</span></span>
      </p>
      <p begin="00:04.000" end="00:07.000" ttm:agent="v1">
        <span begin="00:04.000" end="00:07.000">Next   line</span>
      </p>
      <p begin="00:05.500" end="00:09.000" ttm:agent="v2">
        <span begin="00:05.500" end="00:09.000">Duet overlap kept</span>
      </p>
    </div>
  </body>
</tt>
"#;
        let parsed = parse_ttml(xml).expect("clean parsed");
        assert_eq!(parsed.lines.len(), 3);
        // 规范化空格 + 微小同声部重叠 (250ms <= 600ms) 已收敛到下一行 begin_ms=4000
        assert_eq!(parsed.lines[0].text, "Hello world");
        assert_eq!(parsed.lines[0].end_ms, 4_000);
        assert_eq!(parsed.lines[0].syllables[1].end_ms, 4_000);
        // 无独立时间戳的 x-bg 已同步并清理多余空格
        assert_eq!(
            parsed.lines[0].background_text.as_deref(),
            Some("(echo bg)")
        );
        assert_eq!(parsed.lines[0].background_syllables.len(), 1);
        assert_eq!(parsed.lines[0].background_syllables[0].begin_ms, 1_000);
        assert_eq!(parsed.lines[0].background_syllables[0].end_ms, 4_000);
        // 不同声部 (v1 vs v2) 对唱重叠应完整保留不被截断
        assert_eq!(parsed.lines[1].text, "Next line");
        assert_eq!(parsed.lines[1].end_ms, 7_000);
    }

    #[test]
    fn solo_songs_stay_left_aligned_even_with_v2_or_redundant_head_agents() {
        // 1) <head> 声明了 v1/v2 但正文全部由 v2 演唱
        let xml_head_v1_v2_body_only_v2 = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    itunes:timing="Line">
  <head>
    <metadata>
      <ttm:agent type="person" xml:id="v1"/>
      <ttm:agent type="person" xml:id="v2"/>
    </metadata>
  </head>
  <body>
    <div>
      <p begin="00:01.000" end="00:04.000" ttm:agent="v2">Solo singer tagged v2</p>
      <p begin="00:04.500" end="00:08.000" ttm:agent="v2">Still the same single singer</p>
    </div>
  </body>
</tt>
"#;
        let parsed_a = parse_ttml(xml_head_v1_v2_body_only_v2).expect("solo with v2");
        assert!(
            parsed_a
                .lines
                .iter()
                .all(|l| l.agent_role == AgentRole::Primary),
            "solo song must normalize v2 to Primary left alignment"
        );

        // 2) 无 <head> 但正文全标 ttm:agent="v2"
        let xml_no_head_only_v2 = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    itunes:timing="Line">
  <body>
    <div>
      <p begin="00:02.000" end="00:05.000" ttm:agent="v2">Only one voice without head</p>
    </div>
  </body>
</tt>
"#;
        let parsed_b = parse_ttml(xml_no_head_only_v2).expect("no-head solo v2");
        assert_eq!(parsed_b.lines[0].agent_role, AgentRole::Primary);

        // 3) 单人主唱 v1 + 合唱团 group v1000（不应触发右对齐，group 保持 Other）
        let xml_solo_plus_group = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:ttm="http://www.w3.org/ns/ttml#metadata"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    itunes:timing="Line">
  <head>
    <metadata>
      <ttm:agent type="person" xml:id="v1"/>
      <ttm:agent type="group" xml:id="v1000"/>
    </metadata>
  </head>
  <body>
    <div>
      <p begin="00:01.000" end="00:04.000" ttm:agent="v1">Lead solo</p>
      <p begin="00:05.000" end="00:08.000" ttm:agent="v1000">Choir group</p>
    </div>
  </body>
</tt>
"#;
        let parsed_c = parse_ttml(xml_solo_plus_group).expect("solo + group");
        assert_eq!(parsed_c.lines[0].agent_role, AgentRole::Primary);
        assert_eq!(
            parsed_c.lines[1].agent_role,
            AgentRole::Other("v1000".to_string())
        );
    }

    #[test]
    fn downgrades_zero_timestamp_line_ttml_to_unsynced_mode() {
        let xml = r#"
<tt xmlns="http://www.w3.org/ns/ttml"
    xmlns:itunes="http://itunes.apple.com/lyric-ttml-extensions"
    itunes:timing="Line">
  <body>
    <div>
      <p>First plain line</p>
      <p>Second plain line</p>
    </div>
  </body>
</tt>
"#;
        let parsed = parse_ttml(xml).expect("zero-timestamp ttml");
        assert_eq!(parsed.timing_mode, LyricsTimingMode::Unsynced);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].begin_ms, 0);
        assert_eq!(parsed.lines[1].end_ms, 0);
    }
}
