//! One-line text field: caret, selection, word moves, clipboard paste via Ui::paste, IME
//! commit, horizontal scroll. Used by the find bar, fuzzy lists, prompts and settings.
//! Owned by the `ui` builder.

use super::kit::{self, Fonts};
use crate::api::{mods, Key, Rect, Theme};
use crate::gfx::Canvas;
use crate::text::Text;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default, Clone, Debug)]
pub struct TextField {
    pub text: String,
    /// Caret and anchor byte offsets.
    pub caret: usize,
    pub anchor: usize,
    /// Horizontal scroll of the text inside the field (buffer px).
    pub scroll: f32,
    /// Where the field was last drawn (for clicks).
    pub rect: Rect,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl TextField {
    pub fn with_text(s: &str) -> TextField {
        TextField { text: s.to_string(), caret: s.len(), anchor: 0, ..Default::default() }
    }

    /// Replace the text and select all of it.
    pub fn set(&mut self, s: &str) {
        self.text.clear();
        self.text.push_str(s);
        self.anchor = 0;
        self.caret = self.text.len();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
        self.anchor = 0;
        self.scroll = 0.0;
    }

    /// Selected byte range (empty when there is no selection).
    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    /// Delete the selection. True if there was one.
    pub fn delete_selection(&mut self) -> bool {
        let r = self.selection();
        if r.is_empty() {
            return false;
        }
        self.text.replace_range(r.clone(), "");
        self.caret = r.start;
        self.anchor = r.start;
        true
    }

    fn prev_grapheme(&self, at: usize) -> usize {
        self.text[..at].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
    }

    fn next_grapheme(&self, at: usize) -> usize {
        self.text[at..].graphemes(true).next().map_or(at, |g| at + g.len())
    }

    fn prev_word(&self, at: usize) -> usize {
        let mut it = self.text[..at].char_indices().rev().peekable();
        let mut pos = at;
        while let Some(&(i, c)) = it.peek() {
            if is_word(c) {
                break;
            }
            pos = i;
            it.next();
        }
        while let Some(&(i, c)) = it.peek() {
            if !is_word(c) {
                break;
            }
            pos = i;
            it.next();
        }
        pos
    }

    fn next_word(&self, at: usize) -> usize {
        let mut pos = at;
        let mut it = self.text[at..].char_indices().peekable();
        while let Some(&(i, c)) = it.peek() {
            if is_word(c) {
                break;
            }
            pos = at + i + c.len_utf8();
            it.next();
        }
        while let Some(&(i, c)) = it.peek() {
            if !is_word(c) {
                break;
            }
            pos = at + i + c.len_utf8();
            it.next();
        }
        pos
    }

    fn move_to(&mut self, to: usize, extend: bool) {
        self.caret = to;
        if !extend {
            self.anchor = to;
        }
    }

    /// Returns true if the text or caret changed.
    pub fn key(&mut self, key: Key, mods: u8, typed: Option<&str>) -> bool {
        let ctrl = mods & mods::CTRL != 0;
        let shift = mods & mods::SHIFT != 0;
        let (old_c, old_a, old_len) = (self.caret, self.anchor, self.text.len());
        match key {
            Key::Left => {
                let sel = self.selection();
                let to = if !shift && !sel.is_empty() && !ctrl {
                    sel.start
                } else if ctrl {
                    self.prev_word(self.caret)
                } else {
                    self.prev_grapheme(self.caret)
                };
                self.move_to(to, shift);
            }
            Key::Right => {
                let sel = self.selection();
                let to = if !shift && !sel.is_empty() && !ctrl {
                    sel.end
                } else if ctrl {
                    self.next_word(self.caret)
                } else {
                    self.next_grapheme(self.caret)
                };
                self.move_to(to, shift);
            }
            Key::Home => self.move_to(0, shift),
            Key::End => self.move_to(self.text.len(), shift),
            Key::Backspace => {
                if !self.delete_selection() {
                    let from = if ctrl { self.prev_word(self.caret) } else { self.prev_grapheme(self.caret) };
                    self.text.replace_range(from..self.caret, "");
                    self.caret = from;
                    self.anchor = from;
                }
            }
            Key::Delete => {
                if !self.delete_selection() {
                    let to = if ctrl { self.next_word(self.caret) } else { self.next_grapheme(self.caret) };
                    self.text.replace_range(self.caret..to, "");
                }
            }
            Key::Char('a') if ctrl => self.select_all(),
            _ => {
                if mods & (mods::CTRL | mods::ALT | mods::SUPER) != 0 {
                    return false;
                }
                match typed {
                    Some(s) if !s.is_empty() && !s.chars().any(char::is_control) => self.insert(s),
                    _ => return false,
                }
            }
        }
        (self.caret, self.anchor, self.text.len()) != (old_c, old_a, old_len)
            || matches!(key, Key::Char(_) | Key::Backspace | Key::Delete)
    }

    /// Insert at the caret, replacing the selection. Newlines and tabs become spaces.
    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        let at = self.caret;
        if s.contains(['\n', '\r', '\t']) {
            let clean: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            self.text.insert_str(at, clean.trim_end());
            self.caret = at + clean.trim_end().len();
        } else {
            self.text.insert_str(at, s);
            self.caret = at + s.len();
        }
        self.anchor = self.caret;
    }

    /// Set the caret from a click at buffer x (inside self.rect). `extend` keeps the anchor.
    pub fn click(&mut self, text: &mut Text, f: &Fonts, x: f64, extend: bool, clicks: u8) {
        if clicks >= 2 {
            self.select_all();
            return;
        }
        let pad = f.px(6.0) as f32;
        let dx = x as f32 - (self.rect.x as f32 + pad) + self.scroll;
        let at = kit::hit_offset(text, f.reg, &self.text, dx);
        self.move_to(at, extend);
    }

    /// Draw the field into r. Placeholder shown dim when empty.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, f: &Fonts, t: &Theme, r: Rect, focused: bool, placeholder: &str) {
        self.rect = r;
        let rad = f.px(4.0) as f32;
        let bw = f.px(1.0).max(1);
        c.fill_round_rect(r, rad, if focused { t.accent } else { t.ui_border });
        let inner = Rect::new(r.x + bw, r.y + bw, r.w - 2 * bw, r.h - 2 * bw);
        c.fill_round_rect(inner, (rad - bw as f32).max(0.0), t.bg);
        let pad = f.px(6.0);
        let area = Rect::new(r.x + pad, r.y, (r.w - 2 * pad).max(1), r.h);
        let old = c.clip();
        c.set_clip(area.intersect(&old).unwrap_or_default());
        let base = f.baseline(r.y, r.h);
        if self.text.is_empty() {
            self.scroll = 0.0;
            if !placeholder.is_empty() {
                kit::draw_str(text, c, f.reg, placeholder, area.x as f32, base, area.w as f32, kit::dim(t));
            }
        } else {
            let cx = kit::offset_x(text, f.reg, &self.text, self.caret);
            let total = text.measure(f.reg, &self.text);
            let w = area.w as f32 - 2.0;
            if cx - self.scroll > w {
                self.scroll = cx - w;
            }
            if cx < self.scroll {
                self.scroll = cx;
            }
            self.scroll = self.scroll.min((total - w).max(0.0)).max(0.0);
            let sel = self.selection();
            if !sel.is_empty() {
                let x0 = kit::offset_x(text, f.reg, &self.text, sel.start);
                let x1 = kit::offset_x(text, f.reg, &self.text, sel.end);
                let sx = area.x as f32 + x0 - self.scroll;
                let h = f.line_h() as i32;
                c.fill_rect(
                    Rect::new(sx.round() as i32, r.y + (r.h - h) / 2, (x1 - x0).round() as i32, h),
                    if focused { t.sel_bg } else { kit::mix(t.bg, t.sel_bg, 0.5) },
                );
            }
            kit::draw_str(text, c, f.reg, &self.text, area.x as f32 - self.scroll, base, f32::MAX, t.fg);
        }
        if focused {
            let cx = if self.text.is_empty() { 0.0 } else { kit::offset_x(text, f.reg, &self.text, self.caret) };
            let x = (area.x as f32 + cx - self.scroll).round() as i32;
            let h = f.line_h() as i32;
            c.fill_rect(Rect::new(x, r.y + (r.h - h) / 2, f.px(1.5).max(1), h), t.caret);
        }
        c.set_clip(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(f: &mut TextField, key: Key, m: u8) -> bool {
        f.key(key, m, None)
    }

    fn typ(f: &mut TextField, s: &str) {
        for ch in s.chars() {
            let mut b = [0u8; 4];
            f.key(Key::Char(ch), 0, Some(ch.encode_utf8(&mut b)));
        }
    }

    #[test]
    fn typing_and_moving() {
        let mut f = TextField::default();
        typ(&mut f, "hello world");
        assert_eq!(f.text, "hello world");
        assert_eq!(f.caret, 11);
        k(&mut f, Key::Left, mods::CTRL);
        assert_eq!(f.caret, 6);
        k(&mut f, Key::Left, mods::CTRL | mods::SHIFT);
        assert_eq!(f.caret, 0);
        assert_eq!(f.selected(), "hello ");
        typ(&mut f, "X");
        assert_eq!(f.text, "Xworld");
        k(&mut f, Key::End, 0);
        k(&mut f, Key::Left, 0);
        k(&mut f, Key::Backspace, mods::CTRL);
        assert_eq!(f.text, "d");
        k(&mut f, Key::Home, 0);
        k(&mut f, Key::Delete, 0);
        assert_eq!(f.text, "");
        assert!(!k(&mut f, Key::Backspace, 0) || f.text.is_empty());
    }

    #[test]
    fn unicode_and_selection() {
        let mut f = TextField::with_text("cafe\u{301} ü");
        assert_eq!(f.selection(), 0..f.text.len());
        k(&mut f, Key::End, 0);
        k(&mut f, Key::Backspace, 0);
        assert_eq!(f.text, "cafe\u{301} ");
        k(&mut f, Key::Left, 0);
        k(&mut f, Key::Left, 0);
        assert_eq!(f.caret, 3, "combining mark is one grapheme with its base");
        k(&mut f, Key::Right, mods::SHIFT);
        assert_eq!(f.selected(), "e\u{301}");
        f.insert("E");
        assert_eq!(f.text, "cafE ");
        k(&mut f, Key::Char('a'), mods::CTRL);
        assert_eq!(f.selected(), "cafE ");
        f.insert("a\nb");
        assert_eq!(f.text, "a b");
        // Ctrl chords that are not field keys are left to the caller.
        assert!(!f.key(Key::Char('s'), mods::CTRL, Some("s")));
        assert_eq!(f.text, "a b");
        k(&mut f, Key::Home, 0);
        k(&mut f, Key::Delete, mods::CTRL);
        assert_eq!(f.text, " b");
    }
}
