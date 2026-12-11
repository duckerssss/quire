//! Block layout: split a block's text into styled pieces, shape each piece once, then
//! break the glyphs into lines (greedy, at cluster boundaries). Positions are in buffer
//! px: x relative to the content column's left edge, y relative to the block's top.

use crate::api::{Block, BlockKind, Task, st};
use crate::text::{FontId, FontStyle, Metrics, ShapedRun, Text};

/// Color role of a piece; resolved against the theme at draw time so a theme switch
/// needs no relayout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ink {
    Fg,
    Dim,
    Link,
    Heading,
}

/// Per-view font facts that layout and height estimates need.
pub struct FontSet {
    /// Scale (buffer px per logical px).
    pub s: f32,
    /// Body size in buffer px.
    pub px: f32,
    pub line_spacing: f32,
    /// Body line height in buffer px.
    pub lh: f32,
    /// Code block line height.
    pub lh_mono: f32,
    /// Heading line heights, levels 1..6.
    pub lh_head: [f32; 6],
    /// Average advance of body text per byte (for height estimates).
    pub adv: f32,
    /// True once measured with real fonts (false: guesses from the font size).
    pub real: bool,
}

pub const HEAD_SCALE: [f32; 6] = [2.0, 1.6, 1.3, 1.15, 1.0, 0.9];
/// Code (block and inline) size relative to the surrounding text.
pub const CODE_SCALE: f32 = 0.9;
/// Headings use a tighter line spacing than body text.
pub fn head_spacing(ls: f32) -> f32 {
    ls.min(1.25)
}

impl FontSet {
    /// Guesses before any font is loaded (height estimates for the first set_doc).
    pub fn guess(px: f32, s: f32, ls: f32) -> FontSet {
        let body = px * s;
        let mut lh_head = [0.0; 6];
        for (i, k) in HEAD_SCALE.iter().enumerate() {
            lh_head[i] = (body * k * head_spacing(ls)).round();
        }
        FontSet {
            s,
            px: body,
            line_spacing: ls,
            lh: (body * ls).round(),
            lh_mono: (body * CODE_SCALE * ls.min(1.35)).round(),
            lh_head,
            adv: body * 0.5,
            real: false,
        }
    }

    /// Measure with the regular face only: other faces load on first use, so the first
    /// frame never pays for a style it does not show. Mono/heading line heights stay
    /// guesses (they only feed height estimates; layout uses real metrics).
    pub fn measure(text: &mut Text, px: f32, s: f32, ls: f32) -> FontSet {
        let mut fs = FontSet::guess(px, s, ls);
        let reg = text.font(FontStyle::Regular, fs.px);
        let m = text.metrics(reg);
        fs.lh = line_h(m, fs.px, ls);
        let k = m.height / fs.px;
        fs.lh_mono = line_h(Metrics { height: m.height * CODE_SCALE, ..m }, fs.px * CODE_SCALE, ls.min(1.35));
        for (i, hk) in HEAD_SCALE.iter().enumerate() {
            let hpx = fs.px * hk;
            fs.lh_head[i] = line_h(Metrics { height: hpx * k, ..m }, hpx, head_spacing(ls));
        }
        const SAMPLE: &str = "The quick brown fox jumps over the lazy dog, and then it rested. ";
        fs.adv = text.measure(reg, SAMPLE) / SAMPLE.len() as f32;
        fs.real = true;
        fs
    }
}

/// Line height for a font: font size times the spacing factor, but never less than the
/// font's own recommended height. (metrics.height * spacing was tried first: with Noto
/// Sans, whose height is 1.36 em, 1.5 spacing looked double spaced.)
pub fn line_h(m: Metrics, px: f32, ls: f32) -> f32 {
    (px * ls).max(m.height).round()
}

/// One shaped piece of a block's text: a span (or part of one) between line/cell
/// separators. An image icon is a piece without glyphs and `icon > 0`.
pub struct Piece {
    pub run: ShapedRun,
    /// Byte range of block text covered.
    pub t0: u32,
    pub t1: u32,
    pub style: u16,
    /// Span index (for link targets and source mapping).
    pub span: u32,
    pub ink: Ink,
    pub asc: f32,
    pub desc: f32,
    /// Line height this piece asks for.
    pub lh: f32,
    /// Picture icon width (IMG placeholder), 0 for text.
    pub icon: f32,
}

/// A run of glyphs of one piece placed on one line.
#[derive(Clone, Copy, Debug)]
pub struct Frag {
    pub piece: u32,
    pub g0: u32,
    pub g1: u32,
    pub x: f32,
    pub w: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Line {
    pub top: f32,
    pub h: f32,
    pub base: f32,
    pub f0: u32,
    pub f1: u32,
    /// Block text byte range (t1 = start of the next line or the cell end).
    pub t0: u32,
    pub t1: u32,
    pub x0: f32,
    pub x1: f32,
}

/// A table cell (or the whole block for other kinds): column x range and its lines.
#[derive(Clone, Copy, Debug)]
pub struct Cell {
    pub x0: f32,
    pub x1: f32,
    pub l0: u32,
    pub l1: u32,
}

pub enum Marker {
    /// Ordered list number and its pen x.
    Text(ShapedRun, f32),
    /// Bullet shape (0 disc, 1 ring, 2 square) centered at x.
    Bullet(u8, f32),
}

pub struct Layout {
    pub pieces: Vec<Piece>,
    pub frags: Vec<Frag>,
    pub lines: Vec<Line>,
    pub cells: Vec<Cell>,
    /// Extra space above the content (headings).
    pub pad_top: f32,
    /// Height of the content box (code: including its padding).
    pub content_h: f32,
    /// Content left edge (indent), column-relative.
    pub x0: f32,
    /// List marker: number text shaped with the body font, or a drawn bullet.
    pub marker: Option<Marker>,
    /// Task check box (x, y, size), block-relative.
    pub task_box: Option<(f32, f32, f32)>,
    /// True if some glyph had no font yet (relayout after fallbacks arrive).
    pub missing: bool,
}

impl Layout {
    pub fn height(&self) -> f32 {
        self.pad_top + self.content_h
    }
}

/// Reusable scratch buffers for layout (no allocation once warmed up).
#[derive(Default)]
pub struct Scratch {
    atoms: Vec<Atom>,
    /// Decoded image sizes (buffer px) by Doc::images index; None = not ready.
    pub img: Vec<Option<(f32, f32)>>,
}

/// An unbreakable piece of a line (or a forced break). Words are runs of atoms up to
/// one with `brk`.
#[derive(Clone, Copy, Debug)]
struct Atom {
    /// u32::MAX for a forced line break.
    piece: u32,
    g0: u32,
    g1: u32,
    w: f32,
    /// Width of trailing whitespace (ignored when it would overflow the line).
    ws: f32,
    /// A line may break after this atom.
    brk: bool,
    /// Block text byte where this atom starts.
    t: u32,
}

/// Geometry constants of a view (buffer px) the layout needs.
pub struct Geo {
    pub col_w: f32,
    pub s: f32,
}

pub const QUOTE_INDENT: f32 = 20.0;
pub const LIST_INDENT: f32 = 28.0;
pub const CODE_PAD_X: f32 = 12.0;
pub const CODE_PAD_Y: f32 = 8.0;
pub const CELL_PAD: f32 = 12.0;

/// Left indent of a block's content (quotes + lists), column-relative.
pub fn indent(b: &Block, s: f32) -> f32 {
    (b.quote as f32 * QUOTE_INDENT + b.list as f32 * LIST_INDENT) * s
}

/// Space above a heading (not for the first block).
pub fn head_pad(level: u8, lh: f32) -> f32 {
    match level {
        1 => 0.9 * lh,
        2 => 0.7 * lh,
        _ => 0.4 * lh,
    }
}

/// Extra content below h1/h2 (space + underline rule).
pub fn head_rule_space(level: u8, s: f32) -> f32 {
    if level <= 2 { (6.0 * s).round() + s.max(1.0).round() } else { 0.0 }
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF |
        0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF |
        0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x2FFFD | 0x30000..=0x3FFFD)
}

fn char_at(s: &str, i: usize) -> char {
    s.get(i..).and_then(|t| t.chars().next()).unwrap_or('\0')
}

/// Lay out block `i` of `blocks`. `first` = it is the first block (no heading pad).
pub fn layout(text: &mut Text, fs: &FontSet, geo: &Geo, b: &Block, first: bool, sc: &mut Scratch) -> Layout {
    let s = geo.s;
    let mut lay = Layout {
        pieces: Vec::new(),
        frags: Vec::new(),
        lines: Vec::new(),
        cells: Vec::new(),
        pad_top: 0.0,
        content_h: 0.0,
        x0: indent(b, s).min(geo.col_w * 0.5),
        marker: None,
        task_box: None,
        missing: false,
    };
    let x0 = lay.x0;
    let width = (geo.col_w - x0).max(20.0 * s);
    match b.kind {
        BlockKind::Rule => {
            lay.content_h = fs.lh;
            lay.cells.push(Cell { x0, x1: geo.col_w, l0: 0, l1: 0 });
        }
        BlockKind::Code | BlockKind::Html => {
            let (px, py) = ((CODE_PAD_X * s).round(), (CODE_PAD_Y * s).round());
            let h = flow(text, fs, b, &mut lay, sc, 0, b.text.len() as u32, x0 + px, width - 2.0 * px, py);
            lay.content_h = h + py;
        }
        BlockKind::Heading(level) => {
            if !first {
                lay.pad_top = head_pad(level, fs.lh).round();
            }
            let h = flow(text, fs, b, &mut lay, sc, 0, b.text.len() as u32, x0, width, 0.0);
            lay.content_h = h + head_rule_space(level, s);
        }
        BlockKind::TableRow { .. } => {
            let n = b.text.bytes().filter(|&c| c == b'\t').count() + 1;
            let cw = width / n as f32;
            let pad = (CELL_PAD * s).round();
            let mut c0 = 0usize;
            let mut h: f32 = 0.0;
            for (ci, part) in b.text.split('\t').enumerate() {
                let c1 = c0 + part.len();
                let cx = x0 + ci as f32 * cw;
                h = h.max(flow(text, fs, b, &mut lay, sc, c0 as u32, c1 as u32, cx, (cw - pad).max(8.0 * s), 0.0));
                if let Some(c) = lay.cells.last_mut() {
                    c.x1 = cx + cw;
                }
                c0 = c1 + 1;
            }
            lay.content_h = h + (0.35 * fs.lh).round();
        }
        BlockKind::Para => {
            lay.content_h = flow(text, fs, b, &mut lay, sc, 0, b.text.len() as u32, x0, width, 0.0);
        }
    }
    // List marker / task box in the hanging indent, aligned with the first line.
    if let Some(l) = lay.lines.first().copied() {
        if b.list > 0 && b.task != Task::None {
            let size = (fs.px * 0.8).round();
            let x = x0 - size - (8.0 * s).round();
            let y = (l.top + (l.h - size) * 0.5).round();
            lay.task_box = Some((x, y, size));
        } else if b.list > 0 && !b.cont && !b.marker.is_empty() {
            let shape = match b.marker.as_str() {
                "•" => Some(0),
                "◦" => Some(1),
                "▪" => Some(2),
                _ => None,
            };
            lay.marker = Some(match shape {
                Some(k) => Marker::Bullet(k, x0 - (13.0 * s).round()),
                None => {
                    let f = text.font(FontStyle::Regular, fs.px);
                    let run = text.shape(f, &b.marker);
                    let x = x0 - run.width - (8.0 * s).round();
                    Marker::Text(run, x)
                }
            });
        }
    }
    lay
}

/// Font and ink for a span inside block `b`.
fn span_font(text: &mut Text, fs: &FontSet, b: &Block, style: u16) -> (FontId, Ink, f32) {
    let (size, base_bold, ls) = match b.kind {
        BlockKind::Heading(l) => {
            let k = HEAD_SCALE[(l.clamp(1, 6) - 1) as usize];
            (fs.px * k, true, head_spacing(fs.line_spacing))
        }
        BlockKind::TableRow { head } => (fs.px, head, fs.line_spacing),
        _ => (fs.px, false, fs.line_spacing),
    };
    let bold = base_bold || style & st::BOLD != 0;
    let italic = style & (st::ITALIC | st::IMG) != 0;
    let code_block = matches!(b.kind, BlockKind::Code | BlockKind::Html);
    let (fstyle, px, ls) = if code_block || style & st::CODE != 0 {
        let fstyle = if bold && !code_block { FontStyle::MonoBold } else { FontStyle::Mono };
        (fstyle, size * CODE_SCALE, if code_block { ls.min(1.35) } else { ls })
    } else {
        let fstyle = match (bold, italic) {
            (false, false) => FontStyle::Regular,
            (true, false) => FontStyle::Bold,
            (false, true) => FontStyle::Italic,
            (true, true) => FontStyle::BoldItalic,
        };
        (fstyle, size, ls)
    };
    let ink = if style & st::LINK != 0 {
        Ink::Link
    } else if style & (st::IMG | st::HTML) != 0 || b.kind == BlockKind::Html || b.quote > 0 {
        Ink::Dim
    } else if matches!(b.kind, BlockKind::Heading(_)) {
        Ink::Heading
    } else {
        Ink::Fg
    };
    let f = text.font(fstyle, px);
    (f, ink, line_h(text.metrics(f), px, ls))
}

/// Shape text bytes c0..c1 of `b` and break them into lines of `width` starting at
/// column x `x0` and block y `y0`. Pushes one Cell. Returns the bottom y.
#[allow(clippy::too_many_arguments)]
fn flow(
    text: &mut Text,
    fs: &FontSet,
    b: &Block,
    lay: &mut Layout,
    sc: &mut Scratch,
    c0: u32,
    c1: u32,
    x0: f32,
    width: f32,
    y0: f32,
) -> f32 {
    let Scratch { atoms, img: sc_img } = sc;
    atoms.clear();
    let src = b.text.as_str();
    let tab_split = !matches!(b.kind, BlockKind::TableRow { .. });
    let (base_font, _, base_lh) = span_font(text, fs, b, 0);
    let base_m = text.metrics(base_font);

    // 1. Pieces and atoms.
    for (si, sp) in b.spans.iter().enumerate() {
        let a = sp.text.start.max(c0);
        let e = sp.text.end.min(c1);
        let icon = sp.style & st::IMG != 0 && sp.text.start >= c0 && sp.text.start <= c1;
        if a >= e && !icon {
            continue;
        }
        let (font, ink, lh) = span_font(text, fs, b, sp.style);
        let m = text.metrics(font);
        if icon {
            if let Some(&Some((iw, ih))) = sc_img.get(sp.target as usize) {
                // Decoded picture: fit the line width, replaces the alt text.
                let k = (width / iw).min(1.0);
                let (w, h) = ((iw * k).round(), (ih * k).round());
                let pad = (fs.lh * 0.15).round();
                lay.pieces.push(Piece {
                    run: ShapedRun { font, glyphs: Vec::new(), width: w },
                    t0: a,
                    t1: e,
                    style: sp.style,
                    span: si as u32,
                    ink,
                    asc: h + pad,
                    desc: pad,
                    lh: h + 2.0 * pad,
                    icon: w,
                });
                atoms.push(Atom { piece: lay.pieces.len() as u32 - 1, g0: 0, g1: 0, w, ws: 0.0, brk: false, t: a });
                continue;
            }
            // Picture placeholder before the alt text.
            let w = (fs.px * 1.25).round();
            lay.pieces.push(Piece {
                run: ShapedRun { font, glyphs: Vec::new(), width: w },
                t0: a,
                t1: a,
                style: sp.style,
                span: si as u32,
                ink,
                asc: m.ascent,
                desc: m.descent,
                lh,
                icon: w,
            });
            atoms.push(Atom { piece: lay.pieces.len() as u32 - 1, g0: 0, g1: 0, w, ws: 0.0, brk: false, t: a });
        }
        let mut p = a as usize;
        let end = e as usize;
        while p < end {
            // Next separator ('\n' always, '\t' outside tables) within the span.
            let bytes = &src.as_bytes()[p..end];
            let sep = if tab_split { memchr::memchr2(b'\n', b'\t', bytes) } else { memchr::memchr(b'\n', bytes) };
            let q = sep.map_or(end, |k| p + k);
            if q > p {
                let run = text.shape(font, &src[p..q]);
                if run.glyphs.iter().any(|g| g.id == 0) {
                    lay.missing = true;
                }
                let pi = lay.pieces.len() as u32;
                // Atoms: break after spaces, after '-', around CJK ideographs.
                let g = &run.glyphs;
                let piece_str = &src[p..q];
                let mut g0 = 0usize;
                let mut w = 0.0f32;
                let mut ws = 0.0f32;
                let mut i = 0;
                while i < g.len() {
                    let cl = g[i].cluster as usize;
                    let ch = char_at(piece_str, cl);
                    w += g[i].x_adv;
                    if ch == ' ' || ch == '\u{3000}' || ch == '\u{200b}' {
                        ws += g[i].x_adv;
                    } else {
                        ws = 0.0;
                    }
                    let same_cluster = i + 1 < g.len() && g[i + 1].cluster as usize == cl;
                    if !same_cluster && i + 1 < g.len() {
                        let next = char_at(piece_str, g[i + 1].cluster as usize);
                        let brk = (ws > 0.0 && next != ' ')
                            || (ch == '-' && i > 0 && next != ' ' && next.is_alphanumeric())
                            || ch == '/' && next.is_alphanumeric() && w > fs.px * 6.0
                            || is_cjk(ch)
                            || is_cjk(next);
                        if brk {
                            atoms.push(Atom {
                                piece: pi,
                                g0: g0 as u32,
                                g1: i as u32 + 1,
                                w,
                                ws,
                                brk: true,
                                t: (p + g[g0].cluster as usize) as u32,
                            });
                            g0 = i + 1;
                            w = 0.0;
                            ws = 0.0;
                        }
                    }
                    i += 1;
                }
                if g0 < g.len() {
                    // Trailing whitespace at a piece end is still a break opportunity.
                    let brk = ws > 0.0;
                    atoms.push(Atom {
                        piece: pi,
                        g0: g0 as u32,
                        g1: g.len() as u32,
                        w,
                        ws,
                        brk,
                        t: (p + g[g0].cluster as usize) as u32,
                    });
                }
                lay.pieces.push(Piece {
                    run,
                    t0: p as u32,
                    t1: q as u32,
                    style: sp.style,
                    span: si as u32,
                    ink,
                    asc: m.ascent,
                    desc: m.descent,
                    lh,
                    icon: 0.0,
                });
            }
            if q < end {
                if src.as_bytes()[q] == b'\n' {
                    atoms.push(Atom { piece: u32::MAX, g0: 0, g1: 0, w: 0.0, ws: 0.0, brk: true, t: q as u32 });
                } else {
                    // Tab: a breakable gap of four spaces (code) or one em.
                    let w = if b.kind == BlockKind::Code { fs.px * CODE_SCALE * 0.6 * 4.0 } else { fs.px };
                    lay.pieces.push(Piece {
                        run: ShapedRun { font, glyphs: Vec::new(), width: w },
                        t0: q as u32,
                        t1: q as u32 + 1,
                        style: sp.style,
                        span: si as u32,
                        ink,
                        asc: m.ascent,
                        desc: m.descent,
                        lh,
                        icon: 0.0,
                    });
                    atoms.push(Atom { piece: lay.pieces.len() as u32 - 1, g0: 0, g1: 0, w, ws: w, brk: true, t: q as u32 });
                }
            }
            p = q + 1;
        }
    }

    // 2. Greedy line breaking.
    let l_first = lay.lines.len() as u32;
    let mut br = Breaker {
        lay,
        x0,
        x: 0.0,
        y: y0,
        f0: 0,
        t0: c0,
        base: (base_m.ascent, base_m.descent, base_lh),
    };
    br.f0 = br.lay.frags.len() as u32;
    let mut i = 0;
    while i < atoms.len() {
        if atoms[i].piece == u32::MAX {
            br.close(atoms[i].t + 1);
            i += 1;
            continue;
        }
        // Word: atoms i..=k.
        let mut k = i;
        let mut ww = atoms[i].w;
        while !atoms[k].brk && k + 1 < atoms.len() && atoms[k + 1].piece != u32::MAX {
            k += 1;
            ww += atoms[k].w;
        }
        let tail = atoms[k].ws;
        if br.x > 0.0 && br.x + ww - tail > width {
            br.close(atoms[i].t);
        }
        if ww - tail > width {
            // Longer than a line: break between glyphs.
            for a in &atoms[i..=k] {
                let piece = &br.lay.pieces[a.piece as usize];
                if piece.run.glyphs.is_empty() {
                    if br.x > 0.0 && br.x + a.w > width {
                        br.close(a.t);
                    }
                    br.place(a.piece, a.g0, a.g1, a.w);
                    continue;
                }
                for gi in a.g0..a.g1 {
                    let piece = &br.lay.pieces[a.piece as usize];
                    let g = piece.run.glyphs[gi as usize];
                    let t = piece.t0 + g.cluster;
                    if br.x > 0.0 && br.x + g.x_adv > width && g.x_adv > 0.0 {
                        br.close(t);
                    }
                    br.place(a.piece, gi, gi + 1, g.x_adv);
                }
            }
        } else {
            for a in &atoms[i..=k] {
                br.place(a.piece, a.g0, a.g1, a.w);
            }
        }
        i = k + 1;
    }
    if br.lay.frags.len() as u32 > br.f0 || br.lay.lines.len() as u32 == l_first {
        br.close(c1);
    }
    // Last line of the cell ends at the cell end.
    if let Some(l) = br.lay.lines.last_mut() {
        l.t1 = c1;
    }
    let y = br.y;
    let l1 = lay.lines.len() as u32;
    lay.cells.push(Cell { x0, x1: x0 + width, l0: l_first, l1 });
    y
}

struct Breaker<'a> {
    lay: &'a mut Layout,
    x0: f32,
    x: f32,
    y: f32,
    /// First frag of the open line.
    f0: u32,
    /// Text start of the open line.
    t0: u32,
    /// Ascent, descent, line height for empty lines.
    base: (f32, f32, f32),
}

impl Breaker<'_> {
    fn place(&mut self, piece: u32, g0: u32, g1: u32, w: f32) {
        let n = self.lay.frags.len() as u32;
        if n > self.f0 {
            let last = self.lay.frags.last_mut().expect("frag");
            if last.piece == piece && last.g1 == g0 && g1 > g0 {
                last.g1 = g1;
                last.w += w;
                self.x += w;
                return;
            }
        }
        self.lay.frags.push(Frag { piece, g0, g1, x: self.x0 + self.x, w });
        self.x += w;
    }

    /// End the open line; the next one starts at text byte `next_t`.
    fn close(&mut self, next_t: u32) {
        let f1 = self.lay.frags.len() as u32;
        let (mut asc, mut desc, mut lh) = (0.0f32, 0.0f32, 0.0f32);
        for f in &self.lay.frags[self.f0 as usize..] {
            let p = &self.lay.pieces[f.piece as usize];
            asc = asc.max(p.asc);
            desc = desc.max(p.desc);
            lh = lh.max(p.lh);
        }
        if f1 == self.f0 {
            (asc, desc, lh) = self.base;
        }
        let base = (self.y + (lh - (asc + desc)) * 0.5 + asc).round();
        self.lay.lines.push(Line {
            top: self.y,
            h: lh,
            base,
            f0: self.f0,
            f1,
            t0: self.t0,
            t1: next_t,
            x0: self.x0,
            x1: self.x0 + self.x,
        });
        self.y += lh;
        self.x = 0.0;
        self.f0 = f1;
        self.t0 = next_t;
    }
}

/// Height estimate for a block that has not been laid out (without spacing below).
pub fn estimate(fs: &FontSet, col_w: f32, b: &Block, first: bool) -> f32 {
    let width = (col_w - indent(b, fs.s)).max(20.0 * fs.s);
    let newlines = |t: &str| memchr::memchr_iter(b'\n', t.as_bytes()).count() as f32;
    match b.kind {
        BlockKind::Rule => fs.lh,
        BlockKind::Code | BlockKind::Html => {
            (newlines(&b.text) + 1.0) * fs.lh_mono + 2.0 * (CODE_PAD_Y * fs.s).round()
        }
        BlockKind::Heading(l) => {
            let l = l.clamp(1, 6);
            let k = HEAD_SCALE[(l - 1) as usize];
            let lines = (b.text.len() as f32 * fs.adv * k * 1.08 / width).ceil().max(1.0);
            let pad = if first { 0.0 } else { head_pad(l, fs.lh).round() };
            pad + lines * fs.lh_head[(l - 1) as usize] + head_rule_space(l, fs.s)
        }
        BlockKind::TableRow { .. } => fs.lh + (0.35 * fs.lh).round(),
        BlockKind::Para => {
            let lines = (b.text.len() as f32 * fs.adv / width).ceil().max(1.0) + newlines(&b.text);
            lines * fs.lh
        }
    }
}
