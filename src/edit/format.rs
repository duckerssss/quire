//! Inline formatting (toggle **bold**, *italic*, `code`, ~~strike~~, [link](url)) and
//! line formatting (heading level, paragraph, quote). Owned by the `helpers` builder.

use super::lists::parse_prefix;
use super::{Change, Ed, TextSrc, apply, is_word_char, lines_change, lines_of, sel_lines};
use crate::editor::{Editor, Sel};

/// Toggle an inline marker around the selection (or the word at the caret; with an empty
/// selection outside a word insert "mm|mm"). Removes the marker if the selection is
/// already wrapped by it (inside or just outside).
pub fn toggle_inline(ed: &mut Editor, marker: &str) {
    toggle_inline_ed(ed, marker)
}

pub fn toggle_inline_ed<E: Ed + ?Sized>(e: &mut E, marker: &str) {
    let ch = inline_change(e, e.sel(), marker);
    apply(e, &ch);
}

/// Does a run of `run` marker chars contain `marker` ("*" needs an odd run so "**bold**"
/// is not taken for italic)?
fn present(marker: &str, run: usize) -> bool {
    match marker {
        "*" | "_" => run % 2 == 1,
        "`" => run >= 1,
        _ => run >= marker.len(),
    }
}

fn run_fwd<T: TextSrc + ?Sized>(t: &T, mut off: usize, end: usize, c: char) -> usize {
    let mut n = 0;
    while off < end && t.char_at(off) == Some(c) {
        off += 1;
        n += 1;
    }
    n
}

fn run_back<T: TextSrc + ?Sized>(t: &T, mut off: usize, start: usize, c: char) -> usize {
    let mut n = 0;
    while off > start && t.char_before(off) == Some(c) {
        off -= 1;
        n += 1;
    }
    n
}

/// Pure part of `toggle_inline`.
pub fn inline_change<T: TextSrc + ?Sized>(t: &T, sel: Sel, m: &str) -> Change {
    let r = sel.range();
    let ml = m.len();
    let mc = m.chars().next().unwrap_or('*');
    let caret_mode = r.is_empty();
    let (mut a, mut b) = (r.start, r.end);
    if caret_mode {
        let c = r.start;
        while let Some(ch) = t.char_before(a).filter(|&ch| is_word_char(ch)) {
            a -= ch.len_utf8();
        }
        while let Some(ch) = t.char_at(b).filter(|&ch| is_word_char(ch)) {
            b += ch.len_utf8();
        }
        if a == b {
            // Not in a word: remove an empty pair "mm|mm" or insert one.
            if c >= ml && t.slice(c - ml..c) == m && t.slice(c..c + ml) == m {
                return Change { edits: vec![(c - ml..c, String::new()), (c..c + ml, String::new())], sel: Sel::caret(c - ml) };
            }
            return Change { edits: vec![(c..c, format!("{m}{m}"))], sel: Sel::caret(c + ml) };
        }
    } else {
        while a < b && t.char_at(a).is_some_and(char::is_whitespace) {
            a += t.char_at(a).map_or(1, char::len_utf8);
        }
        while b > a && t.char_before(b).is_some_and(char::is_whitespace) {
            b -= t.char_before(b).map_or(1, char::len_utf8);
        }
        if a == b {
            return Change { edits: vec![], sel };
        }
    }
    let c = sel.head;
    let len = t.len();
    // Markers inside the range: "«**word**»".
    let inner = run_fwd(t, a, b, mc).min(run_back(t, b, a, mc));
    if b - a > 2 * ml && present(m, inner) {
        let edits = vec![(a..a + ml, String::new()), (b - ml..b, String::new())];
        let sel = if caret_mode {
            Sel::caret(c.saturating_sub(ml).clamp(a, b - 2 * ml))
        } else {
            Sel { anchor: map_sel(sel.anchor, a, b - 2 * ml), head: map_sel(sel.head, a, b - 2 * ml) }
        };
        return Change { edits, sel };
    }
    // Markers just outside: "**«word»**".
    let outer = run_back(t, a, 0, mc).min(run_fwd(t, b, len, mc));
    if a >= ml && present(m, outer) {
        let edits = vec![(a - ml..a, String::new()), (b..b + ml, String::new())];
        let sel = Sel { anchor: sel.anchor.saturating_sub(ml).clamp(a - ml, b - ml), head: sel.head.saturating_sub(ml).clamp(a - ml, b - ml) };
        return Change { edits, sel };
    }
    let edits = vec![(a..a, m.to_string()), (b..b, m.to_string())];
    let sel = if caret_mode { Sel::caret(c + ml) } else { Sel { anchor: if sel.anchor <= a { a + ml } else { b + ml }, head: if sel.head <= a { a + ml } else { b + ml } } };
    Change { edits, sel }
}

/// Selection end after rewrapping: the start side goes to `a`, the end side to `b`.
fn map_sel(off: usize, a: usize, b: usize) -> usize {
    if off <= a { a } else { b.max(a) }
}

/// Ctrl+K: wrap the selection as "[sel](|)" with the caret in the url; if the selection
/// looks like a URL, "[|](url)".
pub fn link(ed: &mut Editor) {
    link_ed(ed)
}

pub fn link_ed<E: Ed + ?Sized>(e: &mut E) {
    let ch = link_change(e, e.sel());
    apply(e, &ch);
}

pub fn looks_like_url(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && !s.contains(char::is_whitespace)
        && (s.contains("://") || s.starts_with("www.") || s.starts_with("mailto:"))
}

pub fn link_change<T: TextSrc + ?Sized>(t: &T, sel: Sel) -> Change {
    let r = sel.range();
    if r.is_empty() {
        return Change { edits: vec![(r.clone(), "[]()".into())], sel: Sel::caret(r.start + 1) };
    }
    let s = t.slice(r.clone());
    if looks_like_url(&s) {
        Change { edits: vec![(r.clone(), format!("[]({})", s.trim()))], sel: Sel::caret(r.start + 1) }
    } else {
        let caret = r.start + s.len() + 3;
        Change { edits: vec![(r, format!("[{s}]()"))], sel: Sel::caret(caret) }
    }
}

/// Set the heading level (1..6) of every line touched by the selection; 0 = paragraph
/// (removes "#"s). Same level again removes it.
pub fn heading(ed: &mut Editor, level: u8) {
    heading_ed(ed, level)
}

pub fn heading_ed<E: Ed + ?Sized>(e: &mut E, level: u8) {
    let sel = e.sel();
    let (l0, l1) = sel_lines(e, sel);
    let old = lines_of(e, l0, l1);
    let new = heading_lines(&old, level);
    let ch = lines_change(e, l0, &old, &new, sel);
    apply(e, &ch);
}

/// (kept prefix bytes, heading level, body start) of a line.
fn heading_parts(line: &str) -> (usize, u8, usize) {
    let keep = parse_prefix(line).map_or(0, |p| p.len);
    let rest = &line[keep..];
    let t = rest.trim_start_matches(' ');
    if rest.len() - t.len() <= 3 {
        let n = t.bytes().take_while(|&c| c == b'#').count();
        let after = &t[n..];
        if (1..=6).contains(&n) && (after.is_empty() || after.starts_with([' ', '\t'])) {
            let body = keep + (rest.len() - t.len()) + n + (after.len() - after.trim_start_matches([' ', '\t']).len());
            return (keep, n as u8, body);
        }
    }
    (keep, 0, keep)
}

/// Pure part of `heading`.
pub fn heading_lines(lines: &[String], level: u8) -> Vec<String> {
    let all_blank = lines.iter().all(|s| s.trim().is_empty());
    let target = |s: &String| all_blank || !s.trim().is_empty();
    let same = level > 0 && lines.iter().filter(|s| target(s)).all(|s| heading_parts(s).1 == level);
    let level = if same { 0 } else { level };
    lines
        .iter()
        .map(|s| {
            if !target(s) {
                return s.clone();
            }
            let (keep, _, body) = heading_parts(s);
            let hashes = if level > 0 { format!("{} ", "#".repeat(level as usize)) } else { String::new() };
            format!("{}{hashes}{}", &s[..keep], &s[body..])
        })
        .collect()
}

/// Toggle "> " on every selected line.
pub fn quote(ed: &mut Editor) {
    quote_ed(ed)
}

pub fn quote_ed<E: Ed + ?Sized>(e: &mut E) {
    let sel = e.sel();
    let (l0, l1) = sel_lines(e, sel);
    let old = lines_of(e, l0, l1);
    let new = quote_lines(&old);
    let ch = lines_change(e, l0, &old, &new, sel);
    apply(e, &ch);
}

fn quoted(line: &str) -> Option<usize> {
    let t = line.trim_start_matches(' ');
    let ws = line.len() - t.len();
    (ws <= 3 && t.starts_with('>')).then_some(ws)
}

/// Pure part of `quote`.
pub fn quote_lines(lines: &[String]) -> Vec<String> {
    let all_blank = lines.iter().all(|s| s.trim().is_empty());
    let remove = !all_blank && lines.iter().filter(|s| !s.trim().is_empty()).all(|s| quoted(s).is_some());
    lines
        .iter()
        .map(|s| {
            if remove {
                match quoted(s) {
                    Some(ws) => {
                        let rest = &s[ws + 1..];
                        rest.strip_prefix(' ').unwrap_or(rest).to_string()
                    }
                    None => s.clone(),
                }
            } else if s.trim().is_empty() && !all_blank {
                ">".to_string()
            } else {
                format!("> {s}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::mock::Mock;
    use super::*;

    fn tog(m: &str, marker: &str) -> String {
        let mut e = Mock::new(m);
        toggle_inline_ed(&mut e, marker);
        e.marked()
    }

    #[test]
    fn inline_word_at_caret() {
        assert_eq!(tog("a wo|rd b", "**"), "a **wo|rd** b");
        assert_eq!(tog("a **wo|rd** b", "**"), "a wo|rd b");
        assert_eq!(tog("a |word b", "*"), "a *|word* b");
        assert_eq!(tog("héllo wö|rld", "`"), "héllo `wö|rld`");
    }

    #[test]
    fn inline_empty_outside_word() {
        assert_eq!(tog("a | b", "**"), "a **|** b");
        assert_eq!(tog("a **|** b", "**"), "a | b");
        assert_eq!(tog("|", "~~"), "~~|~~");
    }

    #[test]
    fn inline_selection() {
        assert_eq!(tog("a «big word» b", "**"), "a **«big word»** b");
        assert_eq!(tog("a **«big word»** b", "**"), "a «big word» b");
        assert_eq!(tog("a «**big word**» b", "**"), "a «big word» b");
        assert_eq!(tog("a «word »b", "~~"), "a ~~«word»~~ b");
        assert_eq!(tog("«x»", "`"), "`«x»`");
    }

    #[test]
    fn italic_vs_bold() {
        // Italic on a bold word adds a star; it does not strip the bold.
        assert_eq!(tog("**wo|rd**", "*"), "***wo|rd***");
        assert_eq!(tog("***wo|rd***", "*"), "**wo|rd**");
        assert_eq!(tog("*wo|rd*", "**"), "***wo|rd***");
        assert_eq!(tog("*wo|rd*", "*"), "wo|rd");
    }

    #[test]
    fn links() {
        let mut e = Mock::new("see «docs» now");
        link_ed(&mut e);
        assert_eq!(e.marked(), "see [docs](|) now");
        let mut e = Mock::new("«https://x.org/a»");
        link_ed(&mut e);
        assert_eq!(e.marked(), "[|](https://x.org/a)");
        let mut e = Mock::new("a|");
        link_ed(&mut e);
        assert_eq!(e.marked(), "a[|]()");
    }

    #[test]
    fn headings() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(heading_lines(&s(&["title"]), 2), s(&["## title"]));
        assert_eq!(heading_lines(&s(&["## title"]), 2), s(&["title"]));
        assert_eq!(heading_lines(&s(&["## title"]), 1), s(&["# title"]));
        assert_eq!(heading_lines(&s(&["### title"]), 0), s(&["title"]));
        assert_eq!(heading_lines(&s(&["a", "", "# b"]), 3), s(&["### a", "", "### b"]));
        assert_eq!(heading_lines(&s(&["> quoted"]), 1), s(&["> # quoted"]));
        assert_eq!(heading_lines(&s(&["#hashtag"]), 1), s(&["# #hashtag"]));
        assert_eq!(heading_lines(&s(&["#"]), 1), s(&[""]));
    }

    #[test]
    fn heading_keeps_caret() {
        let mut e = Mock::new("ti|tle");
        heading_ed(&mut e, 3);
        assert_eq!(e.marked(), "### ti|tle");
        heading_ed(&mut e, 1);
        assert_eq!(e.marked(), "# ti|tle");
        heading_ed(&mut e, 1);
        assert_eq!(e.marked(), "ti|tle");
        let mut e = Mock::new("a\r\n«b\r\nc»\r\n");
        heading_ed(&mut e, 2);
        assert_eq!(e.text, "a\r\n## b\r\n## c\r\n");
    }

    #[test]
    fn quotes() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(quote_lines(&s(&["a", "", "b"])), s(&["> a", ">", "> b"]));
        assert_eq!(quote_lines(&s(&["> a", ">", "> b"])), s(&["a", "", "b"]));
        assert_eq!(quote_lines(&s(&["> - a"])), s(&["- a"]));
        assert_eq!(quote_lines(&s(&["- a"])), s(&["> - a"]));
        assert_eq!(quote_lines(&s(&[""])), s(&["> "]));
        assert_eq!(quote_lines(&s(&["> a", "b"])), s(&["> > a", "> b"]));
    }
}
