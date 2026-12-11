//! Rendered markdown view: lazy layout with height estimates + Fenwick tree, drawing,
//! scrolling, selection, hit testing. Owned by the `view` builder.
//!
//! Scroll position is an anchor: (top block, pixel offset into it). Blocks are laid out
//! only when they become visible; until then their height is an estimate. Measuring a
//! block changes the Fenwick sums below and above it, but never the anchor, so content
//! on screen does not jump.

/// Also used by the source editor for its line heights.
pub mod fenwick;
pub mod hl;
pub mod image;
mod layout;
mod table;

use crate::api::{BlockKind, Color, Doc, Rect, Task, Theme, st};
use crate::gfx::Canvas;
use crate::text::Text;
use fenwick::Fenwick;
use layout::{FontSet, Geo, Ink, Layout, Line, Marker, Scratch};

#[derive(Clone, Debug)]
pub struct ViewOpts {
    pub scale: f32,
    /// Body size in logical px (default 16).
    pub font_px: f32,
    /// Content column width in logical px (default 760).
    pub max_width: f32,
    /// Line height multiplier (default 1.5).
    pub line_spacing: f32,
    pub theme: Theme,
    /// Space between blocks, multiple of the default (1.0).
    pub block_spacing: f32,
    /// Minimum side margin in logical px.
    pub margin: f32,
}

/// Selection end point: block index and byte offset in Block::text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
struct Pos {
    block: u32,
    byte: u32,
}

/// Padding around the column (logical px).
const TOP_PAD: f32 = 32.0;
/// Layouts kept before far-away ones are dropped.
const MAX_LAYOUTS: usize = 3000;
/// Layouts kept around the anchor when dropping.
const KEEP_NEAR: usize = 400;

/// Coverage masks for task boxes and list bullets at one font size.
struct TaskMasks {
    size: u32,
    open: Vec<u8>,
    filled: Vec<u8>,
    check: Vec<u8>,
    /// Bullet mask size and the disc, ring and square bullets.
    bsize: u32,
    bullets: [Vec<u8>; 3],
}

pub struct View {
    opts: ViewOpts,
    doc: Doc,
    /// Buffer size.
    w: u32,
    /// Left edge of the viewport (window buffer px).
    vx: i32,
    /// Top edge of the viewport (window buffer px).
    vy: i32,
    waker: Option<std::sync::Arc<dyn crate::api::Waker>>,
    hl_data: Option<std::sync::Arc<hl::HlData>>,
    hl_rx: Option<std::sync::mpsc::Receiver<hl::HlData>>,
    /// Highlight runs per code block (None = no highlighting for it).
    hl_cache: std::collections::HashMap<usize, Option<Vec<hl::HlRun>>>,
    base_dir: Option<std::path::PathBuf>,
    /// Images by Doc::images index: 0 = not requested, 1 = loading, 2 = ready, 3 = failed.
    img_state: Vec<u8>,
    imgs: std::collections::HashMap<u32, std::sync::Arc<image::Decoded>>,
    img_tx: std::sync::mpsc::Sender<(u32, Option<image::Decoded>)>,
    img_rx: std::sync::mpsc::Receiver<(u32, Option<image::Decoded>)>,
    h: u32,
    fs: FontSet,
    /// Block heights including the spacing below each block.
    fen: Fenwick,
    lay: Vec<Option<Box<Layout>>>,
    /// Indices of blocks that have a layout (for eviction and set_doc reuse).
    laid: Vec<u32>,
    scratch: Scratch,
    /// Top block and offset (buffer px) of the screen top into it, padding excluded.
    anchor: usize,
    off: f64,
    /// The anchor was reached scrolling up: when it gets measured, keep its bottom fixed.
    from_bottom: bool,
    sel_anchor: Pos,
    sel_head: Pos,
    /// Unit range picked by the press that started the selection (char/word/block).
    sel_origin: (Pos, Pos),
    sel_unit: u8,
    dragging: bool,
    masks: Option<TaskMasks>,
}

impl View {
    pub fn new(opts: ViewOpts) -> View {
        let fs = FontSet::guess(opts.font_px, opts.scale, opts.line_spacing);
        let (img_tx, img_rx) = std::sync::mpsc::channel();
        View {
            opts,
            doc: Doc::default(),
            w: 1,
            vx: 0,
            vy: 0,
            waker: None,
            hl_data: None,
            hl_rx: None,
            hl_cache: std::collections::HashMap::new(),
            base_dir: None,
            img_state: Vec::new(),
            imgs: std::collections::HashMap::new(),
            img_tx,
            img_rx,
            h: 1,
            fs,
            fen: Fenwick::new(),
            lay: Vec::new(),
            laid: Vec::new(),
            scratch: Scratch::default(),
            anchor: 0,
            off: 0.0,
            from_bottom: false,
            sel_anchor: Pos::default(),
            sel_head: Pos::default(),
            sel_origin: (Pos::default(), Pos::default()),
            sel_unit: 1,
            dragging: false,
            masks: None,
        }
    }

    /// Replace the document. keep_pos: keep the same source offset at the top of the screen
    /// (prefix -> full swap must not visibly change anything).
    pub fn set_doc(&mut self, doc: Doc, keep_pos: bool) {
        let keep = keep_pos && self.anchor < self.doc.blocks.len();
        let top_src = if keep { self.doc.blocks[self.anchor].src.start } else { 0 };
        self.hl_cache.clear();
        self.img_state.clear();
        self.imgs.clear();
        self.scratch.img.clear();
        let old_doc = std::mem::replace(&mut self.doc, doc);
        let old_lay = std::mem::take(&mut self.lay);
        let old_laid = std::mem::take(&mut self.laid);
        let n = self.doc.blocks.len();
        self.lay.resize_with(n, || None);
        // Reuse layouts of blocks that did not change (same index, same content).
        let mut old_lay = old_lay;
        for i in old_laid {
            let i = i as usize;
            if i >= n {
                continue;
            }
            let (a, b) = (&old_doc.blocks[i], &self.doc.blocks[i]);
            let same = a.kind == b.kind
                && a.quote == b.quote
                && a.list == b.list
                && a.task == b.task
                && a.cont == b.cont
                && a.marker == b.marker
                && a.text == b.text
                && a.spans.len() == b.spans.len()
                && a.spans.iter().zip(&b.spans).all(|(x, y)| x.text == y.text && x.style == y.style);
            if same {
                if let Some(l) = old_lay.get_mut(i).and_then(|l| l.take()) {
                    self.lay[i] = Some(l);
                    self.laid.push(i as u32);
                }
            }
        }
        self.rebuild_heights();
        if keep && n > 0 {
            self.anchor = self.doc.blocks.partition_point(|b| b.src.start <= top_src).saturating_sub(1);
        } else {
            self.anchor = 0;
            self.off = 0.0;
        }
        if !keep {
            self.clear_selection();
        } else {
            let clamp = |p: &mut Pos, blocks: &[crate::api::Block]| {
                if p.block as usize >= blocks.len() {
                    *p = Pos::default();
                } else {
                    p.byte = p.byte.min(blocks[p.block as usize].text.len() as u32);
                }
            };
            clamp(&mut self.sel_anchor, &self.doc.blocks);
            clamp(&mut self.sel_head, &self.doc.blocks);
        }
    }

    #[allow(dead_code)] // for the source editor switch (phase 2)
    pub fn doc(&self) -> &Doc {
        &self.doc
    }

    pub fn set_opts(&mut self, opts: ViewOpts) {
        if opts.theme.code_theme != self.opts.theme.code_theme {
            self.hl_cache.clear();
        }
        let relayout = opts.scale != self.opts.scale
            || opts.font_px != self.opts.font_px
            || opts.max_width != self.opts.max_width
            || opts.line_spacing != self.opts.line_spacing
            || opts.block_spacing != self.opts.block_spacing
            || opts.margin != self.opts.margin;
        let ratio = if self.opts.scale > 0.0 { (opts.scale / self.opts.scale) as f64 } else { 1.0 };
        self.opts = opts;
        if relayout {
            self.off *= ratio;
            self.fs = FontSet::guess(self.opts.font_px, self.opts.scale, self.opts.line_spacing);
            self.masks = None;
            self.drop_layouts();
            self.rebuild_heights();
        }
    }

    /// Buffer px.
    pub fn resize(&mut self, w: u32, h: u32) {
        let old_col = self.col_w();
        self.w = w.max(1);
        self.h = h.max(1);
        if self.col_w() != old_col {
            self.drop_layouts();
            self.rebuild_heights();
        }
    }

    /// Draw `damage` (buffer px). Lays out only visible blocks.
    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, damage: Rect) {
        self.ensure_fonts(text);
        let full = Rect::new(0, 0, c.w as i32, c.h as i32);
        let vp = Rect::new(self.vx, self.vy, self.w as i32, self.h as i32);
        let Some(dmg) = damage.intersect(&full).and_then(|d| d.intersect(&vp)) else { return };
        c.set_clip(dmg);
        c.fill_rect(dmg, self.opts.theme.bg);
        if !self.doc.blocks.is_empty() {
            self.prepare(text);
            let pad = self.pad();
            let col_x = self.col_x();
            let (s0, s1) = self.sel_range();
            let has_sel = s0 != s1;
            let mut i = self.anchor;
            let mut y = self.vy as f32 + pad - self.off as f32;
            let bottom = (dmg.y + dmg.h) as f32;
            while i < self.doc.blocks.len() && y < bottom.min((self.vy + self.h as i32) as f32) {
                let bh = self.fen.get(i) as f32;
                if y + bh > dmg.y as f32 {
                    let sel = if has_sel && (i as u32) >= s0.block && (i as u32) <= s1.block {
                        let a = if i as u32 == s0.block { s0.byte } else { 0 };
                        let b = if i as u32 == s1.block { s1.byte } else { u32::MAX };
                        Some((a, b))
                    } else {
                        None
                    };
                    self.ensure_hl(i);
                    self.ensure_imgs(i);
                    self.draw_block(text, c, i, col_x, y, sel, dmg);
                }
                y += bh;
                i += 1;
            }
            self.draw_scrollbar(c);
        }
        c.set_clip(full);
    }

    /// Drop cached layouts (fonts changed, fallbacks arrived).
    pub fn invalidate_layout(&mut self) {
        self.drop_layouts();
        self.fs.real = false;
    }

    /// Scroll by dy buffer px. True if moved.
    pub fn scroll(&mut self, dy: f64) -> bool {
        if self.doc.blocks.is_empty() || dy == 0.0 {
            return false;
        }
        let old = self.scroll_y();
        let max = self.max_scroll().max(if dy < 0.0 { 0.0 } else { old });
        let new = (old + dy).clamp(0.0, max);
        if (new - old).abs() < 0.01 {
            return false;
        }
        self.set_scroll_y(new);
        self.from_bottom = dy < 0.0;
        true
    }

    pub fn page(&mut self, dir: i32) {
        let step = (self.h as f64 * 0.9).max(1.0);
        self.scroll(dir as f64 * step);
    }

    pub fn home_end(&mut self, end: bool) {
        if self.doc.blocks.is_empty() {
            return;
        }
        if end {
            // Draw clamps to the real end once the last screen is measured.
            self.set_scroll_y(f64::MAX / 4.0);
            self.from_bottom = true;
        } else {
            self.anchor = 0;
            self.off = 0.0;
            self.from_bottom = false;
        }
    }

    /// Select text bytes a..b of `block` and scroll it to the upper third of the screen.
    pub fn select_text(&mut self, block: u32, a: u32, b: u32) {
        let Some(bl) = self.doc.blocks.get(block as usize) else { return };
        let src = src_of(bl, a);
        self.sel_anchor = Pos { block, byte: a };
        self.sel_head = Pos { block, byte: b };
        self.scroll_to_src(src);
        self.scroll(-(self.h as f64) / 3.0);
    }

    /// Block at the top of the screen.
    pub fn top_block(&self) -> usize {
        self.anchor
    }

    #[allow(dead_code)] // for the source editor switch (phase 2)
    pub fn scroll_to_src(&mut self, src: u32) {
        if self.doc.blocks.is_empty() {
            return;
        }
        let i = self.block_at_src(src);
        self.anchor = i;
        self.off = 0.0;
        self.from_bottom = false;
        if let Some(l) = &self.lay[i] {
            let b = &self.doc.blocks[i];
            if let Some(line) = l.lines.iter().find(|ln| src_of(b, ln.t1.saturating_sub(1)) >= src) {
                self.off = (l.pad_top + line.top) as f64;
            }
        }
    }

    #[allow(dead_code)] // for the source editor switch (phase 2)
    pub fn top_src(&self) -> u32 {
        let Some(b) = self.doc.blocks.get(self.anchor) else { return 0 };
        if let Some(l) = &self.lay[self.anchor] {
            let y = self.off as f32 - l.pad_top;
            if let Some(line) = l.lines.iter().find(|ln| ln.top + ln.h > y) {
                return src_of(b, line.t0);
            }
        }
        b.src.start
    }

    /// Pointer in buffer px. True if a redraw is needed.
    pub fn press(&mut self, text: &mut Text, x: f64, y: f64, clicks: u8, shift: bool) -> bool {
        let _ = text;
        let had = self.has_selection();
        let Some(p) = self.hit(x, y) else {
            self.clear_selection();
            return had;
        };
        self.dragging = true;
        if shift {
            self.sel_head = p;
            self.sel_unit = 1;
            self.sel_origin = (self.sel_anchor, self.sel_anchor);
            return true;
        }
        self.sel_unit = clicks.clamp(1, 3);
        let (a, b) = self.unit_range(p, self.sel_unit);
        self.sel_origin = (a, b);
        self.sel_anchor = a;
        self.sel_head = b;
        had || a != b
    }

    pub fn motion(&mut self, text: &mut Text, x: f64, y: f64, dragging: bool) -> bool {
        let _ = text;
        if !dragging || !self.dragging {
            return false;
        }
        let Some(p) = self.hit(x, y) else { return false };
        let (u0, u1) = self.unit_range(p, self.sel_unit);
        let (o0, o1) = self.sel_origin;
        let (a, h) = if p < o0 { (o1, u0) } else { (o0, u1) };
        let changed = a != self.sel_anchor || h != self.sel_head;
        self.sel_anchor = a;
        self.sel_head = h;
        changed
    }

    pub fn release(&mut self, x: f64, y: f64) -> bool {
        let _ = (x, y);
        self.dragging = false;
        false
    }

    pub fn link_at(&self, x: f64, y: f64) -> Option<&str> {
        let (i, l, line) = self.line_at(x, y, true)?;
        let xr = (x as f32) - self.col_x();
        for f in &l.frags[line.f0 as usize..line.f1 as usize] {
            if xr >= f.x && xr < f.x + f.w {
                let p = &l.pieces[f.piece as usize];
                if p.style & st::LINK == 0 {
                    return None;
                }
                let sp = self.doc.blocks[i].spans.get(p.span as usize)?;
                return self.doc.links.get(sp.target as usize).map(|s| s.as_str());
            }
        }
        None
    }

    /// Source offset of the task mark under the pointer.
    pub fn task_at(&self, x: f64, y: f64) -> Option<u32> {
        let (i, top) = self.block_at_y(y)?;
        let b = &self.doc.blocks[i];
        if b.task == Task::None {
            return None;
        }
        let l = self.lay[i].as_ref()?;
        let (bx, by, size) = l.task_box?;
        let slop = 4.0 * self.fs.s;
        let x0 = self.col_x() + bx;
        let y0 = top + l.pad_top + by;
        let (x, y) = (x as f32, y as f32);
        (x >= x0 - slop && x <= x0 + size + slop && y >= y0 - slop && y <= y0 + size + slop).then_some(b.task_src)
    }

    #[allow(dead_code)] // for the source editor switch (phase 2)
    pub fn src_at(&self, x: f64, y: f64) -> u32 {
        match self.hit(x, y) {
            Some(p) => src_of(&self.doc.blocks[p.block as usize], p.byte),
            None => 0,
        }
    }

    pub fn selection(&self) -> Option<String> {
        let (a, b) = self.sel_range();
        if a == b {
            return None;
        }
        let mut out = String::new();
        for i in a.block..=b.block {
            let t = &self.doc.blocks.get(i as usize)?.text;
            let s = if i == a.block { a.byte as usize } else { 0 };
            let e = if i == b.block { (b.byte as usize).min(t.len()) } else { t.len() };
            if i > a.block {
                out.push_str("\n\n");
            }
            if let Some(part) = t.get(s.min(e)..e) {
                out.push_str(part);
            }
        }
        Some(out)
    }

    pub fn select_all(&mut self) {
        let Some(last) = self.doc.blocks.last() else { return };
        self.sel_anchor = Pos::default();
        self.sel_head = Pos { block: self.doc.blocks.len() as u32 - 1, byte: last.text.len() as u32 };
        self.sel_origin = (self.sel_anchor, self.sel_anchor);
    }

    pub fn has_selection(&self) -> bool {
        self.sel_anchor != self.sel_head
    }

    // ------------------------------------------------------------------ internals

    fn clear_selection(&mut self) {
        self.sel_anchor = Pos::default();
        self.sel_head = Pos::default();
        self.sel_origin = (Pos::default(), Pos::default());
        self.dragging = false;
    }

    /// Source byte range of the selection, if any.
    pub fn selection_src(&self) -> Option<std::ops::Range<u32>> {
        let (a, b) = self.sel_range();
        if a == b {
            return None;
        }
        let ba = self.doc.blocks.get(a.block as usize)?;
        let bb = self.doc.blocks.get(b.block as usize)?;
        Some(src_of(ba, a.byte)..src_of(bb, b.byte))
    }

    fn sel_range(&self) -> (Pos, Pos) {
        if self.sel_anchor <= self.sel_head { (self.sel_anchor, self.sel_head) } else { (self.sel_head, self.sel_anchor) }
    }

    fn pad(&self) -> f32 {
        (TOP_PAD * self.opts.scale).round()
    }

    fn col_w(&self) -> f32 {
        let s = self.opts.scale;
        (self.opts.max_width * s).min(self.w as f32 - 2.0 * self.opts.margin * s).max(40.0 * s).round()
    }

    fn col_x(&self) -> f32 {
        self.vx as f32 + ((self.w as f32 - self.col_w()) * 0.5).max(0.0).round()
    }

    fn scroll_y(&self) -> f64 {
        self.fen.prefix(self.anchor) + self.off
    }

    fn max_scroll(&self) -> f64 {
        (self.fen.total() + 2.0 * self.pad() as f64 - self.h as f64).max(0.0)
    }

    fn set_scroll_y(&mut self, y: f64) {
        let (i, off) = self.fen.find(y.max(0.0));
        self.anchor = i;
        self.off = off;
    }

    /// Spacing below block i.
    fn gap(&self, i: usize) -> f32 {
        let blocks = &self.doc.blocks;
        let Some(n) = blocks.get(i + 1) else { return 0.0 };
        let b = &blocks[i];
        let lh = self.fs.lh;
        if matches!(b.kind, BlockKind::TableRow { .. }) && matches!(n.kind, BlockKind::TableRow { .. }) {
            0.0
        } else if b.list > 0 && n.list > 0 {
            (0.25 * lh).round()
        } else {
            (0.75 * lh * self.opts.block_spacing).round()
        }
    }

    fn est_height(&self, i: usize) -> f64 {
        let h = match &self.lay[i] {
            Some(l) => l.height(),
            None => layout::estimate(&self.fs, self.col_w(), &self.doc.blocks[i], i == 0),
        };
        (h + self.gap(i)) as f64
    }

    /// Recompute all heights (estimates for blocks without layout) and the tree. O(n).
    fn rebuild_heights(&mut self) {
        let n = self.doc.blocks.len();
        let mut f = std::mem::replace(&mut self.fen, Fenwick::new());
        f.build((0..n).map(|i| self.est_height(i)));
        self.fen = f;
        if self.anchor >= n {
            self.anchor = n.saturating_sub(1);
            self.off = 0.0;
        }
    }

    fn drop_layouts(&mut self) {
        for &i in &self.laid {
            if let Some(l) = self.lay.get_mut(i as usize) {
                *l = None;
            }
        }
        self.laid.clear();
    }

    fn ensure_fonts(&mut self, text: &mut Text) {
        if self.fs.real {
            return;
        }
        self.fs = FontSet::measure(text, self.opts.font_px, self.opts.scale, self.opts.line_spacing);
        self.rebuild_heights();
    }

    /// Lay out block i if needed. Returns the height change.
    fn ensure(&mut self, text: &mut Text, i: usize) -> f64 {
        if self.lay[i].is_some() {
            return 0.0;
        }
        let geo = Geo { col_w: self.col_w(), s: self.fs.s };
        let l = layout::layout(text, &self.fs, &geo, &self.doc.blocks[i], i == 0, &mut self.scratch);
        let h = (l.height() + self.gap(i)) as f64;
        self.lay[i] = Some(Box::new(l));
        self.laid.push(i as u32);
        let old = self.fen.get(i);
        self.fen.set(i, h);
        h - old
    }

    /// Lay out the visible blocks, then clamp the scroll position to the content end.
    fn prepare(&mut self, text: &mut Text) {
        let n = self.doc.blocks.len();
        let pad = self.pad() as f64;
        // Task boxes and bullets are drawn from masks made on first need.
        let mut need_masks = false;
        for _ in 0..8 {
            let y = self.scroll_y();
            self.set_scroll_y(y);
            let d = self.ensure(text, self.anchor);
            if self.from_bottom && d != 0.0 {
                self.off = (self.off + d).max(0.0);
                let y = self.scroll_y();
                self.set_scroll_y(y);
                self.ensure(text, self.anchor);
            }
            let mut i = self.anchor;
            let mut y = pad - self.off;
            while i < n && y < self.h as f64 {
                self.ensure(text, i);
                let b = &self.doc.blocks[i];
                need_masks |= b.task != Task::None || (b.list > 0 && !b.marker.is_empty());
                y += self.fen.get(i);
                i += 1;
            }
            let max = self.max_scroll();
            if self.scroll_y() > max + 0.5 {
                self.set_scroll_y(max);
                self.from_bottom = true;
                continue;
            }
            break;
        }
        if self.laid.len() > MAX_LAYOUTS {
            self.evict();
        }
        // Task box and bullet masks for the current size.
        let size = (self.fs.px * 0.8).round().max(4.0) as u32;
        if need_masks && self.masks.as_ref().is_none_or(|m| m.size != size) {
            self.masks = Some(task_masks(size, self.fs.s));
        }
    }

    fn evict(&mut self) {
        let lo = self.anchor.saturating_sub(KEEP_NEAR);
        let hi = self.anchor + KEEP_NEAR;
        let lay = &mut self.lay;
        self.laid.retain(|&i| {
            let keep = (i as usize) >= lo && (i as usize) <= hi;
            if !keep {
                lay[i as usize] = None;
            }
            keep
        });
    }

    #[allow(dead_code)] // used by scroll_to_src and src_at (phase 2)
    fn block_at_src(&self, src: u32) -> usize {
        self.doc.blocks.partition_point(|b| b.src.start <= src).saturating_sub(1)
    }

    /// Block under screen y and its screen top.
    fn block_at_y(&self, y: f64) -> Option<(usize, f32)> {
        if self.doc.blocks.is_empty() {
            return None;
        }
        let cy = self.scroll_y() + y - self.vy as f64 - self.pad() as f64;
        if cy < 0.0 || cy >= self.fen.total() {
            return None;
        }
        let (i, off) = self.fen.find(cy);
        Some((i, (y - off) as f32))
    }

    /// Line under the pointer. `exact`: y must be inside the line and x inside the cell.
    fn line_at(&self, x: f64, y: f64, exact: bool) -> Option<(usize, &Layout, Line)> {
        let (i, top) = self.block_at_y(y)?;
        let l = self.lay[i].as_deref()?;
        let ly = y as f32 - top - l.pad_top;
        let xr = x as f32 - self.col_x();
        let cell = if l.cells.len() > 1 {
            l.cells.iter().find(|c| xr < c.x1).or(l.cells.last())?
        } else {
            l.cells.first()?
        };
        if exact && (xr < cell.x0 - 1.0 || xr > cell.x1) {
            return None;
        }
        let lines = &l.lines[cell.l0 as usize..cell.l1 as usize];
        let line = match lines.iter().find(|ln| ly < ln.top + ln.h) {
            Some(ln) if !exact || ly >= ln.top => *ln,
            Some(_) => return None,
            None if exact => return None,
            None => *lines.last()?,
        };
        Some((i, l, line))
    }

    /// Nearest text position to a screen point.
    fn hit(&self, x: f64, y: f64) -> Option<Pos> {
        let n = self.doc.blocks.len();
        if n == 0 {
            return None;
        }
        let cy = self.scroll_y() + y - self.vy as f64 - self.pad() as f64;
        if cy < 0.0 {
            return Some(Pos::default());
        }
        if cy >= self.fen.total() {
            return Some(Pos { block: n as u32 - 1, byte: self.doc.blocks[n - 1].text.len() as u32 });
        }
        let (i, _) = self.fen.find(cy);
        let Some((_, l, line)) = self.line_at(x, y, false) else {
            return Some(Pos { block: i as u32, byte: 0 });
        };
        let xr = x as f32 - self.col_x();
        Some(Pos { block: i as u32, byte: byte_at_x(l, &line, xr) })
    }

    /// Range of the char (1), word (2) or block (3) at p.
    fn unit_range(&self, p: Pos, unit: u8) -> (Pos, Pos) {
        let t = &self.doc.blocks[p.block as usize].text;
        let at = |byte: usize| Pos { block: p.block, byte: byte as u32 };
        match unit {
            3 => (at(0), at(t.len())),
            2 => {
                let k = (p.byte as usize).min(t.len());
                let word = |c: char| c.is_alphanumeric() || c == '_' || c == '\'';
                let mut a = k;
                for (j, c) in t[..k].char_indices().rev() {
                    if !word(c) {
                        break;
                    }
                    a = j;
                }
                let mut e = k;
                for (j, c) in t[k..].char_indices() {
                    if !word(c) {
                        break;
                    }
                    e = k + j + c.len_utf8();
                }
                if a == e {
                    // Not on a word: select the single character.
                    e = t[k..].chars().next().map_or(k, |c| k + c.len_utf8());
                }
                (at(a), at(e))
            }
            _ => (p, p),
        }
    }

    fn ink(&self, ink: Ink) -> Color {
        let t = &self.opts.theme;
        match ink {
            Ink::Fg => t.fg,
            Ink::Dim => t.dim,
            Ink::Link => t.link,
            Ink::Heading => t.heading,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_block(&self, text: &mut Text, c: &mut Canvas, i: usize, col_x: f32, top: f32, sel: Option<(u32, u32)>, dmg: Rect) {
        let Some(l) = self.lay[i].as_deref() else { return };
        let b = &self.doc.blocks[i];
        let t = &self.opts.theme;
        let s = self.fs.s;
        let y0 = top + l.pad_top;
        let px1 = s.max(1.0).round() as i32;
        let col_w = self.col_w();
        let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(x.round() as i32, y.round() as i32, w.round() as i32, h.round() as i32);

        // Quote bars, joined across the gap when the next block is quoted too.
        for d in 0..b.quote {
            let next_q = self.doc.blocks.get(i + 1).map_or(0, |n| n.quote);
            let extra = if next_q > d { self.gap(i) } else { 0.0 };
            let x = col_x + d as f32 * layout::QUOTE_INDENT * s;
            c.fill_rect(r(x, y0, (3.0 * s).max(2.0), l.content_h + extra), t.quote_bar);
        }
        match b.kind {
            BlockKind::Code | BlockKind::Html => {
                c.fill_rect(r(col_x + l.x0, y0, col_w - l.x0, l.content_h), t.code_bg);
            }
            BlockKind::Rule => {
                let y = (y0 + l.content_h * 0.5).round();
                c.fill_rect(Rect::new((col_x + l.x0) as i32, y as i32, (col_w - l.x0) as i32, px1), t.rule);
            }
            _ => {}
        }

        // Inline code backgrounds, below the selection.
        let (d0, d1) = (dmg.y as f32, (dmg.y + dmg.h) as f32);
        let code_block = matches!(b.kind, BlockKind::Code | BlockKind::Html);
        if !code_block {
            let pad = (2.0 * s).round();
            for line in &l.lines {
                let ly = y0 + line.top;
                if ly > d1 || ly + line.h < d0 {
                    continue;
                }
                let base = y0 + line.base;
                for f in &l.frags[line.f0 as usize..line.f1 as usize] {
                    let p = &l.pieces[f.piece as usize];
                    if p.style & st::CODE != 0 {
                        let fx = col_x + f.x;
                        c.fill_rect(r(fx - pad, base - p.asc - pad * 0.5, f.w + 2.0 * pad, p.asc + p.desc + pad), t.code_bg);
                    }
                }
            }
        }

        // Selection behind the text.
        if let Some((s0, s1)) = sel {
            for line in &l.lines {
                let hit = (s0 < line.t1 && s1 > line.t0) || (line.t0 == line.t1 && s0 <= line.t0 && s1 > line.t0);
                if !hit {
                    continue;
                }
                let xa = if s0 <= line.t0 { line.x0 } else { x_of_byte(l, line, s0) };
                let mut xb = if s1 >= line.t1 { line.x1 } else { x_of_byte(l, line, s1) };
                if s1 >= line.t1 && xb - xa < 4.0 * s {
                    xb = xa + (self.fs.px * 0.4).round();
                }
                if xb > xa {
                    c.fill_rect(r(col_x + xa, y0 + line.top, xb - xa, line.h), t.sel_bg);
                }
            }
        }

        // Marker or task box.
        match (&l.marker, l.lines.first(), &self.masks) {
            (Some(Marker::Text(run, mx)), Some(line), _) => {
                text.draw(c, run, 0..run.glyphs.len(), col_x + mx, y0 + line.base, t.dim);
            }
            (Some(Marker::Bullet(k, cx)), Some(line), Some(m)) => {
                let half = m.bsize as f32 * 0.5;
                let cy = y0 + line.base - self.fs.px * 0.3;
                let (x, y) = ((col_x + cx - half).round() as i32, (cy - half).round() as i32);
                c.blend_mask(x, y, &m.bullets[*k as usize % 3], m.bsize, m.bsize, t.dim);
            }
            _ => {}
        }
        if let (Some((bx, by, _)), Some(m)) = (l.task_box, &self.masks) {
            let (x, y) = ((col_x + bx).round() as i32, (y0 + by).round() as i32);
            if b.task == Task::Done {
                c.blend_mask(x, y, &m.filled, m.size, m.size, t.link);
                c.blend_mask(x, y, &m.check, m.size, m.size, t.bg);
            } else {
                c.blend_mask(x, y, &m.open, m.size, m.size, t.task_box);
            }
        }

        // Text lines.
        for line in &l.lines {
            let ly = y0 + line.top;
            if ly > d1 || ly + line.h < d0 {
                continue;
            }
            let base = y0 + line.base;
            for f in &l.frags[line.f0 as usize..line.f1 as usize] {
                let p = &l.pieces[f.piece as usize];
                let color = self.ink(p.ink);
                let fx = col_x + f.x;
                if p.icon > 0.0 && p.style & st::IMG != 0 && self.imgs.contains_key(&b.spans[p.span as usize].target) {
                    let im = &self.imgs[&b.spans[p.span as usize].target];
                    let y = (base - p.asc + p.desc).round() as i32;
                    c.blend_rgba(fx.round() as i32, y, &im.rgba, im.w, im.h);
                } else if p.icon > 0.0 {
                    draw_icon(c, fx, base, p.icon, p.asc, s, color);
                } else if let Some(Some(runs)) = self.hl_cache.get(&i) {
                    // Highlighted code: draw glyphs in same-color groups.
                    let gl = &p.run.glyphs;
                    let (mut g, mut x) = (f.g0 as usize, fx);
                    while g < f.g1 as usize {
                        let col = hl::color_at(runs, p.t0 + gl[g].cluster).unwrap_or(color);
                        let (g0, x0) = (g, x);
                        while g < f.g1 as usize && hl::color_at(runs, p.t0 + gl[g].cluster).unwrap_or(color) == col {
                            x += gl[g].x_adv;
                            g += 1;
                        }
                        text.draw(c, &p.run, g0..g, x0, base, col);
                    }
                } else if f.g1 > f.g0 {
                    text.draw(c, &p.run, f.g0 as usize..f.g1 as usize, fx, base, color);
                }
                if p.style & st::LINK != 0 {
                    let uy = (base + (p.desc * 0.35).max(1.0)).round();
                    c.fill_rect(Rect::new(fx.round() as i32, uy as i32, f.w.round() as i32, px1), color);
                }
                if p.style & st::STRIKE != 0 {
                    let sy = (base - p.asc * 0.3).round();
                    c.fill_rect(Rect::new(fx.round() as i32, sy as i32, f.w.round() as i32, px1), color);
                }
            }
        }

        // Rules under h1/h2 and table header rows.
        let under = match b.kind {
            BlockKind::Heading(lv) => lv <= 2,
            BlockKind::TableRow { head } => head,
            _ => false,
        };
        if under {
            let y = (y0 + l.content_h).round() as i32 - px1;
            c.fill_rect(Rect::new((col_x + l.x0) as i32, y, (col_w - l.x0) as i32, px1), t.rule);
        }
    }

    fn draw_scrollbar(&self, c: &mut Canvas) {
        let total = self.fen.total() + 2.0 * self.pad() as f64;
        let h = self.h as f64;
        if total <= h + 0.5 {
            return;
        }
        let s = self.opts.scale as f64;
        let th = (h * h / total).max(32.0 * s).min(h);
        let max = self.max_scroll().max(1.0);
        let ty = (self.scroll_y() / max).clamp(0.0, 1.0) * (h - th);
        let w = (5.0 * s).round().max(3.0);
        let x = self.vx as f64 + self.w as f64 - w - (3.0 * s).round();
        c.fill_rect(
            Rect::new(x as i32, self.vy + ty.round() as i32, w as i32, th.round() as i32),
            self.opts.theme.scrollbar,
        );
    }
}

/// Source offset of block text byte `byte`: span source + delta, clamped to the block.
#[allow(dead_code)] // used by src_at, which the source editor calls (phase 2)
fn src_of(b: &crate::api::Block, byte: u32) -> u32 {
    let k = b.spans.partition_point(|sp| sp.text.start <= byte).saturating_sub(1);
    let src = match b.spans.get(k) {
        Some(sp) if sp.src != u32::MAX => sp.src.saturating_add(byte.saturating_sub(sp.text.start)),
        _ => b.src.start,
    };
    src.clamp(b.src.start, b.src.end.max(b.src.start))
}

/// Block text byte where glyph `gi` of piece `p` ends.
fn glyph_end(p: &layout::Piece, gi: usize) -> u32 {
    let g = &p.run.glyphs;
    let c = g[gi].cluster;
    g[gi + 1..].iter().find(|n| n.cluster != c).map_or(p.t1, |n| p.t0 + n.cluster)
}

/// Text position nearest to column x on a line.
fn byte_at_x(l: &Layout, line: &Line, x: f32) -> u32 {
    let frags = &l.frags[line.f0 as usize..line.f1 as usize];
    let Some(first) = frags.first() else { return line.t0 };
    if x <= first.x {
        return l.pieces[first.piece as usize].t0.max(line.t0);
    }
    for f in frags {
        let p = &l.pieces[f.piece as usize];
        if f.g1 == f.g0 {
            if x < f.x + f.w {
                return if x < f.x + f.w * 0.5 { p.t0 } else { p.t1 };
            }
            continue;
        }
        let mut gx = f.x;
        for gi in f.g0 as usize..f.g1 as usize {
            let adv = p.run.glyphs[gi].x_adv;
            if x < gx + adv {
                return if x < gx + adv * 0.5 { p.t0 + p.run.glyphs[gi].cluster } else { glyph_end(p, gi) };
            }
            gx += adv;
        }
    }
    let f = frags.last().expect("frag");
    let p = &l.pieces[f.piece as usize];
    if f.g1 > f.g0 { glyph_end(p, f.g1 as usize - 1) } else { p.t1 }
}

/// Column x of text position `byte` on a line.
fn x_of_byte(l: &Layout, line: &Line, byte: u32) -> f32 {
    for f in &l.frags[line.f0 as usize..line.f1 as usize] {
        let p = &l.pieces[f.piece as usize];
        if f.g1 == f.g0 {
            if byte <= p.t0 {
                return f.x;
            }
            continue;
        }
        let mut gx = f.x;
        for gi in f.g0 as usize..f.g1 as usize {
            if p.t0 + p.run.glyphs[gi].cluster >= byte {
                return gx;
            }
            gx += p.run.glyphs[gi].x_adv;
        }
    }
    line.x1
}

/// Picture placeholder: a framed box with a small "mountain".
fn draw_icon(c: &mut Canvas, x: f32, base: f32, w: f32, asc: f32, s: f32, color: Color) {
    let t = s.max(1.0).round() as i32;
    let bw = (w - 4.0 * s).round() as i32;
    let bh = (asc * 0.8).round() as i32;
    let bx = (x + s).round() as i32;
    let by = (base - asc * 0.8).round() as i32;
    c.fill_rect(Rect::new(bx, by, bw, t), color);
    c.fill_rect(Rect::new(bx, by + bh - t, bw, t), color);
    c.fill_rect(Rect::new(bx, by, t, bh), color);
    c.fill_rect(Rect::new(bx + bw - t, by, t, bh), color);
    // Steps of a small mountain.
    let step = (bw / 5).max(1);
    for k in 0..3 {
        let hh = (bh / 2 - k * bh / 8).max(t);
        c.fill_rect(Rect::new(bx + step * (k + 1), by + bh - hh, step, hh), color);
    }
}

/// Render task box masks with tiny-skia (alpha channel as coverage).
fn task_masks(size: u32, s: f32) -> TaskMasks {
    use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};
    let n = size as f32;
    let alpha = |pm: &Pixmap| pm.data().chunks_exact(4).map(|p| p[3]).collect::<Vec<u8>>();
    let rrect = |inset: f32| {
        let (x0, y0, x1, y1) = (inset, inset, n - inset, n - inset);
        let r = (n * 0.22).min((x1 - x0) * 0.5);
        let mut pb = PathBuilder::new();
        pb.move_to(x0 + r, y0);
        pb.line_to(x1 - r, y0);
        pb.quad_to(x1, y0, x1, y0 + r);
        pb.line_to(x1, y1 - r);
        pb.quad_to(x1, y1, x1 - r, y1);
        pb.line_to(x0 + r, y1);
        pb.quad_to(x0, y1, x0, y1 - r);
        pb.line_to(x0, y0 + r);
        pb.quad_to(x0, y0, x0 + r, y0);
        pb.close();
        pb.finish()
    };
    let paint = Paint::default();
    let mut open = Pixmap::new(size, size).expect("mask size");
    let mut filled = Pixmap::new(size, size).expect("mask size");
    let mut check = Pixmap::new(size, size).expect("mask size");
    let sw = (1.5 * s).max(1.2);
    if let Some(p) = rrect(sw * 0.5) {
        let stroke = Stroke { width: sw, ..Stroke::default() };
        open.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
    }
    if let Some(p) = rrect(0.0) {
        filled.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
    }
    let mut pb = PathBuilder::new();
    pb.move_to(n * 0.24, n * 0.52);
    pb.line_to(n * 0.43, n * 0.71);
    pb.line_to(n * 0.77, n * 0.31);
    if let Some(p) = pb.finish() {
        let stroke = Stroke { width: (n * 0.14).max(1.5), line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
        check.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
    }
    // Bullets: disc, ring, square.
    let bsize = (n * 0.45).round().max(3.0) as u32;
    let bn = bsize as f32;
    let r = bn * 0.4;
    let mut disc = Pixmap::new(bsize, bsize).expect("mask size");
    let mut ring = Pixmap::new(bsize, bsize).expect("mask size");
    let mut square = Pixmap::new(bsize, bsize).expect("mask size");
    if let Some(p) = PathBuilder::from_circle(bn * 0.5, bn * 0.5, r) {
        disc.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
    }
    let rw = (1.2 * s).max(1.0);
    if let Some(p) = PathBuilder::from_circle(bn * 0.5, bn * 0.5, r - rw * 0.5) {
        let stroke = Stroke { width: rw, ..Stroke::default() };
        ring.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
    }
    let q = bn * 0.5 - r * 0.85;
    if let Some(rect) = tiny_skia::Rect::from_xywh(q, q, bn - 2.0 * q, bn - 2.0 * q) {
        square.fill_path(&PathBuilder::from_rect(rect), &paint, FillRule::Winding, Transform::identity(), None);
    }
    TaskMasks {
        size,
        open: alpha(&open),
        filled: alpha(&filled),
        check: alpha(&check),
        bsize,
        bullets: [alpha(&disc), alpha(&ring), alpha(&square)],
    }
}

// ---------------------------------------------------------------- feature wave contract
// SKELETON (view builder): these bodies are harmless placeholders so the app can call
// them before the real implementations land. Replace each one and remove the allow.
#[allow(dead_code, unused_variables)]
impl View {
    /// Area of the window (buffer px) the view owns: content is drawn and hit-tested
    /// relative to r.x/r.y, nothing outside r is touched. resize(w, h) stays as
    /// set_viewport(Rect::new(0, 0, w, h)).
    pub fn set_viewport(&mut self, r: Rect) {
        self.vx = r.x;
        self.vy = r.y;
        self.resize(r.w.max(1) as u32, r.h.max(1) as u32);
    }
    /// Directory relative image URLs resolve against (the file's folder).
    pub fn set_base_dir(&mut self, dir: Option<std::path::PathBuf>) {
        self.base_dir = dir;
    }

    /// Request decoding of the images in block `i`.
    fn ensure_imgs(&mut self, i: usize) {
        let Some(w) = self.waker.clone() else { return };
        let b = &self.doc.blocks[i];
        if self.img_state.len() < self.doc.images.len() {
            self.img_state.resize(self.doc.images.len(), 0);
        }
        for sp in &b.spans {
            if sp.style & st::IMG == 0 || sp.target == u32::MAX {
                continue;
            }
            let k = sp.target;
            if self.img_state.get(k as usize) != Some(&0) {
                continue;
            }
            self.img_state[k as usize] = 1;
            let url = &self.doc.images[k as usize];
            if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("data:") {
                self.img_state[k as usize] = 3;
                continue;
            }
            let rel = url.strip_prefix("file://").unwrap_or(url);
            let path = match &self.base_dir {
                Some(d) if !std::path::Path::new(rel).is_absolute() => d.join(rel),
                _ => std::path::PathBuf::from(rel),
            };
            let max_w = self.col_w() as u32;
            let (tx, w) = (self.img_tx.clone(), w.clone());
            std::thread::spawn(move || {
                let r = image::decode(&path, max_w).ok();
                if tx.send((k, r)).is_ok() {
                    w.wake();
                }
            });
        }
    }

    pub fn img(&self, k: u32) -> Option<&image::Decoded> {
        self.imgs.get(&k).map(|a| &**a)
    }
    /// Waker for image decoding and syntax loading threads (started lazily on first need,
    /// never before the first frame).
    pub fn set_waker(&mut self, w: std::sync::Arc<dyn crate::api::Waker>) {
        self.waker = Some(w);
    }
    /// Collect finished images / highlighting. True = relayout happened, redraw.
    pub fn poll(&mut self) -> bool {
        let mut relayout = false;
        while let Ok((k, r)) = self.img_rx.try_recv() {
            let st = match r {
                Some(d) => {
                    if self.scratch.img.len() <= k as usize {
                        self.scratch.img.resize(k as usize + 1, None);
                    }
                    self.scratch.img[k as usize] = Some((d.w as f32, d.h as f32));
                    self.imgs.insert(k, std::sync::Arc::new(d));
                    relayout = true;
                    2
                }
                None => 3,
            };
            if let Some(s) = self.img_state.get_mut(k as usize) {
                *s = st;
            }
        }
        if relayout {
            self.drop_layouts();
            self.rebuild_heights();
            return true;
        }
        if let Some(d) = self.hl_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.hl_rx = None;
            self.hl_data = Some(std::sync::Arc::new(d));
            self.hl_cache.clear();
            return true;
        }
        false
    }

    pub fn img_loading(&self) -> bool {
        self.img_state.contains(&1)
    }

    pub fn hl_loading(&self) -> bool {
        self.hl_rx.is_some()
    }

    /// Compute highlighting for code block `i` if possible (starts the loader thread).
    fn ensure_hl(&mut self, i: usize) {
        let b = &self.doc.blocks[i];
        if b.kind != BlockKind::Code || b.lang.is_empty() || self.hl_cache.contains_key(&i) {
            return;
        }
        match &self.hl_data {
            Some(d) => {
                let runs = hl::highlight(d, &b.lang, &b.text, self.opts.theme.code_theme);
                self.hl_cache.insert(i, runs);
            }
            None => {
                if self.hl_rx.is_none() {
                    if let Some(w) = self.waker.clone() {
                        let (tx, rx) = std::sync::mpsc::channel();
                        std::thread::spawn(move || {
                            if tx.send(hl::load()).is_ok() {
                                w.wake();
                            }
                        });
                        self.hl_rx = Some(rx);
                    }
                }
            }
        }
    }
    /// Search the rendered text (Block::text, so markup is ignored) and return the source
    /// byte ranges of the matches (mapped through Span::src; a match crossing spans maps
    /// from its first to its last char), in document order.
    pub fn find(&self, req: &crate::api::FindReq) -> Vec<std::ops::Range<u32>> {
        Vec::new()
    }
    /// Highlight matches (source ranges, as returned by find) and scroll the current one
    /// into view (centered if off screen).
    pub fn set_matches(&mut self, m: Vec<std::ops::Range<u32>>, cur: Option<usize>) {}
    /// Index into doc().outline of the section containing the screen top.
    pub fn current_heading(&self) -> Option<usize> {
        None
    }
    /// Swap in a reparsed document after edits (md::incr::reparse). Blocks outside
    /// `changed` keep their layouts (blocks after it are shifted); the screen top stays
    /// on the same source text.
    pub fn replace_doc(&mut self, doc: Doc, changed: std::ops::Range<usize>) {
        self.set_doc(doc, true);
    }
    /// y (buffer px, window coordinates) where source offset `src` is drawn, if on screen.
    pub fn src_y(&self, src: u32) -> Option<f64> {
        None
    }
    /// Scroll so that the text at `src` is drawn at window y (buffer px). Used for exact
    /// mode switching (the line under the caret stays at the same height).
    pub fn scroll_to_src_at(&mut self, src: u32, y: f64) {
        self.scroll_to_src(src);
    }
}
