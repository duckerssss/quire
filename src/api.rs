//! Shared types: the contract between modules. Only the integrator edits this file.
//!
//! Layering (dependencies point downward only):
//!   main.rs            CLI, startup critical path, --bench, --png, --script
//!   app.rs, app/       app state, tabs, key dispatch, commands, file watching, autosave,
//!                      headless script runner
//!   ui/                chrome drawn by mded: tab bar, status bar, sidebar, fuzzy lists,
//!                      find bar, prompts, help overlay, settings screen
//!   editor/            source editor: rope buffer + undo, soft-wrapped mono view, IME
//!   edit/              editing helpers on top of editor/: formatting, lists, pairs, vim
//!   spell.rs, export.rs  optional modules (spellcheck, HTML export)
//!   config.rs, state.rs  ~/.config/quire/config.toml, ~/.local/state/quire/state.toml
//!   view.rs, view/     rendered markdown view: lazy layout, draw, scroll, selection,
//!                      tables, images, code highlighting
//!   md.rs, md/incr.rs  pulldown-cmark -> flat Block list + source map, incremental reparse
//!   text/              fonts (cached paths), shaping (rustybuzz), raster (swash), glyph cache
//!   gfx.rs             Canvas over a pixel buffer, rect fill, mask blit
//!   platform/          OS layer. platform/wayland.rs (sctk) now; macos/windows/ios later.
//!
//! Nothing above `platform/` may use Wayland, Linux-only APIs, or fontconfig directly.
//! Linux-specific font discovery lives in text/fontdb.rs behind a cfg.

use std::ops::Range;

/// Straight (non-premultiplied) RGBA color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(hex: u32) -> Color {
        Color { r: (hex >> 16) as u8, g: (hex >> 8) as u8, b: hex as u8, a: 255 }
    }
    pub const fn rgba(hex: u32) -> Color {
        Color { r: (hex >> 24) as u8, g: (hex >> 16) as u8, b: (hex >> 8) as u8, a: hex as u8 }
    }
}

/// Integer rectangle in buffer pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = (self.x + self.w).min(o.x + o.w);
        let y1 = (self.y + self.h).min(o.y + o.h);
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }
    pub fn union(&self, o: &Rect) -> Rect {
        if self.w <= 0 || self.h <= 0 {
            return *o;
        }
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = (self.x + self.w).max(o.x + o.w);
        let y1 = (self.y + self.h).max(o.y + o.h);
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub dark: bool,
    pub bg: Color,
    pub fg: Color,
    pub dim: Color,
    pub link: Color,
    pub code_bg: Color,
    pub quote_bar: Color,
    pub rule: Color,
    pub sel_bg: Color,
    pub heading: Color,
    pub scrollbar: Color,
    pub task_box: Color,
    // ---- chrome (ui/)
    /// Panels: tab bar, status bar, sidebar, find bar, lists.
    pub ui_bg: Color,
    pub ui_fg: Color,
    pub ui_border: Color,
    /// Hovered / selected row in lists and the sidebar.
    pub ui_hover: Color,
    /// Focus rings, active tab marker, toggles that are on, fuzzy match highlights.
    pub accent: Color,
    /// Dim layer drawn over the content behind modal overlays.
    pub overlay_dim: Color,
    // ---- find highlights (view and editor)
    pub find_bg: Color,
    pub find_cur_bg: Color,
    // ---- source editor (editor/)
    pub caret: Color,
    pub line_no: Color,
    pub cur_line_bg: Color,
    /// Markdown syntax colors in the source editor.
    pub syn_heading: Color,
    pub syn_marker: Color,
    pub syn_emph: Color,
    pub syn_code: Color,
    pub syn_link: Color,
    pub syn_quote: Color,
    /// Spelling error squiggle.
    pub spell_err: Color,
    /// Errors and warnings in prompts and the status bar.
    pub error: Color,
    /// syntect theme name for fenced code ("base16-ocean.dark", "InspiredGitHub").
    pub code_theme: &'static str,
}

// ------------------------------------------------------------------ markdown model (md.rs)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Para,
    Heading(u8),
    Code,
    Rule,
    Html,
    TableRow { head: bool },
}

/// Table column alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    None,
    Left,
    Center,
    Right,
}

/// One table: its rows are the consecutive TableRow blocks with Block::table == index.
#[derive(Clone, Debug, Default)]
pub struct Table {
    pub aligns: Vec<Align>,
    /// Index of the first row block in Doc::blocks.
    pub first_block: u32,
    pub rows: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Task {
    #[default]
    None,
    Open,
    Done,
}

/// Inline style bits for a Span.
pub mod st {
    pub const BOLD: u16 = 1;
    pub const ITALIC: u16 = 2;
    pub const CODE: u16 = 4;
    pub const STRIKE: u16 = 8;
    pub const LINK: u16 = 16;
    pub const IMG: u16 = 32;
    pub const HTML: u16 = 64;
}

/// A styled run of a block's rendered text.
#[derive(Clone, Debug)]
pub struct Span {
    /// Byte range in Block::text.
    pub text: Range<u32>,
    pub style: u16,
    /// Index into Doc::links (LINK) or Doc::images (IMG); u32::MAX if none.
    pub target: u32,
    /// Source byte offset of text[span.text.start]; u32::MAX if synthetic (entity, marker).
    pub src: u32,
}

/// One leaf block. Containers (quotes, lists) become attributes.
#[derive(Clone, Debug)]
pub struct Block {
    pub kind: BlockKind,
    pub quote: u8,
    /// List nesting depth, 0 = not in a list.
    pub list: u8,
    /// "•", "◦", "▪", "12.", or "" (tasks and continuation blocks).
    pub marker: String,
    pub task: Task,
    /// Source byte offset of the ' ' or 'x' inside "[ ]".
    pub task_src: u32,
    /// Continuation block inside a list item (no marker).
    pub cont: bool,
    /// Source byte range of the whole block (monotonic across the Doc).
    pub src: Range<u32>,
    /// Rendered text: entities decoded, soft breaks -> ' ', hard breaks -> '\n',
    /// table cells separated by '\t', code keeps '\n' (no trailing newline).
    pub text: String,
    /// Cover `text` fully, sorted, non-overlapping.
    pub spans: Vec<Span>,
    /// Fenced code language (first word of info string).
    pub lang: String,
    /// Index into Doc::tables for TableRow blocks; u32::MAX otherwise.
    pub table: u32,
}

#[derive(Clone, Debug)]
pub struct Heading {
    pub level: u8,
    pub title: String,
    pub block: u32,
}

#[derive(Default, Debug)]
pub struct Doc {
    pub blocks: Vec<Block>,
    pub links: Vec<String>,
    /// Image URLs (relative to the file's directory unless absolute/URL).
    pub images: Vec<String>,
    pub outline: Vec<Heading>,
    pub tables: Vec<Table>,
    /// Bytes of source parsed.
    pub src_len: usize,
    /// Built from a prefix of the file (first screen); full parse follows.
    pub partial: bool,
}

// ------------------------------------------------------------------ input events (platform)

pub mod mods {
    pub const SHIFT: u8 = 1;
    pub const CTRL: u8 = 2;
    pub const ALT: u8 = 4;
    pub const SUPER: u8 = 8;
}

/// Platform-independent key. Named keys plus characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    F(u8),
    Other(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Default,
    Text,
    Pointer,
    EwResize,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// New size in logical px and scale. App should relayout and redraw.
    Configure { w: u32, h: u32, scale: f32 },
    /// Key press or repeat. `key` ignores modifiers for letters (Ctrl+S -> Char('s'));
    /// `text` is the text the key produces with modifiers applied (None for shortcuts/named keys).
    Key { key: Key, mods: u8, text: Option<String> },
    /// IME commit (text-input-v3) or compose result.
    Commit(String),
    /// IME preedit string and cursor byte range (None = clear).
    Preedit(Option<(String, Option<Range<usize>>)>),
    /// Pointer in logical px. button 1 left, 2 middle, 3 right. clicks 1..3.
    Button { x: f64, y: f64, button: u8, pressed: bool, clicks: u8, mods: u8 },
    Motion { x: f64, y: f64, left_down: bool },
    Leave,
    /// Scroll in logical px (wheel notch = 48 px).
    Scroll { dx: f64, dy: f64 },
    /// Clipboard or primary-selection text arrived after `Platform::request_paste`.
    Paste { primary: bool, text: String },
    /// Files dropped on the window.
    Drop(Vec<std::path::PathBuf>),
    /// Window close requested. App answers with Platform::quit or ignores.
    CloseRequested,
    /// Woken by a Waker from another thread.
    Wake,
    /// First frame committed (0) / presented (1). For --bench.
    FirstFrame(u8),
    /// Focus change.
    Focus(bool),
    /// One-shot timer set with Platform::set_timer fired.
    Timer(u32),
}

/// Thread-safe wakeup handle: posts Event::Wake on the main thread.
pub trait Waker: Send + Sync {
    fn wake(&self);
}

/// Timer ids for Platform::set_timer. Each owner uses only its own ids.
pub mod timer {
    /// Caret blink in the source editor (app re-arms it, editor toggles visibility).
    pub const CARET_BLINK: u32 = 1;
    /// Autosave after the last edit (app).
    pub const AUTOSAVE: u32 = 2;
    /// Transient status-bar message expiry (app).
    pub const STATUS_MSG: u32 = 3;
    /// File watcher debounce (app).
    pub const WATCH: u32 = 4;
    /// Ids 100..200 belong to ui/ (e.g. find-as-you-type debounce).
    pub const UI_BASE: u32 = 100;
}

// ------------------------------------------------------------------ feature wave

/// What the main content area shows for a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Rendered,
    Source,
}

/// A byte-range edit of the source, in the order it was applied.
/// `start..old_end` in the old text was replaced by `start..new_end` in the new text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub start: usize,
    pub old_end: usize,
    pub new_end: usize,
}

/// Spelling checker as seen by the editor (implemented by spell.rs).
pub trait WordCheck: Send + Sync {
    /// True if `word` is spelled correctly (or should not be flagged).
    fn check(&self, word: &str) -> bool;
}

macro_rules! commands {
    ($($v:ident = $id:literal, $name:literal;)*) => {
        /// Every user action that can be bound to a key or run from the command palette.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Command { $($v),* }

        impl Command {
            pub const ALL: &'static [Command] = &[$(Command::$v),*];
            /// Stable id used in config.toml [keys] and in scripts ("file.save").
            pub fn id(self) -> &'static str {
                match self { $(Command::$v => $id),* }
            }
            /// Human name shown in the palette and the help overlay.
            pub fn name(self) -> &'static str {
                match self { $(Command::$v => $name),* }
            }
            pub fn from_id(id: &str) -> Option<Command> {
                Command::ALL.iter().copied().find(|c| c.id() == id)
            }
        }
    };
}

commands! {
    ToggleMode = "view.toggle_mode", "Toggle rendered / source";
    Save = "file.save", "Save";
    SaveAs = "file.save_as", "Save as…";
    Open = "file.open", "Open file…";
    New = "file.new", "New file";
    NewTab = "tab.new", "New tab";
    NewWindow = "window.new", "New window";
    CloseTab = "tab.close", "Close tab";
    Quit = "app.quit", "Quit";
    NextTab = "tab.next", "Next tab";
    PrevTab = "tab.prev", "Previous tab";
    Reload = "file.reload", "Reload from disk";
    Undo = "edit.undo", "Undo";
    Redo = "edit.redo", "Redo";
    Cut = "edit.cut", "Cut";
    Copy = "edit.copy", "Copy";
    Paste = "edit.paste", "Paste";
    SelectAll = "edit.select_all", "Select all";
    Find = "find.open", "Find";
    Replace = "find.replace", "Find and replace";
    FindNext = "find.next", "Find next";
    FindPrev = "find.prev", "Find previous";
    GoToHeading = "nav.heading", "Go to heading…";
    ToggleOutline = "sidebar.outline", "Sidebar: outline";
    ToggleFiles = "sidebar.files", "Sidebar: files";
    CommandPalette = "app.palette", "Command palette";
    Bold = "fmt.bold", "Bold";
    Italic = "fmt.italic", "Italic";
    InlineCode = "fmt.code", "Inline code";
    Link = "fmt.link", "Link";
    Strike = "fmt.strike", "Strikethrough";
    Heading1 = "fmt.h1", "Heading 1";
    Heading2 = "fmt.h2", "Heading 2";
    Heading3 = "fmt.h3", "Heading 3";
    Heading4 = "fmt.h4", "Heading 4";
    Heading5 = "fmt.h5", "Heading 5";
    Heading6 = "fmt.h6", "Heading 6";
    Paragraph = "fmt.paragraph", "Paragraph";
    NumberedList = "fmt.numbered", "Numbered list";
    BulletList = "fmt.bullets", "Bullet list";
    TaskList = "fmt.tasks", "Task list";
    Quote = "fmt.quote", "Quote";
    Indent = "edit.indent", "Indent";
    Unindent = "edit.unindent", "Unindent";
    ToggleTask = "edit.toggle_task", "Toggle task checkbox";
    ZoomIn = "view.zoom_in", "Zoom in";
    ZoomOut = "view.zoom_out", "Zoom out";
    ZoomReset = "view.zoom_reset", "Reset zoom";
    Fullscreen = "view.fullscreen", "Fullscreen";
    Help = "app.help", "Keyboard shortcuts";
    Settings = "app.settings", "Settings";
    ExportHtml = "file.export_html", "Export HTML";
    ToggleVim = "edit.toggle_vim", "Toggle vim mode";
    ToggleSpell = "edit.toggle_spell", "Toggle spellcheck";
    CycleTheme = "view.cycle_theme", "Theme: system / dark / light";
    RecentFiles = "file.recent", "Recent files…";
}

/// Find options shared by the find bar, the view and the editor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindReq {
    pub query: String,
    pub replace: String,
    pub case: bool,
    pub word: bool,
    /// 0 = query changed (re-search, keep position), 1 = next, -1 = previous.
    pub dir: i8,
}

/// A config value as edited by the settings screen.
#[derive(Clone, Debug, PartialEq)]
pub enum CfgValue {
    Bool(bool),
    Num(f64),
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FieldKind {
    Bool,
    Num { min: f64, max: f64, step: f64 },
    /// One of these strings (CfgValue::Text).
    Choice(&'static [&'static str]),
    Text,
    /// Font family name (CfgValue::Text); mono = list monospace families first.
    Font { mono: bool },
}

/// One row of the settings screen. config.rs defines the list (config::FIELDS).
#[derive(Clone, Copy, Debug)]
pub struct FieldDesc {
    /// Dotted key, same as in config.toml ("editor.tab_width").
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    /// Section heading in the settings screen.
    pub section: &'static str,
    pub kind: FieldKind,
}

/// What a ui/ widget asks the app to do. Returned by Ui::key/press/commit.
#[derive(Clone, Debug, PartialEq)]
pub enum UiAction {
    /// Not for the ui (nothing focused or outside the chrome): app handles the event.
    None,
    /// Handled by the ui; redraw.
    Consumed,
    Run(Command),
    Open { path: std::path::PathBuf, new_tab: bool },
    /// Scroll to / put the cursor at this source byte offset (outline, go to heading).
    JumpSrc(u32),
    /// Find bar state changed or next/previous asked.
    Find(FindReq),
    /// Replace the current match (all = false) or all matches with FindReq::replace.
    Replace { all: bool },
    /// The find bar was closed: clear highlights.
    FindClosed,
    /// A prompt was answered. button = index into Prompt::buttons; u8::MAX = cancelled
    /// (Esc). text = the prompt's input field, if it has one.
    PromptAnswer { id: u32, button: u8, text: String },
    /// A setting was changed on the settings screen: apply live and save.
    SetConfig { key: &'static str, value: CfgValue },
    SwitchTab(usize),
    CloseTabAt(usize),
}

/// One row of a fuzzy list (palette, file picker, go to heading, recent files).
#[derive(Clone, Debug)]
pub struct ListItem {
    pub label: String,
    /// Secondary text drawn dimmer (path, heading level, ...).
    pub detail: String,
    /// Right-aligned hint (shortcut).
    pub hint: String,
    /// Returned when the row is picked (Enter or click).
    pub action: UiAction,
}

/// Data for the status bar, refreshed by the app when it changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusInfo {
    pub mode: Mode,
    pub words: usize,
    /// 1-based line and column of the caret (source mode only; 0 = hide).
    pub line: usize,
    pub col: usize,
    pub dirty: bool,
    pub spell: bool,
    /// Vim mode label ("NORMAL", "INSERT", ...), empty when vim mode is off.
    pub vim: String,
    /// Transient message (saved, reloaded, errors); empty = none.
    pub msg: String,
    pub msg_error: bool,
}

/// One tab in the tab bar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabInfo {
    pub title: String,
    pub dirty: bool,
}
