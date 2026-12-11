//! Lists: continuation on Enter, indent/unindent, toggling list kinds, renumbering.
//! Owned by the `helpers` builder.

use super::{Change, Ed, TextSrc, apply, eol, in_fence, lines_change, lines_of, sel_lines};
use crate::editor::{Editor, Sel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Bullet,
    Numbered,
    Task,
}

/// Parsed list item prefix of a line: indentation, marker, checkbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefix {
    /// Bytes of leading whitespace (after any "> " quote prefix).
    pub indent: usize,
    /// "> " quote prefix bytes before the indent.
    pub quote: usize,
    /// "-", "*", "+", "1.", "1)". Empty for a blockquote line that is not a list item
    /// (then `len` == `quote`).
    pub marker: String,
    /// Some(checked) if the item has "[ ]" / "[x]".
    pub task: Option<bool>,
    /// Byte length of the whole prefix including the space after it.
    pub len: usize,
    /// Byte index in the line of the checkbox mark (' ' or 'x'); 0 if no checkbox.
    pub task_at: usize,
}

impl Prefix {
    pub fn is_item(&self) -> bool {
        !self.marker.is_empty()
    }
    pub fn kind(&self) -> Option<ListKind> {
        if !self.is_item() {
            None
        } else if self.task.is_some() {
            Some(ListKind::Task)
        } else if self.marker.as_bytes()[0].is_ascii_digit() {
            Some(ListKind::Numbered)
        } else {
            Some(ListKind::Bullet)
        }
    }
    /// The number of an ordered item.
    pub fn number(&self) -> Option<u64> {
        self.marker[..self.marker.len() - 1].parse().ok().filter(|_| self.marker.as_bytes()[0].is_ascii_digit())
    }
}

/// Parse the blockquote and list item prefix of a line. None if the line is neither a
/// list item nor inside a blockquote.
pub fn parse_prefix(line: &str) -> Option<Prefix> {
    let b = line.as_bytes();
    let mut quote = 0;
    loop {
        let mut j = quote;
        while j < b.len() && b[j] == b' ' && j - quote < 3 {
            j += 1;
        }
        if j < b.len() && b[j] == b'>' {
            j += 1;
            if j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
                j += 1;
            }
            quote = j;
        } else {
            break;
        }
    }
    let mut ms = quote;
    while ms < b.len() && (b[ms] == b' ' || b[ms] == b'\t') {
        ms += 1;
    }
    let indent = ms - quote;
    let mlen = if ms < b.len() && matches!(b[ms], b'-' | b'*' | b'+') {
        1
    } else {
        let mut k = ms;
        while k < b.len() && b[k].is_ascii_digit() && k - ms < 9 {
            k += 1;
        }
        if k > ms && k < b.len() && (b[k] == b'.' || b[k] == b')') { k + 1 - ms } else { 0 }
    };
    let spaced = |k: usize| k == b.len() || b[k] == b' ' || b[k] == b'\t';
    if mlen == 0 || !spaced(ms + mlen) || is_rule(&line[ms..]) {
        return (quote > 0).then(|| Prefix { indent, quote, marker: String::new(), task: None, len: quote, task_at: 0 });
    }
    let mut k = ms + mlen;
    let gap = k;
    while k < b.len() && (b[k] == b' ' || b[k] == b'\t') && k - gap < 4 {
        k += 1;
    }
    let mut task = None;
    let mut task_at = 0;
    if k > gap && k + 2 < b.len() && b[k] == b'[' && b[k + 2] == b']' && matches!(b[k + 1], b' ' | b'x' | b'X') && spaced(k + 3) {
        task = Some(b[k + 1] != b' ');
        task_at = k + 1;
        k += 3;
        let g = k;
        while k < b.len() && b[k] == b' ' && k - g < 4 {
            k += 1;
        }
    }
    Some(Prefix { indent, quote, marker: line[ms..ms + mlen].to_string(), task, len: k, task_at })
}

/// Thematic break ("- - -", "***")?
fn is_rule(s: &str) -> bool {
    let t = s.trim();
    let Some(c) = t.chars().next() else { return false };
    matches!(c, '-' | '*' | '_') && t.chars().all(|x| x == c || x == ' ' || x == '\t') && t.chars().filter(|&x| x == c).count() >= 3
}

/// Indentation width in columns (tab = 4).
pub fn cols(ws: &str) -> usize {
    ws.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

fn quote_depth(line: &str, quote: usize) -> usize {
    line[..quote].matches('>').count()
}

fn blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Item prefix of a line (None for non-items and quote-only lines).
fn item(line: &str) -> Option<Prefix> {
    parse_prefix(line).filter(|p| p.is_item())
}

/// (quote end, indent columns) of any line.
fn shape(line: &str) -> (usize, usize, usize) {
    let q = parse_prefix(line).map_or(0, |p| p.quote);
    let rest = &line[q..];
    let ws = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    (q, quote_depth(line, q), cols(&rest[..ws]))
}

// ------------------------------------------------------------------ renumbering

/// Rewrite the numbers of ordered items so each list level counts up from its first
/// item. `reset(i)` makes item i restart at 1 when it begins a new level.
pub fn renumber(lines: &mut [String], reset: &dyn Fn(usize) -> bool) {
    struct Lvl {
        quote: usize,
        indent: usize,
        next: Option<u64>,
    }
    let mut stack: Vec<Lvl> = Vec::new();
    for i in 0..lines.len() {
        if blank(&lines[i]) {
            continue;
        }
        let (_, q, ind) = shape(&lines[i]);
        if stack.last().is_some_and(|l| l.quote != q) {
            stack.clear();
        }
        let Some(p) = item(&lines[i]) else {
            // A paragraph line ends the levels it is not indented into.
            while stack.last().is_some_and(|l| l.indent >= ind) {
                stack.pop();
            }
            continue;
        };
        while stack.last().is_some_and(|l| l.indent > ind) {
            stack.pop();
        }
        let num = p.number();
        match stack.last_mut() {
            Some(top) if top.indent == ind => match (num, top.next) {
                (Some(_), Some(n)) => {
                    set_number(&mut lines[i], &p, n);
                    top.next = Some(n + 1);
                }
                (Some(own), None) => top.next = Some(own + 1),
                (None, _) => top.next = None,
            },
            _ => {
                let start = match num {
                    Some(_) if reset(i) => {
                        set_number(&mut lines[i], &p, 1);
                        Some(2)
                    }
                    Some(own) => Some(own + 1),
                    None => None,
                };
                stack.push(Lvl { quote: q, indent: ind, next: start });
            }
        }
    }
}

fn set_number(line: &mut String, p: &Prefix, n: u64) {
    let at = p.quote + p.indent;
    let digits = p.marker.len() - 1;
    if p.number() != Some(n) {
        line.replace_range(at..at + digits, &n.to_string());
    }
}

/// Lines around `l` that belong to the same list (items, their continuation lines and
/// single blank lines between them). Bounded to 2000 lines each way.
pub fn list_region<T: TextSrc + ?Sized>(t: &T, l: usize) -> (usize, usize) {
    let listish = |i: usize| {
        let s = t.line_text(i);
        !blank(&s) && (item(&s).is_some() || shape(&s).2 > 0)
    };
    let n = t.line_count();
    let mut a = l;
    while a > 0 && l - a < 2000 {
        if listish(a - 1) {
            a -= 1;
        } else if a >= 2 && blank(&t.line_text(a - 1)) && listish(a - 2) {
            a -= 2;
        } else {
            break;
        }
    }
    let mut b = l;
    while b + 1 < n && b - l < 2000 {
        if listish(b + 1) {
            b += 1;
        } else if b + 2 < n && blank(&t.line_text(b + 1)) && listish(b + 2) {
            b += 2;
        } else {
            break;
        }
    }
    (a, b)
}

// ------------------------------------------------------------------ Enter

/// What Enter does on a list or quote line (pure part of `enter`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnterAct {
    /// Split the line: `before` stays, `after` (new prefix + carried text) is the new
    /// line, the caret goes to byte `caret` of `after`.
    Split { before: String, after: String, caret: usize },
    /// Replace the line (empty item: the marker is removed); caret at its end.
    Replace(String),
    /// Empty nested item: unindent it one level.
    Unindent,
}

/// Enter with the selection `c0..c1` (bytes within `line`). None = not a list/quote line
/// or the caret is inside the prefix (plain Enter then).
pub fn enter_line(line: &str, c0: usize, c1: usize) -> Option<EnterAct> {
    let p = parse_prefix(line)?;
    if c0 < p.len {
        return None;
    }
    if blank(&line[p.len..]) {
        if !p.is_item() {
            // Empty quote line: drop one quote level.
            let last = line[..p.quote].rfind('>').unwrap_or(0);
            return Some(EnterAct::Replace(line[..last].to_string()));
        }
        if p.indent > 0 {
            return Some(EnterAct::Unindent);
        }
        return Some(EnterAct::Replace(line[..p.quote].to_string()));
    }
    let mut prefix = line[..p.len].to_string();
    if p.is_item() {
        let at = p.quote + p.indent;
        if let Some(n) = p.number() {
            prefix.replace_range(at..at + p.marker.len() - 1, &(n + 1).to_string());
        }
        if p.task.is_some() {
            let shift = prefix.len() as isize - p.len as isize;
            let ta = (p.task_at as isize + shift) as usize;
            prefix.replace_range(ta..ta + 1, " ");
        }
    }
    let rest = line[c1..].trim_start_matches([' ', '\t']);
    let caret = prefix.len();
    Some(EnterAct::Split { before: line[..c0].to_string(), after: prefix + rest, caret })
}

/// Enter: continue the list/quote of the caret line. Returns false if not in a list/quote.
pub fn enter(ed: &mut Editor) -> bool {
    enter_ed(ed, true, 4)
}

pub fn enter_ed<E: Ed + ?Sized>(e: &mut E, cont: bool, tab_width: u8) -> bool {
    let sel = e.sel();
    let r = sel.range();
    let l = e.line_of(r.start);
    if e.line_of(r.end) != l {
        return false;
    }
    let ls = e.line_start(l);
    let nl = eol(e, l);
    if in_fence(e, l) {
        let line = e.line_text(l);
        let q = parse_prefix(&line).map_or(0, |p| p.quote);
        let ws = line[q..].len() - line[q..].trim_start_matches([' ', '\t']).len();
        let ins = format!("{nl}{}", &line[..q + ws]);
        let caret = r.start + ins.len();
        apply(e, &Change { edits: vec![(r, ins)], sel: Sel::caret(caret) });
        return true;
    }
    if !cont {
        return false;
    }
    let line = e.line_text(l);
    let Some(act) = enter_line(&line, r.start - ls, r.end - ls) else { return false };
    match act {
        EnterAct::Unindent => {
            e.set_sel(Sel::caret(e.line_end(l)));
            indent_ed(e, -1, tab_width);
        }
        EnterAct::Replace(s) => {
            let caret = ls + s.len();
            let ch = lines_change(e, l, &[line], &[s], sel);
            apply(e, &Change { edits: ch.edits, sel: Sel::caret(caret) });
        }
        EnterAct::Split { before, after, caret } => {
            let (a, b) = list_region(e, l);
            let old = lines_of(e, a, b);
            let k = l - a;
            let mut v: Vec<String> = Vec::with_capacity(old.len() + 1);
            v.extend_from_slice(&old[..k]);
            v.push(before);
            v.push(after.clone());
            v.extend_from_slice(&old[k + 1..]);
            renumber(&mut v, &|_| false);
            // Lines above the caret line keep their text.
            v[..k].clone_from_slice(&old[..k]);
            let new_after = v.remove(k + 1);
            let caret = caret + new_after.len() - after.len();
            let caret_off = ls + v[k].len() + nl.len() + caret;
            v[k] = format!("{}{nl}{}", v[k], new_after);
            let ch = lines_change(e, a, &old, &v, sel);
            apply(e, &Change { edits: ch.edits, sel: Sel::caret(caret_off) });
        }
    }
    true
}

// ------------------------------------------------------------------ indent

/// Tab / Shift+Tab: indent on a list item line or a multi-line selection. False otherwise.
pub fn tab_ed<E: Ed + ?Sized>(e: &mut E, dir: i32, tab_width: u8) -> bool {
    let (l0, l1) = sel_lines(e, e.sel());
    if l0 == l1 && item(&e.line_text(l0)).is_none() {
        return false;
    }
    indent_ed(e, dir, tab_width);
    true
}

/// Indent (dir = 1) or unindent (-1) the selected lines by one list level (or tab_width
/// spaces outside lists). Renumbers affected ordered lists.
pub fn indent(ed: &mut Editor, dir: i32, tab_width: u8) {
    indent_ed(ed, dir, tab_width)
}

pub fn indent_ed<E: Ed + ?Sized>(e: &mut E, dir: i32, tab_width: u8) {
    let sel = e.sel();
    let (l0, mut l1) = sel_lines(e, sel);
    let tw = tab_width.max(1) as usize;
    let first = e.line_text(l0);
    let n = e.line_count();
    if l0 == l1
        && let Some(_) = item(&first)
    {
        // A single item moves with its children.
        let ind = shape(&first).2;
        while l1 + 1 < n {
            let s = e.line_text(l1 + 1);
            if blank(&s) || shape(&s).2 <= ind {
                break;
            }
            l1 += 1;
        }
    }
    let (a, _) = list_region(e, l0);
    let (_, b) = list_region(e, l1);
    let old = lines_of(e, a, b);
    // Indent step from the first item in the selection and its parent above.
    let delta = (l0..=l1)
        .find(|&i| item(&old[i - a]).is_some())
        .map_or(tw, |i| level_step(&old[..i - a], &old[i - a], dir, tw));
    let mut new = old.clone();
    for i in l0..=l1 {
        new[i - a] = shift_line(&old[i - a], dir, delta);
    }
    renumber(&mut new, &|i| dir > 0 && (l0..=l1).contains(&(i + a)));
    let ch = lines_change(e, a, &old, &new, sel);
    apply(e, &ch);
}

/// Columns to move item `line` by: to the content column of the previous sibling
/// (indent) or to the parent's indent (unindent).
fn level_step(above: &[String], line: &str, dir: i32, tw: usize) -> usize {
    let (_, q, ind) = shape(line);
    for s in above.iter().rev().take(500) {
        let Some(p) = item(s) else { continue };
        let (_, sq, sind) = shape(s);
        if sq != q {
            break;
        }
        if dir > 0 && sind <= ind {
            return if sind == ind { p.marker.len() + 1 } else { tw };
        }
        if dir < 0 && sind < ind {
            return ind - sind;
        }
    }
    if dir > 0 { tw } else { ind.min(tw) }
}

/// Add or remove `delta` columns of indentation after the quote prefix.
pub fn shift_line(line: &str, dir: i32, delta: usize) -> String {
    if blank(line) || delta == 0 {
        return line.to_string();
    }
    let (q, _, _) = shape(line);
    if dir > 0 {
        return format!("{}{}{}", &line[..q], " ".repeat(delta), &line[q..]);
    }
    let mut removed = 0;
    let mut end = q;
    for c in line[q..].chars() {
        if removed >= delta || !(c == ' ' || c == '\t') {
            break;
        }
        removed += if c == '\t' { 4 } else { 1 };
        end += 1;
    }
    format!("{}{}", &line[..q], &line[end..])
}

// ------------------------------------------------------------------ toggling kinds

/// Toggle the selected lines between `kind` and plain paragraphs.
pub fn toggle(ed: &mut Editor, kind: ListKind) {
    toggle_ed(ed, kind)
}

pub fn toggle_ed<E: Ed + ?Sized>(e: &mut E, kind: ListKind) {
    let sel = e.sel();
    let (l0, l1) = sel_lines(e, sel);
    let (a, _) = list_region(e, l0);
    let (_, b) = list_region(e, l1);
    let (a, b) = (a.min(l0), b.max(l1));
    let old = lines_of(e, a, b);
    let new = toggle_lines(&old, l0 - a, l1 - a, kind);
    let ch = lines_change(e, a, &old, &new, sel);
    apply(e, &ch);
}

/// Pure part of `toggle`: lines `i0..=i1` of `lines` are the selection; the rest is context
/// for renumbering.
pub fn toggle_lines(lines: &[String], i0: usize, i1: usize, kind: ListKind) -> Vec<String> {
    let mut new = lines.to_vec();
    let all_blank = lines[i0..=i1].iter().all(|s| blank(s));
    let targets: Vec<usize> = (i0..=i1).filter(|&i| all_blank || !blank(&lines[i])).collect();
    let all_kind = !all_blank && targets.iter().all(|&i| item(&lines[i]).and_then(|p| p.kind()) == Some(kind));
    for &i in &targets {
        new[i] = if all_kind { remove_marker(&lines[i]) } else { set_kind(&lines[i], kind) };
    }
    renumber(&mut new, &|_| false);
    new
}

fn remove_marker(line: &str) -> String {
    match item(line) {
        Some(p) => format!("{}{}", &line[..p.quote + p.indent], &line[p.len..]),
        None => line.to_string(),
    }
}

fn set_kind(line: &str, kind: ListKind) -> String {
    let (base, bullet, body) = match item(line) {
        Some(p) => {
            let b = (!p.marker.as_bytes()[0].is_ascii_digit()).then(|| p.marker.clone());
            (&line[..p.quote + p.indent], b, &line[p.len..])
        }
        None => {
            let (q, _, _) = shape(line);
            let ws = line[q..].len() - line[q..].trim_start_matches([' ', '\t']).len();
            (&line[..q + ws], None, &line[q + ws..])
        }
    };
    let bullet = bullet.unwrap_or_else(|| "-".to_string());
    match kind {
        ListKind::Bullet => format!("{base}{bullet} {body}"),
        ListKind::Numbered => format!("{base}1. {body}"),
        ListKind::Task => format!("{base}{bullet} [ ] {body}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::mock::Mock;
    use super::super::{EditCfg, on_key_ed};
    use super::*;
    use crate::api::{Key, mods};

    fn enter(m: &str) -> String {
        let mut e = Mock::new(m);
        assert!(on_key_ed(&mut e, &EditCfg::default(), Key::Enter, 0, None), "not handled: {m}");
        e.marked()
    }
    fn tab(m: &str, shift: bool) -> (bool, String) {
        let mut e = Mock::new(m);
        let h = on_key_ed(&mut e, &EditCfg::default(), Key::Tab, if shift { mods::SHIFT } else { 0 }, None);
        (h, e.marked())
    }

    #[test]
    fn prefixes() {
        let p = parse_prefix("- item").unwrap();
        assert_eq!((p.indent, p.quote, p.marker.as_str(), p.task, p.len), (0, 0, "-", None, 2));
        let p = parse_prefix("  12) x").unwrap();
        assert_eq!((p.indent, p.marker.as_str(), p.len, p.number()), (2, "12)", 6, Some(12)));
        let p = parse_prefix("> - [x] done").unwrap();
        assert_eq!((p.quote, p.marker.as_str(), p.task, p.len, p.task_at), (2, "-", Some(true), 8, 5));
        let p = parse_prefix("> > quote").unwrap();
        assert_eq!((p.quote, p.marker.as_str(), p.len), (4, "", 4));
        assert_eq!(parse_prefix("plain"), None);
        assert_eq!(parse_prefix("*emph*"), None);
        assert_eq!(parse_prefix("- - -"), None);
        assert_eq!(parse_prefix("1.5 apples"), None);
        assert!(parse_prefix("-").unwrap().is_item());
        let p = parse_prefix("- [ ]").unwrap();
        assert_eq!(p.task, Some(false));
        assert_eq!(parse_prefix("- [a] x").unwrap().task, None);
        assert_eq!(parse_prefix("- [ ] é").unwrap().len, 6);
    }

    #[test]
    fn enter_bullet() {
        assert_eq!(enter("- item|"), "- item\n- |");
        assert_eq!(enter("* a|"), "* a\n* |");
        assert_eq!(enter("  + a|"), "  + a\n  + |");
    }

    #[test]
    fn enter_mid_line_carries_rest() {
        assert_eq!(enter("- ab|cd"), "- ab\n- |cd");
        assert_eq!(enter("- ab| cd"), "- ab\n- |cd");
        assert_eq!(enter("- a«bc»d"), "- a\n- |d");
    }

    #[test]
    fn enter_numbered_renumbers() {
        assert_eq!(enter("3. a|"), "3. a\n4. |");
        assert_eq!(enter("1. a|\n2. b\n3. c"), "1. a\n2. |\n3. b\n4. c");
        assert_eq!(enter("1) a|\n2) b"), "1) a\n2) |\n3) b");
        // Nested items are left alone, the outer list keeps counting.
        assert_eq!(enter("1. a|\n   1. x\n2. b"), "1. a\n2. |\n   1. x\n3. b");
        assert_eq!(enter("9. a|"), "9. a\n10. |");
    }

    #[test]
    fn enter_task() {
        assert_eq!(enter("- [x] a|"), "- [x] a\n- [ ] |");
        assert_eq!(enter("- [ ] a|"), "- [ ] a\n- [ ] |");
        assert_eq!(enter("1. [X] a|"), "1. [X] a\n2. [ ] |");
    }

    #[test]
    fn enter_quote() {
        assert_eq!(enter("> q|"), "> q\n> |");
        assert_eq!(enter("> - a|"), "> - a\n> - |");
        assert_eq!(enter("> > 1. a|"), "> > 1. a\n> > 2. |");
        assert_eq!(enter("> |"), "|");
        assert_eq!(enter("> > |"), "> |");
        assert_eq!(enter("> - |"), "> |");
    }

    #[test]
    fn enter_empty_item_ends_list() {
        assert_eq!(enter("- a\n- |"), "- a\n|");
        assert_eq!(enter("1. a\n2. |"), "1. a\n|");
        assert_eq!(enter("- [ ] |"), "|");
    }

    #[test]
    fn enter_empty_nested_unindents() {
        assert_eq!(enter("- a\n    - |"), "- a\n- |");
        assert_eq!(enter("1. a\n   1. |"), "1. a\n2. |");
    }

    #[test]
    fn enter_inside_prefix_is_plain() {
        let mut e = Mock::new("|- a");
        assert!(!on_key_ed(&mut e, &EditCfg::default(), Key::Enter, 0, None));
        let mut e = Mock::new("- |a");
        assert!(on_key_ed(&mut e, &EditCfg::default(), Key::Enter, 0, None));
        assert_eq!(e.marked(), "- \n- |a");
    }

    #[test]
    fn enter_crlf() {
        assert_eq!(enter("- a|\r\n- b"), "- a\r\n- |\r\n- b");
        assert_eq!(enter("x\r\n1. a|"), "x\r\n1. a\r\n2. |");
    }

    #[test]
    fn enter_multibyte() {
        assert_eq!(enter("- héllo|"), "- héllo\n- |");
        assert_eq!(enter("- 日本|語"), "- 日本\n- |語");
        assert_eq!(enter("> ü|"), "> ü\n> |");
    }

    #[test]
    fn enter_one_undo_step() {
        let mut e = Mock::new("1. a|\n2. b");
        on_key_ed(&mut e, &EditCfg::default(), Key::Enter, 0, None);
        assert_eq!(e.undo_len(), 1);
        e.undo();
        assert_eq!(e.text, "1. a\n2. b");
    }

    #[test]
    fn tab_indent() {
        assert_eq!(tab("- a\n- b|", false), (true, "- a\n  - b|".into()));
        assert_eq!(tab("1. a\n2. b|", false), (true, "1. a\n   1. b|".into()));
        assert_eq!(tab("- a|", false), (true, "    - a|".into()));
        assert_eq!(tab("plain|", false), (false, "plain|".into()));
        assert_eq!(tab("- a\n  - b|", true), (true, "- a\n- b|".into()));
        assert_eq!(tab("1. a\n   1. b|\n2. c", true), (true, "1. a\n2. b|\n3. c".into()));
        assert_eq!(tab("> - a\n> - b|", false), (true, "> - a\n>   - b|".into()));
    }

    #[test]
    fn tab_moves_children() {
        assert_eq!(tab("- a\n- b|\n  - c\n- d", false), (true, "- a\n  - b|\n    - c\n- d".into()));
    }

    #[test]
    fn tab_multiline_selection() {
        assert_eq!(tab("«a\nb»", false), (true, "    «a\n    b»".into()));
        assert_eq!(tab("«    a\n  b»", true), (true, "«a\nb»".into()));
    }

    #[test]
    fn renumbering() {
        let mut v: Vec<String> = ["3. a", "1. b", "   1. x", "   5. y", "7. c", "", "8. d", "para", "1. new"].map(String::from).to_vec();
        renumber(&mut v, &|_| false);
        assert_eq!(v, ["3. a", "4. b", "   1. x", "   2. y", "5. c", "", "6. d", "para", "1. new"]);
    }

    #[test]
    fn toggles() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(toggle_lines(&s(&["a", "", "b"]), 0, 2, ListKind::Numbered), s(&["1. a", "", "2. b"]));
        assert_eq!(toggle_lines(&s(&["1. a", "2. b"]), 0, 1, ListKind::Numbered), s(&["a", "b"]));
        assert_eq!(toggle_lines(&s(&["- a", "b"]), 0, 1, ListKind::Bullet), s(&["- a", "- b"]));
        assert_eq!(toggle_lines(&s(&["* a"]), 0, 0, ListKind::Task), s(&["* [ ] a"]));
        assert_eq!(toggle_lines(&s(&["- [x] a"]), 0, 0, ListKind::Task), s(&["a"]));
        assert_eq!(toggle_lines(&s(&["- [x] a"]), 0, 0, ListKind::Numbered), s(&["1. a"]));
        assert_eq!(toggle_lines(&s(&["> a"]), 0, 0, ListKind::Bullet), s(&["> - a"]));
        assert_eq!(toggle_lines(&s(&[""]), 0, 0, ListKind::Bullet), s(&["- "]));
        assert_eq!(toggle_lines(&s(&["1. a", "b"]), 1, 1, ListKind::Numbered), s(&["1. a", "2. b"]));
    }

    #[test]
    fn toggle_keeps_caret_on_text() {
        let mut e = Mock::new("ab|c");
        toggle_ed(&mut e, ListKind::Task);
        assert_eq!(e.marked(), "- [ ] ab|c");
        toggle_ed(&mut e, ListKind::Task);
        assert_eq!(e.marked(), "ab|c");
    }
}
