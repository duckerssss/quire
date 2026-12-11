//! Source editor: soft-wrapped monospace view of a Buffer with caret, selection, standard
//! keys, mouse, clipboard, IME preedit, markdown highlighting, find matches and spelling
//! squiggles. Owned by the `editor` builder. OS-independent: talks to the OS only through
//! `Platform` (clipboard, IME, timers).
//!
//! Coordinates: all x/y are buffer px of the window. The editor draws only inside its
//! viewport (set_viewport) and ignores events outside it.

pub mod buffer;
pub mod file;
pub mod highlight;

use crate::api::{mods, Color, Key, Rect, TextEdit, Theme, WordCheck};
use crate::gfx::Canvas;
use crate::platform::Platform;
use crate::text::{FontStyle, Text};
use buffer::{Buffer, LineEdit};
use highlight::{LineState, Tok};
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct EditorOpts {
    pub scale: f32,
    /// Mono font size in logical px.
    pub font_px: f32,
    pub line_spacing: f32,
    pub tab_width: u8,
    /// Soft wrap at the column width (otherwise horizontal scrolling).
    pub wrap: bool,
    pub line_numbers: bool,
    /// Text column width limit in logical px (0 = viewport width).
    pub max_width: f32,
    pub theme: Theme,
}

/// Caret and selection. head is the caret; anchor == head means no selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Sel {
    pub anchor: usize,
    pub head: usize,
}

impl Sel {
    pub fn caret(off: usize) -> Sel {
        Sel { anchor: off, head: off }
    }
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    /// Visual (wrapped) line up/down, keeping the goal column.
    Up,
    Down,
    /// Start / end of the visual line (Home goes to the first non-blank first, then col 0).
    LineStart,
    LineEnd,
    PageUp,
    PageDown,
    DocStart,
    DocEnd,
    /// Logical line start / end (vim 0 and $).
    LogicalLineStart,
    LogicalLineEnd,
}

/// Where reveal() puts an offset on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Align {
    /// Scroll as little as possible to make it visible.
    Nearest,
    Center,
    /// Put the line containing the offset at this y (buffer px from the viewport top).
    At(f64),
}

pub struct Editor {
    pub buf: Buffer,
    pub sel: Sel,
    opts: EditorOpts,
    viewport: Rect,
    /// Monospace advance and line height in buffer px (measured at first draw).
    cw: f32,
    lh: f32,
    ascent: f32,
    measured: bool,
    /// Wrap width in columns.
    cols: usize,
    /// Visual rows per logical line and their prefix sums (prefix[i] = rows before line i).
    rows: Vec<u32>,
    prefix: Vec<u64>,
    ver: u64,
    /// Highlight start state per line, valid for lines < states_ok.
    states: Vec<LineState>,
    states_ok: usize,
    /// Scroll offset in buffer px.
    scroll_y: f64,
    goal_col: Option<usize>,
    caret_on: bool,
    block_caret: bool,
    preedit: Option<(String, Option<Range<usize>>)>,
    matches: Vec<Range<usize>>,
    cur_match: Option<usize>,
    spell: Option<Arc<dyn WordCheck>>,
    dragging: bool,
    drag_unit: u8,
    drag_origin: Range<usize>,
    // scratch
    line: String,
    toks: Vec<(Range<u32>, Tok)>,
    edits: Vec<LineEdit>,
}

/// Display width of a char in columns (tabs handled by the caller).
fn char_cols(ch: char) -> usize {
    let c = ch as u32;
    if c < 0x1100 {
        1
    } else if (0x1100..=0x115f).contains(&c)
        || (0x2e80..=0xa4cf).contains(&c)
        || (0xac00..=0xd7a3).contains(&c)
        || (0xf900..=0xfaff).contains(&c)
        || (0xfe30..=0xfe4f).contains(&c)
        || (0xff00..=0xff60).contains(&c)
        || (0x1f300..=0x1faff).contains(&c)
        || (0x20000..=0x3fffd).contains(&c)
    {
        2
    } else {
        1
    }
}

/// Byte offsets where each visual row of `line` starts (always starts with 0).
/// Breaks after the last space that fits, else mid-word.
fn wrap_breaks(line: &str, cols: usize, tab: usize, out: &mut Vec<usize>) {
    out.clear();
    out.push(0);
    if cols == 0 {
        return;
    }
    let mut col = 0;
    let mut row_start = 0;
    let mut last_space: Option<usize> = None;
    for (i, ch) in line.char_indices() {
        let w = if ch == '\t' { tab - col % tab } else { char_cols(ch) };
        if col + w > cols && i > row_start {
            let brk = match last_space {
                Some(sp) if sp > row_start => sp,
                _ => i,
            };
            out.push(brk);
            row_start = brk;
            last_space = None;
            col = cols_between(line, brk, i, tab, 0);
        }
        col += if ch == '\t' { tab - col % tab } else { w };
        if ch == ' ' || ch == '\t' {
            last_space = Some(i + 1);
        }
    }
}

/// Columns used by line[a..b] starting at column `col0`.
fn cols_between(line: &str, a: usize, b: usize, tab: usize, col0: usize) -> usize {
    let mut col = col0;
    for ch in line[a..b].chars() {
        col += if ch == '\t' { tab - col % tab } else { char_cols(ch) };
    }
    col
}

impl Editor {
    /// Build an editor over `src`. Line wrapping is computed on first use; nothing here is
    /// proportional to more than one pass over the text.
    pub fn new(src: &str, opts: EditorOpts) -> Editor {
        let cw = (opts.font_px * 0.92 * 0.6 * opts.scale).max(1.0);
        let lh = (opts.font_px * opts.scale * opts.line_spacing).max(1.0);
        Editor {
            buf: Buffer::new(src),
            sel: Sel::default(),
            opts,
            viewport: Rect::default(),
            cw,
            lh,
            ascent: lh * 0.7,
            measured: false,
            cols: 0,
            rows: Vec::new(),
            prefix: Vec::new(),
            ver: u64::MAX,
            states: Vec::new(),
            states_ok: 0,
            scroll_y: 0.0,
            goal_col: None,
            caret_on: true,
            block_caret: false,
            preedit: None,
            matches: Vec::new(),
            cur_match: None,
            spell: None,
            dragging: false,
            drag_unit: 1,
            drag_origin: 0..0,
            line: String::new(),
            toks: Vec::new(),
            edits: Vec::new(),
        }
    }
    pub fn set_opts(&mut self, opts: EditorOpts) {
        let top = self.top_src();
        self.opts = opts;
        self.measured = false;
        self.cols = 0;
        self.reveal(top, Align::At(0.0));
    }
    /// Area of the window (buffer px) the editor owns.
    pub fn set_viewport(&mut self, r: Rect) {
        if r != self.viewport {
            let top = if self.rows.is_empty() { 0 } else { self.top_src() };
            self.viewport = r;
            self.layout();
            self.reveal(top, Align::At(0.0));
        }
    }
    pub fn viewport(&self) -> Rect {
        self.viewport
    }

    // ---------------------------------------------------------------- geometry

    fn gutter(&self) -> f32 {
        if !self.opts.line_numbers {
            return 0.0;
        }
        let digits = (self.buf.line_count().max(1) as f64).log10().floor() as f32 + 1.0;
        (digits + 2.0) * self.cw
    }
    /// Left x of the text column and its width in px.
    fn text_x(&self) -> (f32, f32) {
        let s = self.opts.scale;
        let pad = 24.0 * s;
        let g = self.gutter();
        let avail = (self.viewport.w as f32 - 2.0 * pad - g).max(self.cw * 8.0);
        let w = if self.opts.max_width > 0.0 { avail.min(self.opts.max_width * s) } else { avail };
        let x = self.viewport.x as f32 + g + pad + ((avail - w) / 2.0).max(0.0);
        (x, w)
    }
    fn top_pad(&self) -> f64 {
        16.0 * self.opts.scale as f64
    }
    fn total_rows(&self) -> u64 {
        self.prefix.last().copied().unwrap_or(0) + self.rows.last().copied().unwrap_or(0) as u64
    }
    fn max_scroll(&self) -> f64 {
        let content = self.total_rows() as f64 * self.lh as f64 + 2.0 * self.top_pad();
        (content - self.viewport.h as f64).max(0.0)
    }
    /// (line, row within line) for an absolute visual row.
    fn line_of_row(&self, row: u64) -> (usize, usize) {
        if self.prefix.is_empty() {
            return (0, 0);
        }
        let i = self.prefix.partition_point(|&p| p <= row).saturating_sub(1);
        (i, (row - self.prefix[i]) as usize)
    }
    fn row_of(&mut self, off: usize) -> (u64, usize, usize) {
        // returns (absolute row, line, column within row)
        let l = self.buf.line_of(off);
        let ls = self.buf.line_start(l);
        self.buf.line_into(l, &mut self.line);
        let mut br = Vec::new();
        wrap_breaks(&self.line, self.cols, self.tab(), &mut br);
        let rel = (off - ls).min(self.line.len());
        let r = br.partition_point(|&b| b <= rel).saturating_sub(1);
        let col = cols_between(&self.line, br[r], rel, self.tab(), 0);
        (self.prefix.get(l).copied().unwrap_or(0) + r as u64, l, col)
    }
    fn tab(&self) -> usize {
        self.opts.tab_width.max(1) as usize
    }

    /// Bring the row table up to date with the buffer and the wrap width.
    fn layout(&mut self) {
        let (_, w) = self.text_x();
        let cols = if self.opts.wrap { ((w / self.cw).floor() as usize).max(8) } else { 0 };
        let n = self.buf.line_count();
        if cols != self.cols || self.rows.len() != n && self.ver == u64::MAX {
            self.cols = cols;
            self.full_rows();
            return;
        }
        if self.buf.version() == self.ver {
            return;
        }
        self.buf.take_line_edits(&mut self.edits);
        let edits = std::mem::take(&mut self.edits);
        let mut br = Vec::new();
        for e in &edits {
            let l0 = e.l0.min(self.rows.len());
            let old_end = (e.old_l1 + 1).min(self.rows.len()).max(l0);
            let new_end = (e.new_l1 + 1).min(n);
            let mut fresh = Vec::with_capacity(new_end.saturating_sub(l0));
            for l in l0..new_end {
                self.buf.line_into(l, &mut self.line);
                wrap_breaks(&self.line, self.cols, self.tab(), &mut br);
                fresh.push(br.len() as u32);
            }
            self.rows.splice(l0..old_end, fresh);
            self.states_ok = self.states_ok.min(l0);
        }
        self.edits = edits;
        if self.rows.len() != n {
            self.full_rows();
            return;
        }
        self.ver = self.buf.version();
        self.rebuild_prefix();
    }
    fn full_rows(&mut self) {
        let n = self.buf.line_count();
        self.rows.clear();
        self.rows.reserve(n);
        let mut br = Vec::new();
        let mut scratch = Vec::new();
        self.buf.take_line_edits(&mut scratch);
        for l in 0..n {
            self.buf.line_into(l, &mut self.line);
            wrap_breaks(&self.line, self.cols, self.tab(), &mut br);
            self.rows.push(br.len() as u32);
        }
        self.states_ok = 0;
        self.ver = self.buf.version();
        self.rebuild_prefix();
    }
    fn rebuild_prefix(&mut self) {
        self.prefix.clear();
        let mut acc = 0u64;
        for &r in &self.rows {
            self.prefix.push(acc);
            acc += r as u64;
        }
        self.scroll_y = self.scroll_y.min(self.max_scroll());
    }
    /// Highlight state at the start of line `l`.
    fn state_at(&mut self, l: usize) -> LineState {
        if self.states.len() < self.rows.len() {
            self.states.resize(self.rows.len(), LineState::default());
        }
        self.states.truncate(self.rows.len().max(1));
        let mut i = self.states_ok.min(l);
        let mut st = if i == 0 { LineState::default() } else { self.states[i] };
        if i == 0 && !self.states.is_empty() {
            self.states[0] = st;
        }
        while i < l {
            self.buf.line_into(i, &mut self.line);
            st = highlight::next_state(&self.line, st, &mut self.toks);
            i += 1;
            if i < self.states.len() {
                self.states[i] = st;
            }
        }
        self.states_ok = self.states_ok.max(l);
        st
    }

    // ---------------------------------------------------------------- drawing

    fn measure(&mut self, text: &mut Text) {
        if self.measured {
            return;
        }
        let px = self.opts.font_px * 0.92 * self.opts.scale;
        let f = text.font(FontStyle::Mono, px);
        let m = text.metrics(f);
        self.cw = text.measure(f, "0").max(1.0);
        self.lh = (m.height * self.opts.line_spacing).round().max(1.0);
        self.ascent = m.ascent + (self.lh - m.height) / 2.0;
        self.measured = true;
        self.cols = usize::MAX; // force relayout with the real advance
        self.layout();
    }

    fn tok_color(&self, t: Tok) -> (Color, bool) {
        let th = &self.opts.theme;
        match t {
            Tok::Text => (th.fg, false),
            Tok::Marker => (th.dim, false),
            Tok::Heading => (th.heading, true),
            Tok::Emph => (th.fg, false),
            Tok::Strong => (th.fg, true),
            Tok::Code => (th.link, false),
            Tok::Link => (th.link, false),
            Tok::Url => (th.dim, false),
            Tok::Quote => (th.dim, false),
            Tok::Html => (th.dim, false),
        }
    }

    /// Paint `damage` ∩ viewport.
    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, damage: Rect) {
        self.measure(text);
        self.layout();
        let Some(area) = damage.intersect(&self.viewport) else { return };
        let th = self.opts.theme.clone();
        c.set_clip(area);
        c.fill_rect(area, th.bg);
        let (x0, _) = self.text_x();
        let px = self.opts.font_px * 0.92 * self.opts.scale;
        let f_reg = text.font(FontStyle::Mono, px);
        let f_bold = text.font(FontStyle::MonoBold, px);
        let lh = self.lh as f64;
        let vy = self.viewport.y as f64 + self.top_pad();
        let first_row = ((self.scroll_y - self.top_pad()).max(0.0) / lh).floor() as u64;
        let total = self.total_rows();
        let sel = self.sel.range();
        let caret = self.sel.head;
        let caret_line = self.buf.line_of(caret);
        let tab = self.tab();
        let mut br = Vec::new();
        let mut row = first_row;
        let (mut l, mut sub) = self.line_of_row(row);
        let mut st = if l < self.rows.len() { self.state_at(l) } else { LineState::default() };
        let mut cur_line = usize::MAX;
        let mut toks: Vec<(Range<u32>, Tok)> = Vec::new();
        let mut line = String::new();
        while row < total.max(1) {
            let y = vy + row as f64 * lh - self.scroll_y;
            if y > (area.y + area.h) as f64 {
                break;
            }
            if l >= self.buf.line_count() {
                break;
            }
            if cur_line != l {
                self.buf.line_into(l, &mut line);
                wrap_breaks(&line, self.cols, tab, &mut br);
                let next = highlight::line(&line, st, &mut toks);
                cur_line = l;
                st = next;
            }
            let ls = self.buf.line_start(l);
            let rs = br[sub];
            let re = if sub + 1 < br.len() { br[sub + 1] } else { line.len() };
            let yi = y.round() as i32;
            let lhi = self.lh.ceil() as i32;
            if y + lh >= area.y as f64 {
                // current line background
                if l == caret_line && sel.is_empty() {
                    let mut bgc = th.code_bg;
                    bgc.a = bgc.a / 2;
                    c.fill_rect(Rect::new(self.viewport.x, yi, self.viewport.w, lhi), bgc);
                }
                // line numbers
                if self.opts.line_numbers && sub == 0 {
                    let num = (l + 1).to_string();
                    let run = text.shape(f_reg, &num);
                    let gx = x0 - self.gutter() + self.cw * 0.5 + (self.gutter() - self.cw * 2.0 - run.width).max(0.0);
                    let n = run.glyphs.len();
                    text.draw(c, &run, 0..n, gx, y as f32 + self.ascent, th.dim);
                }
                let colx = |a: usize, b: usize| x0 + cols_between(&line, rs, a.clamp(rs, b.max(rs)), tab, 0) as f32 * self.cw;
                // selection and matches
                let paint_range = |c: &mut Canvas, r: &Range<usize>, col: Color| {
                    let a = r.start.max(ls + rs);
                    let b = r.end.min(ls + re + if re == line.len() { 1 } else { 0 });
                    if a < b || (a == b && r.start < r.end && a == ls + re) {
                        let xa = colx(a - ls, re);
                        let mut xb = colx((b - ls).min(re), re);
                        if b > ls + re {
                            xb += self.cw * 0.5;
                        }
                        c.fill_rect(Rect::new(xa as i32, yi, ((xb - xa).ceil() as i32).max(2), lhi), col);
                    }
                };
                for (i, m) in self.matches.iter().enumerate() {
                    if m.end < ls + rs || m.start > ls + re {
                        continue;
                    }
                    let mut mc = th.link;
                    mc.a = if Some(i) == self.cur_match { 110 } else { 50 };
                    paint_range(c, m, mc);
                }
                if !sel.is_empty() {
                    paint_range(c, &sel, th.sel_bg);
                }
                // text, token by token
                let mut pos = rs;
                let mut ti = toks.partition_point(|t| (t.0.end as usize) <= rs);
                while pos < re {
                    let (end, tok) = match toks.get(ti) {
                        Some((r, t)) if (r.start as usize) <= pos => ((r.end as usize).min(re), *t),
                        Some((r, _)) => ((r.start as usize).min(re), Tok::Text),
                        None => (re, Tok::Text),
                    };
                    if end <= pos {
                        ti += 1;
                        continue;
                    }
                    let (col, bold) = self.tok_color(tok);
                    let font = if bold { f_bold } else { f_reg };
                    for (k, piece) in line[pos..end].split('\t').enumerate() {
                        let _ = k;
                        let off = piece.as_ptr() as usize - line.as_ptr() as usize;
                        if !piece.is_empty() {
                            let px0 = colx(off, re);
                            let run = text.shape(font, piece);
                            let n = run.glyphs.len();
                            text.draw(c, &run, 0..n, px0, y as f32 + self.ascent, col);
                            if tok == Tok::Emph || tok == Tok::Link {
                                let ux = colx(off + piece.len(), re);
                                if tok == Tok::Link {
                                    c.fill_rect(Rect::new(px0 as i32, (y as f32 + self.ascent + 2.0) as i32, (ux - px0) as i32, 1), col);
                                }
                            }
                        }
                    }
                    if let Some(sp) = &self.spell {
                        if tok == Tok::Text {
                            let seg = &line[pos..end];
                            let base = pos;
                            let mut ws: Option<usize> = None;
                            for (i, ch) in seg.char_indices().chain(std::iter::once((seg.len(), ' '))) {
                                if ch.is_alphabetic() || ch == '\'' {
                                    ws.get_or_insert(i);
                                } else if let Some(s0) = ws.take() {
                                    let w = &seg[s0..i];
                                    if w.chars().count() > 1 && !sp.check(w.trim_matches('\'')) {
                                        let xa = colx(base + s0, re);
                                        let xb = colx(base + i, re);
                                        let uy = (y as f32 + self.ascent + 3.0) as i32;
                                        let mut x = xa as i32;
                                        while x < xb as i32 {
                                            c.fill_rect(Rect::new(x, uy, 2, 1), Color::rgb(0xe05252));
                                            x += 4;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    pos = end;
                    if let Some((r, _)) = toks.get(ti) {
                        if pos >= r.end as usize {
                            ti += 1;
                        }
                    }
                }
                // caret and preedit
                let caret_rel = caret.wrapping_sub(ls);
                let on_row = caret >= ls + rs && (caret_rel < re || (caret_rel == re && (re == line.len())));
                if on_row {
                    let cx = colx(caret_rel, re);
                    if let Some((pre, _)) = &self.preedit {
                        let run = text.shape(f_reg, pre);
                        let n = run.glyphs.len();
                        c.fill_rect(Rect::new(cx as i32, yi, run.width.ceil() as i32, lhi), th.bg);
                        text.draw(c, &run, 0..n, cx, y as f32 + self.ascent, th.fg);
                        c.fill_rect(Rect::new(cx as i32, (y as f32 + self.ascent + 2.0) as i32, run.width.ceil() as i32, 1), th.fg);
                    } else if self.caret_on {
                        if self.block_caret {
                            let mut bc = th.fg;
                            bc.a = 120;
                            c.fill_rect(Rect::new(cx as i32, yi, self.cw.ceil() as i32, lhi), bc);
                        } else {
                            let w = (2.0 * self.opts.scale).round().max(1.0) as i32;
                            c.fill_rect(Rect::new(cx as i32, yi, w, lhi), th.fg);
                        }
                    }
                }
            }
            row += 1;
            sub += 1;
            if sub >= br.len() {
                sub = 0;
                l += 1;
            }
        }
        // scrollbar
        let content = total as f64 * lh + 2.0 * self.top_pad();
        if content > self.viewport.h as f64 {
            let vh = self.viewport.h as f64;
            let th_h = (vh * vh / content).max(24.0);
            let ty = self.viewport.y as f64 + (vh - th_h) * (self.scroll_y / self.max_scroll().max(1.0));
            let w = (4.0 * self.opts.scale) as i32;
            c.fill_round_rect(Rect::new(self.viewport.x + self.viewport.w - w - 2, ty as i32, w, th_h as i32), w as f32 / 2.0, th.scrollbar);
        }
        c.reset_clip();
    }

    // ---------------------------------------------------------------- editing

    /// Standard editing keys. Returns true if handled.
    pub fn key(&mut self, p: &mut dyn Platform, text: &mut Text, key: Key, mods: u8, typed: Option<&str>) -> bool {
        let _ = text;
        let ctrl = mods & mods::CTRL != 0;
        let shift = mods & mods::SHIFT != 0;
        self.caret_on = true;
        let mv = |e: &mut Editor, m: Motion| {
            e.buf.seal();
            e.move_cursor_inner(m, shift);
        };
        match key {
            Key::Left => mv(self, if ctrl { Motion::WordLeft } else { Motion::Left }),
            Key::Right => mv(self, if ctrl { Motion::WordRight } else { Motion::Right }),
            Key::Up => mv(self, Motion::Up),
            Key::Down => mv(self, Motion::Down),
            Key::Home => mv(self, if ctrl { Motion::DocStart } else { Motion::LineStart }),
            Key::End => mv(self, if ctrl { Motion::DocEnd } else { Motion::LineEnd }),
            Key::PageUp => mv(self, Motion::PageUp),
            Key::PageDown => mv(self, Motion::PageDown),
            Key::Backspace | Key::Delete => {
                let mut r = self.sel.range();
                if r.is_empty() {
                    let h = self.sel.head;
                    r = match (key == Key::Backspace, ctrl) {
                        (true, false) => self.buf.prev_grapheme(h)..h,
                        (true, true) => self.buf.word_start(h)..h,
                        (false, false) => h..self.buf.next_grapheme(h),
                        (false, true) => h..self.buf.word_end(h),
                    };
                }
                if !r.is_empty() {
                    let te = self.edit(r, "");
                    self.sel = Sel::caret(te.new_end);
                    self.goal_col = None;
                    self.reveal(self.sel.head, Align::Nearest);
                }
            }
            Key::Enter => {
                let lb = self.buf.line_break();
                self.insert(lb);
            }
            Key::Tab if !ctrl => {
                if self.opts.tab_width > 0 {
                    let (_, _, col) = self.row_of(self.sel.head);
                    let n = self.tab() - col % self.tab();
                    self.insert(&" ".repeat(n));
                } else {
                    self.insert("\t");
                }
            }
            Key::Insert if shift => p.request_paste(true),
            Key::Char(ch) if ctrl => match (ch, shift) {
                ('a', false) => {
                    self.sel = Sel { anchor: 0, head: self.buf.len() };
                }
                ('z', false) => {
                    self.undo();
                }
                ('z', true) | ('y', false) => {
                    self.redo();
                }
                ('c', false) | ('x', false) => {
                    if let Some(t) = self.selection_text() {
                        p.set_clipboard(t);
                        if ch == 'x' {
                            self.insert("");
                        }
                    }
                }
                ('v', false) => p.request_paste(false),
                _ => return false,
            },
            _ => match typed {
                Some(t) if !ctrl && !t.is_empty() && !t.chars().any(|c| c.is_control()) => {
                    self.insert(t);
                }
                _ => return false,
            },
        }
        true
    }

    /// Replace the selection with `s` and move the caret after it.
    pub fn insert(&mut self, s: &str) {
        let r = self.sel.range();
        let te = self.edit(r, s);
        self.sel = Sel::caret(te.new_end);
        self.goal_col = None;
        self.reveal(self.sel.head, Align::Nearest);
    }

    /// Replace a byte range, keeping the selection consistent.
    pub fn edit(&mut self, r: Range<usize>, s: &str) -> TextEdit {
        self.buf.note_selection(self.sel.anchor..self.sel.head);
        let te = self.buf.replace(r, s);
        let map = |o: usize| {
            if o <= te.start {
                o
            } else if o >= te.old_end {
                o + te.new_end - te.old_end
            } else {
                te.new_end
            }
        };
        self.sel = Sel { anchor: map(self.sel.anchor), head: map(self.sel.head) };
        self.matches.clear();
        self.layout();
        te
    }
    pub fn undo(&mut self) -> bool {
        match self.buf.undo() {
            Some(r) => {
                self.sel = Sel { anchor: r.start, head: r.end };
                self.after_history();
                true
            }
            None => false,
        }
    }
    pub fn redo(&mut self) -> bool {
        match self.buf.redo() {
            Some(r) => {
                self.sel = Sel::caret(r.end);
                self.after_history();
                true
            }
            None => false,
        }
    }
    fn after_history(&mut self) {
        let len = self.buf.len();
        self.sel.anchor = self.buf.snap(self.sel.anchor.min(len));
        self.sel.head = self.buf.snap(self.sel.head.min(len));
        self.goal_col = None;
        self.layout();
        self.reveal(self.sel.head, Align::Nearest);
    }
    pub fn set_preedit(&mut self, pre: Option<(String, Option<Range<usize>>)>) {
        self.preedit = pre.filter(|(s, _)| !s.is_empty());
    }
    /// Caret rectangle in buffer px.
    pub fn caret_rect(&self) -> Rect {
        let l = self.buf.line_of(self.sel.head);
        let ls = self.buf.line_start(l);
        let line = self.buf.line_text(l);
        let mut br = Vec::new();
        wrap_breaks(&line, self.cols, self.tab(), &mut br);
        let rel = (self.sel.head - ls).min(line.len());
        let r = br.partition_point(|&b| b <= rel).saturating_sub(1);
        let col = cols_between(&line, br[r], rel, self.tab(), 0);
        let row = self.prefix.get(l).copied().unwrap_or(0) + r as u64;
        let y = self.viewport.y as f64 + self.top_pad() + row as f64 * self.lh as f64 - self.scroll_y;
        let (x0, _) = self.text_x();
        Rect::new((x0 + col as f32 * self.cw) as i32, y as i32, 2, self.lh as i32)
    }
    pub fn set_caret_visible(&mut self, on: bool) {
        self.caret_on = on;
    }
    pub fn set_block_caret(&mut self, on: bool) {
        self.block_caret = on;
    }

    // ---------------------------------------------------------------- mouse

    pub fn press(&mut self, text: &mut Text, x: f64, y: f64, clicks: u8, shift: bool) -> bool {
        if !self.viewport_contains(x, y) {
            return false;
        }
        let off = self.src_at(text, x, y);
        self.buf.seal();
        self.caret_on = true;
        self.goal_col = None;
        self.dragging = true;
        self.drag_unit = clicks.clamp(1, 3);
        let unit = self.unit_at(off);
        self.drag_origin = unit.clone();
        if shift && clicks == 1 {
            self.sel.head = off;
        } else {
            self.sel = Sel { anchor: unit.start, head: unit.end };
        }
        true
    }
    fn unit_at(&self, off: usize) -> Range<usize> {
        match self.drag_unit {
            2 => self.buf.word_at(off),
            3 => {
                let l = self.buf.line_of(off);
                let end = if l + 1 < self.buf.line_count() { self.buf.line_start(l + 1) } else { self.buf.len() };
                self.buf.line_start(l)..end
            }
            _ => off..off,
        }
    }
    pub fn motion(&mut self, text: &mut Text, x: f64, y: f64, dragging: bool) -> bool {
        if !(dragging && self.dragging) {
            return false;
        }
        // auto-scroll when dragging past the edges
        let vt = self.viewport.y as f64;
        let vb = vt + self.viewport.h as f64;
        if y < vt {
            self.scroll(y - vt);
        } else if y > vb {
            self.scroll(y - vb);
        }
        let off = self.src_at(text, x, y);
        let u = self.unit_at(off);
        let o = self.drag_origin.clone();
        if u.start < o.start {
            self.sel = Sel { anchor: o.end, head: u.start };
        } else {
            self.sel = Sel { anchor: o.start, head: u.end.max(o.end) };
        }
        true
    }
    pub fn release(&mut self, x: f64, y: f64) -> bool {
        let _ = (x, y);
        let was = self.dragging;
        self.dragging = false;
        was
    }
    fn viewport_contains(&self, x: f64, y: f64) -> bool {
        let v = self.viewport;
        x >= v.x as f64 && y >= v.y as f64 && x < (v.x + v.w) as f64 && y < (v.y + v.h) as f64
    }
    pub fn scroll(&mut self, dy: f64) -> bool {
        let old = self.scroll_y;
        self.scroll_y = (self.scroll_y + dy).clamp(0.0, self.max_scroll());
        self.scroll_y != old
    }

    // ---------------------------------------------------------------- cursor

    pub fn move_cursor(&mut self, text: &mut Text, m: Motion, extend: bool) {
        let _ = text;
        self.buf.seal();
        self.move_cursor_inner(m, extend);
    }
    fn move_cursor_inner(&mut self, m: Motion, extend: bool) {
        self.layout();
        let h = self.sel.head;
        let sel = self.sel.range();
        let collapse = !extend && !sel.is_empty();
        let target = match m {
            Motion::Left if collapse => sel.start,
            Motion::Right if collapse => sel.end,
            Motion::Left => self.buf.prev_grapheme(h),
            Motion::Right => self.buf.next_grapheme(h),
            Motion::WordLeft => self.buf.word_start(h),
            Motion::WordRight => self.buf.word_end(h),
            Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown => {
                let (row, _, col) = self.row_of(h);
                let goal = *self.goal_col.get_or_insert(col);
                let page = ((self.viewport.h as f64 / self.lh as f64) as u64).saturating_sub(1).max(1);
                let total = self.total_rows().max(1);
                let nr = match m {
                    Motion::Up => row.checked_sub(1),
                    Motion::Down => (row + 1 < total).then_some(row + 1),
                    Motion::PageUp => Some(row.saturating_sub(page)),
                    _ => Some((row + page).min(total - 1)),
                };
                let t = match nr {
                    Some(r) => self.off_at_row_col(r, goal),
                    None if m == Motion::Up => 0,
                    None => self.buf.len(),
                };
                if matches!(m, Motion::PageUp | Motion::PageDown) {
                    let dy = (nr.unwrap_or(row) as f64 - row as f64) * self.lh as f64;
                    self.scroll(dy);
                }
                self.set_head(t, extend);
                return;
            }
            Motion::LineStart => {
                let (row, l, _) = self.row_of(h);
                let ls = self.buf.line_start(l);
                let rs = self.off_at_row_col(row, 0);
                if rs == ls {
                    let line = self.buf.line_text(l);
                    let indent = line.len() - line.trim_start().len();
                    if h == ls + indent { ls } else { ls + indent }
                } else {
                    rs
                }
            }
            Motion::LineEnd => {
                let (row, l, _) = self.row_of(h);
                let le = self.buf.line_end(l);
                let (rl, sub) = self.line_of_row(row);
                if rl == l && sub + 1 < self.rows[l] as usize {
                    let next = self.off_at_row_col(row + 1, 0);
                    self.buf.prev_grapheme(next)
                } else {
                    le
                }
            }
            Motion::DocStart => 0,
            Motion::DocEnd => self.buf.len(),
            Motion::LogicalLineStart => self.buf.line_start(self.buf.line_of(h)),
            Motion::LogicalLineEnd => self.buf.line_end(self.buf.line_of(h)),
        };
        self.goal_col = None;
        self.set_head(target, extend);
    }
    fn set_head(&mut self, off: usize, extend: bool) {
        let off = self.buf.snap(off);
        if extend {
            self.sel.head = off;
        } else {
            self.sel = Sel::caret(off);
        }
        self.reveal(off, Align::Nearest);
    }
    /// Byte offset at a visual row and column.
    fn off_at_row_col(&mut self, row: u64, col: usize) -> usize {
        let (l, sub) = self.line_of_row(row);
        if l >= self.buf.line_count() {
            return self.buf.len();
        }
        let ls = self.buf.line_start(l);
        self.buf.line_into(l, &mut self.line);
        let mut br = Vec::new();
        wrap_breaks(&self.line, self.cols, self.tab(), &mut br);
        let sub = sub.min(br.len() - 1);
        let rs = br[sub];
        let re = if sub + 1 < br.len() { br[sub + 1] } else { self.line.len() };
        let tab = self.tab();
        let mut c = 0;
        for (i, ch) in self.line[rs..re].char_indices() {
            let w = if ch == '\t' { tab - c % tab } else { char_cols(ch) };
            if c + w / 2 >= col && c + w > col {
                return ls + rs + i + if c + (w + 1) / 2 <= col { ch.len_utf8() } else { 0 };
            }
            c += w;
        }
        // end of row: on a wrapped row stay before the break
        if sub + 1 < br.len() {
            ls + self.buf_prev_in_line(re, rs)
        } else {
            ls + re
        }
    }
    fn buf_prev_in_line(&self, re: usize, rs: usize) -> usize {
        let mut i = re.saturating_sub(1).max(rs);
        while i > rs && !self.line.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
    pub fn set_cursor(&mut self, off: usize, extend: bool) {
        self.buf.seal();
        self.layout();
        self.goal_col = None;
        self.set_head(off.min(self.buf.len()), extend);
    }
    pub fn select(&mut self, r: Range<usize>) {
        self.layout();
        let len = self.buf.len();
        self.sel = Sel { anchor: self.buf.snap(r.start.min(len)), head: self.buf.snap(r.end.min(len)) };
        self.reveal(self.sel.head, Align::Nearest);
    }
    pub fn selection_text(&self) -> Option<String> {
        let r = self.sel.range();
        (!r.is_empty()).then(|| self.buf.slice(r))
    }
    /// Scroll so that `off` is placed per `align`.
    pub fn reveal(&mut self, off: usize, align: Align) {
        if self.rows.is_empty() || self.cols == 0 {
            self.layout();
        }
        if self.rows.is_empty() {
            return;
        }
        let off = off.min(self.buf.len());
        let (row, _, _) = self.row_of(off);
        let lh = self.lh as f64;
        let y = self.top_pad() + row as f64 * lh;
        let vh = self.viewport.h as f64;
        let want = match align {
            Align::Nearest => {
                let margin = lh * 2.0;
                if y - margin < self.scroll_y {
                    y - margin
                } else if y + lh + margin > self.scroll_y + vh {
                    y + lh + margin - vh
                } else {
                    self.scroll_y
                }
            }
            Align::Center => y - (vh - lh) / 2.0,
            Align::At(at) => y - at,
        };
        self.scroll_y = want.clamp(0.0, self.max_scroll());
    }
    pub fn top_src(&self) -> usize {
        if self.rows.is_empty() {
            return 0;
        }
        let row = ((self.scroll_y - self.top_pad()).max(0.0) / self.lh as f64) as u64;
        let (l, _) = self.line_of_row(row);
        self.buf.line_start(l.min(self.buf.line_count().saturating_sub(1)))
    }
    pub fn src_y(&self, off: usize) -> Option<f64> {
        if self.rows.is_empty() {
            return None;
        }
        let l = self.buf.line_of(off.min(self.buf.len()));
        let row = self.prefix.get(l).copied()?;
        let y = self.viewport.y as f64 + self.top_pad() + row as f64 * self.lh as f64 - self.scroll_y;
        (y >= self.viewport.y as f64 && y < (self.viewport.y + self.viewport.h) as f64).then_some(y)
    }
    pub fn src_at(&self, text: &mut Text, x: f64, y: f64) -> usize {
        let _ = text;
        if self.rows.is_empty() {
            return 0;
        }
        let rel = y - self.viewport.y as f64 - self.top_pad() + self.scroll_y;
        let total = self.total_rows();
        if rel < 0.0 {
            return 0;
        }
        let row = (rel / self.lh as f64) as u64;
        if row >= total {
            return self.buf.len();
        }
        let (x0, _) = self.text_x();
        let col = ((x as f32 - x0) / self.cw).round().max(0.0) as usize;
        // off_at_row_col needs &mut for scratch; use a local copy
        let (l, sub) = self.line_of_row(row);
        let ls = self.buf.line_start(l);
        let line = self.buf.line_text(l);
        let mut br = Vec::new();
        wrap_breaks(&line, self.cols, self.tab(), &mut br);
        let sub = sub.min(br.len() - 1);
        let rs = br[sub];
        let re = if sub + 1 < br.len() { br[sub + 1] } else { line.len() };
        let tab = self.tab();
        let mut c = 0;
        for (i, ch) in line[rs..re].char_indices() {
            let w = if ch == '\t' { tab - c % tab } else { char_cols(ch) };
            if c + w > col {
                return ls + rs + i + if col - c >= (w + 1) / 2 { ch.len_utf8() } else { 0 };
            }
            c += w;
        }
        if sub + 1 < br.len() {
            let mut i = re.saturating_sub(1).max(rs);
            while i > rs && !line.is_char_boundary(i) {
                i -= 1;
            }
            ls + i
        } else {
            ls + re
        }
    }
    pub fn set_matches(&mut self, m: Vec<Range<usize>>, cur: Option<usize>) {
        self.matches = m;
        self.cur_match = cur;
        if let Some(r) = cur.and_then(|i| self.matches.get(i)).cloned() {
            self.reveal(r.start, Align::Center);
        }
    }
    pub fn set_spell(&mut self, s: Option<Arc<dyn WordCheck>>) {
        self.spell = s;
    }
    /// 1-based (line, column in chars) of the caret.
    pub fn line_col(&self) -> (usize, usize) {
        let l = self.buf.line_of(self.sel.head);
        let ls = self.buf.line_start(l);
        let col = self.buf.slice(ls..self.sel.head).chars().count();
        (l + 1, col + 1)
    }
    pub fn invalidate_layout(&mut self) {
        self.measured = false;
        self.cols = 0;
        self.rows.clear();
    }
}
