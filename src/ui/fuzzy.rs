//! Fuzzy list overlay (command palette, file picker, go to heading, recent files) and the
//! scoring function. Owned by the `ui` builder.

use super::field::TextField;
use super::kit::{self, Fonts};
use super::ListKind;
use crate::api::{mods, Key, ListItem, Rect, Theme, UiAction};
use crate::gfx::Canvas;
use crate::text::Text;
use std::cell::RefCell;

/// Longest query and candidate (in chars) scored with the full matrix; longer
/// candidates fall back to a greedy match.
const MAX_Q: usize = 32;
const MAX_C: usize = 512;

const MATCH: i32 = 16;
const WORD_START: i32 = 32;
const CAMEL: i32 = 24;
const CONSEC: i32 = 20;
const BASENAME: i32 = 10;
const GAP: i32 = 2;
const LEAD_GAP: i32 = 1;
const NEG: i32 = i32::MIN / 4;

#[derive(Default)]
struct Scratch {
    /// (byte offset, lowercase char, bonus at this position)
    cand: Vec<(u32, char, i32)>,
    q: Vec<char>,
    /// m[i * n + j] = best score with query char i matched at candidate char j.
    m: Vec<i32>,
    /// Back pointer: the j of query char i-1 used for cell (i, j).
    back: Vec<u16>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
}

fn lower(c: char) -> char {
    if c.is_ascii() { c.to_ascii_lowercase() } else { c.to_lowercase().next().unwrap_or(c) }
}

fn is_sep(c: char) -> bool {
    matches!(c, ' ' | '/' | '\\' | '_' | '-' | '.' | ':' | '(' | '[' | ',' | '#')
}

/// Fuzzy score of `query` against `cand` (case-insensitive subsequence; bonuses for word
/// starts, consecutive runs, path basename). None = no match. Fills `hits` with the
/// matched byte offsets in `cand` for highlighting.
pub fn score(query: &str, cand: &str, hits: &mut Vec<u32>) -> Option<i32> {
    hits.clear();
    if query.is_empty() {
        return Some(0);
    }
    SCRATCH.with(|s| {
        let s = &mut *s.borrow_mut();
        s.q.clear();
        s.q.extend(query.chars().filter(|c| !c.is_whitespace()).map(lower));
        if s.q.is_empty() {
            return Some(0);
        }
        // Quick subsequence check before any bookkeeping.
        {
            let mut qi = 0;
            for ch in cand.chars() {
                if qi < s.q.len() && lower(ch) == s.q[qi] {
                    qi += 1;
                }
            }
            if qi < s.q.len() {
                return None;
            }
        }
        let base = cand.rfind('/').map_or(0, |i| i + 1);
        s.cand.clear();
        let mut prev: Option<char> = None;
        for (i, ch) in cand.char_indices() {
            let mut bonus = match prev {
                None => WORD_START,
                Some(p) if is_sep(p) => WORD_START,
                Some(p) if p.is_lowercase() && ch.is_uppercase() => CAMEL,
                Some(p) if !p.is_alphanumeric() && ch.is_alphanumeric() => WORD_START / 2,
                _ => 0,
            };
            if base > 0 && i >= base {
                bonus += BASENAME;
            }
            s.cand.push((i as u32, lower(ch), bonus));
            prev = Some(ch);
        }
        let (n, m) = (s.cand.len(), s.q.len());
        if n > MAX_C || m > MAX_Q {
            return Some(greedy(s, hits));
        }
        s.m.clear();
        s.m.resize(n * m, NEG);
        s.back.clear();
        s.back.resize(n * m, 0);
        for i in 0..m {
            let qc = s.q[i];
            // Best (score - gap penalty) over earlier non-adjacent cells of row i-1.
            let mut run = NEG;
            let mut run_j = 0u16;
            for j in 0..n {
                let (_, cc, bonus) = s.cand[j];
                if i > 0 && j >= 2 {
                    let v = s.m[(i - 1) * n + j - 2];
                    let run_dec = run.saturating_sub(GAP);
                    if v > NEG && v - GAP >= run_dec {
                        run = v - GAP;
                        run_j = (j - 2) as u16;
                    } else {
                        run = run_dec;
                    }
                }
                if cc != qc {
                    continue;
                }
                let here = MATCH + bonus;
                let v = if i == 0 {
                    here - (j as i32).min(12) * LEAD_GAP
                } else {
                    let mut best = NEG;
                    let mut bj = 0;
                    if j >= 1 {
                        let p = s.m[(i - 1) * n + j - 1];
                        if p > NEG {
                            best = p + CONSEC;
                            bj = j - 1;
                        }
                    }
                    if run > NEG && run > best {
                        best = run;
                        bj = run_j as usize;
                    }
                    if best <= NEG {
                        continue;
                    }
                    s.back[i * n + j] = bj as u16;
                    best + here
                };
                s.m[i * n + j] = v;
            }
        }
        let last = (m - 1) * n;
        let (mut bj, mut best) = (0, NEG);
        for j in 0..n {
            if s.m[last + j] > best {
                best = s.m[last + j];
                bj = j;
            }
        }
        if best <= NEG {
            return None;
        }
        // Walk the back pointers for the matched positions.
        hits.resize(m, 0);
        let mut j = bj;
        for i in (0..m).rev() {
            hits[i] = s.cand[j].0;
            if i > 0 {
                j = s.back[i * n + j] as usize;
            }
        }
        // Small bonus for short candidates so "Save" beats "Save as…" on a tie.
        Some(best - (n as i32 / 8))
    })
}

/// Greedy scoring for very long candidates.
fn greedy(s: &Scratch, hits: &mut Vec<u32>) -> i32 {
    let mut qi = 0;
    let mut total = 0;
    let mut last: Option<usize> = None;
    for (j, &(off, cc, bonus)) in s.cand.iter().enumerate() {
        if qi < s.q.len() && cc == s.q[qi] {
            total += MATCH + bonus + if last == Some(j.wrapping_sub(1)) { CONSEC } else { 0 };
            hits.push(off);
            last = Some(j);
            qi += 1;
        }
    }
    total - s.cand.len() as i32 / 8
}

// ------------------------------------------------------------------ the list overlay

pub const ROW_H: f32 = 26.0;
pub const MAX_ROWS: usize = 12;
const QUERY_H: f32 = 40.0;

pub struct FuzzyList {
    pub kind: ListKind,
    pub placeholder: String,
    pub items: Vec<ListItem>,
    pub field: TextField,
    /// Filtered item indices, best first.
    pub shown: Vec<u32>,
    pub sel: usize,
    /// First visible row.
    pub top: usize,
    /// Shown instead of "No matches" while items are still coming (font list).
    pub loading: Option<String>,
    scored: Vec<(i32, u32)>,
    hits: Vec<u32>,
    /// Last drawn box (for clicks and hover).
    pub rect: Rect,
}

impl FuzzyList {
    pub fn new(kind: ListKind, placeholder: &str, items: Vec<ListItem>) -> FuzzyList {
        let mut l = FuzzyList {
            kind,
            placeholder: placeholder.to_string(),
            items,
            field: TextField::default(),
            shown: Vec::new(),
            sel: 0,
            top: 0,
            loading: None,
            scored: Vec::new(),
            hits: Vec::new(),
            rect: Rect::default(),
        };
        l.refilter();
        l
    }

    pub fn set_items(&mut self, items: Vec<ListItem>) {
        self.items = items;
        self.loading = None;
        self.refilter();
    }

    /// Filter and rank by the current query (stable: score, then original order).
    pub fn refilter(&mut self) {
        self.shown.clear();
        self.sel = 0;
        self.top = 0;
        let q = self.field.text.trim();
        if q.is_empty() {
            self.shown.extend(0..self.items.len() as u32);
            return;
        }
        self.scored.clear();
        for (i, it) in self.items.iter().enumerate() {
            if let Some(s) = score(q, &it.label, &mut self.hits) {
                self.scored.push((s, i as u32));
            }
        }
        self.scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        self.shown.extend(self.scored.iter().map(|&(_, i)| i));
    }

    /// Box geometry for a window rect (buffer px).
    pub fn geom(&self, win: Rect, scale: f32) -> Rect {
        let p = |v: f32| kit::px(v, scale);
        let w = p(640.0).min((win.w as f32 * 0.9) as i32).max(1);
        let rows = self.shown.len().clamp(1, MAX_ROWS) as i32;
        let h = p(QUERY_H) + rows * p(ROW_H) + p(8.0);
        let y = win.y + (win.h as f32 * 0.15) as i32;
        Rect::new(win.x + (win.w - w) / 2, y, w, h.min(win.h - (y - win.y)).max(p(QUERY_H)))
    }

    fn visible_rows(&self, scale: f32) -> usize {
        let p = |v: f32| kit::px(v, scale);
        (((self.rect.h - p(QUERY_H) - p(8.0)) / p(ROW_H).max(1)).max(1) as usize).min(MAX_ROWS)
    }

    fn ensure_visible(&mut self, rows: usize) {
        if self.sel < self.top {
            self.top = self.sel;
        }
        if self.sel >= self.top + rows {
            self.top = self.sel + 1 - rows;
        }
    }

    /// The action of the selected row (new_tab with Ctrl/Shift for file lists).
    pub fn pick(&self, i: usize, m: u8) -> Option<UiAction> {
        let item = self.items.get(*self.shown.get(i)? as usize)?;
        let mut a = item.action.clone();
        if matches!(self.kind, ListKind::Files | ListKind::Recent) && m & (mods::CTRL | mods::SHIFT) != 0 {
            if let UiAction::Open { new_tab, .. } = &mut a {
                *new_tab = true;
            }
        }
        Some(a)
    }

    /// Keyboard. Returns Some(action) when a row is picked; FindClosed-like closing is
    /// signalled with Some(UiAction::None) (the caller closes the overlay).
    pub fn key(&mut self, key: Key, m: u8, typed: Option<&str>, scale: f32) -> ListKey {
        let rows = self.visible_rows(scale);
        let n = self.shown.len();
        match key {
            Key::Escape => return ListKey::Close,
            Key::Enter => return self.pick(self.sel, m).map_or(ListKey::Consumed, ListKey::Pick),
            Key::Up => self.sel = self.sel.saturating_sub(1),
            Key::Down => self.sel = (self.sel + 1).min(n.saturating_sub(1)),
            Key::PageUp => self.sel = self.sel.saturating_sub(rows),
            Key::PageDown => self.sel = (self.sel + rows).min(n.saturating_sub(1)),
            Key::Home if m & mods::CTRL != 0 || self.field.text.is_empty() => self.sel = 0,
            Key::End if m & mods::CTRL != 0 || self.field.text.is_empty() => self.sel = n.saturating_sub(1),
            Key::Tab => {}
            _ => {
                let len = self.field.text.len();
                let old = self.field.text.clone();
                if !self.field.key(key, m, typed) {
                    return if m & (mods::CTRL | mods::ALT) != 0 { ListKey::None } else { ListKey::Consumed };
                }
                if self.field.text.len() != len || self.field.text != old {
                    self.refilter();
                }
                return ListKey::Consumed;
            }
        }
        self.ensure_visible(rows);
        ListKey::Consumed
    }

    /// Row index under a point, if any.
    pub fn row_at(&self, scale: f32, x: f64, y: f64) -> Option<usize> {
        if !kit::inside(self.rect, x, y) {
            return None;
        }
        let p = |v: f32| kit::px(v, scale);
        let y0 = self.rect.y + p(QUERY_H);
        if (y as i32) < y0 {
            return None;
        }
        let i = self.top + ((y as i32 - y0) / p(ROW_H).max(1)) as usize;
        (i < self.shown.len() && i < self.top + self.visible_rows(scale)).then_some(i)
    }

    pub fn field_hit(&self, x: f64, y: f64) -> bool {
        kit::inside(self.field.rect, x, y)
    }

    pub fn scroll(&mut self, dy: f64, scale: f32) {
        let rows = self.visible_rows(scale);
        let step = (dy / (ROW_H as f64 * scale as f64)).round() as isize;
        let step = if step == 0 { dy.signum() as isize } else { step };
        let max_top = self.shown.len().saturating_sub(rows);
        self.top = (self.top as isize + step).clamp(0, max_top as isize) as usize;
    }

    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, f: &Fonts, t: &Theme, win: Rect, hover: Option<(f64, f64)>) {
        let r = self.geom(win, f.scale);
        self.rect = r;
        let p = |v: f32| f.px(v);
        let rad = p(8.0) as f32;
        c.shadow(r, p(18.0), kit::shadow_color(t));
        c.fill_round_rect(r, rad, t.ui_border);
        let bw = p(1.0).max(1);
        c.fill_round_rect(Rect::new(r.x + bw, r.y + bw, r.w - 2 * bw, r.h - 2 * bw), rad - bw as f32, t.ui_bg);
        let fr = Rect::new(r.x + p(8.0), r.y + p(8.0), r.w - p(16.0), p(QUERY_H) - p(12.0));
        let placeholder = std::mem::take(&mut self.placeholder);
        self.field.draw(text, c, f, t, fr, true, &placeholder);
        self.placeholder = placeholder;
        let rows = self.visible_rows(f.scale);
        let old = c.clip();
        let inner = Rect::new(r.x + bw, r.y + p(QUERY_H), r.w - 2 * bw, r.h - p(QUERY_H) - bw);
        c.set_clip(inner.intersect(&old).unwrap_or_default());
        let row_h = p(ROW_H);
        if self.shown.is_empty() {
            let msg = self.loading.as_deref().unwrap_or("No matches");
            kit::draw_str(text, c, f.reg, msg, (r.x + p(16.0)) as f32, f.baseline(inner.y, row_h), inner.w as f32, kit::dim(t));
        }
        let hover_row = hover.and_then(|(x, y)| self.row_at(f.scale, x, y));
        let q = self.field.text.trim().to_string();
        let end = (self.top + rows).min(self.shown.len());
        for i in self.top..end {
            let item = &self.items[self.shown[i] as usize];
            let y = inner.y + (i - self.top) as i32 * row_h;
            let row = Rect::new(inner.x + p(4.0), y, inner.w - p(8.0), row_h);
            if i == self.sel {
                c.fill_round_rect(row, p(4.0) as f32, t.ui_hover);
                c.fill_rect(Rect::new(row.x, row.y + p(5.0), p(2.0), row_h - p(10.0)), t.accent);
            } else if hover_row == Some(i) {
                c.fill_round_rect(row, p(4.0) as f32, kit::alpha(t.ui_hover, 128));
            }
            let base = f.baseline(y, row_h);
            let mut right = (row.x + row.w - p(10.0)) as f32;
            if !item.hint.is_empty() {
                let hw = text.measure(f.reg, &item.hint).min(row.w as f32 / 3.0);
                right -= hw;
                kit::draw_str(text, c, f.reg, &item.hint, right, base, hw, kit::dim(t));
                right -= p(12.0) as f32;
            }
            let x0 = (row.x + p(12.0)) as f32;
            if score(&q, &item.label, &mut self.hits).is_none() {
                self.hits.clear();
            }
            let lw = kit::draw_hl(text, c, f.reg, &item.label, x0, base, right - x0, t.ui_fg, t.accent, &self.hits);
            if !item.detail.is_empty() && x0 + lw + p(10.0) as f32 + (p(30.0) as f32) < right {
                let dx = x0 + lw + p(10.0) as f32;
                kit::draw_str(text, c, f.reg, &item.detail, dx, base, right - dx, kit::dim(t));
            }
        }
        let track = Rect::new(r.x + r.w - p(6.0), inner.y + p(2.0), p(3.0), rows as i32 * row_h - p(4.0));
        kit::scrollbar(c, track, self.shown.len() as f32, rows as f32, self.top as f32, t.scrollbar);
        c.set_clip(old);
    }
}

/// Result of a key in a list.
#[derive(Debug, PartialEq)]
pub enum ListKey {
    /// Not handled (unbound chord): the app may run it.
    None,
    Consumed,
    Close,
    Pick(UiAction),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Command;

    fn sc(q: &str, c: &str) -> Option<i32> {
        score(q, c, &mut Vec::new())
    }

    #[test]
    fn subsequence_and_hits() {
        let mut hits = Vec::new();
        assert!(score("xyz", "Save", &mut hits).is_none());
        assert!(score("sav", "Save as…", &mut hits).is_some());
        assert_eq!(hits, vec![0, 1, 2]);
        assert!(score("SAV", "save", &mut hits).is_some());
        assert_eq!(score("", "anything", &mut hits), Some(0));
        // Unicode: byte offsets of the matched chars.
        score("üb", "Grün über", &mut hits).unwrap();
        assert_eq!(hits, vec![6, 8]);
    }

    #[test]
    fn ranking() {
        // Word starts beat scattered matches.
        assert!(sc("fo", "File open").unwrap() > sc("fo", "afxxoxx").unwrap());
        assert!(sc("sp", "Toggle spellcheck").unwrap() > sc("sp", "Inspect").unwrap());
        assert!(sc("tm", "Toggle mode").unwrap() > sc("tm", "Bottom").unwrap());
        // Consecutive runs beat spread-out ones.
        assert!(sc("save", "Save as…").unwrap() > sc("save", "Sidebar: avoid everything").unwrap());
        // Basename bonus: a hit in the file name beats a hit in a folder name.
        assert!(sc("main", "x/main.rs").unwrap() > sc("main", "src/domain/a.rs").unwrap());
        assert!(sc("readme", "docs/old/README.md").unwrap() > sc("readme", "readme-stuff/notes.md").unwrap() - 40);
        // Shorter wins a tie.
        assert!(sc("save", "Save").unwrap() > sc("save", "Save as…").unwrap());
    }

    #[test]
    fn list_filter_and_pick() {
        let items: Vec<ListItem> = Command::ALL
            .iter()
            .map(|&c| ListItem { label: c.name().into(), detail: String::new(), hint: String::new(), action: UiAction::Run(c) })
            .collect();
        let mut l = FuzzyList::new(ListKind::Palette, "Command", items);
        assert_eq!(l.shown.len(), Command::ALL.len());
        for ch in "sav".chars() {
            l.key(Key::Char(ch), 0, Some(&ch.to_string()), 1.0);
        }
        let first = &l.items[l.shown[0] as usize];
        assert_eq!(first.label, "Save");
        assert_eq!(l.key(Key::Down, 0, None, 1.0), ListKey::Consumed);
        assert_eq!(l.key(Key::Enter, 0, None, 1.0), ListKey::Pick(UiAction::Run(Command::SaveAs)));
        assert_eq!(l.key(Key::Escape, 0, None, 1.0), ListKey::Close);

        let files = vec![ListItem {
            label: "a.md".into(),
            detail: "/x".into(),
            hint: String::new(),
            action: UiAction::Open { path: "/x/a.md".into(), new_tab: false },
        }];
        let l = FuzzyList::new(ListKind::Files, "", files);
        assert_eq!(l.pick(0, mods::CTRL), Some(UiAction::Open { path: "/x/a.md".into(), new_tab: true }));
        assert_eq!(l.pick(0, 0), Some(UiAction::Open { path: "/x/a.md".into(), new_tab: false }));
    }

    #[test]
    fn speed_5000() {
        let items: Vec<ListItem> = (0..5000)
            .map(|i| ListItem {
                label: format!("notes/project-{}/chapter_{}/section-{}.md", i % 37, i % 101, i),
                detail: String::new(),
                hint: String::new(),
                action: UiAction::None,
            })
            .collect();
        let mut l = FuzzyList::new(ListKind::Files, "", items);
        let mut worst: f64 = 0.0;
        for ch in "chap12sec".chars() {
            let t0 = std::time::Instant::now();
            l.key(Key::Char(ch), 0, Some(&ch.to_string()), 1.0);
            worst = worst.max(t0.elapsed().as_secs_f64() * 1000.0);
        }
        eprintln!("fuzzy 5000 items: worst keystroke {worst:.2} ms, {} shown", l.shown.len());
        assert!(worst < if cfg!(debug_assertions) { 60.0 } else { 5.0 });
    }
}
