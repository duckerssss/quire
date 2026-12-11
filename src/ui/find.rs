//! Find / replace bar (both modes): query field, replace field, case and whole-word
//! toggles, "n of m", next/prev/replace/replace-all buttons. Also the plain-text search
//! used by the editor. Owned by the `ui` builder.

use super::field::TextField;
use super::kit::{self, Fonts};
use crate::api::{mods, FindReq, Key, Rect, Theme, UiAction};
use crate::gfx::Canvas;
use crate::text::Text;
use memchr::memmem;
use std::ops::Range;

/// All non-overlapping matches of req.query in `hay` (byte ranges), honoring case and
/// whole-word. Empty query = no matches. Must scan 4.4 MB in < 30 ms (memchr/memmem).
pub fn search(hay: &str, req: &FindReq) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if req.query.is_empty() {
        return out;
    }
    let word_ok = |r: &Range<usize>| !req.word || is_whole_word(hay, r);
    if req.case {
        scan(hay.as_bytes(), req.query.as_bytes(), &mut out, word_ok);
    } else if req.query.is_ascii() {
        // ASCII query: compare against an ASCII-lowercased copy. Non-ASCII bytes are left
        // as they are, so offsets match and an ASCII needle only matches ASCII text.
        let lower = hay.as_bytes().to_ascii_lowercase();
        let needle = req.query.as_bytes().to_ascii_lowercase();
        scan(&lower, &needle, &mut out, word_ok);
    } else {
        search_fold(hay, &req.query, &mut out, word_ok);
    }
    out
}

/// memmem scan that restarts one byte later when a candidate fails the word check, so
/// rejected candidates do not hide later overlapping ones.
fn scan(hay: &[u8], needle: &[u8], out: &mut Vec<Range<usize>>, ok: impl Fn(&Range<usize>) -> bool) {
    let finder = memmem::Finder::new(needle);
    let mut pos = 0;
    while pos <= hay.len() {
        let Some(i) = finder.find(&hay[pos..]) else { break };
        let r = pos + i..pos + i + needle.len();
        if ok(&r) {
            pos = r.end;
            out.push(r);
        } else {
            pos = r.start + 1;
        }
    }
}

/// Case-insensitive search for a non-ASCII query: compare lowercased characters.
fn search_fold(hay: &str, query: &str, out: &mut Vec<Range<usize>>, ok: impl Fn(&Range<usize>) -> bool) {
    let q: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let Some(&first) = q.first() else { return };
    let mut it = hay.char_indices();
    let mut skip_to = 0;
    while let Some((i, ch)) = it.next() {
        if i < skip_to {
            continue;
        }
        // Quick reject on the first character.
        let mut lc = ch.to_lowercase();
        if lc.next() != Some(first) {
            continue;
        }
        if let Some(end) = match_fold(hay, i, &q) {
            let r = i..end;
            if ok(&r) {
                skip_to = end;
                out.push(r);
            }
        }
    }
}

/// If the lowercased characters of hay starting at `at` begin with `q`, the end offset.
fn match_fold(hay: &str, at: usize, q: &[char]) -> Option<usize> {
    let mut qi = 0;
    for (i, ch) in hay[at..].char_indices() {
        for l in ch.to_lowercase() {
            if qi >= q.len() || q[qi] != l {
                return None;
            }
            qi += 1;
        }
        if qi == q.len() {
            return Some(at + i + ch.len_utf8());
        }
    }
    None
}

/// Cheap content hash to detect query edits without keeping a copy.
fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

fn is_whole_word(hay: &str, r: &Range<usize>) -> bool {
    let before = hay[..r.start].chars().next_back();
    let after = hay[r.end..].chars().next();
    !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
}

// ------------------------------------------------------------------ the bar

/// Height of one row of the bar, logical px.
pub const ROW_H: f32 = 34.0;

#[derive(Default)]
pub struct FindBar {
    pub open: bool,
    pub replace: bool,
    pub focused: bool,
    pub query: TextField,
    pub repl: TextField,
    /// The replace field has the keyboard (else the query field).
    pub in_repl: bool,
    pub case: bool,
    pub word: bool,
    /// (current match, total) from set_find_count; None = not searched yet.
    pub count: Option<(Option<usize>, usize)>,
    count_text: String,
}

/// Clickable parts of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Query,
    Repl,
    Case,
    Word,
    Prev,
    Next,
    Close,
    ReplaceOne,
    ReplaceAll,
}

pub struct Geom {
    pub query: Rect,
    pub repl: Rect,
    pub case: Rect,
    pub word: Rect,
    pub count: Rect,
    pub prev: Rect,
    pub next: Rect,
    pub close: Rect,
    pub one: Rect,
    pub all: Rect,
}

impl FindBar {
    pub fn height(&self) -> f32 {
        if self.replace { ROW_H * 2.0 } else { ROW_H }
    }

    pub fn req(&self, dir: i8) -> FindReq {
        FindReq { query: self.query.text.clone(), replace: self.repl.text.clone(), case: self.case, word: self.word, dir }
    }

    pub fn set_count(&mut self, cur: Option<usize>, total: usize) {
        self.count = Some((cur, total));
        self.count_text.clear();
        use std::fmt::Write;
        if total == 0 {
            self.count_text.push_str("No results");
        } else if let Some(c) = cur {
            let _ = write!(self.count_text, "{} of {}", c + 1, total);
        } else {
            let _ = write!(self.count_text, "{total} matches");
        }
    }

    pub fn geom(&self, r: Rect, scale: f32) -> Geom {
        let p = |v: f32| kit::px(v, scale);
        let row = p(ROW_H);
        let fh = p(24.0);
        let fy = r.y + (row - fh) / 2;
        let btn = p(26.0);
        let gap = p(4.0);
        // Right to left: close, next, prev, count, word, case.
        let mut x = r.x + r.w - p(8.0);
        let mut take = |w: i32| {
            x -= w;
            let rr = Rect::new(x, fy - (btn - fh) / 2, w, btn);
            x -= gap;
            rr
        };
        let close = take(btn);
        let next = take(btn);
        let prev = take(btn);
        let count = take(p(84.0));
        let word = take(btn);
        let case = take(btn);
        let fx = r.x + p(8.0);
        let fw = (x - fx - p(4.0)).clamp(p(40.0).min(r.w), p(420.0).max(1));
        let query = Rect::new(fx, fy, fw, fh);
        let ry = fy + row;
        let repl = Rect::new(fx, ry, fw, fh);
        let bw = p(70.0);
        let one = Rect::new(fx + fw + p(8.0), ry, bw, fh);
        let all = Rect::new(one.x + bw + gap, ry, bw, fh);
        Geom { query, repl, case, word, count, prev, next, close, one, all }
    }

    pub fn part_at(&self, r: Rect, scale: f32, x: f64, y: f64) -> Option<Part> {
        let g = self.geom(r, scale);
        let mut parts = vec![
            (g.query, Part::Query),
            (g.case, Part::Case),
            (g.word, Part::Word),
            (g.prev, Part::Prev),
            (g.next, Part::Next),
            (g.close, Part::Close),
        ];
        if self.replace {
            parts.extend([(g.repl, Part::Repl), (g.one, Part::ReplaceOne), (g.all, Part::ReplaceAll)]);
        }
        parts.into_iter().find(|(rr, _)| kit::inside(*rr, x, y)).map(|(_, p)| p)
    }

    fn field(&mut self) -> &mut TextField {
        if self.in_repl && self.replace { &mut self.repl } else { &mut self.query }
    }

    /// Keyboard input while the bar has focus.
    pub fn key(&mut self, key: Key, m: u8, typed: Option<&str>) -> UiAction {
        let shift = m & mods::SHIFT != 0;
        let ctrl = m & mods::CTRL != 0;
        let alt = m & mods::ALT != 0;
        match key {
            Key::Escape => {
                self.open = false;
                self.focused = false;
                return UiAction::FindClosed;
            }
            Key::Enter if self.in_repl && self.replace => {
                return UiAction::Replace { all: ctrl && alt };
            }
            Key::Enter => return UiAction::Find(self.req(if shift { -1 } else { 1 })),
            Key::Tab if self.replace => {
                self.in_repl = !self.in_repl;
                return UiAction::Consumed;
            }
            Key::Tab => return UiAction::Consumed,
            Key::Char('c') if alt && !ctrl => {
                self.case = !self.case;
                return UiAction::Find(self.req(0));
            }
            Key::Char('w') if alt && !ctrl => {
                self.word = !self.word;
                return UiAction::Find(self.req(0));
            }
            Key::F(_) | Key::Up | Key::Down | Key::PageUp | Key::PageDown => return UiAction::None,
            _ => {}
        }
        let in_query = !(self.in_repl && self.replace);
        let old_len = self.query.text.len();
        let old_hash = hash(&self.query.text);
        if !self.field().key(key, m, typed) {
            return if ctrl || alt { UiAction::None } else { UiAction::Consumed };
        }
        if in_query && (self.query.text.len() != old_len || hash(&self.query.text) != old_hash) {
            UiAction::Find(self.req(0))
        } else {
            UiAction::Consumed
        }
    }

    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, f: &Fonts, t: &Theme, r: Rect, hover: Option<Part>) {
        c.fill_rect(r, t.ui_bg);
        let bw = f.px(1.0).max(1);
        c.fill_rect(Rect::new(r.x, r.y + r.h - bw, r.w, bw), t.ui_border);
        let g = self.geom(r, f.scale);
        let fq = self.focused && !(self.in_repl && self.replace);
        self.query.draw(text, c, f, t, g.query, fq, "Find");
        if self.replace {
            let fr = self.focused && self.in_repl;
            self.repl.draw(text, c, f, t, g.repl, fr, "Replace with");
            kit::button(text, c, f, g.one, "Replace", t, false, hover == Some(Part::ReplaceOne), false);
            kit::button(text, c, f, g.all, "All", t, false, hover == Some(Part::ReplaceAll), false);
        }
        kit::toggle(text, c, f, g.case, "Aa", t, self.case, hover == Some(Part::Case));
        kit::toggle(text, c, f, g.word, "W", t, self.word, hover == Some(Part::Word));
        if self.count.is_some() && !self.query.text.is_empty() {
            let col = if self.count.is_some_and(|(_, n)| n == 0) { t.error } else { kit::dim(t) };
            let w = text.measure(f.reg, &self.count_text).min(g.count.w as f32);
            kit::draw_str(text, c, f.reg, &self.count_text, (g.count.x + g.count.w) as f32 - w, f.baseline(g.count.y, g.count.h), g.count.w as f32, col);
        }
        let icon = |c: &mut Canvas, rr: Rect, part: Part| {
            if hover == Some(part) {
                c.fill_round_rect(rr, f.px(4.0) as f32, t.ui_hover);
            }
        };
        icon(c, g.prev, Part::Prev);
        icon(c, g.next, Part::Next);
        icon(c, g.close, Part::Close);
        let s = f.px(10.0) as f32;
        let lw = (1.5 * f.scale).max(1.0);
        let mid = |rr: Rect| (rr.x as f32 + rr.w as f32 / 2.0, rr.y as f32 + rr.h as f32 / 2.0);
        let (x, y) = mid(g.prev);
        kit::chevron(c, x, y, s, lw, 0, t.ui_fg);
        let (x, y) = mid(g.next);
        kit::chevron(c, x, y, s, lw, 1, t.ui_fg);
        let (x, y) = mid(g.close);
        kit::cross(c, x, y, s * 0.8, lw, t.ui_fg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(q: &str, case: bool, word: bool) -> FindReq {
        FindReq { query: q.into(), case, word, ..Default::default() }
    }

    #[test]
    fn case_and_word() {
        let hay = "The theme, then THE end. the";
        assert_eq!(search(hay, &req("the", true, false)), vec![4..7, 11..14, 25..28]);
        assert_eq!(search(hay, &req("the", false, false)).len(), 5);
        assert_eq!(search(hay, &req("the", false, true)), vec![0..3, 16..19, 25..28]);
        assert!(search(hay, &req("", false, false)).is_empty());
    }

    #[test]
    fn overlapping_and_unicode() {
        assert_eq!(search("aaaa", &req("aa", true, false)), vec![0..2, 2..4]);
        assert_eq!(search("aaa", &req("aa", false, false)), vec![0..2]);
        // Word check failing on the first candidate must not hide the next one.
        assert_eq!(search("xab ab", &req("ab", true, true)), vec![4..6]);
        let hay = "Ärger über ÄRGER, straße";
        let r = search(hay, &req("ärger", false, false));
        assert_eq!(r.len(), 2);
        assert_eq!(&hay[r[1].clone()], "ÄRGER");
        assert!(search(hay, &req("ärger", true, false)).is_empty());
        assert_eq!(search(hay, &req("über", false, true)).len(), 1);
        // ASCII query in non-ASCII text keeps valid offsets.
        let r = search("ä e é E", &req("e", false, false));
        assert_eq!(r, vec![3..4, 8..9]);
        assert_eq!(search("naïve naive", &req("NAÏVE", false, true)), vec![0..6]);
    }

    #[test]
    fn bar_keys() {
        let mut b = FindBar { open: true, focused: true, ..Default::default() };
        assert!(matches!(b.key(Key::Char('x'), 0, Some("x")), UiAction::Find(FindReq { dir: 0, .. })));
        assert!(matches!(b.key(Key::Enter, 0, None), UiAction::Find(FindReq { dir: 1, .. })));
        assert!(matches!(b.key(Key::Enter, mods::SHIFT, None), UiAction::Find(FindReq { dir: -1, .. })));
        assert_eq!(b.key(Key::Left, 0, None), UiAction::Consumed);
        b.replace = true;
        assert_eq!(b.key(Key::Tab, 0, None), UiAction::Consumed);
        assert_eq!(b.key(Key::Char('y'), 0, Some("y")), UiAction::Consumed);
        assert_eq!(b.repl.text, "y");
        assert_eq!(b.key(Key::Enter, 0, None), UiAction::Replace { all: false });
        assert_eq!(b.key(Key::Enter, mods::CTRL | mods::ALT, None), UiAction::Replace { all: true });
        assert_eq!(b.key(Key::Char('s'), mods::CTRL, None), UiAction::None);
        assert_eq!(b.key(Key::Escape, 0, None), UiAction::FindClosed);
        assert!(!b.open);
    }

    #[test]
    fn bible_speed() {
        let Ok(hay) = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/bible.md")) else { return };
        for (q, case, word) in [("the", false, false), ("LORD", true, true), ("Ärger", false, false), ("lord", false, true)] {
            let t0 = std::time::Instant::now();
            let n = search(&hay, &req(q, case, word)).len();
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            eprintln!("search {q:?} case={case} word={word}: {n} matches in {ms:.1} ms");
            // Generous in debug builds; the release target is 30 ms.
            assert!(ms < if cfg!(debug_assertions) { 600.0 } else { 30.0 }, "{q} took {ms} ms");
        }
    }
}
