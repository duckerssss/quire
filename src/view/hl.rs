//! Code block highlighting with syntect (fancy-regex, pure Rust). The default SyntaxSet
//! and ThemeSet load on a worker thread the first time a fenced block with a language is
//! drawn (never before the first frame); until then code draws plain and is redrawn when
//! highlighting arrives.

use crate::api::Color;

/// Styled range of a code block's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HlRun {
    pub start: u32,
    pub end: u32,
    pub color: Color,
}

pub struct HlData {
    ss: syntect::parsing::SyntaxSet,
    ts: syntect::highlighting::ThemeSet,
}

/// Blocking (tens of ms): worker thread only.
pub fn load() -> HlData {
    HlData {
        ss: syntect::parsing::SyntaxSet::load_defaults_newlines(),
        ts: syntect::highlighting::ThemeSet::load_defaults(),
    }
}

/// Highlight `code` (lang = Block::lang) with syntect theme `theme`. None if the language
/// or theme is unknown.
pub fn highlight(d: &HlData, lang: &str, code: &str, theme: &str) -> Option<Vec<HlRun>> {
    use syntect::easy::HighlightLines;
    use syntect::util::LinesWithEndings;
    let syn = d.ss.find_syntax_by_token(lang)?;
    let th = d.ts.themes.get(theme)?;
    let mut h = HighlightLines::new(syn, th);
    let mut out = Vec::new();
    let mut off = 0u32;
    for line in LinesWithEndings::from(code) {
        let Ok(parts) = h.highlight_line(line, &d.ss) else { return None };
        for (style, s) in parts {
            let end = off + s.len() as u32;
            let c = style.foreground;
            out.push(HlRun { start: off, end, color: Color { r: c.r, g: c.g, b: c.b, a: 255 } });
            off = end;
        }
    }
    Some(out)
}

/// Color of byte `at` (runs sorted, non-overlapping).
pub fn color_at(runs: &[HlRun], at: u32) -> Option<Color> {
    let i = runs.partition_point(|r| r.end <= at);
    runs.get(i).filter(|r| r.start <= at).map(|r| r.color)
}
