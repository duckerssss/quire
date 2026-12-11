//! Left panel, modelled on Bear / Obsidian's Notebook Navigator: two columns.
//!
//! - Library column: space switcher, then "All notes", "Recent", "Pinned", the folders the
//!   user added (folders only, expandable) and #tags. Or, on the Outline tab, the current
//!   document's headings.
//! - Note list column: the notes of the selected library item, newest first, with title,
//!   preview line and date.
//!
//! Resizable by dragging the library column's right edge; slides in and out.

use crate::api::{Heading, Rect, Theme};
use crate::gfx::Canvas;
use crate::text::{FontStyle, Text};
use crate::ui::anim::Anim;
use crate::ui::files;
use crate::ui::icons::{self, Icon};
use crate::ui::kit::{self, Fonts};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const MIN_W: f32 = 170.0;
pub const MAX_W: f32 = 480.0;
pub const LIST_W: f32 = 290.0;
const ROW: f32 = 30.0;
const SECTION: f32 = 32.0;
const SPACE_H: f32 = 46.0;
const TABS: f32 = 36.0;
const NOTE_H: f32 = 70.0;
const LIST_HEAD: f32 = 46.0;
const INDENT: f32 = 14.0;
const GRIP: f32 = 5.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    /// Library + note list.
    Files,
    Outline,
}

/// What the note list shows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Filter {
    All,
    Recent,
    Pinned,
    Folder(PathBuf),
    Tag(String),
}

impl Filter {
    pub fn title(&self) -> String {
        match self {
            Filter::All => "All notes".into(),
            Filter::Recent => "Recent".into(),
            Filter::Pinned => "Pinned".into(),
            Filter::Folder(p) => name_of(p),
            Filter::Tag(t) => format!("#{t}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Note {
    pub path: PathBuf,
    pub title: String,
    pub snippet: String,
    /// Seconds since the epoch.
    pub mtime: u64,
}

struct Node {
    path: PathBuf,
    depth: u16,
    expanded: bool,
    has_kids: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    Nav(u8),
    Section(u8),
    AddFolder,
    Tree(usize),
    Tag(usize),
    Heading(usize),
    Empty(&'static str),
}

pub struct Sidebar {
    pub open: bool,
    /// Library column width, logical px.
    pub width: f32,
    pub tab: Tab,
    scroll: f64,
    list_scroll: f64,
    hover: Option<usize>,
    /// 1 = space header, 2.. = tabs, 10 = list header button, 11 = section "+" button.
    hover_part: u8,
    list_hover: Option<usize>,
    resizing: bool,
    roots: Vec<PathBuf>,
    nodes: Vec<Node>,
    /// File currently shown (highlighted).
    pub current: Option<PathBuf>,
    pub pinned: Vec<PathBuf>,
    /// (tag, files), sorted by tag.
    pub tags: Vec<(String, Vec<PathBuf>)>,
    pub space_name: String,
    pub filter: Filter,
    pub notes: Vec<Note>,
    pub notes_loading: bool,
    /// Show the note list column.
    pub show_list: bool,
    slide: Anim,
}

pub enum Act {
    None,
    Redraw,
    Heading(usize),
    Open(PathBuf, bool),
    /// Right-click on a note or folder: (path, is_dir, at, is_root).
    ItemMenu(PathBuf, bool, (i32, i32), bool),
    SpaceMenu((i32, i32)),
    /// New note in the selected folder (or the first folder).
    NewNote,
    /// Open today's daily note.
    Today,
    AddFolder,
    /// Selected library item changed: reload the note list.
    Filter,
    /// The tab changed (save state).
    TabChanged,
}

pub fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned())
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    files::scan_dir(dir).into_iter().filter(|e| e.dir).map(|e| e.path).collect()
}

impl Sidebar {
    pub fn new(open: bool, width: f32, tab: Tab) -> Self {
        Sidebar {
            open,
            width: width.clamp(MIN_W, MAX_W),
            tab,
            scroll: 0.0,
            list_scroll: 0.0,
            hover: None,
            hover_part: 0,
            list_hover: None,
            resizing: false,
            roots: Vec::new(),
            nodes: Vec::new(),
            current: None,
            pinned: Vec::new(),
            tags: Vec::new(),
            space_name: String::new(),
            filter: Filter::All,
            notes: Vec::new(),
            notes_loading: false,
            show_list: true,
            slide: Anim::at(if open { 1.0 } else { 0.0 }),
        }
    }

    fn list_on(&self) -> bool {
        self.show_list && self.tab == Tab::Files
    }

    fn nav_w(&self, scale: f32) -> i32 {
        kit::px(self.width, scale)
    }

    fn list_w(&self, scale: f32) -> i32 {
        if self.list_on() { kit::px(LIST_W, scale) } else { 0 }
    }

    /// Layout width in buffer px (0 when closed): both columns.
    pub fn buf_w(&self, scale: f32) -> i32 {
        if self.open { self.nav_w(scale) + self.list_w(scale) } else { 0 }
    }

    pub fn set_open(&mut self, open: bool, now: u64) {
        self.open = open;
        self.slide.go(if open { 1.0 } else { 0.0 }, 180.0, now);
    }

    pub fn animating(&self, now: u64) -> bool {
        self.slide.running(now)
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Folder new notes go to: the selected folder, else the first root.
    pub fn target_dir(&self) -> Option<PathBuf> {
        match &self.filter {
            Filter::Folder(p) => Some(p.clone()),
            _ => self.roots.first().cloned(),
        }
    }

    pub fn set_roots(&mut self, roots: Vec<PathBuf>) {
        if roots != self.roots {
            self.roots = roots;
            self.build_nodes();
            if let Filter::Folder(f) = &self.filter {
                if !self.roots.iter().any(|r| f.starts_with(r)) {
                    self.filter = Filter::All;
                }
            }
        }
    }

    fn build_nodes(&mut self) {
        self.nodes = self
            .roots
            .iter()
            .map(|r| Node { path: r.clone(), depth: 0, expanded: false, has_kids: !subdirs(r).is_empty() })
            .collect();
    }

    /// Rescan folders, keeping expanded ones open.
    pub fn refresh(&mut self) {
        let open: HashSet<PathBuf> = self.nodes.iter().filter(|n| n.expanded).map(|n| n.path.clone()).collect();
        self.build_nodes();
        let mut i = 0;
        while i < self.nodes.len() {
            if open.contains(&self.nodes[i].path) {
                self.toggle_dir(i);
            }
            i += 1;
        }
    }

    fn toggle_dir(&mut self, i: usize) {
        let depth = self.nodes[i].depth;
        if self.nodes[i].expanded {
            let end = self.nodes[i + 1..].iter().position(|r| r.depth <= depth).map_or(self.nodes.len(), |k| i + 1 + k);
            self.nodes.drain(i + 1..end);
            self.nodes[i].expanded = false;
        } else {
            let kids: Vec<Node> = subdirs(&self.nodes[i].path)
                .into_iter()
                .map(|p| {
                    let has_kids = !subdirs(&p).is_empty();
                    Node { path: p, depth: depth + 1, expanded: false, has_kids }
                })
                .collect();
            self.nodes.splice(i + 1..i + 1, kids);
            self.nodes[i].expanded = true;
        }
    }

    pub fn set_tab(&mut self, tab: Tab) {
        if tab != self.tab {
            self.tab = tab;
            self.scroll = 0.0;
            self.hover = None;
        }
    }

    fn rows(&self, outline: usize) -> Vec<Row> {
        let mut v = Vec::new();
        match self.tab {
            Tab::Files => {
                v.push(Row::Nav(3));
                v.push(Row::Nav(0));
                v.push(Row::Nav(1));
                if !self.pinned.is_empty() {
                    v.push(Row::Nav(2));
                }
                v.push(Row::Section(0));
                if self.roots.is_empty() {
                    v.push(Row::AddFolder);
                }
                v.extend((0..self.nodes.len()).map(Row::Tree));
                if !self.tags.is_empty() {
                    v.push(Row::Section(1));
                    v.extend((0..self.tags.len()).map(Row::Tag));
                }
            }
            Tab::Outline => {
                if outline == 0 {
                    v.push(Row::Empty("No headings"));
                }
                v.extend((0..outline).map(Row::Heading));
            }
        }
        v
    }

    fn row_h(r: Row, f: &Fonts) -> i32 {
        match r {
            Row::Section(_) => f.px(SECTION),
            Row::AddFolder => f.px(ROW + 16.0),
            _ => f.px(ROW),
        }
    }

    fn list_top(f: &Fonts) -> i32 {
        f.px(SPACE_H) + f.px(TABS) + f.px(4.0)
    }

    /// Row index at y, and the row's top y.
    fn row_at(&self, f: &Fonts, rows: &[Row], y: f64) -> Option<(usize, i32)> {
        let mut yy = Self::list_top(f) as f64 - self.scroll;
        for (i, r) in rows.iter().enumerate() {
            let h = Self::row_h(*r, f) as f64;
            if y >= yy && y < yy + h {
                return Some((i, yy.round() as i32));
            }
            yy += h;
        }
        None
    }

    fn tab_rects(f: &Fonts, w: i32) -> [(Rect, Tab); 2] {
        let y = f.px(SPACE_H);
        let tw = (w - f.px(16.0)) / 2;
        let x0 = f.px(8.0);
        [(Rect::new(x0, y, tw, f.px(TABS)), Tab::Files), (Rect::new(x0 + tw, y, tw, f.px(TABS)), Tab::Outline)]
    }

    /// "+" button on the FOLDERS section row.
    fn section_plus(f: &Fonts, w: i32, row_y: i32) -> Rect {
        Rect::new(w - f.px(34.0), row_y + (f.px(SECTION) - f.px(22.0)) / 2, f.px(22.0), f.px(22.0))
    }

    /// "New note" button in the note list header.
    fn list_plus(f: &Fonts, x0: i32, lw: i32) -> Rect {
        Rect::new(x0 + lw - f.px(40.0), (f.px(LIST_HEAD) - f.px(28.0)) / 2, f.px(28.0), f.px(28.0))
    }

    fn note_at(&self, f: &Fonts, y: f64) -> Option<usize> {
        let top = f.px(LIST_HEAD) as f64;
        if y < top {
            return None;
        }
        let i = ((y - top + self.list_scroll) / f.px(NOTE_H) as f64) as usize;
        (i < self.notes.len()).then_some(i)
    }

    /// Pointer press inside the panel (or its grip). button: 1 left, 2 middle, 3 right.
    #[allow(clippy::too_many_arguments)]
    pub fn press(&mut self, text: &mut Text, x: f64, y: f64, scale: f32, _h: i32, outline: usize, button: u8) -> Act {
        let f = Fonts::get(text, scale);
        let nw = self.nav_w(scale);
        if !self.open || x > (self.buf_w(scale) as f32 + GRIP * scale) as f64 {
            return Act::None;
        }
        if button == 1 && (x - nw as f64).abs() <= (GRIP * scale) as f64 {
            self.resizing = true;
            return Act::None;
        }
        let at = (x as i32, y as i32);
        // Note list column.
        if x > nw as f64 {
            if !self.list_on() {
                return Act::None;
            }
            if kit::inside(Self::list_plus(&f, nw, self.list_w(scale)), x, y) {
                return if button == 1 { Act::NewNote } else { Act::None };
            }
            let Some(i) = self.note_at(&f, y) else { return Act::None };
            let p = self.notes[i].path.clone();
            return match button {
                3 => Act::ItemMenu(p, false, at, false),
                2 => Act::Open(p, true),
                _ => Act::Open(p, false),
            };
        }
        if y < f.px(SPACE_H) as f64 {
            return Act::SpaceMenu((f.px(8.0), f.px(SPACE_H)));
        }
        for (r, t) in Self::tab_rects(&f, nw) {
            if kit::inside(r, x, y) {
                self.set_tab(t);
                return Act::TabChanged;
            }
        }
        let rows = self.rows(outline);
        let Some((i, ry)) = self.row_at(&f, &rows, y) else { return Act::None };
        match rows[i] {
            Row::Heading(k) if button == 1 => Act::Heading(k),
            Row::Nav(3) if button == 1 => Act::Today,
            Row::Nav(k) if button == 1 => {
                self.filter = match k {
                    0 => Filter::All,
                    1 => Filter::Recent,
                    _ => Filter::Pinned,
                };
                Act::Filter
            }
            Row::Section(0) if kit::inside(Self::section_plus(&f, nw, ry), x, y) => Act::AddFolder,
            Row::AddFolder => Act::AddFolder,
            Row::Tree(k) => {
                let n = &self.nodes[k];
                if button == 3 {
                    return Act::ItemMenu(n.path.clone(), true, at, n.depth == 0);
                }
                if button != 1 {
                    return Act::None;
                }
                let xx = f.px(14.0) as f64 + n.depth as f64 * (INDENT * scale) as f64;
                // The chevron toggles; the name selects (and opens a collapsed folder).
                if x < xx + (14.0 * scale) as f64 {
                    if n.has_kids {
                        self.toggle_dir(k);
                    }
                    return Act::Redraw;
                }
                let path = n.path.clone();
                if self.filter == Filter::Folder(path.clone()) {
                    if n.has_kids {
                        self.toggle_dir(k);
                    }
                    return Act::Redraw;
                }
                if !n.expanded && n.has_kids {
                    self.toggle_dir(k);
                }
                self.filter = Filter::Folder(path);
                Act::Filter
            }
            Row::Tag(k) if button == 1 => {
                self.filter = Filter::Tag(self.tags[k].0.clone());
                Act::Filter
            }
            _ => Act::None,
        }
    }

    pub fn release(&mut self) -> bool {
        std::mem::take(&mut self.resizing)
    }

    pub fn resizing(&self) -> bool {
        self.resizing
    }

    /// Pointer motion. True = redraw (and, when resizing, relayout).
    pub fn motion(&mut self, text: &mut Text, x: f64, y: f64, scale: f32, outline: usize) -> bool {
        if self.resizing {
            let w = (x as f32 / scale).clamp(MIN_W, MAX_W).round();
            let changed = w != self.width;
            self.width = w;
            return changed;
        }
        let f = Fonts::get(text, scale);
        let nw = self.nav_w(scale);
        let mut part = 0u8;
        let mut lh = None;
        let mut h = None;
        if x > nw as f64 {
            if kit::inside(Self::list_plus(&f, nw, self.list_w(scale)), x, y) {
                part = 10;
            } else {
                lh = self.note_at(&f, y);
            }
        } else if y < f.px(SPACE_H) as f64 {
            part = 1;
        } else if y < (f.px(SPACE_H) + f.px(TABS)) as f64 {
            part = 2 + Self::tab_rects(&f, nw).iter().position(|(r, _)| kit::inside(*r, x, y)).unwrap_or(9) as u8;
        } else {
            let rows = self.rows(outline);
            if let Some((i, ry)) = self.row_at(&f, &rows, y) {
                match rows[i] {
                    Row::Section(0) if kit::inside(Self::section_plus(&f, nw, ry), x, y) => part = 11,
                    Row::Section(_) | Row::Empty(_) => {}
                    _ => h = Some(i),
                }
            }
        }
        let changed = h != self.hover || part != self.hover_part || lh != self.list_hover;
        self.hover = h;
        self.hover_part = part;
        self.list_hover = lh;
        changed
    }

    pub fn leave(&mut self) -> bool {
        let ch = self.hover.is_some() || self.hover_part != 0 || self.list_hover.is_some();
        self.hover = None;
        self.hover_part = 0;
        self.list_hover = None;
        ch
    }

    pub fn over_grip(&self, x: f64, scale: f32) -> bool {
        let w = self.nav_w(scale) as f64;
        self.open && (x - w).abs() <= (GRIP * scale) as f64
    }

    /// Scroll the column under x.
    pub fn scroll(&mut self, x: f64, dy: f64, scale: f32, outline: usize, h: i32) -> bool {
        let f_px = |v: f32| (v * scale).round() as f64;
        if x > self.nav_w(scale) as f64 {
            let total = self.notes.len() as f64 * f_px(NOTE_H) + f_px(LIST_HEAD + 8.0);
            let max = (total - h as f64).max(0.0);
            let s = (self.list_scroll + dy).clamp(0.0, max);
            let changed = s != self.list_scroll;
            self.list_scroll = s;
            return changed;
        }
        let rows = self.rows(outline);
        let total: f64 = rows
            .iter()
            .map(|r| match r {
                Row::Section(_) => f_px(SECTION),
                Row::AddFolder => f_px(ROW + 16.0),
                _ => f_px(ROW),
            })
            .sum::<f64>()
            + f_px(SPACE_H + TABS + 16.0);
        let max = (total - h as f64).max(0.0);
        let s = (self.scroll + dy).clamp(0.0, max);
        let changed = s != self.scroll;
        self.scroll = s;
        changed
    }

    pub fn set_notes(&mut self, notes: Vec<Note>) {
        self.notes = notes;
        self.notes_loading = false;
        self.list_scroll = 0.0;
        self.list_hover = None;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, t: &Theme, h: i32, scale: f32, outline: &[Heading], cur: Option<usize>, now: u64) {
        let e = self.slide.get(now);
        if e <= 0.001 {
            return;
        }
        let f = Fonts::get(text, scale);
        let w = self.nav_w(scale);
        let full = w + self.list_w(scale);
        // Slide: the panel is drawn shifted left by (1 - e) of its width.
        let dx = -((1.0 - e) * full as f32).round() as i32;
        if full + dx <= 0 {
            return;
        }
        if self.list_on() {
            let lw = self.list_w(scale);
            self.draw_list(text, c, t, &f, h, scale, dx + w, lw);
            let line = f.px(1.0).max(1);
            c.fill_rect(Rect::new(dx + full - line, 0, line, h), t.ui_border);
            c.reset_clip();
        }
        self.draw_nav(text, c, t, &f, h, scale, outline, cur, dx, w);
        c.reset_clip();
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_nav(&mut self, text: &mut Text, c: &mut Canvas, t: &Theme, f: &Fonts, h: i32, scale: f32, outline: &[Heading], cur: Option<usize>, dx: i32, w: i32) {
        let r = Rect::new(0, 0, (w + dx).max(0), h);
        if r.w == 0 {
            return;
        }
        c.set_clip(r);
        c.fill_rect(r, t.ui_bg);
        let line = f.px(1.0).max(1);
        c.fill_rect(Rect::new(w + dx - line, 0, line, h), t.ui_border);
        let pad = f.px(14.0) as f32;
        let x = |v: f32| v + dx as f32;
        let right = (w + dx) as f32;

        let rows = self.rows(outline.len());
        let min_level = outline.iter().map(|h| h.level).min().unwrap_or(1);
        let mut y = Self::list_top(f) as f64 - self.scroll;
        for (i, row) in rows.iter().enumerate() {
            let rh = Self::row_h(*row, f);
            let yi = y.round() as i32;
            y += rh as f64;
            if yi + rh < Self::list_top(f) || yi > h {
                continue;
            }
            // Highlight hugs the text: 3 px in from the row top and bottom.
            let rr = Rect::new(f.px(10.0) + dx, yi + f.px(4.0), w - f.px(20.0), rh - f.px(8.0));
            let b = f.baseline(yi, rh);
            let selected = match row {
                Row::Heading(k) => Some(*k) == cur,
                Row::Nav(k) => *k < 3 && self.filter == [Filter::All, Filter::Recent, Filter::Pinned][*k as usize],
                Row::Tree(k) => self.filter == Filter::Folder(self.nodes[*k].path.clone()),
                Row::Tag(k) => self.filter == Filter::Tag(self.tags[*k].0.clone()),
                _ => false,
            };
            // Selected rows have no background: accent icon and bold text mark them.
            if !selected && self.hover == Some(i) && !matches!(row, Row::AddFolder) {
                c.fill_round_rect(rr, 5.0 * scale, kit::alpha(t.ui_fg, 14));
            }
            let icon_box = |xx: f32| Rect::new(xx as i32, yi, f.px(18.0), rh);
            let icol = if selected { t.accent } else { kit::dim(t) };
            match *row {
                Row::Nav(k) => {
                    let (icon, label, n) = match k {
                        0 => (Icon::Notes, "All notes", None),
                        1 => (Icon::Recent, "Recent", None),
                        3 => (Icon::Today, "Today", None),
                        _ => (Icon::Pinned, "Pinned", Some(self.pinned.len())),
                    };
                    icons::draw(text, c, icon, icon_box(x(pad)), scale * 0.85, icol);
                    let tx = x(pad) + 26.0 * scale;
                    kit::draw_str(text, c, if selected { f.bold } else { f.reg }, label, tx, b, right - tx - pad, t.ui_fg);
                    if let Some(n) = n {
                        let s = n.to_string();
                        let nw = kit::width(text, f.reg, &s);
                        kit::draw_str(text, c, f.reg, &s, right - pad - nw, b, nw + 1.0, kit::dim(t));
                    }
                }
                Row::Section(k) => {
                    let name = if k == 0 { "FOLDERS" } else { "TAGS" };
                    kit::label(text, c, FontStyle::Bold, 11.0 * scale, name, x(pad), b + 3.0 * scale, w as f32, kit::dim(t));
                    if k == 0 {
                        let pr = Self::section_plus(f, w, yi);
                        let pr = Rect::new(pr.x + dx, pr.y, pr.w, pr.h);
                        if self.hover_part == 11 {
                            c.fill_round_rect(pr, 5.0 * scale, t.ui_hover);
                        }
                        icons::draw(text, c, Icon::Plus, pr, scale * 0.75, kit::dim(t));
                    }
                }
                Row::AddFolder => {
                    let br = Rect::new(rr.x + f.px(4.0), yi + f.px(6.0), rr.w - f.px(8.0), rh - f.px(12.0));
                    let hov = self.hover == Some(i);
                    c.fill_round_rect(br, 7.0 * scale, kit::alpha(t.accent, if hov { 80 } else { 44 }));
                    let ib = Rect::new(br.x + f.px(10.0), br.y, f.px(18.0), br.h);
                    icons::draw(text, c, Icon::Folder, ib, scale * 0.85, t.accent);
                    kit::draw_str(text, c, f.bold, "Add a folder…", (br.x + f.px(36.0)) as f32, f.baseline(br.y, br.h), br.w as f32, t.ui_fg);
                }
                Row::Empty(msg) => {
                    kit::draw_str(text, c, f.reg, msg, x(pad), b, w as f32 - 2.0 * pad, kit::dim(t));
                }
                Row::Tree(k) => {
                    let n = &self.nodes[k];
                    let xx = x(pad) + n.depth as f32 * INDENT * scale;
                    let cy = yi as f32 + rh as f32 / 2.0;
                    if n.has_kids {
                        kit::chevron(c, xx + 4.0 * scale, cy, 7.0 * scale, 1.5 * scale, if n.expanded { 1 } else { 3 }, kit::dim(t));
                    }
                    let fi = if n.expanded { Icon::FolderOpen } else { Icon::Folder };
                    icons::draw(text, c, fi, icon_box(xx + 14.0 * scale), scale * 0.85, icol);
                    let tx = xx + 38.0 * scale;
                    let font = if n.depth == 0 || selected { f.bold } else { f.reg };
                    kit::draw_str(text, c, font, &name_of(&n.path), tx, b, right - tx - pad, t.ui_fg);
                }
                Row::Tag(k) => {
                    let (tag, fs) = &self.tags[k];
                    icons::draw(text, c, Icon::Tag, icon_box(x(pad)), scale * 0.85, icol);
                    let tx = x(pad) + 26.0 * scale;
                    kit::draw_str(text, c, if selected { f.bold } else { f.reg }, tag, tx, b, right - tx - pad - 30.0 * scale, t.ui_fg);
                    let n = fs.len().to_string();
                    let nw = kit::width(text, f.reg, &n);
                    kit::draw_str(text, c, f.reg, &n, right - pad - nw, b, nw + 1.0, kit::dim(t));
                }
                Row::Heading(k) => {
                    let hd = &outline[k];
                    let xx = x(pad) + (hd.level.saturating_sub(min_level)) as f32 * INDENT * scale;
                    let font = if hd.level <= min_level { f.bold } else { f.reg };
                    let color = if hd.level > min_level + 1 && Some(k) != cur { kit::dim(t) } else { t.ui_fg };
                    let title = if hd.title.is_empty() { "(untitled)" } else { hd.title.as_str() };
                    kit::draw_str(text, c, font, title, xx, b, right - xx - pad, color);
                }
            }
        }

        // Header: space switcher.
        let sh = f.px(SPACE_H);
        c.fill_rect(Rect::new(dx, 0, w - line, sh + f.px(TABS)), t.ui_bg);
        let sr = Rect::new(f.px(6.0) + dx, f.px(6.0), w - f.px(12.0), sh - f.px(10.0));
        if self.hover_part == 1 {
            c.fill_round_rect(sr, 6.0 * scale, t.ui_hover);
        }
        let badge = Rect::new(sr.x + f.px(4.0), sr.y, f.px(22.0), sr.h);
        icons::draw(text, c, Icon::Library, badge, scale, kit::dim(t));
        let name = if self.space_name.is_empty() { "Default" } else { self.space_name.as_str() };
        let tb = f.baseline(sr.y, sr.h);
        kit::draw_str(text, c, f.bold, name, (badge.x + badge.w + f.px(10.0)) as f32, tb, (sr.w - f.px(70.0)) as f32, t.ui_fg);
        kit::chevron(c, (sr.x + sr.w - f.px(14.0)) as f32, (sr.y + sr.h / 2) as f32, 7.0 * scale, 1.5 * scale, 1, kit::dim(t));

        // Tabs (segmented control).
        let tabs = Self::tab_rects(f, w);
        let seg = Rect::new(tabs[0].0.x + dx, tabs[0].0.y + f.px(2.0), tabs[1].0.x + tabs[1].0.w - tabs[0].0.x, tabs[0].0.h - f.px(6.0));
        c.fill_round_rect(seg, 7.0 * scale, kit::mix(t.ui_bg, t.ui_fg, 0.06));
        for (k, (r0, tab)) in tabs.iter().enumerate() {
            let r = Rect::new(r0.x + dx + f.px(2.0), r0.y + f.px(4.0), r0.w - f.px(4.0), r0.h - f.px(10.0));
            let on = *tab == self.tab;
            if on {
                c.fill_round_rect(r, 6.0 * scale, t.bg);
            } else if self.hover_part == 2 + k as u8 {
                c.fill_round_rect(r, 6.0 * scale, t.ui_hover);
            }
            let label = match tab {
                Tab::Files => "Library",
                Tab::Outline => "Outline",
            };
            kit::centered(text, c, f, if on { f.bold } else { f.reg }, label, r, if on { t.ui_fg } else { kit::dim(t) });
        }
        c.reset_clip();
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_list(&mut self, text: &mut Text, c: &mut Canvas, t: &Theme, f: &Fonts, h: i32, scale: f32, x0: i32, lw: i32) {
        let r = Rect::new(x0.max(0), 0, (lw + x0.min(0)).max(0), h);
        if r.w == 0 {
            return;
        }
        c.set_clip(r);
        let bg = kit::mix(t.ui_bg, t.bg, 0.55);
        c.fill_rect(Rect::new(x0, 0, lw, h), bg);
        let pad = f.px(16.0);
        let head = f.px(LIST_HEAD);
        let cur = self.current.clone();
        let nh = f.px(NOTE_H);
        let line = f.px(1.0).max(1);
        let sep = kit::mix(bg, t.ui_fg, 0.08);
        let first = (self.list_scroll / nh as f64) as usize;
        let small = text.font(FontStyle::Regular, 12.0 * scale);
        for i in first..self.notes.len() {
            let y = head + (i as i32 * nh) - self.list_scroll as i32;
            if y > h {
                break;
            }
            let n = &self.notes[i];
            let rr = Rect::new(x0 + f.px(10.0), y + f.px(6.0), lw - f.px(20.0), nh - f.px(12.0));
            if cur.as_ref() == Some(&n.path) {
                c.fill_round_rect(rr, 5.0 * scale, kit::alpha(t.ui_fg, 14));
            } else if self.list_hover == Some(i) {
                c.fill_round_rect(rr, 5.0 * scale, kit::alpha(t.ui_fg, 9));
            } else {
                c.fill_rect(Rect::new(x0 + pad, y + nh - line, lw - 2 * pad, line), sep);
            }
            let tx = (x0 + pad) as f32;
            let tw = (lw - 2 * pad) as f32;
            let date = fmt_date(n.mtime);
            let dw = kit::width(text, small, &date);
            let b1 = f.baseline(y + f.px(8.0), f.px(24.0));
            kit::draw_str(text, c, f.bold, &n.title, tx, b1, tw - dw - 10.0 * scale, t.ui_fg);
            kit::draw_str(text, c, small, &date, tx + tw - dw, b1, dw + 1.0, kit::dim(t));
            let snip = if n.snippet.is_empty() { "No additional text" } else { n.snippet.as_str() };
            kit::draw_str(text, c, f.reg, snip, tx, f.baseline(y + f.px(34.0), f.px(24.0)), tw, kit::dim(t));
        }
        if self.notes.is_empty() {
            let msg = if self.notes_loading {
                "Loading…"
            } else if self.roots.is_empty() {
                "Add a folder to see notes"
            } else {
                "No notes here"
            };
            let mw = kit::width(text, f.reg, msg);
            kit::draw_str(text, c, f.reg, msg, x0 as f32 + (lw as f32 - mw) / 2.0, (h / 3) as f32, mw + 1.0, kit::dim(t));
        }
        // Header.
        c.fill_rect(Rect::new(x0, 0, lw, head), bg);
        c.fill_rect(Rect::new(x0, head - line, lw, line), sep);
        let title = self.filter.title();
        let b = f.baseline(0, head);
        let tw = kit::draw_str(text, c, f.bold, &title, (x0 + pad) as f32, b, (lw - pad - f.px(90.0)) as f32, t.ui_fg);
        let count = self.notes.len().to_string();
        kit::draw_str(text, c, small, &count, (x0 + pad) as f32 + tw + 8.0 * scale, b, 60.0 * scale, kit::dim(t));
        let pr = Self::list_plus(f, x0, lw);
        if self.hover_part == 10 {
            c.fill_round_rect(pr, 6.0 * scale, t.ui_hover);
        }
        icons::draw(text, c, Icon::Edit, pr, scale * 0.85, t.ui_fg);
        c.reset_clip();
    }
}

/// "14:02" today, "Yesterday", weekday within a week, "3 Dec" this year, else "3 Dec 2024".
fn fmt_date(secs: u64) -> String {
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const DAY: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let (tm, now) = unsafe {
        let mut a: libc::tm = std::mem::zeroed();
        let mut b: libc::tm = std::mem::zeroed();
        let s = secs as libc::time_t;
        let n = libc::time(std::ptr::null_mut());
        crate::util::local_tm(s, &mut a);
        crate::util::local_tm(n, &mut b);
        (a, b)
    };
    let same_year = tm.tm_year == now.tm_year;
    let d = now.tm_yday - tm.tm_yday;
    if same_year && d == 0 {
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    } else if same_year && d == 1 {
        "Yesterday".into()
    } else if same_year && d > 0 && d < 7 {
        DAY[tm.tm_wday as usize % 7].into()
    } else if same_year {
        format!("{} {}", tm.tm_mday, MON[tm.tm_mon as usize % 12])
    } else {
        format!("{} {} {}", tm.tm_mday, MON[tm.tm_mon as usize % 12], tm.tm_year + 1900)
    }
}

/// Title (first heading, else first line, else file name) and a one-line preview.
pub fn note_meta(path: &Path) -> Option<Note> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let mut buf = vec![0u8; 4096];
    let n = std::fs::File::open(path).ok()?.read(&mut buf).ok()?;
    buf.truncate(n);
    let s = String::from_utf8_lossy(&buf);
    let mut title = String::new();
    let mut snippet = String::new();
    let mut fence = false;
    let mut front = false;
    for (i, line) in s.lines().enumerate() {
        let l = line.trim();
        if i == 0 && l == "---" {
            front = true;
            continue;
        }
        if front {
            if l == "---" {
                front = false;
            }
            continue;
        }
        if l.starts_with("```") || l.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if l.is_empty() || fence {
            continue;
        }
        if title.is_empty() {
            title = l.trim_start_matches('#').trim().to_string();
            continue;
        }
        if snippet.len() > 160 {
            break;
        }
        let l = l.trim_start_matches(['#', '>', '-', '*', '+', ' ']);
        let l = l.trim_start_matches("[ ] ").trim_start_matches("[x] ");
        if !snippet.is_empty() {
            snippet.push(' ');
        }
        snippet.extend(l.chars().filter(|c| !matches!(c, '*' | '_' | '`' | '[' | ']' | '~')));
    }
    if title.is_empty() {
        title = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
    Some(Note { path: path.to_path_buf(), title, snippet, mtime })
}

#[cfg(test)]
mod tests {
    #[test]
    fn meta() {
        let dir = std::env::temp_dir().join(format!("mded-meta-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.md");
        std::fs::write(&p, "---\ntags: x\n---\n# Hello *there*\n\nSome **bold** text\n- item\n").unwrap();
        let n = super::note_meta(&p).unwrap();
        assert_eq!(n.title, "Hello *there*");
        assert_eq!(n.snippet, "Some bold text item");
        let _ = std::fs::remove_dir_all(dir);
    }
}
