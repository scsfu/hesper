//! Apple Music TTML 歌词数据模型与骨架解析器（M2a Track A 补全全量解析）。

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
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// 解析 Apple Music TTML 文档。
///
/// M2 骨架阶段验证 `<tt>` 根节点、语言标记与 `itunes:timing` 属性；
/// 完整的逐字时间戳、`x-bg`、`ttm:agent` 与 `<iTunesMetadata>` 解析将在 M2a Track A 落地。
pub fn parse_ttml(xml: &str) -> Result<ParsedLyrics, TtmlError> {
    let doc = roxmltree::Document::parse(xml)?;
    let root = doc.root_element();
    if root.tag_name().name() != "tt" {
        return Err(TtmlError::MissingRootTt);
    }

    let timing_mode = match root
        .attributes()
        .find(|attr| attr.name() == "timing")
        .map(|attr| attr.value())
    {
        Some("Word") => LyricsTimingMode::Word,
        Some("Line") => LyricsTimingMode::Line,
        _ => LyricsTimingMode::Unsynced,
    };

    let language = root
        .attributes()
        .find(|attr| attr.name() == "lang")
        .map(|attr| attr.value().to_string());

    Ok(ParsedLyrics {
        timing_mode,
        language,
        lines: Vec::new(),
    })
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
}
