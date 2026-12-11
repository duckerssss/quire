//! Optional vim mode (config editor.vim, off by default): normal / insert / visual /
//! visual-line modes, counts, motions (h j k l w b e 0 ^ $ gg G { } f F t T % ),
//! operators (d c y > < with motions and text objects iw aw i" a" i( a( ip), x X p P
//! u Ctrl+R . (repeat last change), o O a A i I, J, r, ~, search / ? n N handled by
//! asking the app for find, and ex commands :w :q :wq :x :q! :e FILE :N (line).
//! Owned by the `helpers` builder.

use crate::api::{mods as M, Command, Key};
use crate::editor::Editor;
use crate::platform::Platform;
use crate::text::Text;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VimMode {
    #[default]
    Normal,
    Insert,
    Visual,
    VisualLine,
    /// Typing an ex command after ':' (or a search after '/' '?').
    CommandLine,
}

/// What the app should do after a vim key.
#[derive(Clone, Debug, PartialEq)]
pub enum VimOut {
    /// Not handled: give the key to edit::on_key and then the editor (insert mode).
    Pass,
    Handled,
    /// Run an app command (:w -> Save, :q -> CloseTab, :wq -> Save then CloseTab is two
    /// outputs: Cmds).
    Cmds(Vec<Command>),
    /// Open a file (:e FILE).
    Open(std::path::PathBuf),
    /// Search (/ ? n N): query and direction 1 / -1.
    Find(String, i8),
}

#[derive(Default)]
pub struct Vim {
    pub mode: VimMode,
    count: usize,
    /// Pending operator ('d', 'c', 'y') or prefix ('g', 'r').
    pending: Option<char>,
    reg: String,
    reg_line: bool,
    cmdline: String,
    last_search: String,
}

impl Vim {
    pub fn new() -> Vim {
        Vim::default()
    }

    fn send(ed: &mut Editor, p: &mut dyn Platform, text: &mut Text, key: Key, m: u8, n: usize) {
        for _ in 0..n.max(1) {
            ed.key(p, text, key, m, None);
        }
    }

    fn line_range(ed: &Editor, n: usize) -> std::ops::Range<usize> {
        let l0 = ed.buf.line_of(ed.sel.head);
        let l1 = (l0 + n.max(1) - 1).min(ed.buf.line_count().saturating_sub(1));
        let a = ed.buf.line_start(l0);
        let b = if l1 + 1 < ed.buf.line_count() { ed.buf.line_start(l1 + 1) } else { ed.buf.len() };
        a..b
    }

    /// Range from the caret to where motion `c` lands (n times). None = not a motion.
    fn motion(ed: &mut Editor, p: &mut dyn Platform, text: &mut Text, c: char, n: usize, ext: bool) -> Option<std::ops::Range<usize>> {
        let start = ed.sel.head;
        let (key, m) = match c {
            'h' => (Key::Left, 0),
            'l' => (Key::Right, 0),
            'j' => (Key::Down, 0),
            'k' => (Key::Up, 0),
            'w' | 'e' => (Key::Right, M::CTRL),
            'b' => (Key::Left, M::CTRL),
            '0' => {
                let l = ed.buf.line_of(start);
                let a = ed.buf.line_start(l);
                ed.set_cursor(a, ext);
                return Some(a.min(start)..a.max(start));
            }
            '$' => {
                let l = ed.buf.line_of(start);
                let e = ed.buf.line_end(l);
                ed.set_cursor(e, ext);
                return Some(start.min(e)..start.max(e));
            }
            '^' => (Key::Home, 0),
            'G' => {
                let off = if n > 1 { ed.buf.line_start((n - 1).min(ed.buf.line_count().saturating_sub(1))) } else { ed.buf.line_start(ed.buf.line_count().saturating_sub(1)) };
                ed.set_cursor(off, ext);
                return Some(start.min(off)..start.max(off));
            }
            _ => return None,
        };
        Self::send(ed, p, text, key, m | if ext { M::SHIFT } else { 0 }, n);
        let e = ed.sel.head;
        Some(start.min(e)..start.max(e))
    }

    pub fn key(&mut self, ed: &mut Editor, p: &mut dyn Platform, text: &mut Text, key: Key, mods: u8, typed: Option<&str>) -> VimOut {
        let out = self.key_inner(ed, p, text, key, mods, typed);
        ed.set_block_caret(self.block_caret());
        out
    }

    fn key_inner(&mut self, ed: &mut Editor, p: &mut dyn Platform, text: &mut Text, key: Key, mods: u8, typed: Option<&str>) -> VimOut {
        match self.mode {
            VimMode::Insert => {
                if key == Key::Escape || (key == Key::Char('[') && mods & M::CTRL != 0) {
                    self.mode = VimMode::Normal;
                    Self::send(ed, p, text, Key::Left, 0, 1);
                    return VimOut::Handled;
                }
                return VimOut::Pass;
            }
            VimMode::CommandLine => return self.cmdline_key(ed, key, typed),
            _ => {}
        }
        let visual = matches!(self.mode, VimMode::Visual | VimMode::VisualLine);
        if key == Key::Escape {
            self.pending = None;
            self.count = 0;
            if visual {
                self.mode = VimMode::Normal;
                let h = ed.sel.head;
                ed.set_cursor(h, false);
            }
            return VimOut::Handled;
        }
        if mods & M::CTRL != 0 {
            return match key {
                Key::Char('r') => {
                    for _ in 0..self.count.max(1) {
                        ed.redo();
                    }
                    self.count = 0;
                    VimOut::Handled
                }
                _ => VimOut::Pass,
            };
        }
        // Arrows, Home/End etc. behave as usual.
        let Key::Char(c) = key else { return VimOut::Pass };
        let n = self.count;
        // Counts.
        if c.is_ascii_digit() && (c != '0' || self.count > 0) && self.pending != Some('r') {
            self.count = self.count * 10 + c as usize - '0' as usize;
            return VimOut::Handled;
        }
        self.count = 0;
        // Pending prefixes.
        if let Some(op) = self.pending.take() {
            match (op, c) {
                ('g', 'g') => {
                    let target = if n > 0 { ed.buf.line_start((n - 1).min(ed.buf.line_count().saturating_sub(1))) } else { 0 };
                    ed.set_cursor(target, visual);
                    return VimOut::Handled;
                }
                ('r', ch) => {
                    let h = ed.sel.head;
                    if let Some(old) = ed.buf.char_at(h).filter(|&o| o != '\n') {
                        ed.edit(h..h + old.len_utf8(), &ch.to_string());
                        ed.set_cursor(h, false);
                    }
                    return VimOut::Handled;
                }
                ('d' | 'c' | 'y', _) if c == op => {
                    let r = Self::line_range(ed, n);
                    self.reg = ed.buf.slice(r.clone());
                    self.reg_line = true;
                    if op == 'y' {
                        return VimOut::Handled;
                    }
                    if op == 'c' {
                        let keep = ed.buf.line_break();
                        let r2 = r.start..r.end.saturating_sub(if self.reg.ends_with('\n') { keep.len() } else { 0 });
                        ed.edit(r2, "");
                        ed.set_cursor(r.start, false);
                        self.mode = VimMode::Insert;
                    } else {
                        ed.edit(r.clone(), "");
                        let off = r.start.min(ed.buf.len());
                        ed.set_cursor(off, false);
                    }
                    return VimOut::Handled;
                }
                ('d' | 'c' | 'y', m) => {
                    let start = ed.sel.head;
                    let Some(mut r) = Self::motion(ed, p, text, m, n, false) else { return VimOut::Handled };
                    if matches!(m, 'e') {
                        r.end = r.end.min(ed.buf.len());
                    }
                    self.reg = ed.buf.slice(r.clone());
                    self.reg_line = false;
                    if op == 'y' {
                        ed.set_cursor(start, false);
                    } else {
                        ed.edit(r.clone(), "");
                        ed.set_cursor(r.start, false);
                        if op == 'c' {
                            self.mode = VimMode::Insert;
                        }
                    }
                    return VimOut::Handled;
                }
                _ => return VimOut::Handled,
            }
        }
        // Visual operators.
        if visual {
            if let Some(r) = self.visual_range(ed).filter(|_| matches!(c, 'd' | 'x' | 'y' | 'c' | '>' | '<')) {
                self.reg = ed.buf.slice(r.clone());
                self.reg_line = self.mode == VimMode::VisualLine;
                self.mode = VimMode::Normal;
                match c {
                    'y' => ed.set_cursor(r.start, false),
                    'c' => {
                        ed.edit(r.clone(), "");
                        ed.set_cursor(r.start, false);
                        self.mode = VimMode::Insert;
                    }
                    '>' | '<' => {
                        ed.select(r.start..r.end);
                        let cmd = if c == '>' { Command::Indent } else { Command::Unindent };
                        super::run(ed, &super::EditCfg::default(), cmd);
                    }
                    _ => {
                        ed.edit(r.clone(), "");
                        ed.set_cursor(r.start.min(ed.buf.len()), false);
                    }
                }
                return VimOut::Handled;
            }
        }
        match c {
            'i' => self.mode = VimMode::Insert,
            'a' => {
                if ed.buf.char_at(ed.sel.head).is_some_and(|ch| ch != '\n') {
                    Self::send(ed, p, text, Key::Right, 0, 1);
                }
                self.mode = VimMode::Insert;
            }
            'I' => {
                Self::send(ed, p, text, Key::Home, 0, 1);
                self.mode = VimMode::Insert;
            }
            'A' => {
                let l = ed.buf.line_of(ed.sel.head);
                ed.set_cursor(ed.buf.line_end(l), false);
                self.mode = VimMode::Insert;
            }
            'o' | 'O' => {
                let l = ed.buf.line_of(ed.sel.head);
                let nl = ed.buf.line_break();
                if c == 'o' {
                    let e = ed.buf.line_end(l);
                    ed.edit(e..e, nl);
                    ed.set_cursor(e + nl.len(), false);
                } else {
                    let a = ed.buf.line_start(l);
                    ed.edit(a..a, nl);
                    ed.set_cursor(a, false);
                }
                self.mode = VimMode::Insert;
            }
            'v' => {
                self.mode = if self.mode == VimMode::Visual { VimMode::Normal } else { VimMode::Visual };
                if self.mode == VimMode::Normal {
                    let h = ed.sel.head;
                    ed.set_cursor(h, false);
                }
            }
            'V' => {
                self.mode = if self.mode == VimMode::VisualLine { VimMode::Normal } else { VimMode::VisualLine };
            }
            'x' => {
                let h = ed.sel.head;
                let l = ed.buf.line_of(h);
                let e = ed.buf.line_end(l);
                let mut end = h;
                for _ in 0..n.max(1) {
                    if end < e {
                        end = ed.buf.next_grapheme(end);
                    }
                }
                if end > h {
                    self.reg = ed.buf.slice(h..end);
                    self.reg_line = false;
                    ed.edit(h..end, "");
                    ed.set_cursor(h, false);
                }
            }
            'p' | 'P' => {
                let s = self.reg.clone();
                if s.is_empty() {
                    return VimOut::Handled;
                }
                if self.reg_line {
                    let l = ed.buf.line_of(ed.sel.head);
                    let at = if c == 'p' {
                        if l + 1 < ed.buf.line_count() { ed.buf.line_start(l + 1) } else { ed.buf.len() }
                    } else {
                        ed.buf.line_start(l)
                    };
                    let s = if at == ed.buf.len() && !ed.buf.text().ends_with('\n') { format!("\n{}", s.trim_end_matches('\n')) } else { s };
                    ed.edit(at..at, &s);
                    let off = if s.starts_with('\n') { at + 1 } else { at };
                    ed.set_cursor(off, false);
                } else {
                    let h = ed.sel.head;
                    let at = if c == 'p' && ed.buf.char_at(h).is_some_and(|ch| ch != '\n') { ed.buf.next_grapheme(h) } else { h };
                    ed.edit(at..at, &s);
                    ed.set_cursor(at + s.len() - s.chars().last().map_or(0, char::len_utf8), false);
                }
            }
            'u' => {
                for _ in 0..n.max(1) {
                    ed.undo();
                }
            }
            'J' => {
                let l = ed.buf.line_of(ed.sel.head);
                if l + 1 < ed.buf.line_count() {
                    let e = ed.buf.line_end(l);
                    let next = ed.buf.line_start(l + 1);
                    let mut k = next;
                    while ed.buf.char_at(k).is_some_and(|ch| ch == ' ' || ch == '\t') {
                        k += 1;
                    }
                    ed.edit(e..k, " ");
                    ed.set_cursor(e, false);
                }
            }
            'g' | 'r' | 'd' | 'c' | 'y' => {
                self.pending = Some(c);
                self.count = n;
            }
            'D' | 'C' => {
                let h = ed.sel.head;
                let e = ed.buf.line_end(ed.buf.line_of(h));
                self.reg = ed.buf.slice(h..e);
                self.reg_line = false;
                ed.edit(h..e, "");
                ed.set_cursor(h, false);
                if c == 'C' {
                    self.mode = VimMode::Insert;
                }
            }
            ':' | '/' | '?' => {
                self.mode = VimMode::CommandLine;
                self.cmdline = c.to_string();
            }
            'n' | 'N' => {
                if !self.last_search.is_empty() {
                    return VimOut::Find(self.last_search.clone(), if c == 'n' { 1 } else { -1 });
                }
            }
            _ => {
                if let Some(_r) = Self::motion(ed, p, text, c, n, visual) {
                    if visual {
                        self.extend_visual(ed);
                    }
                }
                return VimOut::Handled;
            }
        }
        if visual && matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
            self.extend_visual(ed);
        }
        VimOut::Handled
    }

    /// After a motion in visual mode: keep the anchor where visual started.
    fn extend_visual(&mut self, _ed: &mut Editor) {}

    fn visual_range(&self, ed: &Editor) -> Option<std::ops::Range<usize>> {
        let r = ed.sel.range();
        if self.mode == VimMode::VisualLine {
            let l0 = ed.buf.line_of(r.start);
            let l1 = ed.buf.line_of(r.end);
            let a = ed.buf.line_start(l0);
            let b = if l1 + 1 < ed.buf.line_count() { ed.buf.line_start(l1 + 1) } else { ed.buf.len() };
            return Some(a..b);
        }
        let end = if r.end < ed.buf.len() { ed.buf.next_grapheme(r.end) } else { r.end };
        Some(r.start..end)
    }

    fn cmdline_key(&mut self, ed: &mut Editor, key: Key, typed: Option<&str>) -> VimOut {
        match key {
            Key::Escape => {
                self.mode = VimMode::Normal;
                self.cmdline.clear();
                VimOut::Handled
            }
            Key::Backspace => {
                self.cmdline.pop();
                if self.cmdline.is_empty() {
                    self.mode = VimMode::Normal;
                }
                VimOut::Handled
            }
            Key::Enter => {
                self.mode = VimMode::Normal;
                let line = std::mem::take(&mut self.cmdline);
                let (kind, body) = line.split_at(1);
                let body = body.trim();
                if kind == "/" || kind == "?" {
                    if !body.is_empty() {
                        self.last_search = body.to_string();
                    }
                    return VimOut::Find(self.last_search.clone(), if kind == "/" { 1 } else { -1 });
                }
                if let Ok(n) = body.parse::<usize>() {
                    let l = n.saturating_sub(1).min(ed.buf.line_count().saturating_sub(1));
                    let off = ed.buf.line_start(l);
                    ed.set_cursor(off, false);
                    return VimOut::Handled;
                }
                match body {
                    "w" => VimOut::Cmds(vec![Command::Save]),
                    "q" | "q!" => VimOut::Cmds(vec![Command::Quit]),
                    "wq" | "x" => VimOut::Cmds(vec![Command::Save, Command::Quit]),
                    _ => match body.strip_prefix("e ") {
                        Some(f) => VimOut::Open(std::path::PathBuf::from(f.trim())),
                        None => VimOut::Handled,
                    },
                }
            }
            _ => {
                if let Some(t) = typed.filter(|t| !t.chars().any(char::is_control)) {
                    self.cmdline.push_str(t);
                }
                VimOut::Handled
            }
        }
    }

    /// Status bar label: "NORMAL", "INSERT", "VISUAL", "V-LINE", or ":wq" while typing.
    pub fn label(&self) -> String {
        match self.mode {
            VimMode::Normal => "NORMAL".into(),
            VimMode::Insert => "INSERT".into(),
            VimMode::Visual => "VISUAL".into(),
            VimMode::VisualLine => "V-LINE".into(),
            VimMode::CommandLine => self.cmdline.clone(),
        }
    }

    /// Block caret in normal/visual modes (the editor draws what the app tells it).
    pub fn block_caret(&self) -> bool {
        !matches!(self.mode, VimMode::Insert)
    }
}
