//! Editing helpers on top of the source editor: formatting commands, list continuation,
//! indent/unindent, auto-pairs, task checkboxes, optional vim mode. Owned by the `helpers`
//! builder. OS-independent.
//!
//! Each edit made by one helper is one undo step (Buffer::begin_group/end_group).
//!
//! Design: the logic is written against two small traits, `TextSrc` (read-only text
//! queries) and `Ed` (text queries plus selection, edits and undo). The real `Editor` and
//! `Buffer` implement them; the unit tests use a String-backed mock. Most helpers compute a
//! `Change` (a sorted list of byte-range replacements plus the new selection) and `apply`
//! it as one undo step.
#![allow(dead_code)] // pub API wired by app.rs at integration

pub mod format;
pub mod lists;
pub mod pairs;
pub mod tasks;
pub mod vim;

use crate::api::{Command, Key, mods};
use crate::editor::buffer::Buffer;
use crate::editor::{Editor, Sel};
use std::ops::Range;

/// Helper settings (from config: editor.auto_pairs, editor.list_continue, editor.tab_width).
#[derive(Clone, Copy, Debug)]
pub struct EditCfg {
    pub auto_pairs: bool,
    pub list_continue: bool,
    pub tab_width: u8,
}

impl Default for EditCfg {
    fn default() -> EditCfg {
        EditCfg { auto_pairs: true, list_continue: true, tab_width: 4 }
    }
}

/// Keys the helpers handle before the editor's standard handling:
/// Enter (list/quote continuation; Enter on an empty item ends the list),
/// Tab / Shift+Tab inside a list item or with a multi-line selection (indent/unindent),
/// typed pair chars ( ( [ { " ` * _ ) with auto-pairs: wrap a selection, insert the
/// closing char, type over an existing closer; Backspace between an empty pair deletes both.
/// Returns true if handled (the editor must not see the key then).
pub fn on_key(ed: &mut Editor, cfg: &EditCfg, key: Key, mods: u8, typed: Option<&str>) -> bool {
    on_key_ed(ed, cfg, key, mods, typed)
}

/// Run an editing command in source mode. Handles Bold, Italic, InlineCode, Link, Strike,
/// Heading1..6, Paragraph, NumberedList, BulletList, TaskList, Quote, Indent, Unindent,
/// ToggleTask. Returns false for any other command (the app handles it).
pub fn run(ed: &mut Editor, cfg: &EditCfg, cmd: Command) -> bool {
    run_ed(ed, cfg, cmd)
}

/// `on_key` over any `Ed` (the real editor or the test mock).
pub fn on_key_ed<E: Ed + ?Sized>(e: &mut E, cfg: &EditCfg, key: Key, m: u8, typed: Option<&str>) -> bool {
    let chord = m & (mods::CTRL | mods::ALT | mods::SUPER) != 0;
    let shift = m & mods::SHIFT != 0;
    match key {
        Key::Enter if !chord => {
            if shift {
                // Shift+Enter: a plain line break, no list logic.
                let s = e.sel();
                let r = s.range();
                let l = e.line_of(r.start);
                let nl = eol(e, l);
                apply(e, &Change { edits: vec![(r.clone(), nl.to_string())], sel: Sel::caret(r.start + nl.len()) });
                return true;
            }
            lists::enter_ed(e, cfg.list_continue, cfg.tab_width)
        }
        Key::Tab if !chord => lists::tab_ed(e, if shift { -1 } else { 1 }, cfg.tab_width),
        Key::Backspace if m == 0 && cfg.auto_pairs => pairs::backspace_ed(e),
        _ => {
            if !cfg.auto_pairs || chord {
                return false;
            }
            let Some(s) = typed else { return false };
            let mut it = s.chars();
            match (it.next(), it.next()) {
                (Some(ch), None) => pairs::typed_ed(e, ch),
                _ => false,
            }
        }
    }
}

/// `run` over any `Ed`.
pub fn run_ed<E: Ed + ?Sized>(e: &mut E, cfg: &EditCfg, cmd: Command) -> bool {
    use Command as C;
    match cmd {
        C::Bold => format::toggle_inline_ed(e, "**"),
        C::Italic => format::toggle_inline_ed(e, "*"),
        C::InlineCode => format::toggle_inline_ed(e, "`"),
        C::Strike => format::toggle_inline_ed(e, "~~"),
        C::Link => format::link_ed(e),
        C::Heading1 => format::heading_ed(e, 1),
        C::Heading2 => format::heading_ed(e, 2),
        C::Heading3 => format::heading_ed(e, 3),
        C::Heading4 => format::heading_ed(e, 4),
        C::Heading5 => format::heading_ed(e, 5),
        C::Heading6 => format::heading_ed(e, 6),
        C::Paragraph => format::heading_ed(e, 0),
        C::NumberedList => lists::toggle_ed(e, lists::ListKind::Numbered),
        C::BulletList => lists::toggle_ed(e, lists::ListKind::Bullet),
        C::TaskList => lists::toggle_ed(e, lists::ListKind::Task),
        C::Quote => format::quote_ed(e),
        C::Indent => lists::indent_ed(e, 1, cfg.tab_width),
        C::Unindent => lists::indent_ed(e, -1, cfg.tab_width),
        C::ToggleTask => {
            tasks::toggle_caret_line_ed(e);
        }
        _ => return false,
    }
    true
}

// ------------------------------------------------------------------ text access traits

/// Read-only text queries the helpers need. Offsets are byte offsets on char boundaries;
/// lines follow `Buffer` (line_end is before "\n" or "\r\n").
pub trait TextSrc {
    fn len(&self) -> usize;
    fn line_count(&self) -> usize;
    fn line_of(&self, off: usize) -> usize;
    fn line_start(&self, line: usize) -> usize;
    fn line_end(&self, line: usize) -> usize;
    fn line_text(&self, line: usize) -> String;
    fn slice(&self, r: Range<usize>) -> String;
    fn char_at(&self, off: usize) -> Option<char>;
    fn char_before(&self, off: usize) -> Option<char>;
}

/// Text plus selection, edits and undo: what the helpers drive.
pub trait Ed: TextSrc {
    fn sel(&self) -> Sel;
    /// Set the selection keeping its direction (anchor and head).
    fn set_sel(&mut self, s: Sel);
    fn replace(&mut self, r: Range<usize>, s: &str);
    fn begin(&mut self);
    fn end(&mut self);
    fn seal(&mut self);
    fn undo(&mut self) -> bool;
    fn redo(&mut self) -> bool;
    fn set_block(&mut self, on: bool);
    /// Logical lines that fit in the viewport (vim page moves).
    fn page_lines(&self) -> usize;
}

impl TextSrc for Buffer {
    fn len(&self) -> usize {
        Buffer::len(self)
    }
    fn line_count(&self) -> usize {
        Buffer::line_count(self)
    }
    fn line_of(&self, off: usize) -> usize {
        Buffer::line_of(self, off)
    }
    fn line_start(&self, line: usize) -> usize {
        Buffer::line_start(self, line)
    }
    fn line_end(&self, line: usize) -> usize {
        Buffer::line_end(self, line)
    }
    fn line_text(&self, line: usize) -> String {
        Buffer::line_text(self, line)
    }
    fn slice(&self, r: Range<usize>) -> String {
        Buffer::slice(self, r)
    }
    fn char_at(&self, off: usize) -> Option<char> {
        Buffer::char_at(self, off)
    }
    fn char_before(&self, off: usize) -> Option<char> {
        Buffer::char_before(self, off)
    }
}

impl TextSrc for Editor {
    fn len(&self) -> usize {
        self.buf.len()
    }
    fn line_count(&self) -> usize {
        self.buf.line_count()
    }
    fn line_of(&self, off: usize) -> usize {
        self.buf.line_of(off)
    }
    fn line_start(&self, line: usize) -> usize {
        self.buf.line_start(line)
    }
    fn line_end(&self, line: usize) -> usize {
        self.buf.line_end(line)
    }
    fn line_text(&self, line: usize) -> String {
        self.buf.line_text(line)
    }
    fn slice(&self, r: Range<usize>) -> String {
        self.buf.slice(r)
    }
    fn char_at(&self, off: usize) -> Option<char> {
        self.buf.char_at(off)
    }
    fn char_before(&self, off: usize) -> Option<char> {
        self.buf.char_before(off)
    }
}

impl Ed for Editor {
    fn sel(&self) -> Sel {
        self.sel
    }
    fn set_sel(&mut self, s: Sel) {
        self.set_cursor(s.anchor, false);
        if !s.is_empty() {
            self.set_cursor(s.head, true);
        }
    }
    fn replace(&mut self, r: Range<usize>, s: &str) {
        self.edit(r, s);
    }
    fn begin(&mut self) {
        self.buf.begin_group();
    }
    fn end(&mut self) {
        self.buf.end_group();
    }
    fn seal(&mut self) {
        self.buf.seal();
    }
    fn undo(&mut self) -> bool {
        Editor::undo(self)
    }
    fn redo(&mut self) -> bool {
        Editor::redo(self)
    }
    fn set_block(&mut self, on: bool) {
        self.set_block_caret(on);
    }
    fn page_lines(&self) -> usize {
        let h = self.caret_rect().h.max(1);
        (self.viewport().h / h).max(1) as usize
    }
}

// ------------------------------------------------------------------ changes

/// A set of replacements (sorted by start, non-overlapping, offsets in the old text) and
/// the selection after them (offsets in the new text).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub edits: Vec<(Range<usize>, String)>,
    pub sel: Sel,
}

/// Apply a change as one undo step and set the selection.
pub fn apply<E: Ed + ?Sized>(e: &mut E, ch: &Change) {
    if !ch.edits.is_empty() {
        e.seal();
        e.begin();
        // Back to front so earlier offsets stay valid.
        for (r, s) in ch.edits.iter().rev() {
            e.replace(r.clone(), s);
        }
        e.end();
        e.seal();
    }
    e.set_sel(ch.sel);
}

/// Map an offset of the old text to the new text after `edits`. An offset at an insertion
/// point moves after the inserted text; one inside a replaced range clamps into the new text.
pub fn map_off(off: usize, edits: &[(Range<usize>, String)]) -> usize {
    let mut delta: isize = 0;
    for (r, s) in edits {
        if r.end <= off {
            delta += s.len() as isize - r.len() as isize;
        } else if r.start < off {
            return (r.start as isize + delta) as usize + (off - r.start).min(s.len());
        } else {
            break;
        }
    }
    (off as isize + delta) as usize
}

/// Line break used at `line`: "\r\n" if that line (or the first line) ends with one.
pub fn eol<T: TextSrc + ?Sized>(t: &T, line: usize) -> &'static str {
    let crlf = |l: usize| t.char_at(t.line_end(l)) == Some('\r');
    if crlf(line) || (line + 1 >= t.line_count() && line > 0 && crlf(0)) { "\r\n" } else { "\n" }
}

/// First and last line touched by the selection (a selection ending at a line start does
/// not touch that line).
pub fn sel_lines<T: TextSrc + ?Sized>(t: &T, s: Sel) -> (usize, usize) {
    let r = s.range();
    let l0 = t.line_of(r.start);
    let mut l1 = t.line_of(r.end);
    if l1 > l0 && t.line_start(l1) == r.end {
        l1 -= 1;
    }
    (l0, l1)
}

/// Byte lengths of the common prefix and (non-overlapping) common suffix of two strings,
/// on char boundaries.
fn common(a: &str, b: &str) -> (usize, usize) {
    let mut pre = 0;
    for ((i, x), y) in a.char_indices().zip(b.chars()) {
        if x != y {
            break;
        }
        pre = i + x.len_utf8();
    }
    let max = a.len().min(b.len()) - pre;
    let mut suf = 0;
    for (x, y) in a.chars().rev().zip(b.chars().rev()) {
        if x != y || suf + x.len_utf8() > max {
            break;
        }
        suf += x.len_utf8();
    }
    (pre, suf)
}

/// Change that turns the lines `first..first + old.len()` (texts `old`) into `new`
/// (same count; an entry of `new` may contain a line break to split a line). Only the
/// differing middle of each line is replaced, and the selection is mapped through.
pub fn lines_change<T: TextSrc + ?Sized>(t: &T, first: usize, old: &[String], new: &[String], sel: Sel) -> Change {
    let mut edits = Vec::new();
    for (i, (o, n)) in old.iter().zip(new).enumerate() {
        if o == n {
            continue;
        }
        let ls = t.line_start(first + i);
        let (pre, suf) = common(o, n);
        edits.push((ls + pre..ls + o.len() - suf, n[pre..n.len() - suf].to_string()));
    }
    let sel = Sel { anchor: map_off(sel.anchor, &edits), head: map_off(sel.head, &edits) };
    Change { edits, sel }
}

/// Lines `a..=b` as owned strings.
pub fn lines_of<T: TextSrc + ?Sized>(t: &T, a: usize, b: usize) -> Vec<String> {
    (a..=b).map(|l| t.line_text(l)).collect()
}

/// Is `line` inside a fenced code block (the fence state before the line is "open")?
/// Scans at most 5000 lines back for speed on huge files.
pub fn in_fence<T: TextSrc + ?Sized>(t: &T, line: usize) -> bool {
    let mut open: Option<(u8, usize)> = None;
    for l in line.saturating_sub(5000)..line {
        let s = t.line_text(l);
        open = fence_step(open, &s);
    }
    open.is_some()
}

/// Advance the fence state over one line.
pub fn fence_step(open: Option<(u8, usize)>, line: &str) -> Option<(u8, usize)> {
    let s = strip_quotes(line).trim_start();
    let b = s.as_bytes();
    let ch = match b.first() {
        Some(&c @ (b'`' | b'~')) => c,
        _ => return open,
    };
    let run = b.iter().take_while(|&&c| c == ch).count();
    if run < 3 {
        return open;
    }
    match open {
        None => {
            if ch == b'`' && s[run..].contains('`') {
                return None;
            }
            Some((ch, run))
        }
        Some((oc, on)) => {
            if oc == ch && run >= on && s[run..].trim().is_empty() {
                None
            } else {
                open
            }
        }
    }
}

/// `line` without its leading blockquote markers.
pub fn strip_quotes(line: &str) -> &str {
    let mut s = line;
    loop {
        let t = s.trim_start_matches(' ');
        if s.len() - t.len() <= 3
            && let Some(r) = t.strip_prefix('>')
        {
            s = r.strip_prefix(' ').unwrap_or(r);
            continue;
        }
        return s;
    }
}

pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

// ------------------------------------------------------------------ test mock

#[cfg(test)]
pub(crate) mod mock {
    use super::*;

    /// String-backed editor for unit tests. Undo keeps whole-text snapshots per group.
    pub struct Mock {
        pub text: String,
        pub sel: Sel,
        undo: Vec<(String, Sel)>,
        redo: Vec<(String, Sel)>,
        depth: u32,
        snap: Option<(String, Sel)>,
        pub block: bool,
        pub page: usize,
    }

    impl Mock {
        /// Text with "|" marking the caret, or "«" and "»" marking anchor and head.
        pub fn new(marked: &str) -> Mock {
            let (text, sel) = unmark(marked);
            Mock { text, sel, undo: vec![], redo: vec![], depth: 0, snap: None, block: false, page: 20 }
        }
        pub fn plain(text: &str, caret: usize) -> Mock {
            Mock { text: text.into(), sel: Sel::caret(caret), undo: vec![], redo: vec![], depth: 0, snap: None, block: false, page: 20 }
        }
        /// Text with the selection marked like `new` takes it.
        pub fn marked(&self) -> String {
            mark(&self.text, self.sel)
        }
        pub fn undo_len(&self) -> usize {
            self.undo.len()
        }
    }

    pub fn unmark(m: &str) -> (String, Sel) {
        let mut text = String::new();
        let (mut a, mut h) = (None, None);
        for c in m.chars() {
            match c {
                '|' => {
                    a = Some(text.len());
                    h = Some(text.len());
                }
                '«' => a = Some(text.len()),
                '»' => h = Some(text.len()),
                _ => text.push(c),
            }
        }
        let a = a.unwrap_or(0);
        (text, Sel { anchor: a, head: h.unwrap_or(a) })
    }

    pub fn mark(text: &str, s: Sel) -> String {
        let mut out = text.to_string();
        if s.is_empty() {
            out.insert(s.head, '|');
        } else {
            let r = s.range();
            out.insert(r.end, '»');
            out.insert(r.start, '«');
        }
        out
    }

    impl TextSrc for Mock {
        fn len(&self) -> usize {
            self.text.len()
        }
        fn line_count(&self) -> usize {
            self.text.matches('\n').count() + 1
        }
        fn line_of(&self, off: usize) -> usize {
            self.text[..off.min(self.text.len())].matches('\n').count()
        }
        fn line_start(&self, line: usize) -> usize {
            if line == 0 {
                return 0;
            }
            self.text.match_indices('\n').nth(line - 1).map_or(self.text.len(), |(i, _)| i + 1)
        }
        fn line_end(&self, line: usize) -> usize {
            let s = self.line_start(line);
            let e = self.text[s..].find('\n').map_or(self.text.len(), |i| s + i);
            if e > s && self.text.as_bytes()[e - 1] == b'\r' && e < self.text.len() { e - 1 } else { e }
        }
        fn line_text(&self, line: usize) -> String {
            self.text[self.line_start(line)..self.line_end(line)].to_string()
        }
        fn slice(&self, r: Range<usize>) -> String {
            self.text[r.start.min(self.text.len())..r.end.min(self.text.len())].to_string()
        }
        fn char_at(&self, off: usize) -> Option<char> {
            self.text.get(off..)?.chars().next()
        }
        fn char_before(&self, off: usize) -> Option<char> {
            self.text.get(..off)?.chars().next_back()
        }
    }

    impl Ed for Mock {
        fn sel(&self) -> Sel {
            self.sel
        }
        fn set_sel(&mut self, s: Sel) {
            assert!(s.anchor <= self.text.len() && s.head <= self.text.len(), "sel out of range {s:?}");
            assert!(self.text.is_char_boundary(s.anchor) && self.text.is_char_boundary(s.head));
            self.sel = s;
        }
        fn replace(&mut self, r: Range<usize>, s: &str) {
            if self.depth == 0 {
                self.undo.push((self.text.clone(), self.sel));
                self.redo.clear();
            } else if self.snap.is_none() {
                self.snap = Some((self.text.clone(), self.sel));
            }
            self.text.replace_range(r.clone(), s);
            // Keep the selection inside the text like Editor::edit does.
            let fix = |o: usize| if o >= r.end { o + s.len() - r.len() } else { o.min(r.start + s.len()) };
            self.sel = Sel { anchor: fix(self.sel.anchor), head: fix(self.sel.head) };
        }
        fn begin(&mut self) {
            self.depth += 1;
        }
        fn end(&mut self) {
            self.depth -= 1;
            if self.depth == 0
                && let Some(s) = self.snap.take()
            {
                self.undo.push(s);
                self.redo.clear();
            }
        }
        fn seal(&mut self) {}
        fn undo(&mut self) -> bool {
            let Some((t, s)) = self.undo.pop() else { return false };
            self.redo.push((std::mem::replace(&mut self.text, t), self.sel));
            self.sel = Sel::caret(s.range().start);
            true
        }
        fn redo(&mut self) -> bool {
            let Some((t, s)) = self.redo.pop() else { return false };
            self.undo.push((std::mem::replace(&mut self.text, t), self.sel));
            self.sel = Sel::caret(s.range().start.min(self.text.len()));
            true
        }
        fn set_block(&mut self, on: bool) {
            self.block = on;
        }
        fn page_lines(&self) -> usize {
            self.page
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::Mock;
    use super::*;

    fn key(m: &mut Mock, k: Key, mods: u8, typed: Option<&str>) -> bool {
        on_key_ed(m, &EditCfg::default(), k, mods, typed)
    }

    #[test]
    fn map_offsets() {
        let e = vec![(2..4, "xyz".to_string()), (6..6, "ab".to_string())];
        assert_eq!(map_off(1, &e), 1);
        assert_eq!(map_off(3, &e), 3);
        assert_eq!(map_off(4, &e), 5);
        assert_eq!(map_off(6, &e), 9);
        assert_eq!(map_off(7, &e), 10);
    }

    #[test]
    fn common_parts() {
        assert_eq!(common("- a", "- [ ] a"), (2, 1));
        assert_eq!(common("abc", "abc"), (3, 0));
        assert_eq!(common("héllo", "hállo"), (1, 3));
    }

    #[test]
    fn fences() {
        let m = Mock::plain("a\n```rust\n- x\n```\n- y", 0);
        assert!(!in_fence(&m, 1));
        assert!(in_fence(&m, 2));
        assert!(in_fence(&m, 3));
        assert!(!in_fence(&m, 4));
        let q = Mock::plain("> ~~~~\n> a\n> ~~~\n> b\n> ~~~~\nc", 0);
        assert!(in_fence(&q, 3));
        assert!(!in_fence(&q, 5));
    }

    #[test]
    fn shift_enter_plain() {
        let mut m = Mock::new("- a|b");
        assert!(key(&mut m, Key::Enter, mods::SHIFT, None));
        assert_eq!(m.marked(), "- a\n|b");
    }

    #[test]
    fn enter_in_fence_keeps_indent() {
        let mut m = Mock::new("```\n  - code|\n```");
        assert!(key(&mut m, Key::Enter, 0, None));
        assert_eq!(m.marked(), "```\n  - code\n  |\n```");
    }

    #[test]
    fn enter_plain_line_not_handled() {
        let mut m = Mock::new("hello|");
        assert!(!key(&mut m, Key::Enter, 0, None));
        let mut m = Mock::new("- a|");
        assert!(!on_key_ed(&mut m, &EditCfg { list_continue: false, ..EditCfg::default() }, Key::Enter, 0, None));
    }

    #[test]
    fn ctrl_keys_ignored() {
        let mut m = Mock::new("- a|");
        assert!(!key(&mut m, Key::Enter, mods::CTRL, None));
        assert!(!key(&mut m, Key::Char('('), mods::CTRL, Some("(")));
    }

    #[test]
    fn run_commands() {
        let cfg = EditCfg::default();
        let mut m = Mock::new("a wo|rd b");
        assert!(run_ed(&mut m, &cfg, Command::Bold));
        assert_eq!(m.text, "a **word** b");
        assert!(run_ed(&mut m, &cfg, Command::Heading2));
        assert_eq!(m.text, "## a **word** b");
        assert!(!run_ed(&mut m, &cfg, Command::Save));
        assert!(run_ed(&mut m, &cfg, Command::Paragraph));
        assert_eq!(m.text, "a **word** b");
        assert!(run_ed(&mut m, &cfg, Command::TaskList));
        assert_eq!(m.text, "- [ ] a **word** b");
        assert!(run_ed(&mut m, &cfg, Command::ToggleTask));
        assert_eq!(m.text, "- [x] a **word** b");
        assert!(run_ed(&mut m, &cfg, Command::Indent));
        assert_eq!(m.text, "    - [x] a **word** b");
        assert!(run_ed(&mut m, &cfg, Command::Unindent));
        assert_eq!(m.text, "- [x] a **word** b");
        assert!(run_ed(&mut m, &cfg, Command::Quote));
        assert_eq!(m.text, "> - [x] a **word** b");
    }

    #[test]
    fn one_undo_step_per_helper() {
        let cfg = EditCfg::default();
        let mut m = Mock::new("«a\nb\nc»");
        run_ed(&mut m, &cfg, Command::NumberedList);
        assert_eq!(m.text, "1. a\n2. b\n3. c");
        assert_eq!(m.undo_len(), 1);
        m.undo();
        assert_eq!(m.text, "a\nb\nc");
    }

    #[test]
    fn crlf_eol() {
        let m = Mock::plain("a\r\nb", 0);
        assert_eq!(eol(&m, 0), "\r\n");
        assert_eq!(eol(&m, 1), "\r\n");
        let m = Mock::plain("a\nb", 0);
        assert_eq!(eol(&m, 1), "\n");
    }
}
