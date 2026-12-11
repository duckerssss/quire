//! Source text buffer: a rope (ropey) with grouped undo/redo, a saved-version marker and an
//! edit log for incremental reparse. Owned by the `editor` builder. OS-independent.

use crate::api::TextEdit;
use std::ops::Range;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

/// One replacement inside an undo step: `old` at `start` was replaced by `new`.
struct Rec {
    start: usize,
    old: String,
    new: String,
}

/// How the last step may grow with the next edit.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Merge {
    /// Closed: the next edit starts a new step.
    No,
    /// Typing: single-char inserts continuing at the end of the last insert.
    Typing,
    /// One small delete; becomes Back or Fwd once a second delete merges.
    Del,
    /// Backspace (deleting towards the start) or forward delete.
    Back,
    Fwd,
}

/// One undo step: the replacements in the order they were applied.
struct Step {
    /// Unique id (never reused), so "dirty" survives undo/redo and merges.
    id: u64,
    recs: Vec<Rec>,
    /// Selection (anchor..head, start may exceed end) before the step.
    sel_before: Option<Range<usize>>,
    merge: Merge,
}

/// Line edit for the editor's layout caches: lines `l0..=old_l1` of the old text became
/// lines `l0..=new_l1` of the new text. Widened by one char on each side so a CR/LF pair
/// joined or split by the edit is covered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineEdit {
    pub l0: usize,
    pub old_l1: usize,
    pub new_l1: usize,
    pub edit: TextEdit,
}

/// All offsets are byte offsets into the UTF-8 text and always on char boundaries.
pub struct Buffer {
    rope: ropey::Rope,
    /// Bumped on every change (edit, undo, redo).
    version: u64,
    saved_version: u64,
    /// Edits since the last take_edits(), for md::incr::reparse.
    edits: Vec<TextEdit>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    next_id: u64,
    /// Id of the newest step at the last save (0 = the initial text).
    saved_id: u64,
    group_depth: u32,
    /// Inside a group: the group's step has been started.
    group_open: bool,
    /// Selection noted by the editor before the next edit.
    sel_hint: Option<Range<usize>>,
    /// Line edits not yet seen by the editor's layout.
    line_edits: Vec<LineEdit>,
}

impl Buffer {
    /// Build from text. 4.4 MB must take < 15 ms (ropey builds ~1 GB/s).
    pub fn new(text: &str) -> Buffer {
        Buffer {
            rope: ropey::Rope::from_str(text),
            version: 0,
            saved_version: 0,
            edits: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            next_id: 1,
            saved_id: 0,
            group_depth: 0,
            group_open: false,
            sel_hint: None,
            line_edits: Vec::new(),
        }
    }
    pub fn len(&self) -> usize {
        self.rope.len_bytes()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Whole text (allocates; for save, export, full reparse).
    pub fn text(&self) -> String {
        let mut s = String::with_capacity(self.len());
        for c in self.rope.chunks() {
            s.push_str(c);
        }
        s
    }
    /// Text of a byte range (clamped to the buffer, snapped to char boundaries).
    pub fn slice(&self, r: Range<usize>) -> String {
        let r = self.clamp(r);
        let mut s = String::with_capacity(r.len());
        self.slice_into(r, &mut s);
        s
    }
    /// Append the text of a byte range to `out` (no allocation once `out` has capacity).
    pub fn slice_into(&self, r: Range<usize>, out: &mut String) {
        let r = self.clamp(r);
        for c in self.rope.byte_slice(r).chunks() {
            out.push_str(c);
        }
    }
    /// Iterate the text as string chunks (no allocation).
    pub fn chunks(&self) -> impl Iterator<Item = &str> + '_ {
        self.rope.chunks()
    }
    /// Number of logical lines (a trailing '\n' starts a new, empty last line).
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }
    /// Line containing byte `off` (off == len() is on the last line).
    pub fn line_of(&self, off: usize) -> usize {
        self.rope.byte_to_line(off.min(self.len()))
    }
    /// Byte offset of the start of `line`.
    pub fn line_start(&self, line: usize) -> usize {
        if line >= self.line_count() {
            return self.len();
        }
        self.rope.line_to_byte(line)
    }
    /// Byte offset of the end of `line`, before its '\n' (or "\r\n").
    pub fn line_end(&self, line: usize) -> usize {
        let n = self.line_count();
        if line + 1 >= n {
            return self.len();
        }
        let next = self.rope.line_to_byte(line + 1);
        let start = self.rope.line_to_byte(line);
        // Strip the line break (any break ropey counts: LF, CRLF, CR, NEL, LS, PS, VT, FF).
        let mut end = next;
        if let Some(c) = self.char_before(end) {
            end -= c.len_utf8();
            if c == '\n' && end > start && self.rope.byte(end - 1) == b'\r' {
                end -= 1;
            }
        }
        end.max(start)
    }
    /// Text of `line` without its line break.
    pub fn line_text(&self, line: usize) -> String {
        let mut s = String::new();
        self.line_into(line, &mut s);
        s
    }
    /// Text of `line` without its line break, written into `out` (cleared first).
    pub fn line_into(&self, line: usize, out: &mut String) {
        out.clear();
        let a = self.line_start(line);
        let b = self.line_end(line);
        self.slice_into(a..b, out);
    }
    /// The file's line break: "\r\n" if the first line ends with CRLF, else "\n".
    pub fn line_break(&self) -> &'static str {
        if self.line_count() > 1 {
            let e = self.line_end(0);
            if self.len() > e && self.rope.byte(e) == b'\r' && e + 1 < self.len() && self.rope.byte(e + 1) == b'\n' {
                return "\r\n";
            }
        }
        "\n"
    }
    pub fn char_at(&self, off: usize) -> Option<char> {
        if off >= self.len() {
            return None;
        }
        self.rope.get_char(self.rope.byte_to_char(off))
    }
    pub fn char_before(&self, off: usize) -> Option<char> {
        let off = off.min(self.len());
        if off == 0 {
            return None;
        }
        let ci = self.rope.byte_to_char(off);
        // byte_to_char floors, so an offset inside a char points at that char.
        let ci = if self.rope.char_to_byte(ci) == off { ci - 1 } else { ci };
        self.rope.get_char(ci)
    }
    /// Previous / next grapheme cluster boundary (unicode-segmentation).
    pub fn prev_grapheme(&self, off: usize) -> usize {
        let len = self.len();
        let off = self.snap(off.min(len));
        if off == 0 {
            return 0;
        }
        let (mut chunk, mut cstart, _, _) = self.rope.chunk_at_byte(off);
        // chunk_at_byte(off) at a chunk boundary returns the chunk starting at off; the
        // cursor needs the chunk that contains off - 1.
        if cstart == off {
            let (c, s, _, _) = self.rope.chunk_at_byte(off - 1);
            chunk = c;
            cstart = s;
        }
        let mut gc = GraphemeCursor::new(off, len, true);
        loop {
            match gc.prev_boundary(chunk, cstart) {
                Ok(None) => return 0,
                Ok(Some(n)) => return n,
                Err(GraphemeIncomplete::PrevChunk) => {
                    let (c, s, _, _) = self.rope.chunk_at_byte(cstart - 1);
                    chunk = c;
                    cstart = s;
                }
                Err(GraphemeIncomplete::PreContext(n)) => {
                    let (c, s, _, _) = self.rope.chunk_at_byte(n - 1);
                    gc.provide_context(c, s);
                }
                Err(_) => return self.prev_char(off),
            }
        }
    }
    pub fn next_grapheme(&self, off: usize) -> usize {
        let len = self.len();
        let off = self.snap(off.min(len));
        if off >= len {
            return len;
        }
        let (mut chunk, mut cstart, _, _) = self.rope.chunk_at_byte(off);
        let mut gc = GraphemeCursor::new(off, len, true);
        loop {
            match gc.next_boundary(chunk, cstart) {
                Ok(None) => return len,
                Ok(Some(n)) => return n,
                Err(GraphemeIncomplete::NextChunk) => {
                    cstart += chunk.len();
                    let (c, s, _, _) = self.rope.chunk_at_byte(cstart);
                    chunk = c;
                    cstart = s;
                }
                Err(GraphemeIncomplete::PreContext(n)) => {
                    let (c, s, _, _) = self.rope.chunk_at_byte(n - 1);
                    gc.provide_context(c, s);
                }
                Err(_) => return self.next_char(off),
            }
        }
    }
    fn prev_char(&self, off: usize) -> usize {
        self.char_before(off).map_or(0, |c| off - c.len_utf8())
    }
    fn next_char(&self, off: usize) -> usize {
        self.char_at(off).map_or(self.len(), |c| off + c.len_utf8())
    }
    /// Start of the word at or before `off` / end of the word at or after `off`
    /// (Ctrl+Left/Right, double-click). Words are alphanumeric runs plus '_' and '\''.
    /// Ctrl+Left skips whitespace, then a run of word chars or a run of punctuation.
    pub fn word_start(&self, off: usize) -> usize {
        let off = self.snap(off.min(self.len()));
        let mut it = self.rope.chars_at(self.rope.byte_to_char(off));
        let mut pos = off;
        let mut class = None;
        while let Some(c) = it.prev() {
            let k = char_class(c);
            match class {
                None if k == 0 => {}
                None => class = Some(k),
                Some(cl) if cl != k => break,
                Some(_) => {}
            }
            pos -= c.len_utf8();
        }
        pos
    }
    pub fn word_end(&self, off: usize) -> usize {
        let off = self.snap(off.min(self.len()));
        let mut it = self.rope.chars_at(self.rope.byte_to_char(off));
        let mut pos = off;
        let mut class = None;
        for c in it.by_ref() {
            let k = char_class(c);
            match class {
                None if k == 0 => {}
                None => class = Some(k),
                Some(cl) if cl != k => break,
                Some(_) => {}
            }
            pos += c.len_utf8();
        }
        pos
    }
    /// Range of the word (or whitespace / punctuation run) around `off`, for double-click.
    pub fn word_at(&self, off: usize) -> Range<usize> {
        let off = self.snap(off.min(self.len()));
        let ci = self.rope.byte_to_char(off);
        let Some(c) = self.rope.get_char(ci).or_else(|| self.char_before(off)) else { return off..off };
        let k = char_class(c);
        if is_break(c) {
            return off..off;
        }
        let mut a = off;
        let mut it = self.rope.chars_at(ci);
        while let Some(p) = it.prev() {
            if char_class(p) != k || is_break(p) {
                break;
            }
            a -= p.len_utf8();
        }
        let mut b = off;
        for n in self.rope.chars_at(ci) {
            if char_class(n) != k || is_break(n) {
                break;
            }
            b += n.len_utf8();
        }
        a..b
    }

    /// Note the selection (anchor..head) before the next edit, for undo.
    pub fn note_selection(&mut self, sel: Range<usize>) {
        self.sel_hint = Some(sel);
    }

    /// Replace `r` with `s`. Records undo (merged with the previous edit when it continues
    /// typing at the same spot, or when inside a group) and appends to the edit log.
    pub fn replace(&mut self, r: Range<usize>, s: &str) -> TextEdit {
        let r = self.clamp(r);
        let old = self.slice(r.clone());
        let e = self.apply(r.start, r.end, s);
        self.record(r.start, old, s);
        e
    }

    /// Apply one replacement to the rope, log it, bump the version.
    fn apply(&mut self, start: usize, end: usize, s: &str) -> TextEdit {
        let len = self.len();
        let w0 = self.prev_char(start);
        let w1 = if end < len { self.next_char(end) } else { len };
        let l0 = self.rope.byte_to_line(w0);
        let old_l1 = self.rope.byte_to_line(w1);
        let c0 = self.rope.byte_to_char(start);
        let c1 = self.rope.byte_to_char(end);
        if c1 > c0 {
            self.rope.remove(c0..c1);
        }
        if !s.is_empty() {
            self.rope.insert(c0, s);
        }
        let new_end = start + s.len();
        let nlen = self.len();
        let nw1 = if new_end < nlen { self.next_char(new_end) } else { nlen };
        let new_l1 = self.rope.byte_to_line(nw1);
        let e = TextEdit { start, old_end: end, new_end };
        self.edits.push(e);
        self.line_edits.push(LineEdit { l0, old_l1, new_l1, edit: e });
        self.version += 1;
        e
    }

    /// Add a replacement to the undo history, merging where allowed.
    fn record(&mut self, start: usize, old: String, new: &str) {
        self.redo.clear();
        let sel = self.sel_hint.take();
        if self.group_depth > 0 {
            if self.group_open {
                if let Some(st) = self.undo.last_mut() {
                    st.recs.push(Rec { start, old, new: new.to_owned() });
                    return;
                }
            }
            self.group_open = true;
            self.push_step(Rec { start, old, new: new.to_owned() }, sel, Merge::No);
            return;
        }
        let one_char = |s: &str| s.chars().count() == 1;
        let kind = if old.is_empty() && one_char(new) && !new.contains(['\n', '\r']) {
            Merge::Typing
        } else if new.is_empty() && !old.is_empty() && old.chars().count() <= 4 && !old.contains(['\n', '\r']) {
            // Single grapheme deletes (a grapheme can be several chars).
            Merge::Del
        } else {
            Merge::No
        };
        if let Some(st) = self.undo.last_mut() {
            let last = st.recs.last_mut().expect("steps are never empty");
            match (st.merge, kind) {
                (Merge::Typing, Merge::Typing) if last.start + last.new.len() == start => {
                    let prev_ws = last.new.chars().next_back().is_some_and(char::is_whitespace);
                    let ws = new.chars().next().is_some_and(char::is_whitespace);
                    if !(prev_ws && !ws) {
                        last.new.push_str(new);
                        return;
                    }
                }
                (Merge::Del | Merge::Back, Merge::Del) if last.new.is_empty() && start + old.len() == last.start => {
                    // Backspace: the deleted text is just before the previous one.
                    let ws = old.chars().all(char::is_whitespace);
                    let prev_ws = last.old.chars().next().is_some_and(char::is_whitespace);
                    if !(prev_ws && !ws) {
                        last.old.insert_str(0, &old);
                        last.start = start;
                        st.merge = Merge::Back;
                        return;
                    }
                }
                (Merge::Del | Merge::Fwd, Merge::Del) if last.new.is_empty() && start == last.start => {
                    // Forward delete at the same spot.
                    let ws = old.chars().all(char::is_whitespace);
                    let prev_ws = last.old.chars().next_back().is_some_and(char::is_whitespace);
                    if !(prev_ws && !ws) {
                        last.old.push_str(&old);
                        st.merge = Merge::Fwd;
                        return;
                    }
                }
                _ => {}
            }
        }
        self.push_step(Rec { start, old, new: new.to_owned() }, sel, kind);
    }

    fn push_step(&mut self, rec: Rec, sel: Option<Range<usize>>, merge: Merge) {
        let id = self.next_id;
        self.next_id += 1;
        self.undo.push(Step { id, recs: vec![rec], sel_before: sel, merge });
    }

    /// Group the following edits into one undo step until the matching end_group. Nests.
    pub fn begin_group(&mut self) {
        if self.group_depth == 0 {
            self.group_open = false;
            self.seal();
        }
        self.group_depth += 1;
    }
    pub fn end_group(&mut self) {
        self.group_depth = self.group_depth.saturating_sub(1);
        if self.group_depth == 0 {
            self.group_open = false;
        }
    }
    /// Stop merging typing into the current undo step (caret moved, focus changed).
    pub fn seal(&mut self) {
        if let Some(st) = self.undo.last_mut() {
            st.merge = Merge::No;
        }
    }
    /// Undo one step. Returns the selection to restore (the range the step covered, as it
    /// was before the step), or None if there is nothing to undo. When the editor noted a
    /// selection before the step, that is returned as anchor..head (start may be > end).
    pub fn undo(&mut self) -> Option<Range<usize>> {
        self.end_all_groups();
        let st = self.undo.pop()?;
        let mut hull: Option<Range<usize>> = None;
        for r in st.recs.iter().rev() {
            self.apply(r.start, r.start + r.new.len(), &r.old);
            hull = Some(grow_hull(hull, r.start, r.new.len(), r.old.len()));
        }
        let ret = st.sel_before.clone().filter(|s| s.start.max(s.end) <= self.len()).or(hull);
        self.redo.push(st);
        ret
    }
    /// Redo one step. Returns the range the step's new text covers.
    pub fn redo(&mut self) -> Option<Range<usize>> {
        self.end_all_groups();
        let mut st = self.redo.pop()?;
        let mut hull: Option<Range<usize>> = None;
        for r in &st.recs {
            self.apply(r.start, r.start + r.old.len(), &r.new);
            hull = Some(grow_hull(hull, r.start, r.old.len(), r.new.len()));
        }
        st.merge = Merge::No;
        self.undo.push(st);
        hull
    }
    fn end_all_groups(&mut self) {
        self.group_depth = 0;
        self.group_open = false;
        self.seal();
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    pub fn version(&self) -> u64 {
        self.version
    }
    /// Unsaved changes (undoing back to the saved state clears it).
    pub fn is_dirty(&self) -> bool {
        self.undo.last().map_or(0, |s| s.id) != self.saved_id
    }
    pub fn mark_saved(&mut self) {
        self.seal();
        // A group still open would keep adding to the saved step: start a new one.
        self.group_open = false;
        self.saved_id = self.undo.last().map_or(0, |s| s.id);
        self.saved_version = self.version;
    }
    /// Edits since the last call, in order (for md::incr::reparse).
    pub fn take_edits(&mut self) -> Vec<TextEdit> {
        std::mem::take(&mut self.edits)
    }
    /// Line edits since the last call, in order (for the editor's layout caches).
    pub fn take_line_edits(&mut self, out: &mut Vec<LineEdit>) {
        out.clear();
        out.append(&mut self.line_edits);
    }
    /// Words (whitespace-separated runs containing an alphanumeric char).
    /// A byte scan over the chunks: non-ASCII bytes count as letters.
    pub fn word_count(&self) -> usize {
        // 0 = space, 1 = letter/digit (or non-ASCII), 2 = other.
        const fn table() -> [u8; 256] {
            let mut t = [2u8; 256];
            let mut i = 0;
            while i < 256 {
                let c = i as u8;
                t[i] = if c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' || c == 0x0b || c == 0x0c {
                    0
                } else if c.is_ascii_alphanumeric() || c >= 0x80 {
                    1
                } else {
                    2
                };
                i += 1;
            }
            t
        }
        static T: [u8; 256] = table();
        let mut n = 0usize;
        // in_word: inside a non-space run; alnum: that run has a letter or digit.
        let mut in_word = false;
        let mut alnum = false;
        for ch in self.rope.chunks() {
            for &b in ch.as_bytes() {
                let k = T[b as usize];
                if k == 0 {
                    n += (in_word & alnum) as usize;
                    in_word = false;
                    alnum = false;
                } else {
                    in_word = true;
                    alnum |= k == 1;
                }
            }
        }
        n + (in_word & alnum) as usize
    }

    /// Clamp a range into the buffer and snap both ends down to char boundaries.
    fn clamp(&self, r: Range<usize>) -> Range<usize> {
        let len = self.len();
        let a = self.snap(r.start.min(len));
        let b = self.snap(r.end.min(len)).max(a);
        a..b
    }
    /// Snap a byte offset down to a char boundary.
    pub fn snap(&self, off: usize) -> usize {
        let off = off.min(self.len());
        self.rope.char_to_byte(self.rope.byte_to_char(off))
    }
}

/// Grow the covered range `hull` by an edit at `start` that replaced `removed` bytes with
/// `inserted` bytes (hull positions after the edit shift by the size change).
fn grow_hull(hull: Option<Range<usize>>, start: usize, removed: usize, inserted: usize) -> Range<usize> {
    let shift = |p: usize| {
        if p >= start + removed {
            p + inserted - removed
        } else {
            p.min(start + inserted)
        }
    };
    match hull {
        None => start..start + inserted,
        Some(h) => shift(h.start).min(start)..shift(h.end).max(start + inserted),
    }
}

/// 0 = whitespace, 1 = word char, 2 = punctuation / other.
fn char_class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' || c == '\'' {
        1
    } else {
        2
    }
}

fn is_break(c: char) -> bool {
    c == '\n' || c == '\r'
}

/// Grapheme clusters of `s` (extended), for caret movement.
#[allow(dead_code)] // kept from the skeleton for callers that segment plain strings
fn graphemes(s: &str) -> unicode_segmentation::Graphemes<'_> {
    unicode_segmentation::UnicodeSegmentation::graphemes(s, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typ(b: &mut Buffer, at: usize, s: &str) -> usize {
        let mut p = at;
        for c in s.chars() {
            let mut t = [0u8; 4];
            b.replace(p..p, c.encode_utf8(&mut t));
            p += c.len_utf8();
        }
        p
    }

    #[test]
    fn undo_merges_typing_and_breaks_at_words() {
        let mut b = Buffer::new("");
        typ(&mut b, 0, "hello world");
        assert_eq!(b.text(), "hello world");
        assert!(b.is_dirty());
        // "world" is its own step (whitespace -> word transition breaks the merge).
        assert_eq!(b.undo(), Some(6..6));
        assert_eq!(b.text(), "hello ");
        assert_eq!(b.undo(), Some(0..0));
        assert_eq!(b.text(), "");
        assert!(!b.is_dirty());
        assert_eq!(b.undo(), None);
        assert_eq!(b.redo(), Some(0..6));
        assert_eq!(b.redo(), Some(6..11));
        assert_eq!(b.text(), "hello world");
        assert_eq!(b.redo(), None);
    }

    #[test]
    fn seal_and_groups() {
        let mut b = Buffer::new("abc");
        typ(&mut b, 3, "de");
        b.seal();
        typ(&mut b, 5, "fg");
        assert_eq!(b.text(), "abcdefg");
        b.undo();
        assert_eq!(b.text(), "abcde");
        b.redo();
        b.begin_group();
        b.replace(0..1, "X");
        b.begin_group();
        b.replace(6..7, "Y");
        b.end_group();
        b.replace(3..3, "--");
        b.end_group();
        assert_eq!(b.text(), "Xbc--defY");
        let r = b.undo();
        assert_eq!(b.text(), "abcdefg");
        assert_eq!(r, Some(0..7));
        b.redo();
        assert_eq!(b.text(), "Xbc--defY");
        // A typed char after a group is a new step.
        typ(&mut b, 9, "z");
        b.undo();
        assert_eq!(b.text(), "Xbc--defY");
    }

    #[test]
    fn deletes_merge() {
        let mut b = Buffer::new("one two three");
        // Backspace x3 from the end.
        for _ in 0..3 {
            let l = b.len();
            b.replace(l - 1..l, "");
        }
        assert_eq!(b.text(), "one two th");
        // Forward delete x2 at 4.
        b.replace(4..5, "");
        b.replace(4..5, "");
        assert_eq!(b.text(), "one o th");
        b.undo();
        assert_eq!(b.text(), "one two th");
        b.undo();
        assert_eq!(b.text(), "one two three");
    }

    #[test]
    fn dirty_after_undo_to_save() {
        let mut b = Buffer::new("x");
        typ(&mut b, 1, "ab");
        b.mark_saved();
        assert!(!b.is_dirty());
        typ(&mut b, 3, "c");
        assert!(b.is_dirty());
        b.undo();
        assert_eq!(b.text(), "xab");
        assert!(!b.is_dirty());
        b.undo();
        assert!(b.is_dirty());
        b.redo();
        assert!(!b.is_dirty());
        // A new edit after undoing past the save makes the saved state unreachable.
        b.undo();
        typ(&mut b, 1, "q");
        assert!(b.is_dirty());
    }

    #[test]
    fn sel_hint_restored() {
        let mut b = Buffer::new("hello");
        b.note_selection(4..1);
        b.replace(1..4, "");
        assert_eq!(b.undo(), Some(4..1));
    }

    #[test]
    fn graphemes_combining_and_zwj() {
        // e + combining acute, family emoji (ZWJ sequence), flag, CRLF.
        let s = "ae\u{301}b👨\u{200d}👩\u{200d}👧c🇸🇪\r\nz";
        let b = Buffer::new(s);
        let mut fwd = vec![0];
        let mut p = 0;
        while p < b.len() {
            p = b.next_grapheme(p);
            fwd.push(p);
        }
        let expect: Vec<usize> = {
            let mut v = vec![0];
            let mut acc = 0;
            for g in graphemes(s) {
                acc += g.len();
                v.push(acc);
            }
            v
        };
        assert_eq!(fwd, expect);
        let mut back = vec![b.len()];
        let mut p = b.len();
        while p > 0 {
            p = b.prev_grapheme(p);
            back.push(p);
        }
        back.reverse();
        assert_eq!(back, expect);
        // e + accent is one cluster, CRLF too.
        assert_eq!(b.next_grapheme(1), 4);
        let cr = s.find('\r').unwrap();
        assert_eq!(b.next_grapheme(cr), cr + 2);
    }

    #[test]
    fn graphemes_across_chunks() {
        // Long text so ropey splits it into several chunks.
        let unit = "x👨\u{200d}👩\u{200d}👧e\u{301}";
        let s = unit.repeat(2000);
        let b = Buffer::new(&s);
        let mut p = 0;
        let mut n = 0;
        while p < b.len() {
            p = b.next_grapheme(p);
            n += 1;
        }
        assert_eq!(n, 6000);
        let mut n = 0;
        while p > 0 {
            p = b.prev_grapheme(p);
            n += 1;
        }
        assert_eq!(n, 6000);
    }

    #[test]
    fn word_moves() {
        let b = Buffer::new("foo_bar, don't  stop.");
        assert_eq!(b.word_end(0), 7);
        assert_eq!(b.word_end(7), 8);
        assert_eq!(b.word_end(8), 14);
        assert_eq!(b.word_start(14), 9);
        assert_eq!(b.word_start(9), 7);
        assert_eq!(b.word_start(7), 0);
        assert_eq!(b.word_start(b.len()), 20);
        assert_eq!(b.word_at(10), 9..14);
        assert_eq!(b.word_at(2), 0..7);
    }

    #[test]
    fn lines_crlf_and_trailing_newline() {
        let b = Buffer::new("ab\r\ncd\n\nef\n");
        assert_eq!(b.line_count(), 5);
        assert_eq!(b.line_text(0), "ab");
        assert_eq!(b.line_end(0), 2);
        assert_eq!(b.line_start(1), 4);
        assert_eq!(b.line_text(1), "cd");
        assert_eq!(b.line_text(2), "");
        assert_eq!(b.line_text(3), "ef");
        assert_eq!(b.line_text(4), "");
        assert_eq!(b.line_start(4), b.len());
        assert_eq!(b.line_of(b.len()), 4);
        assert_eq!(b.line_of(3), 0);
        assert_eq!(b.line_break(), "\r\n");
        assert_eq!(Buffer::new("a\nb").line_break(), "\n");
        let e = Buffer::new("");
        assert_eq!(e.line_count(), 1);
        assert_eq!(e.line_text(0), "");
    }

    #[test]
    fn edit_log_and_version() {
        let mut b = Buffer::new("abc");
        let v = b.version();
        let e = b.replace(1..2, "XY");
        assert_eq!(e, TextEdit { start: 1, old_end: 2, new_end: 3 });
        assert!(b.version() > v);
        b.undo();
        let log = b.take_edits();
        assert_eq!(log.len(), 2);
        assert_eq!(log[1], TextEdit { start: 1, old_end: 3, new_end: 2 });
        assert!(b.take_edits().is_empty());
        // Replace snaps into char boundaries.
        let mut u = Buffer::new("é");
        u.replace(1..2, "x");
        assert_eq!(u.text(), "x");
    }

    #[test]
    fn word_count_basic() {
        assert_eq!(Buffer::new("Hello, world! -- ** 42 ok\n\nnext").word_count(), 5);
        assert_eq!(Buffer::new("").word_count(), 0);
        assert_eq!(Buffer::new("  héllo  ").word_count(), 1);
    }

    #[test]
    #[ignore] // timing: cargo test --release -- --ignored buffer_perf
    fn buffer_perf() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/bible.md")).unwrap();
        let t = std::time::Instant::now();
        let mut b = Buffer::new(&src);
        let tn = t.elapsed();
        let t = std::time::Instant::now();
        let w = b.word_count();
        let tw = t.elapsed();
        let t = std::time::Instant::now();
        for i in 0..1000 {
            let p = (i * 4099) % b.len();
            let p = b.snap(p);
            b.replace(p..p, "x");
        }
        let tr = t.elapsed();
        println!("new {tn:?} word_count {w} in {tw:?} 1000 replaces {tr:?}");
        assert!(tn.as_millis() < 15);
        assert!(tw.as_millis() < 5);
    }
}
