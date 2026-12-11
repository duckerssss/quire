//! pulldown-cmark -> flat Block list with source offsets. Owned by the `md` builder.
//!
//! The parser walks pulldown-cmark's offset iterator once and flattens the tree:
//! container blocks (quotes, lists, list items, footnote definitions, tables) become
//! attributes of the leaf blocks inside them. This module is OS-independent.

use std::collections::HashMap;
use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::api::{Block, BlockKind, Doc, Heading, Span, Task, st};

/// Marker for spans whose text does not come from the source (table tabs, "[n]").
const SYNTH: u32 = u32::MAX;

/// Parse `src` (whole file or a prefix cut). `partial` is stored in Doc::partial.
pub fn parse(src: &str, partial: bool) -> Doc {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut b = Builder::new(src);
    for (ev, range) in Parser::new_ext(src, opts).into_offset_iter() {
        b.event(ev, range);
    }
    b.close_implicit();
    let mut doc = b.doc;
    doc.src_len = src.len();
    doc.partial = partial;
    doc
}

/// Byte offset >= want of a line start after a blank line outside fenced code, for
/// parsing a first-screen prefix. Returns src.len() if none.
///
/// Fences are tracked from the start of the file, so the scan costs O(want + distance).
/// Any indentation is accepted for fence lines, so fences nested in list items count too.
pub fn prefix_cut(src: &str, want: usize) -> usize {
    let bytes = src.as_bytes();
    if want >= bytes.len() {
        return bytes.len();
    }
    // Open fence: (fence byte, run length).
    let mut fence: Option<(u8, usize)> = None;
    let mut pos = 0;
    while pos < bytes.len() {
        let end = match memchr::memchr(b'\n', &bytes[pos..]) {
            Some(i) => pos + i,
            None => bytes.len(),
        };
        let next = (end + 1).min(bytes.len());
        let line = &bytes[pos..end];
        let body = trim_start_ws(line);
        let run_char = body.first().copied().filter(|c| *c == b'`' || *c == b'~');
        if let Some(c) = run_char {
            let run = body.iter().take_while(|&&x| x == c).count();
            if run >= 3 {
                match fence {
                    None => {
                        // A backtick fence's info string may not contain backticks.
                        if c == b'~' || !body[run..].contains(&b'`') {
                            fence = Some((c, run));
                        }
                    }
                    Some((fc, frun)) => {
                        if fc == c && run >= frun && is_blank(&body[run..]) {
                            fence = None;
                        }
                    }
                }
            }
        } else if fence.is_none() && end >= want && is_blank(line) && end < bytes.len() {
            return next;
        }
        pos = next;
    }
    bytes.len()
}

/// Index of the block containing source byte `src` (binary search on Block::src.start).
#[allow(dead_code)] // used by the source editor (phase 2)
pub fn block_at_src(doc: &Doc, src: u32) -> usize {
    doc.blocks.partition_point(|b| b.src.start <= src).saturating_sub(1)
}

fn trim_start_ws(s: &[u8]) -> &[u8] {
    let n = s.iter().take_while(|&&c| c == b' ' || c == b'\t').count();
    &s[n..]
}

fn is_blank(s: &[u8]) -> bool {
    s.iter().all(|&c| c == b' ' || c == b'\t' || c == b'\r')
}

/// One open list and the state of its current item.
struct ListState {
    /// Start number for ordered lists.
    start: Option<u64>,
    /// Items seen so far (the current item's index).
    index: u64,
    /// Marker for the current item, taken by its first leaf block.
    marker: String,
    /// Set once the current item's first block has been emitted (or started).
    used: bool,
    /// Source range of the current item, for locating the task box.
    item_src: Range<usize>,
}

struct Builder<'s> {
    src: &'s str,
    doc: Doc,
    /// Leaf block being filled.
    cur: Option<Block>,
    /// `cur` was opened by inline content directly inside a list item (tight list).
    implicit: bool,
    /// `cur` is the first block of the innermost list item.
    cur_first_of_item: bool,
    quote: u8,
    lists: Vec<ListState>,
    style: u16,
    target: u32,
    style_stack: Vec<(u16, u32)>,
    /// Inside a table row: the next cell is not the first.
    cell_seen: bool,
    /// Footnote label -> number (1-based, in order of first appearance).
    footnotes: HashMap<String, u32>,
    /// Footnote number to prefix to the next leaf block ("[n] ").
    footnote_prefix: Option<u32>,
}

impl<'s> Builder<'s> {
    fn new(src: &'s str) -> Self {
        Builder {
            src,
            doc: Doc {
                // Rough guess: one block per ~120 bytes keeps reallocations low.
                blocks: Vec::with_capacity(src.len() / 120 + 4),
                ..Doc::default()
            },
            cur: None,
            implicit: false,
            cur_first_of_item: false,
            quote: 0,
            lists: Vec::new(),
            style: 0,
            target: SYNTH,
            style_stack: Vec::new(),
            cell_seen: false,
            footnotes: HashMap::new(),
            footnote_prefix: None,
        }
    }

    fn footnote_number(&mut self, label: &str) -> u32 {
        if let Some(&n) = self.footnotes.get(label) {
            return n;
        }
        let n = self.footnotes.len() as u32 + 1;
        self.footnotes.insert(label.to_owned(), n);
        n
    }

    /// Start a leaf block. `src` is the block's source range.
    fn open(&mut self, kind: BlockKind, src: Range<usize>, lang: String) {
        self.close_implicit();
        let prev_start = self.doc.blocks.last().map_or(0, |b| b.src.start);
        let start = (src.start as u32).max(prev_start);
        let end = (src.end as u32).max(start);
        let mut block = Block {
            kind,
            quote: self.quote,
            list: self.lists.len().min(u8::MAX as usize) as u8,
            marker: String::new(),
            task: Task::None,
            task_src: SYNTH,
            cont: false,
            src: start..end,
            text: String::new(),
            spans: Vec::new(),
            lang,
            table: SYNTH,
        };
        self.cur_first_of_item = false;
        if let Some(l) = self.lists.last_mut() {
            if l.used {
                block.cont = true;
            } else {
                l.used = true;
                block.marker = std::mem::take(&mut l.marker);
                self.cur_first_of_item = true;
            }
        }
        self.cur = Some(block);
        if let Some(n) = self.footnote_prefix.take() {
            self.push_synth_fmt(n, " ");
        }
    }

    /// Finish the current leaf block and append it to the document.
    fn close(&mut self) {
        let Some(mut b) = self.cur.take() else { return };
        self.implicit = false;
        if matches!(b.kind, BlockKind::Code | BlockKind::Html) && b.text.ends_with('\n') {
            b.text.pop();
            let len = b.text.len() as u32;
            if let Some(last) = b.spans.last_mut() {
                last.text.end = last.text.end.min(len);
                if last.text.is_empty() {
                    b.spans.pop();
                }
            }
        }
        if let BlockKind::Heading(level) = b.kind {
            self.doc.outline.push(Heading {
                level,
                title: b.text.clone(),
                block: self.doc.blocks.len() as u32,
            });
        }
        self.doc.blocks.push(b);
    }

    fn close_implicit(&mut self) {
        if self.implicit {
            self.close();
        }
    }

    /// Make sure a leaf exists for inline content at `range`: tight list items have no
    /// Paragraph events, so their text opens an implicit paragraph.
    fn ensure_leaf(&mut self, range: &Range<usize>) {
        if self.cur.is_none() {
            self.open(BlockKind::Para, range.clone(), String::new());
            self.implicit = true;
        }
        if self.implicit {
            if let Some(b) = self.cur.as_mut() {
                b.src.end = b.src.end.max(range.end as u32);
            }
        }
    }

    /// Append text with the current style. Adjacent spans with the same style and target
    /// merge when their source positions are contiguous (so offsets stay exact).
    fn push(&mut self, s: &str, src: u32, style: u16) {
        let target = self.target;
        let Some(b) = self.cur.as_mut() else { return };
        if s.is_empty() {
            return;
        }
        let start = b.text.len() as u32;
        b.text.push_str(s);
        let end = b.text.len() as u32;
        if let Some(last) = b.spans.last_mut() {
            let contiguous = if last.src == SYNTH || src == SYNTH {
                last.src == src
            } else {
                last.src + (last.text.end - last.text.start) == src
            };
            if last.style == style && last.target == target && last.text.end == start && contiguous {
                last.text.end = end;
                return;
            }
        }
        b.spans.push(Span { text: start..end, style, target, src });
    }

    /// Append synthetic "[n]" plus `suffix` without allocating.
    fn push_synth_fmt(&mut self, n: u32, suffix: &str) {
        use std::io::Write;
        let mut buf = [0u8; 24];
        let mut w = &mut buf[..];
        let _ = write!(w, "[{n}]{suffix}");
        let len = 24 - w.len();
        // Only ASCII digits, brackets and the ASCII suffix were written.
        let s = std::str::from_utf8(&buf[..len]).unwrap_or("[?]");
        self.push(s, SYNTH, self.style);
    }

    fn push_style(&mut self, add: u16, target: Option<u32>) {
        self.style_stack.push((self.style, self.target));
        self.style |= add;
        if let Some(t) = target {
            self.target = t;
        }
    }

    fn pop_style(&mut self) {
        if let Some((s, t)) = self.style_stack.pop() {
            self.style = s;
            self.target = t;
        }
    }

    /// Source offset of the ' ' or 'x' of a task box, given the marker's event range.
    fn task_src(&self, range: &Range<usize>) -> u32 {
        let bytes = self.src.as_bytes();
        if bytes.get(range.start) == Some(&b'[') {
            return range.start as u32 + 1;
        }
        // Fall back to searching the item's source.
        if let Some(l) = self.lists.last() {
            let r = l.item_src.start.min(bytes.len())..l.item_src.end.min(bytes.len());
            if let Some(i) = memchr::memchr(b'[', &bytes[r.clone()]) {
                return (r.start + i + 1) as u32;
            }
        }
        range.start as u32
    }

    fn event(&mut self, ev: Event<'_>, range: Range<usize>) {
        match ev {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => {
                self.ensure_leaf(&range);
                let style = match self.cur.as_ref().map(|b| b.kind) {
                    Some(BlockKind::Code) => self.style | st::CODE,
                    Some(BlockKind::Html) => self.style | st::HTML,
                    _ => self.style,
                };
                self.push(&t, range.start as u32, style);
            }
            Event::Code(t) => {
                self.ensure_leaf(&range);
                let s = self.src.as_bytes();
                let ticks = s[range.clone()].iter().take_while(|&&c| c == b'`').count();
                let mut p = range.start + ticks;
                if s.get(p) == Some(&b' ') && !t.starts_with(' ') {
                    p += 1;
                }
                let p = p.min(range.end.saturating_sub(1)).max(range.start);
                self.push(&t, p as u32, self.style | st::CODE);
            }
            Event::InlineMath(t) | Event::DisplayMath(t) => {
                self.ensure_leaf(&range);
                self.push(&t, range.start as u32, self.style | st::CODE);
            }
            Event::Html(t) => {
                if self.cur.is_none() {
                    self.open(BlockKind::Html, range.clone(), String::new());
                    self.implicit = true;
                }
                self.push(&t, range.start as u32, self.style | st::HTML);
            }
            Event::InlineHtml(t) => {
                self.ensure_leaf(&range);
                self.push(&t, range.start as u32, self.style | st::HTML);
            }
            Event::FootnoteReference(label) => {
                self.ensure_leaf(&range);
                let n = self.footnote_number(&label);
                self.push_synth_fmt(n, "");
            }
            Event::SoftBreak => {
                self.ensure_leaf(&range);
                self.push(" ", range.start as u32, self.style);
            }
            Event::HardBreak => {
                self.ensure_leaf(&range);
                self.push("\n", range.start as u32, self.style);
            }
            Event::Rule => {
                self.close_implicit();
                self.open(BlockKind::Rule, range, String::new());
                self.close();
            }
            Event::TaskListMarker(done) => {
                let task = if done { Task::Done } else { Task::Open };
                let tsrc = self.task_src(&range);
                if let (Some(b), true) = (self.cur.as_mut(), self.cur_first_of_item) {
                    // Loose list: the marker arrives inside the item's first paragraph.
                    b.task = task;
                    b.task_src = tsrc;
                    b.marker.clear();
                } else if self.cur.is_none() {
                    // Tight list: the marker arrives before the item's text. Open the
                    // implicit paragraph now so the task lands on it.
                    if let Some(l) = self.lists.last_mut() {
                        if !l.used {
                            l.marker.clear();
                        }
                    }
                    let at = range.end..range.end;
                    self.ensure_leaf(&at);
                    if let (Some(b), true) = (self.cur.as_mut(), self.cur_first_of_item) {
                        b.task = task;
                        b.task_src = tsrc;
                        b.marker.clear();
                    }
                }
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::Paragraph => {
                self.close_implicit();
                if self.cur.is_none() {
                    self.open(BlockKind::Para, range, String::new());
                }
            }
            Tag::Heading { level, .. } => {
                self.open(BlockKind::Heading(level as u8), range, String::new());
            }
            Tag::CodeBlock(kind) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_owned()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.open(BlockKind::Code, range, lang);
            }
            Tag::HtmlBlock => self.open(BlockKind::Html, range, String::new()),
            Tag::BlockQuote(_) => {
                self.close_implicit();
                self.quote = self.quote.saturating_add(1);
            }
            Tag::List(start) => {
                self.close_implicit();
                // An item whose first content is a nested list loses its own marker.
                if let Some(l) = self.lists.last_mut() {
                    l.used = true;
                }
                self.lists.push(ListState {
                    start,
                    index: 0,
                    marker: String::new(),
                    used: true,
                    item_src: 0..0,
                });
            }
            Tag::Item => {
                self.close_implicit();
                let depth = self.lists.len();
                if let Some(l) = self.lists.last_mut() {
                    l.marker = match l.start {
                        Some(s) => format!("{}.", s.saturating_add(l.index)),
                        None => match depth {
                            1 => "•".to_owned(),
                            2 => "◦".to_owned(),
                            _ => "▪".to_owned(),
                        },
                    };
                    l.index += 1;
                    l.used = false;
                    l.item_src = range;
                }
            }
            Tag::FootnoteDefinition(label) => {
                self.close_implicit();
                let n = self.footnote_number(&label);
                self.footnote_prefix = Some(n);
            }
            Tag::Table(_) => self.close_implicit(),
            Tag::TableHead => {
                self.open(BlockKind::TableRow { head: true }, range, String::new());
                self.cell_seen = false;
            }
            Tag::TableRow => {
                self.open(BlockKind::TableRow { head: false }, range, String::new());
                self.cell_seen = false;
            }
            Tag::TableCell => {
                if self.cell_seen {
                    self.push("\t", SYNTH, 0);
                }
                self.cell_seen = true;
            }
            Tag::Emphasis => {
                self.ensure_leaf(&range);
                self.push_style(st::ITALIC, None);
            }
            Tag::Strong => {
                self.ensure_leaf(&range);
                self.push_style(st::BOLD, None);
            }
            Tag::Strikethrough => {
                self.ensure_leaf(&range);
                self.push_style(st::STRIKE, None);
            }
            Tag::Superscript | Tag::Subscript => {
                self.ensure_leaf(&range);
                self.push_style(0, None);
            }
            Tag::Link { dest_url, .. } => {
                self.ensure_leaf(&range);
                let idx = self.doc.links.len() as u32;
                self.doc.links.push(dest_url.into_string());
                self.push_style(st::LINK, Some(idx));
            }
            Tag::Image { dest_url, .. } => {
                self.ensure_leaf(&range);
                let idx = self.doc.images.len() as u32;
                self.doc.images.push(dest_url.into_string());
                self.push_style(st::IMG, Some(idx));
            }
            Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::MetadataBlock(_) => self.close_implicit(),
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::TableHead
            | TagEnd::TableRow => self.close(),
            TagEnd::BlockQuote(_) => {
                self.close_implicit();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::List(_) => {
                self.close_implicit();
                self.lists.pop();
            }
            TagEnd::Item => {
                self.close_implicit();
                if let Some(l) = self.lists.last_mut() {
                    l.used = true;
                }
            }
            TagEnd::FootnoteDefinition => {
                self.close_implicit();
                self.footnote_prefix = None;
            }
            TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::Link
            | TagEnd::Image => self.pop_style(),
            TagEnd::Table
            | TagEnd::TableCell
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::MetadataBlock(_) => {}
        }
    }
}

#[cfg(test)]
mod tests;

/// Incremental reparse after source edits (owned by the editor builder). The path
/// attribute keeps examples that include md.rs by path working.
#[path = "md/incr.rs"]
pub mod incr;
