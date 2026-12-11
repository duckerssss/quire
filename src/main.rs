//! mded: fast markdown editor. Owned by the `main` builder.
//!
//! Startup critical path: read the file, open the cached fonts, parse only a prefix of a
//! large file, then hand control to the platform loop. The full parse and fallback-font
//! discovery start after the first frame is committed.

// Windows: a GUI program, so no console window opens next to it (see attach_console).
#![cfg_attr(windows, windows_subsystem = "windows")]

// The contract carries fields and variants for later phases (source editor, IME,
// paste); they are filled in by the backend but not read yet.
#[allow(dead_code)]
mod api;
mod app;
mod config;
mod edit;
mod editor;
mod export;
mod gfx;
mod md;
mod platform;
mod shell;
mod spell;
mod state;
mod text;
mod theme;
mod ui;
mod util;
mod view;

use api::{mods, CursorShape, Doc, Event, FindReq, Key, Rect, UiAction};
use platform::{App, Platform, WindowOpts};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use editor::{Editor, EditorOpts};
use text::Text;
use view::{View, ViewOpts};

/// Files larger than this show their first screen from a prefix parse.
const PREFIX_MIN: usize = 64 * 1024;
/// Target size of that prefix.
const PREFIX_WANT: usize = 16 * 1024;
/// How much of a large file is read before the first frame. Reading all of a 4.4 MB file
/// costs 1-5 ms warm and far more under memory pressure; the rest is read on the parse
/// thread.
const HEAD_BYTES: usize = 64 * 1024;
const WELCOME: &str = "# Quire\n\nNo file opened. Run `quire FILE.md`.\n";

struct Args {
    bench: bool,
    png: Option<PathBuf>,
    scroll: u32,
    size: (u32, u32),
    scale: f32,
    /// --theme given: Some(light).
    light: Option<bool>,
    file: Option<PathBuf>,
}

fn usage() -> ! {
    eprintln!(
        "usage: quire [--bench] [--png OUT.png [--scroll N] [--size WxH] [--scale S]] \
         [--theme dark|light] [FILE]"
    );
    std::process::exit(2)
}

fn parse_args() -> Args {
    let mut a = Args {
        bench: false,
        png: None,
        scroll: 0,
        size: (900, 1000),
        scale: 1.0,
        light: None,
        file: None,
    };
    let mut it = std::env::args_os().skip(1);
    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy();
        let mut val = || it.next().map(|v| v.to_string_lossy().into_owned()).unwrap_or_else(|| usage());
        match s.as_ref() {
            "--bench" => a.bench = true,
            "--png" => a.png = Some(PathBuf::from(val())),
            "--scroll" => a.scroll = val().parse().unwrap_or_else(|_| usage()),
            "--scale" => a.scale = val().parse().ok().filter(|s: &f32| *s > 0.0).unwrap_or_else(|| usage()),
            "--size" => {
                let v = val();
                let (w, h) = v.split_once(['x', 'X']).unwrap_or_else(|| usage());
                a.size = (w.parse().unwrap_or_else(|_| usage()), h.parse().unwrap_or_else(|_| usage()));
                if a.size.0 == 0 || a.size.1 == 0 {
                    usage();
                }
            }
            "--theme" => match val().as_str() {
                "dark" => a.light = Some(false),
                "light" => a.light = Some(true),
                _ => usage(),
            },
            "-h" | "--help" => usage(),
            _ if s.starts_with("--") => usage(),
            _ => {
                if a.file.is_some() {
                    usage();
                }
                a.file = Some(PathBuf::from(arg));
            }
        }
    }
    a
}

/// Bytes to UTF-8, replacing invalid sequences only when there are any.
fn to_string(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn die_io(path: &Path, e: std::io::Error) -> ! {
    eprintln!("quire: {}: {e}", path.display());
    std::process::exit(1)
}

/// Read the whole file.
fn read_source(path: Option<&Path>) -> String {
    let Some(path) = path else { return WELCOME.to_string() };
    match std::fs::read(path) {
        Ok(b) => to_string(b),
        // A new file: start empty, created on save.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => die_io(path, e),
    }
}

/// What the first frame is built from.
enum Head {
    /// The whole file (small files, or no usable cut in the head).
    Whole(String),
    /// A prefix of a large file, already cut at a block boundary.
    Prefix(String),
}

/// Read only as much of the file as the first screen needs. Files up to PREFIX_MIN are read
/// whole; larger ones read HEAD_BYTES and cut at a block boundary near PREFIX_WANT.
fn read_head(path: Option<&Path>) -> Head {
    use std::io::Read;
    let Some(path) = path else { return Head::Whole(WELCOME.to_string()) };
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Head::Whole(String::new()),
        Err(e) => die_io(path, e),
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
    if len <= PREFIX_MIN as u64 {
        let mut bytes = Vec::with_capacity(len as usize + 1);
        f.read_to_end(&mut bytes).unwrap_or_else(|e| die_io(path, e));
        return Head::Whole(to_string(bytes));
    }
    let mut bytes = Vec::with_capacity(HEAD_BYTES);
    (&mut f).take(HEAD_BYTES as u64).read_to_end(&mut bytes).unwrap_or_else(|e| die_io(path, e));
    // End at a line break so no UTF-8 sequence or markdown line is split.
    if let Some(nl) = memchr::memrchr(b'\n', &bytes) {
        bytes.truncate(nl + 1);
        let mut head = to_string(bytes);
        let cut = md::prefix_cut(&head, PREFIX_WANT);
        if cut < head.len() {
            head.truncate(cut);
            return Head::Prefix(head);
        }
    }
    // No block boundary in the head (one huge paragraph or code block): read it all.
    Head::Whole(read_source(Some(path)))
}

/// Light theme? --theme, else config, else the system preference (last one seen).
fn want_light(arg: Option<bool>, cfg: &config::Config) -> bool {
    arg.or(match cfg.view.theme.as_str() {
        "light" => Some(true),
        "dark" => Some(false),
        _ => sys_scheme_cached(),
    })
    .unwrap_or(false)
}

fn scheme_file() -> Option<PathBuf> {
    side_state_file().map(|f| f.with_file_name("scheme"))
}

fn sys_scheme_cached() -> Option<bool> {
    match std::fs::read(scheme_file()?).ok()?.as_slice() {
        b"light" => Some(true),
        b"dark" => Some(false),
        _ => None,
    }
}

fn view_opts(scale: f32, light_arg: Option<bool>, cfg: &config::Config) -> ViewOpts {
    gfx::set_radius(cfg.view.radius);
    let light = want_light(light_arg, cfg);
    ViewOpts {
        scale,
        font_px: cfg.view.font_px,
        max_width: cfg.view.max_width,
        line_spacing: cfg.view.line_spacing,
        // --theme dark/light wins; else a named theme from the config; else dark/light.
        theme: match (light_arg, theme::named(&cfg.view.theme)) {
            (None, Some(t)) => t,
            _ if light => theme::light(),
            _ => theme::dark(),
        },
        block_spacing: cfg.view.block_spacing,
        margin: cfg.view.margin,
    }
}

fn main() {
    let t0 = util::start_clock();
    #[cfg(windows)]
    attach_console();
    let mut args = parse_args();
    if args.file.is_none() && args.png.is_none() {
        args.file = last_file();
    }
    if args.png.is_some() {
        // Headless: no first-frame budget, parse everything.
        let src = read_source(args.file.as_deref());
        util::trace("read");
        let (cfg, _) = config::load();
        let text = load_fonts(&cfg);
        render_png(&args, text, &src, t0);
        return;
    }
    let head = read_head(args.file.as_deref());
    util::trace("read");
    let (cfg, cfg_err) = config::load();
    let text = load_fonts(&cfg);
    let fonts_in_use = (cfg.view.font.trim().to_string(), cfg.view.mono_font.trim().to_string());

    // First screen from a prefix parse for big files; the rest follows on a thread.
    let (doc, partial, pending_src) = match head {
        Head::Whole(s) => (md::parse(&s, false), false, Some(s)),
        Head::Prefix(s) => (md::parse(&s, true), true, None),
    };
    util::trace("parse");
    if let Some(e) = &cfg_err {
        eprintln!("quire: {e}");
    }
    let opts = view_opts(1.0, args.light, &cfg);
    let mut view = View::new(opts.clone());
    view.set_doc(doc, false);
    util::trace("view");

    let title = match &args.file {
        Some(p) => format!(
            "{} — Quire",
            p.file_name().map(|n| n.to_string_lossy()).unwrap_or_else(|| p.to_string_lossy())
        ),
        None => "Quire".to_string(),
    };
    let mut app = Mded {
        text,
        view,
        opts,
        file: args.file,
        src: Arc::from(""),
        pending_src,
        partial,
        full_rx: None,
        bench: args.bench,
        t0,
        scale: 0.0,
        fullscreen: false,
        cursor: CursorShape::Default,
        press: None,
        drawn: false,
        editor: None,
        source: false,
        rendered_ver: 0,
        size: (1, 1),
        quit_armed: false,
        side: load_side(),
        cfg,
        settings: Default::default(),
        wc: (usize::MAX, 0, 0),
        mtime: None,
        theme_arg: args.light,
        portal: None,
        spell: None,
        vim: Default::default(),
        fonts_in_use,
        waker: None,
        spell_rx: None,
        list: None,
        list_rx: None,
        find: Default::default(),
        vmatch: Vec::new(),
        ematch: Vec::new(),
        cur_match: None,
        ptr: (0.0, 0.0),
        tabs: vec![None],
        active: 0,
        pick_new_tab: false,
        tab_hits: Vec::new(),
        toolbar: Default::default(),
        menu: None,
        anim_on: false,
        spaces: Default::default(),
        prompt: None,
        tags_rx: None,
        notes_rx: None,
        toast: None,
    };
    let wopts = WindowOpts { title, app_id: "quire".into(), w: args.size.0, h: args.size.1 };
    if let Err(e) = platform::run(wopts, &mut app) {
        eprintln!("quire: {e}");
        std::process::exit(1);
    }
}

fn nonempty(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty()).then_some(s)
}

fn load_fonts(cfg: &config::Config) -> Text {
    let (sans, mono) = (nonempty(&cfg.view.font), nonempty(&cfg.view.mono_font));
    let r = Text::new(sans, mono).or_else(|e| {
        if sans.is_some() || mono.is_some() {
            eprintln!("quire: fonts: {e}; using defaults");
            Text::new(None, None)
        } else {
            Err(e)
        }
    });
    let text = r.unwrap_or_else(|e| {
        eprintln!("quire: fonts: {e}");
        std::process::exit(1)
    });
    util::trace("fonts");
    text
}

/// Headless render of one screen into a PNG (no window, full parse).
fn render_png(args: &Args, mut text: Text, src: &str, t0: u64) {
    let out = args.png.as_deref().unwrap_or(Path::new("out.png"));
    // Load fallback fonts up front (the window does this after its first frame) so the
    // PNG shows the same glyphs the window ends up with.
    let (tx, rx) = mpsc::channel();
    text.start_fallbacks(Arc::new(ChannelWaker(tx)));
    let doc = md::parse(src, false);
    let t_parse = util::now_ns();
    let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
    text.poll_fallbacks();
    let (w, h) = (
        (args.size.0 as f32 * args.scale).round() as u32,
        (args.size.1 as f32 * args.scale).round() as u32,
    );
    let (cfg, _) = config::load();
    let mut view = View::new(view_opts(args.scale, args.light, &cfg));
    view.set_doc(doc, false);
    let mut side = load_side();
    let chrome = std::env::var_os("MDED_PNG_CHROME").is_some();
    if chrome {
        side = ui::sidebar::Sidebar::new(true, 240.0, ui::sidebar::Tab::Files);
        side.set_tab(ui::sidebar::Tab::Files);
        side.space_name = "Notes".into();
    }
    if let Some(d) = args.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok()).and_then(|f| f.parent().map(Path::to_path_buf)) {
        side.set_roots(vec![d]);
    }
    let sw = side.buf_w(args.scale).min(w as i32 - 80).max(0);
    let vy: i32 = std::env::var("MDED_PNG_VY").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    view.set_viewport(Rect::new(sw, vy, w as i32 - sw, h as i32 - vy));
    for _ in 0..args.scroll {
        view.page(1);
    }
    let mut buf = vec![0u8; w as usize * h as usize * 4];
    {
        // Start code highlighting and wait for it (headless only).
        struct Nop;
        impl api::Waker for Nop {
            fn wake(&self) {}
        }
        view.set_waker(Arc::new(Nop));
        view.set_base_dir(args.file.as_ref().and_then(|f| f.parent()).map(Path::to_path_buf));
        let mut cv = gfx::Canvas::new(&mut buf, w, h);
        view.draw(&mut text, &mut cv, Rect::new(0, 0, w as i32, h as i32));
        while view.hl_loading() || view.img_loading() {
            std::thread::sleep(std::time::Duration::from_millis(5));
            view.poll();
        }
    }
    let t_draw0 = util::now_ns();
    {
        let mut canvas = gfx::Canvas::new(&mut buf, w, h);
        view.draw(&mut text, &mut canvas, Rect::new(0, 0, w as i32, h as i32));
        let theme = view_opts(args.scale, args.light, &cfg).theme;
        let ol = &view.doc().outline;
        let top = view.top_block() as u32;
        let cur = ol.partition_point(|h| h.block <= top).checked_sub(1);
        if chrome {
            let mut notes: Vec<_> = side.roots().iter().flat_map(|d| ui::files::scan_tree(d)).filter(|e| !e.dir).filter_map(|e| ui::sidebar::note_meta(&e.path)).collect();
            notes.sort_by(|a, b| b.mtime.cmp(&a.mtime));
            side.set_notes(notes);
            side.current = args.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok());
        }
        side.draw(&mut text, &mut canvas, &theme, h as i32, args.scale, ol, cur, util::now_ns());
        if chrome {
            let sw = side.buf_w(args.scale);
            let mut tb = ui::toolbar::Toolbar::default();
            let r = Rect::new(sw, 0, w as i32 - sw, ui::kit::px(ui::toolbar::HEIGHT, args.scale));
            tb.draw(&mut text, &mut canvas, &theme, args.scale, r, false, util::now_ns());
        }
        if std::env::var_os("MDED_PNG_LIST").is_some() {
            let items = view.doc().outline.iter().map(|h| api::ListItem { label: h.title.clone(), detail: String::new(), hint: format!("H{}", h.level), action: UiAction::None }).collect();
            let mut l = ui::fuzzy::FuzzyList::new(ui::ListKind::Headings, "Go to heading…", items);
            let f = ui::kit::Fonts::get(&mut text, args.scale);
            l.draw(&mut text, &mut canvas, &f, &theme, Rect::new(0, 0, w as i32, h as i32), None);
        }
        if std::env::var_os("MDED_PNG_SETTINGS").is_some() {
            let mut st = ui::settings::Settings::default();
            st.show();
            st.draw(&mut text, &mut canvas, &theme, &cfg, args.scale, w as i32, h as i32);
        }
    }
    let t_draw1 = util::now_ns();
    if let Err(e) = util::write_png(out, &buf, w, h) {
        eprintln!("quire: png: {e}");
        std::process::exit(1);
    }
    eprintln!(
        "png {}x{}: parse done {:.2} ms, draw {:.2} ms, total {:.2} ms -> {}",
        w,
        h,
        util::ms(t0, t_parse),
        util::ms(t_draw0, t_draw1),
        util::ms(t0, util::now_ns()),
        out.display()
    );
}

/// Waker for headless runs: signals a channel.
struct ChannelWaker(mpsc::Sender<()>);

impl api::Waker for ChannelWaker {
    fn wake(&self) {
        let _ = self.0.send(());
    }
}

struct Mded {
    text: Text,
    view: View,
    opts: ViewOpts,
    file: Option<PathBuf>,
    /// Full source (filled after the first frame; for big files once the thread has read
    /// it).
    src: Arc<str>,
    /// Whole source of a small file before the first frame; moved into `src` afterwards so
    /// the copy into an Arc never delays startup.
    pending_src: Option<String>,
    /// The view shows a prefix; the parse thread reads and parses the whole file.
    partial: bool,
    full_rx: Option<Receiver<(Arc<str>, Doc)>>,
    bench: bool,
    t0: u64,
    /// Current buffer scale; 0 until the first configure.
    scale: f32,
    fullscreen: bool,
    cursor: CursorShape,
    /// Where the left button went down (buffer px), to tell clicks from drags.
    press: Option<(f64, f64)>,
    /// Set after the first draw (for MDED_TRACE).
    drawn: bool,
    /// Source editor, created on first use (Ctrl+E, double-click, checkbox click).
    editor: Option<Editor>,
    /// Showing the source editor instead of the rendered view.
    source: bool,
    /// Buffer version the rendered view was built from.
    rendered_ver: u64,
    /// Window size in buffer px.
    size: (u32, u32),
    /// Ctrl+Q pressed once with unsaved changes.
    quit_armed: bool,
    side: ui::sidebar::Sidebar,
    cfg: config::Config,
    settings: ui::settings::Settings,
    /// Word count cache: (blocks, end of last block, words).
    wc: (usize, u32, usize),
    /// Modification time of the file as last loaded or saved.
    mtime: Option<std::time::SystemTime>,
    theme_arg: Option<bool>,
    portal: Option<platform::portal::Portal>,
    spell: Option<Arc<spell::Spell>>,
    vim: edit::vim::Vim,
    /// (sans, mono) families the Text was built with.
    fonts_in_use: (String, String),
    waker: Option<Arc<dyn api::Waker>>,
    spell_rx: Option<Receiver<Result<Arc<spell::Spell>, String>>>,
    /// Open fuzzy overlay (palette, file picker, go to heading).
    list: Option<ui::fuzzy::FuzzyList>,
    list_rx: Option<Receiver<Vec<api::ListItem>>>,
    find: ui::find::FindBar,
    /// Rendered-mode matches (block, text bytes).
    vmatch: Vec<(u32, std::ops::Range<u32>)>,
    /// Source-mode matches (buffer bytes).
    ematch: Vec<std::ops::Range<usize>>,
    cur_match: Option<usize>,
    /// Last pointer position (buffer px), for wheel routing.
    ptr: (f64, f64),
    /// Open documents; the active one's slot is None (its state lives in the fields above).
    tabs: Vec<Option<DocSlot>>,
    active: usize,
    /// The picker opens its file in a new tab (Ctrl+T).
    pick_new_tab: bool,
    /// Tab labels in the status bar (for clicks).
    tab_hits: Vec<(Rect, usize)>,
    toolbar: ui::toolbar::Toolbar,
    /// Open popup menu and what it is for.
    menu: Option<(ui::menu::Menu, MenuFor)>,
    /// Animation timer armed.
    anim_on: bool,
    spaces: shell::Spaces,
    prompt: Option<shell::Prompt>,
    tags_rx: Option<Receiver<Vec<(String, Vec<PathBuf>)>>>,
    notes_rx: Option<Receiver<(ui::sidebar::Filter, Vec<ui::sidebar::Note>)>>,
    /// Short message at the bottom (text, shown at ns).
    toast: Option<(String, u64)>,
}

#[derive(Clone, Debug)]
enum MenuFor {
    Heading,
    /// Right-click on a sidebar file row (path, is dir).
    File(PathBuf, bool),
    /// Right-click on empty sidebar space (folder to create in).
    Folder(PathBuf),
    Tab(usize),
    Space,
    /// Right-click in the document.
    Doc,
    /// Toolbar "+" menu.
    Insert,
}

/// Per-document state of an inactive tab.
struct DocSlot {
    view: View,
    file: Option<PathBuf>,
    src: Arc<str>,
    pending_src: Option<String>,
    partial: bool,
    full_rx: Option<Receiver<(Arc<str>, Doc)>>,
    editor: Option<Editor>,
    source: bool,
    rendered_ver: u64,
    mtime: Option<std::time::SystemTime>,
}

impl Mded {
    fn after_first_commit(&mut self, p: &mut dyn Platform) {
        self.set_side_file();
        self.spaces = shell::Spaces::load();
        self.apply_space_sidebar();
        self.rescan_tags(p);
        self.load_notes(p);
        self.save_position();
        self.mtime = self.file.as_deref().and_then(file_mtime);
        self.view.set_waker(p.waker());
        self.waker = Some(p.waker());
        self.sync_spell();
        if !self.partial {
            self.restore_position();
            p.damage(None);
        }
        self.view.set_base_dir(self.file.as_ref().and_then(|f| f.parent()).map(Path::to_path_buf));
        if self.theme_arg.is_none() {
            self.portal = Some(platform::portal::Portal::start(p.waker()));
        }
        if let Some(s) = self.pending_src.take() {
            self.src = Arc::from(s);
        }
        if self.partial {
            if let Some(path) = self.file.clone() {
                let (tx, rx) = mpsc::channel();
                let waker = p.waker();
                std::thread::spawn(move || {
                    let src: Arc<str> = match std::fs::read(&path) {
                        Ok(bytes) => Arc::from(to_string(bytes)),
                        Err(e) => {
                            eprintln!("quire: {}: {e}", path.display());
                            return;
                        }
                    };
                    let doc = md::parse(&src, false);
                    if tx.send((src, doc)).is_ok() {
                        waker.wake();
                    }
                });
                self.full_rx = Some(rx);
            }
        }
        self.text.start_fallbacks(p.waker());
    }

    fn on_wake(&mut self, p: &mut dyn Platform) {
        if self.view.poll() {
            p.damage(None);
        }
        if self.poll_tags() {
            p.damage(None);
        }
        if self.poll_notes() {
            p.damage(None);
        }
        if let Some(r) = self.spell_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.spell_rx = None;
            match r {
                Ok(sp) => {
                    self.spell = Some(sp);
                    self.sync_spell();
                    p.damage(None);
                }
                Err(e) => p.set_title(&format!("spellcheck: {e} — Quire")),
            }
        }
        if let Some(items) = self.list_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.list_rx = None;
            if let Some(l) = self.list.as_mut() {
                l.loading = None;
                l.set_items(items);
                p.damage(None);
            }
        }
        let msgs = self.portal.as_mut().map(|x| x.poll()).unwrap_or_default();
        for m in msgs {
            if let platform::portal::PortalMsg::Folder(Some(dir)) = &m {
                self.add_folder_path(p, dir.clone());
                continue;
            }
            if let platform::portal::PortalMsg::Picked { path: Some(path), save } = &m {
                if *save {
                    self.ensure_editor();
                    self.file = Some(path.clone());
                    self.view.set_base_dir(path.parent().map(Path::to_path_buf));
                    self.side.current = std::fs::canonicalize(path).ok();
                    if let Some(ed) = self.editor.as_mut() {
                        ed.buf.note_selection(0..0);
                    }
                    self.save(p);
                } else {
                    self.open_path(p, path.clone());
                }
                continue;
            }
            if let platform::portal::PortalMsg::ColorScheme(Some(dark)) = m {
                if sys_scheme_cached() != Some(!dark) {
                    if let Some(f) = scheme_file() {
                        let _ = std::fs::create_dir_all(f.parent().unwrap());
                        let _ = std::fs::write(f, if dark { "dark" } else { "light" });
                    }
                    if self.cfg.view.theme == "system" {
                        self.apply_theme(p);
                    }
                }
            }
        }
        if let Some(rx) = &self.full_rx {
            if let Ok((src, doc)) = rx.try_recv() {
                self.full_rx = None;
                self.src = src;
                self.partial = false;
                self.view.set_doc(doc, true);
                self.restore_position();
                p.damage(None);
                util::trace("full parse");
            }
        }
        if self.text.poll_fallbacks() {
            self.view.invalidate_layout();
            p.damage(None);
        }
    }

    fn line_px(&self) -> f64 {
        (self.opts.font_px * self.opts.line_spacing * self.scale.max(1.0)) as f64
    }

    fn zoom(&mut self, p: &mut dyn Platform, px: f32) {
        let px = px.clamp(8.0, 48.0);
        if px != self.opts.font_px {
            self.opts.font_px = px;
            self.view.set_opts(self.opts.clone());
            p.damage(None);
        }
    }

    fn publish_selection(&mut self, p: &mut dyn Platform) {
        if let Some(s) = self.view.selection() {
            p.set_primary(s);
        }
    }

    fn key(&mut self, p: &mut dyn Platform, key: Key, m: u8, typed: Option<String>) {
        let ctrl = m & mods::CTRL != 0;
        let shift = m & mods::SHIFT != 0;
        if self.prompt.is_some() {
            return self.prompt_key(p, key, m, typed.as_deref());
        }
        if self.menu.is_some() {
            if key == Key::Escape {
                self.menu = None;
                p.damage(None);
            }
            return;
        }
        if self.settings.open {
            match self.settings.key(&mut self.cfg, key, m, typed.as_deref()) {
                ui::settings::Out::Changed => self.apply_cfg(p),
                ui::settings::Out::None => {}
                _ => p.damage(None),
            }
            return;
        }
        if let Some(l) = self.list.as_mut() {
            use ui::fuzzy::ListKey;
            match l.key(key, m, typed.as_deref(), self.scale) {
                ListKey::Close => self.list = None,
                ListKey::Pick(a) => {
                    self.list = None;
                    self.ui_action(p, a);
                }
                ListKey::Consumed => {}
                ListKey::None => return,
            }
            p.damage(None);
            return;
        }
        if ctrl && !shift && key == Key::Char('n') {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).spawn();
            }
            return;
        }
        if ctrl && !shift && key == Key::Char('o') {
            if self.cfg.files.portal_dialogs {
                let dir = self.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok()).and_then(|f| f.parent().map(Path::to_path_buf));
                self.ensure_portal(p).open_file(dir.as_deref());
                return;
            }
            return self.open_picker(p);
        }
        if ctrl && shift && matches!(key, Key::Char('s') | Key::Char('S')) {
            return self.save_as(p);
        }
        if ctrl && !shift && key == Key::Char('g') {
            return self.open_headings(p);
        }
        if key == Key::F(1) {
            return self.open_palette(p);
        }
        if ctrl && shift && matches!(key, Key::Char('p') | Key::Char('P')) {
            return self.open_palette(p);
        }
        if ctrl && key == Key::Char(',') {
            self.settings.show();
            p.damage(None);
            return;
        }
        if ctrl && shift && matches!(key, Key::Char('e') | Key::Char('E')) {
            return self.export_html(p);
        }
        if key == Key::F(9) {
            return self.sidebar_tab(p, ui::sidebar::Tab::Outline);
        }
        if ctrl && shift && matches!(key, Key::Char('b') | Key::Char('B')) {
            return self.sidebar_tab(p, ui::sidebar::Tab::Files);
        }
        if ctrl && !shift && key == Key::Char('f') {
            return self.open_find(p, false);
        }
        if ctrl && key == Key::Char('h') {
            return self.open_find(p, true);
        }
        if self.find.open && self.find.focused {
            if key == Key::F(3) {
                let a = UiAction::Find(self.find.req(if shift { -1 } else { 1 }));
                return self.find_action(p, a);
            }
            let a = self.find.key(key, m, typed.as_deref());
            if !matches!(a, UiAction::None) {
                return self.find_action(p, a);
            }
        }
        if ctrl && !shift {
            match key {
                Key::Char('e') => return self.toggle_source(p, None),
                Key::Char('s') => return self.save(p),
                Key::Char('q') => return self.try_quit(p),
                Key::Char('w') => return self.close_tab(p),
                Key::Char('t') => {
                    self.open_picker(p);
                    self.pick_new_tab = true;
                    return;
                }
                Key::Tab | Key::PageDown => return self.switch_tab(p, (self.active + 1) % self.tabs.len()),
                Key::PageUp => return self.switch_tab(p, (self.active + self.tabs.len() - 1) % self.tabs.len()),
                _ => {}
            }
        }
        self.quit_armed = false;
        if self.source {
            let vim_normal = self.vim.mode == edit::vim::VimMode::Normal;
            if key == Key::Escape && m == 0 && (!self.cfg.editor.vim || vim_normal) {
                return self.toggle_source(p, None);
            }
            let zoom = ctrl && matches!(key, Key::Char('=') | Key::Char('+') | Key::Char('-') | Key::Char('_'));
            if !zoom && self.cfg.editor.vim && self.editor.is_some() {
                use edit::vim::VimOut;
                let ed = self.editor.as_mut().unwrap();
                match self.vim.key(ed, p, &mut self.text, key, m, typed.as_deref()) {
                    VimOut::Pass => {}
                    VimOut::Handled => return self.after_edit(p),
                    VimOut::Cmds(cmds) => {
                        for c in cmds {
                            self.ui_action(p, UiAction::Run(c));
                        }
                        return;
                    }
                    VimOut::Open(path) => return self.open_path(p, path),
                    VimOut::Find(q, dir) => {
                        self.find.query.set(&q);
                        let mut req = self.find.req(0);
                        self.run_find(&req);
                        req.dir = dir;
                        self.run_find(&req);
                        return self.after_edit(p);
                    }
                }
            }
            if let Some(ed) = self.editor.as_mut().filter(|_| !zoom) {
                let cfg = edit::EditCfg {
                    auto_pairs: self.cfg.editor.auto_pairs,
                    list_continue: self.cfg.editor.list_continue,
                    tab_width: self.cfg.editor.tab_width,
                };
                let handled = match format_cmd(key, m) {
                    Some(cmd) => edit::run(ed, &cfg, cmd),
                    None => edit::on_key(ed, &cfg, key, m, typed.as_deref()),
                };
                if handled {
                    let h = ed.sel.head;
                    ed.reveal(h, editor::Align::Nearest);
                    self.after_edit(p);
                    return;
                }
                if ed.key(p, &mut self.text, key, m, typed.as_deref()) {
                    self.after_edit(p);
                }
                return;
            }
        }
        if m & (mods::ALT | mods::SUPER) != 0 {
            return;
        }
        if ctrl {
            match key {
                Key::Char('c') => {
                    if let Some(s) = self.view.selection() {
                        p.set_clipboard(s);
                    }
                }
                Key::Char('a') => {
                    self.view.select_all();
                    self.publish_selection(p);
                    p.damage(None);
                }
                Key::Char('=') | Key::Char('+') => self.zoom(p, self.opts.font_px + 1.0),
                Key::Char('-') | Key::Char('_') => self.zoom(p, self.opts.font_px - 1.0),
                Key::Char('0') | Key::Char(')') if shift => self.zoom(p, self.cfg.view.font_px),
                _ => {}
            }
            return;
        }
        let moved = match key {
            Key::Up | Key::Char('k') => self.view.scroll(-3.0 * self.line_px()),
            Key::Down | Key::Char('j') => self.view.scroll(3.0 * self.line_px()),
            Key::PageUp => self.page(-1),
            Key::PageDown => self.page(1),
            Key::Char(' ') => self.page(if shift { -1 } else { 1 }),
            Key::Home => self.home_end(false),
            Key::End | Key::Char('G') => self.home_end(true),
            Key::Char('g') => self.home_end(shift),
            Key::F(11) => {
                self.fullscreen = !self.fullscreen;
                p.set_fullscreen(self.fullscreen);
                false
            }
            _ => false,
        };
        if moved {
            p.damage(None);
        }
    }

    fn find_rect(&self) -> Rect {
        let c = self.content_rect();
        let h = kit_px(self.find.height(), self.scale);
        Rect::new(c.x, c.y, c.w, h)
    }

    fn open_find(&mut self, p: &mut dyn Platform, replace: bool) {
        if self.source == false && replace {
            // Replace edits the source.
            self.toggle_source(p, None);
        }
        self.find.open = true;
        self.find.focused = true;
        self.find.replace = replace;
        self.find.in_repl = false;
        // Seed with the selection.
        let sel = if self.source { self.editor.as_ref().and_then(|e| e.selection_text()) } else { self.view.selection() };
        if let Some(s) = sel.filter(|s| !s.is_empty() && !s.contains('\n')) {
            self.find.query.set(&s);
            self.find.query.select_all();
        }
        let a = UiAction::Find(self.find.req(0));
        self.find_action(p, a);
    }

    fn find_action(&mut self, p: &mut dyn Platform, a: UiAction) {
        match a {
            UiAction::Find(req) => self.run_find(&req),
            UiAction::Replace { all } => self.replace(all),
            UiAction::FindClosed => {
                self.vmatch.clear();
                self.ematch.clear();
                self.cur_match = None;
                if let Some(ed) = self.editor.as_mut() {
                    ed.set_matches(Vec::new(), None);
                }
            }
            _ => {}
        }
        p.damage(None);
    }

    fn run_find(&mut self, req: &FindReq) {
        let n_old = if self.source { self.ematch.len() } else { self.vmatch.len() };
        if req.dir == 0 || n_old == 0 {
            if self.source {
                if let Some(ed) = self.editor.as_ref() {
                    self.ematch = ui::find::search(&ed.buf.text(), req);
                }
            } else {
                self.vmatch = find_text(self.view.doc(), req);
            }
        }
        let n = if self.source { self.ematch.len() } else { self.vmatch.len() };
        self.cur_match = if n == 0 {
            None
        } else {
            Some(match (self.cur_match, req.dir) {
                (Some(c), 1) => (c + 1) % n,
                (Some(c), -1) => (c + n - 1) % n,
                (Some(c), _) => c.min(n - 1),
                (None, -1) => n - 1,
                (None, _) => 0,
            })
        };
        self.find.set_count(self.cur_match, n);
        if self.source {
            let m = self.ematch.clone();
            if let Some(ed) = self.editor.as_mut() {
                ed.set_matches(m, self.cur_match);
            }
        } else if let Some((b, r)) = self.cur_match.and_then(|i| self.vmatch.get(i)).cloned() {
            self.view.select_text(b, r.start, r.end);
        }
    }

    fn replace(&mut self, all: bool) {
        let req = self.find.req(0);
        let Some(ed) = self.editor.as_mut() else { return };
        if all {
            for r in self.ematch.iter().rev() {
                ed.edit(r.clone(), &req.replace);
            }
        } else if let Some(r) = self.cur_match.and_then(|i| self.ematch.get(i)).cloned() {
            ed.edit(r, &req.replace);
        }
        self.run_find(&req);
    }

    /// Area right of the sidebar (buffer px).
    fn content_rect(&self) -> Rect {
        let sw = self.side.buf_w(self.scale).min(self.size.0 as i32 - 80);
        let sw = sw.max(0);
        let th = self.tabbar_h() + self.toolbar_h();
        Rect::new(sw, th, self.size.0 as i32 - sw, self.size.1 as i32 - self.status_h() - th)
    }

    /// Tab strip height (only shown with more than one tab).
    fn toolbar_h(&self) -> i32 {
        if self.cfg.view.toolbar { ui::kit::px(ui::toolbar::HEIGHT, self.scale.max(1.0)) } else { 0 }
    }

    fn toolbar_rect(&self) -> Rect {
        let sw = self.side.buf_w(self.scale).max(0);
        Rect::new(sw, 0, self.size.0 as i32 - sw, self.toolbar_h())
    }

    fn tabbar_h(&self) -> i32 {
        if self.tabs.len() > 1 { ui::kit::px(32.0, self.scale.max(1.0)) } else { 0 }
    }

    fn draw_tabbar(&mut self, c: &mut gfx::Canvas) {
        self.tab_hits.clear();
        let h = self.tabbar_h();
        if h == 0 {
            return;
        }
        let sw = self.side.buf_w(self.scale).max(0);
        let ty = self.toolbar_h();
        let bar = Rect::new(sw, ty, self.size.0 as i32 - sw, h);
        let t = self.opts.theme.clone();
        let f = ui::kit::Fonts::get(&mut self.text, self.scale);
        c.set_clip(bar);
        c.fill_rect(bar, t.ui_bg);
        let line = f.px(1.0).max(1);
        c.fill_rect(Rect::new(bar.x, ty + h - line, bar.w, line), t.ui_border);
        let n = self.tabs.len();
        let pinned: Vec<bool> = (0..n).map(|i| self.tab_pinned(i)).collect();
        let np = pinned.iter().filter(|&&x| x).count() as i32;
        let pw = f.px(130.0);
        let tw = ((bar.w - np * pw) / (n as i32 - np).max(1)).clamp(f.px(90.0), f.px(220.0));
        let mut x = bar.x;
        for i in 0..n {
            let w = if pinned[i] { pw } else { tw };
            let r = Rect::new(x, ty, w, h - line);
            x += w;
            if r.x >= bar.x + bar.w {
                break;
            }
            let active = i == self.active;
            let hover = ui::kit::inside(r, self.ptr.0, self.ptr.1);
            if active {
                c.fill_rect(r, t.bg);
                c.fill_rect(Rect::new(r.x, ty, r.w, f.px(2.0)), t.accent);
            } else if hover {
                c.fill_rect(r, ui::kit::mix(t.ui_bg, t.bg, 0.5));
            }
            c.fill_rect(Rect::new(r.x + r.w - line, ty + f.px(6.0), line, h - f.px(12.0)), t.ui_border);
            let dirty = if active { self.dirty() } else { self.tabs[i].as_ref().is_some_and(|d| d.editor.as_ref().is_some_and(|e| e.buf.is_dirty())) };
            let name = format!("{}{}", if dirty { "● " } else { "" }, self.tab_name(i));
            let col = if active { t.ui_fg } else { ui::kit::dim(&t) };
            let b = f.baseline(ty, h);
            let font = if active { f.bold } else { f.reg };
            let mut tx = r.x + f.px(12.0);
            if pinned[i] {
                let ib = Rect::new(r.x + f.px(6.0), ty, f.px(18.0), h);
                ui::icons::draw(&mut self.text, c, ui::icons::Icon::Pin, ib, self.scale * 0.8, t.accent);
                tx = r.x + f.px(26.0);
                ui::kit::draw_str(&mut self.text, c, font, &name, tx as f32, b, (r.x + r.w - tx - f.px(8.0)) as f32, col);
                self.tab_hits.push((r, i));
                continue;
            }
            let close = Rect::new(r.x + r.w - f.px(26.0), ty + (h - f.px(18.0)) / 2, f.px(18.0), f.px(18.0));
            ui::kit::draw_str(&mut self.text, c, font, &name, tx as f32, b, (close.x - tx - f.px(4.0)) as f32, col);
            if active || hover {
                if ui::kit::inside(close, self.ptr.0, self.ptr.1) {
                    c.fill_round_rect(close, 4.0 * self.scale, t.ui_hover);
                }
                ui::kit::cross(c, (close.x + close.w / 2) as f32, (close.y + close.h / 2) as f32, f.px(8.0) as f32, f.px(1.2) as f32, ui::kit::dim(&t));
                self.tab_hits.push((r, i));
                self.tab_hits.push((close, i + 1000));
            } else {
                self.tab_hits.push((r, i));
            }
        }
        c.reset_clip();
    }

    fn status_h(&self) -> i32 {
        if self.cfg.view.status_bar { ui::kit::px(24.0, self.scale.max(1.0)) } else { 0 }
    }

    fn words(&mut self) -> usize {
        let d = self.view.doc();
        let key = (d.blocks.len(), d.blocks.last().map_or(0, |b| b.src.end));
        if (self.wc.0, self.wc.1) != key {
            let n = d.blocks.iter().map(|b| b.text.split_whitespace().count()).sum();
            self.wc = (key.0, key.1, n);
        }
        self.wc.2
    }

    /// Move the active document's state out (leaving an empty document).
    fn take_doc(&mut self) -> DocSlot {
        let mut v = View::new(self.opts.clone());
        v.set_viewport(self.content_rect());
        if let Some(w) = self.waker.clone() {
            v.set_waker(w);
        }
        DocSlot {
            view: std::mem::replace(&mut self.view, v),
            file: self.file.take(),
            src: std::mem::replace(&mut self.src, Arc::from("")),
            pending_src: self.pending_src.take(),
            partial: std::mem::take(&mut self.partial),
            full_rx: self.full_rx.take(),
            editor: self.editor.take(),
            source: std::mem::take(&mut self.source),
            rendered_ver: self.rendered_ver,
            mtime: self.mtime.take(),
        }
    }

    fn put_doc(&mut self, d: DocSlot) {
        self.view = d.view;
        self.file = d.file;
        self.src = d.src;
        self.pending_src = d.pending_src;
        self.partial = d.partial;
        self.full_rx = d.full_rx;
        self.editor = d.editor;
        self.source = d.source;
        self.rendered_ver = d.rendered_ver;
        self.mtime = d.mtime;
        self.view.set_opts(self.opts.clone());
        self.vmatch.clear();
        self.ematch.clear();
        self.cur_match = None;
        self.find.open = false;
        self.quit_armed = false;
    }

    fn after_switch(&mut self, p: &mut dyn Platform) {
        self.side.current = self.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok());
        let eo = self.editor_opts();
        if let Some(ed) = self.editor.as_mut() {
            ed.set_opts(eo);
        }
        self.relayout();
        p.ime_enable(self.source);
        self.update_title(p);
        self.on_wake(p);
        p.damage(None);
    }

    fn new_tab(&mut self, p: &mut dyn Platform, path: PathBuf) {
        let cur = self.take_doc();
        self.tabs[self.active] = Some(cur);
        self.tabs.push(None);
        self.active = self.tabs.len() - 1;
        self.open_path(p, path);
        self.after_switch(p);
    }

    fn switch_tab(&mut self, p: &mut dyn Platform, i: usize) {
        if i == self.active || i >= self.tabs.len() {
            return;
        }
        self.save_position();
        let cur = self.take_doc();
        self.tabs[self.active] = Some(cur);
        let next = self.tabs[i].take().expect("inactive tab has state");
        self.put_doc(next);
        self.active = i;
        self.after_switch(p);
    }

    fn close_tab(&mut self, p: &mut dyn Platform) {
        if self.tabs.len() > 1 && self.tab_pinned(self.active) {
            return self.notify(p, "pinned tab: unpin it first (right-click the tab)");
        }
        if self.tabs.len() <= 1 {
            return self.try_quit(p);
        }
        if self.dirty() && !self.quit_armed {
            self.quit_armed = true;
            p.set_title("unsaved changes — Ctrl+S to save, Ctrl+W again to discard — Quire");
            return;
        }
        self.save_position();
        self.tabs.remove(self.active);
        self.active = self.active.min(self.tabs.len() - 1);
        let next = self.tabs[self.active].take().expect("inactive tab has state");
        self.put_doc(next);
        self.after_switch(p);
    }

    fn tab_name(&self, i: usize) -> String {
        let f = if i == self.active { self.file.as_ref() } else { self.tabs[i].as_ref().and_then(|d| d.file.as_ref()) };
        f.and_then(|f| f.file_name()).map_or_else(|| "untitled".into(), |n| n.to_string_lossy().into_owned())
    }

    fn draw_status(&mut self, c: &mut gfx::Canvas) {
        let h = self.status_h();
        if h == 0 {
            return;
        }
        let r = self.content_rect();
        let bar = Rect::new(r.x, r.y + r.h, r.w, h);
        let t = &self.opts.theme;
        let (bg, border, fg) = (t.ui_bg, t.ui_border, ui::kit::dim(t));
        c.set_clip(bar);
        c.fill_rect(bar, bg);
        c.fill_rect(Rect::new(bar.x, bar.y, bar.w, ui::kit::px(1.0, self.scale).max(1)), border);
        let f = ui::kit::Fonts::get(&mut self.text, self.scale);
        let b = f.baseline(bar.y, bar.h);
        let pad = f.px(10.0) as f32;
        let x = bar.x as f32 + pad;
        let words = self.words();
        let mut left = format!("{} words", group(words));
        if self.source {
            if let Some(ed) = self.editor.as_ref() {
                let (l, col) = ed.line_col();
                left = format!("Ln {}, Col {}   {left}", l + 1, col + 1);
            }
        }
        if let Some((cur, n)) = self.find.count.filter(|_| self.find.open) {
            left = format!("{left}   match {}/{n}", cur.map_or(0, |c| c + 1));
        }
        ui::kit::draw_str(&mut self.text, c, f.reg, &left, x, b, (bar.w as f32 * 0.7 - (x - bar.x as f32)).max(0.0), fg);
        let vl;
        let mode = if self.source && self.cfg.editor.vim {
            vl = format!("Source  {}", self.vim.label());
            vl.as_str()
        } else if self.source {
            "Source"
        } else {
            "Rendered"
        };
        let right = if self.dirty() { format!("● {mode}") } else { mode.to_string() };
        let w = ui::kit::width(&mut self.text, f.reg, &right);
        ui::kit::draw_str(&mut self.text, c, f.reg, &right, (bar.x + bar.w) as f32 - pad - w, b, w + 1.0, fg);
        c.reset_clip();
    }

    fn relayout(&mut self) {
        let r = self.content_rect();
        self.view.set_viewport(r);
        if let Some(ed) = self.editor.as_mut() {
            ed.set_viewport(r);
        }
    }

    /// The file changed on disk: reload it when there are no unsaved edits.
    fn check_disk(&mut self, p: &mut dyn Platform) {
        if !self.cfg.files.auto_reload || self.partial {
            return;
        }
        let Some(path) = self.file.clone() else { return };
        let now = file_mtime(&path);
        if now.is_none() || now == self.mtime {
            return;
        }
        if self.dirty() {
            p.set_title("file changed on disk — you have unsaved edits — Quire");
            self.mtime = now;
            return;
        }
        let top = self.view.top_block();
        let src = self.view.doc().blocks.get(top).map(|b| b.src.start);
        let was_source = self.source;
        self.open_path(p, path);
        if let Some(s) = src {
            self.view.scroll_to_src(s);
        }
        if was_source {
            self.toggle_source(p, None);
        }
    }

    fn open_picker(&mut self, p: &mut dyn Platform) {
        use ui::ListKind;
        let mut l = ui::fuzzy::FuzzyList::new(ListKind::Files, "Open file…", Vec::new());
        l.loading = Some("Scanning…".into());
        self.list = Some(l);
        let root = self
            .file
            .as_ref()
            .and_then(|f| std::fs::canonicalize(f).ok())
            .and_then(|f| f.parent().map(Path::to_path_buf))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let (tx, rx) = mpsc::channel();
        let waker = p.waker();
        std::thread::spawn(move || {
            let items = ui::files::scan_tree(&root)
                .into_iter()
                .map(|e| {
                    let rel = e.path.strip_prefix(&root).unwrap_or(&e.path).to_string_lossy().into_owned();
                    let name = e.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let dir = rel.strip_suffix(&name).unwrap_or("").trim_end_matches('/').to_string();
                    api::ListItem {
                        label: name,
                        detail: dir,
                        hint: String::new(),
                        action: UiAction::Open { path: e.path, new_tab: false },
                    }
                })
                .collect();
            if tx.send(items).is_ok() {
                waker.wake();
            }
        });
        self.list_rx = Some(rx);
        p.damage(None);
    }

    fn open_headings(&mut self, p: &mut dyn Platform) {
        let d = self.view.doc();
        let items = d
            .outline
            .iter()
            .map(|h| api::ListItem {
                label: format!("{}{}", "  ".repeat(h.level.saturating_sub(1) as usize), h.title),
                detail: String::new(),
                hint: format!("H{}", h.level),
                action: UiAction::JumpSrc(d.blocks.get(h.block as usize).map_or(0, |b| b.src.start)),
            })
            .collect();
        self.list = Some(ui::fuzzy::FuzzyList::new(ui::ListKind::Headings, "Go to heading…", items));
        p.damage(None);
    }

    fn open_palette(&mut self, p: &mut dyn Platform) {
        let items = api::Command::ALL
            .iter()
            .filter_map(|&c| {
                let (hint, _) = command_key(c)?;
                Some(api::ListItem { label: c.name().into(), detail: String::new(), hint: hint.into(), action: UiAction::Run(c) })
            })
            .collect();
        self.list = Some(ui::fuzzy::FuzzyList::new(ui::ListKind::Palette, "Run a command…", items));
        p.damage(None);
    }

    fn ui_action(&mut self, p: &mut dyn Platform, a: UiAction) {
        match a {
            UiAction::Open { path, new_tab } => {
                let nt = new_tab || std::mem::take(&mut self.pick_new_tab);
                if nt {
                    self.new_tab(p, path);
                } else {
                    self.open_path(p, path);
                }
            }
            UiAction::JumpSrc(src) => {
                if self.source {
                    if let Some(ed) = self.editor.as_mut() {
                        ed.set_cursor(src as usize, false);
                        ed.reveal(src as usize, editor::Align::At(0.0));
                    }
                } else {
                    self.view.scroll_to_src(src);
                }
            }
            UiAction::Run(c) => {
                if let Some((_, (key, m))) = command_key(c) {
                    let typed = match key {
                        Key::Char(ch) if m & mods::CTRL == 0 => Some(ch.to_string()),
                        _ => None,
                    };
                    self.key(p, key, m, typed);
                }
            }
            _ => {}
        }
        p.damage(None);
    }

    fn draw_toast(&mut self, c: &mut gfx::Canvas) {
        let Some((msg, t0)) = self.toast.clone() else { return };
        let f = ui::kit::Fonts::get(&mut self.text, self.scale);
        let t = self.opts.theme.clone();
        let w = ui::kit::width(&mut self.text, f.reg, &msg) as i32 + f.px(32.0);
        let h = f.px(34.0);
        let cr = self.content_rect();
        // Slide up a little as it appears.
        let age = (util::now_ns().saturating_sub(t0)) as f32 / 1e6;
        let e = ui::anim::ease(age / 180.0);
        let y = cr.y + cr.h - h - f.px(16.0) + ((1.0 - e) * 10.0 * self.scale) as i32;
        let r = Rect::new(cr.x + (cr.w - w) / 2, y, w, h);
        ui::kit::overlay_box(c, &f, &t, r);
        ui::kit::draw_str(&mut self.text, c, f.reg, &msg, (r.x + f.px(16.0)) as f32, f.baseline(r.y, r.h), (w - f.px(32.0)) as f32, t.ui_fg);
    }

    /// Keep a ~60 Hz timer running while something animates.
    fn kick_anim(&mut self, p: &mut dyn Platform) {
        let now = util::now_ns();
        let menu = self.menu.as_ref().is_some_and(|(m, _)| m.t < 1.0);
        let toast = self.toast.as_ref().is_some_and(|(_, t0)| now.saturating_sub(*t0) < 200_000_000);
        let running = self.toolbar.animating(now) || menu || self.side.animating(now) || toast;
        if let Some((m, _)) = self.menu.as_mut() {
            m.t = (m.t + 0.25).min(1.0);
        }
        if running && !self.anim_on {
            self.anim_on = true;
            p.set_timer(TIMER_ANIM, 16);
        }
    }

    fn open_menu(&mut self, p: &mut dyn Platform, items: Vec<ui::menu::Item>, at: (i32, i32), what: MenuFor) {
        let native: Vec<(Option<u32>, &str, &str)> = items.iter().map(|i| (i.id, i.label.as_str(), i.hint.as_str())).collect();
        if let Some(pick) = p.popup_menu(&native, at) {
            if let Some(id) = pick {
                self.menu_action(p, what, id);
            }
            p.damage(None);
            return;
        }
        self.menu = Some((ui::menu::Menu::new(items, at), what));
        self.toolbar.leave();
        p.damage(None);
        self.kick_anim(p);
    }

    fn menu_action(&mut self, p: &mut dyn Platform, what: MenuFor, id: u32) {
        match what {
            MenuFor::Heading => {
                use api::Command as C;
                let cmd = [C::Paragraph, C::Heading1, C::Heading2, C::Heading3, C::Heading4, C::Heading5, C::Heading6][id.min(6) as usize];
                self.format(p, cmd);
            }
            MenuFor::Insert => {
                use ui::toolbar::Btn;
                let b = [Btn::Numbers, Btn::Quote, Btn::Strike, Btn::Code, Btn::CodeBlock, Btn::Table, Btn::Image, Btn::Rule];
                if let Some(&b) = b.get(id as usize) {
                    self.tool(p, b);
                }
            }
            MenuFor::Doc => {
                use api::Command as C;
                match id {
                    4 => self.format(p, C::Bold),
                    5 => self.format(p, C::Italic),
                    _ => {
                        let c = ['x', 'c', 'v', 'a', ' ', ' ', 'e'][id.min(6) as usize];
                        self.key(p, Key::Char(c), mods::CTRL, None);
                    }
                }
            }
            other => self.side_menu_action(p, other, id),
        }
    }

    /// Switch to the source editor at the rendered selection (or screen top) if needed.
    fn enter_source_for_edit(&mut self, p: &mut dyn Platform) {
        if self.source {
            return;
        }
        let sel = self.view.selection_src();
        let at = sel.as_ref().map(|r| r.start as usize);
        self.toggle_source(p, at);
        if let (Some(r), Some(ed)) = (sel, self.editor.as_mut()) {
            ed.select(r.start as usize..r.end as usize);
        }
    }

    fn format(&mut self, p: &mut dyn Platform, cmd: api::Command) {
        self.enter_source_for_edit(p);
        let cfg = edit::EditCfg {
            auto_pairs: self.cfg.editor.auto_pairs,
            list_continue: self.cfg.editor.list_continue,
            tab_width: self.cfg.editor.tab_width,
        };
        if let Some(ed) = self.editor.as_mut() {
            edit::run(ed, &cfg, cmd);
            let h = ed.sel.head;
            ed.reveal(h, editor::Align::Nearest);
        }
        self.after_edit(p);
    }

    /// Insert a block snippet on its own line; the caret goes to byte `caret` of it.
    fn insert_block(&mut self, p: &mut dyn Platform, snippet: &str, caret: usize) {
        self.enter_source_for_edit(p);
        let Some(ed) = self.editor.as_mut() else { return };
        let r = ed.sel.range();
        let l = ed.buf.line_of(r.start);
        let at_line_start = ed.buf.line_start(l) == r.start;
        let line_empty = ed.buf.line_start(l) == ed.buf.line_end(l);
        let pre = if line_empty { "" } else if at_line_start { "" } else { "\n\n" };
        let post = if line_empty { "" } else { "\n" };
        let text = format!("{pre}{snippet}{post}");
        ed.edit(r.clone(), &text);
        let c = r.start + pre.len() + caret;
        ed.set_cursor(c, false);
        ed.reveal(c, editor::Align::Nearest);
        self.after_edit(p);
    }

    fn inline_snippet(&mut self, p: &mut dyn Platform, before: &str, placeholder: &str, after: &str) {
        self.enter_source_for_edit(p);
        let Some(ed) = self.editor.as_mut() else { return };
        let r = ed.sel.range();
        let inner = if r.is_empty() { placeholder.to_string() } else { ed.buf.slice(r.clone()) };
        let text = format!("{before}{inner}{after}");
        ed.edit(r.clone(), &text);
        let a = r.start + before.len();
        ed.select(a..a + inner.len());
        self.after_edit(p);
    }

    fn tool(&mut self, p: &mut dyn Platform, b: ui::toolbar::Btn) {
        use api::Command as C;
        use ui::toolbar::Btn;
        match b {
            Btn::Sidebar => self.toggle_sidebar(p),
            Btn::Mode => self.toggle_source(p, None),
            Btn::Bold => self.format(p, C::Bold),
            Btn::Italic => self.format(p, C::Italic),
            Btn::Strike => self.format(p, C::Strike),
            Btn::Code => self.format(p, C::InlineCode),
            Btn::Link => self.format(p, C::Link),
            Btn::Bullets => self.format(p, C::BulletList),
            Btn::Numbers => self.format(p, C::NumberedList),
            Btn::Tasks => self.format(p, C::TaskList),
            Btn::Quote => self.format(p, C::Quote),
            Btn::Heading => {
                use ui::menu::Item;
                let r = self.toolbar.rect_of(Btn::Heading).unwrap_or_default();
                let items = vec![
                    Item::new(0, "Paragraph", "Ctrl+0"),
                    Item::sep(),
                    Item::new(1, "Heading 1", "Ctrl+1"),
                    Item::new(2, "Heading 2", "Ctrl+2"),
                    Item::new(3, "Heading 3", "Ctrl+3"),
                    Item::new(4, "Heading 4", "Ctrl+4"),
                    Item::new(5, "Heading 5", "Ctrl+5"),
                    Item::new(6, "Heading 6", "Ctrl+6"),
                ];
                self.open_menu(p, items, (r.x, r.y + r.h + 4), MenuFor::Heading);
            }
            Btn::Insert => {
                use ui::menu::Item;
                let r = self.toolbar.rect_of(Btn::Insert).unwrap_or_default();
                let items = vec![
                    Item::new(0, "Numbered list", "Ctrl+Shift+7"),
                    Item::new(1, "Quote", "Ctrl+Shift+."),
                    Item::new(2, "Strikethrough", "Ctrl+Shift+X"),
                    Item::new(3, "Inline code", ""),
                    Item::sep(),
                    Item::new(4, "Code block", ""),
                    Item::new(5, "Table", ""),
                    Item::new(6, "Image", ""),
                    Item::new(7, "Divider", ""),
                ];
                self.open_menu(p, items, (r.x, r.y + r.h + 4), MenuFor::Insert);
            }
            Btn::Image => self.inline_snippet(p, "![", "description", "](image.png)"),
            Btn::Table => self.insert_block(p, "| Column | Column |\n| --- | --- |\n| Cell | Cell |", 2),
            Btn::CodeBlock => self.insert_block(p, "```\n\n```", 4),
            Btn::Rule => self.insert_block(p, "---\n", 4),
            Btn::Find => self.open_find(p, false),
            Btn::Export => self.export_html(p),
            Btn::Settings => {
                self.settings.show();
                p.damage(None);
            }
        }
    }

    fn export_html(&mut self, p: &mut dyn Platform) {
        self.ensure_editor();
        let src = match self.editor.as_ref() {
            Some(ed) => ed.buf.text(),
            None => self.src.to_string(),
        };
        let msg = match export::export(self.file.as_deref(), &src, &self.opts.theme) {
            Ok(out) => format!("exported {} — Quire", out.display()),
            Err(e) => format!("export failed: {e} — Quire"),
        };
        p.set_title(&msg);
    }

    fn apply_theme(&mut self, p: &mut dyn Platform) {
        let mut o = view_opts(self.scale, self.theme_arg, &self.cfg);
        o.scale = self.opts.scale;
        self.opts = o;
        self.view.set_opts(self.opts.clone());
        let eo = self.editor_opts();
        if let Some(ed) = self.editor.as_mut() {
            ed.set_opts(eo);
        }
        p.damage(None);
    }

    /// Give the editor the dictionary when spellcheck is on (loading it if needed).
    fn sync_spell(&mut self) {
        let on = self.cfg.editor.spellcheck;
        if on && self.spell.is_none() && self.spell_rx.is_none() {
            if let Some(w) = self.waker.clone() {
                self.spell_rx = Some(spell::load_async(&self.cfg.editor.spell_lang, w));
            }
        }
        let s: Option<Arc<dyn api::WordCheck>> = if on { self.spell.clone().map(|s| s as Arc<dyn api::WordCheck>) } else { None };
        if let Some(ed) = self.editor.as_mut() {
            ed.set_spell(s);
        }
    }

    /// Apply self.cfg (after a settings change) and save it.
    fn apply_cfg(&mut self, p: &mut dyn Platform) {
        self.sync_spell();
        let fonts = (self.cfg.view.font.trim().to_string(), self.cfg.view.mono_font.trim().to_string());
        if fonts != self.fonts_in_use {
            self.fonts_in_use = fonts;
            let mut t = load_fonts(&self.cfg);
            if let Some(w) = self.waker.clone() {
                t.start_fallbacks(w);
            }
            self.text = t;
            self.view.invalidate_layout();
            if let Some(ed) = self.editor.as_mut() {
                ed.invalidate_layout();
            }
            for d in self.tabs.iter_mut().flatten() {
                d.view.invalidate_layout();
                if let Some(ed) = d.editor.as_mut() {
                    ed.invalidate_layout();
                }
            }
        }
        let mut o = view_opts(self.scale, self.theme_arg, &self.cfg);
        o.scale = self.opts.scale;
        self.opts = o;
        self.view.set_opts(self.opts.clone());
        let eo = self.editor_opts();
        if let Some(ed) = self.editor.as_mut() {
            ed.set_opts(eo);
        }
        self.relayout();
        if let Err(e) = config::save(&self.cfg) {
            p.set_title(&format!("cannot save settings: {e} — Quire"));
        }
        p.damage(None);
    }

    /// F9 / Ctrl+Shift+B: show the sidebar on `tab`, or hide it if it already shows `tab`.
    fn sidebar_tab(&mut self, p: &mut dyn Platform, tab: ui::sidebar::Tab) {
        if self.side.open && self.side.tab == tab {
            return self.toggle_sidebar(p);
        }
        self.side.set_tab(tab);
        if !self.side.open {
            return self.toggle_sidebar(p);
        }
        self.save_side();
        p.damage(None);
    }

    fn toggle_sidebar(&mut self, p: &mut dyn Platform) {
        let open = !self.side.open;
        self.side.set_open(open, util::now_ns());
        self.kick_anim(p);
        self.relayout();
        self.save_side();
        p.damage(None);
    }

    fn save_side(&self) {
        if let Some(f) = side_state_file() {
            let _ = std::fs::create_dir_all(f.parent().unwrap());
            let _ = std::fs::write(f, format!(
                "{} {} {}\n",
                self.side.open as u8,
                self.side.width,
                match self.side.tab {
                    ui::sidebar::Tab::Outline => 0,
                    ui::sidebar::Tab::Files => 1,
                }
            ));
        }
    }

    fn set_side_file(&mut self) {
        let abs = self.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok());
        self.side.current = abs;
    }

    /// Replace the document in this window with `path` (full parse).
    fn open_path(&mut self, p: &mut dyn Platform, path: PathBuf) {
        if self.dirty() && !self.quit_armed {
            self.quit_armed = true;
            p.set_title("unsaved changes — save (Ctrl+S) or click again to discard — Quire");
            return;
        }
        self.quit_armed = false;
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                p.set_title(&format!("cannot open {}: {e} — Quire", path.display()));
                return;
            }
        };
        self.save_position();
        let src: Arc<str> = Arc::from(to_string(bytes));
        let doc = md::parse(&src, false);
        self.full_rx = None;
        self.partial = false;
        self.pending_src = None;
        self.src = src;
        self.view.set_doc(doc, false);
        self.editor = None;
        if self.source {
            self.source = false;
            p.ime_enable(false);
        }
        self.rendered_ver = 0;
        self.vmatch.clear();
        self.ematch.clear();
        self.cur_match = None;
        self.find.open = false;
        self.mtime = file_mtime(&path);
        self.view.set_base_dir(path.parent().map(Path::to_path_buf));
        self.file = Some(path);
        self.side.current = self.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok());
        self.relayout();
        self.restore_position();
        self.update_title(p);
        p.damage(None);
    }

    /// Source offset at the top of the screen.
    fn top_src(&self) -> u32 {
        if self.source {
            if let Some(ed) = self.editor.as_ref() {
                return ed.top_src() as u32;
            }
        }
        self.view.doc().blocks.get(self.view.top_block()).map_or(0, |b| b.src.start)
    }

    /// Remember the file and its scroll offset. The first line is the last file open,
    /// reopened on a launch without arguments.
    fn save_position(&self) {
        let (Some(f), Some(path)) = (pos_file(), self.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok())) else {
            return;
        };
        let key = path.to_string_lossy().into_owned();
        let old = std::fs::read_to_string(&f).unwrap_or_default();
        let mut out = format!("{}\t{}\n", self.top_src(), key);
        for line in old.lines().filter(|l| l.split_once('\t').is_some_and(|(_, p)| p != key)).take(199) {
            out.push_str(line);
            out.push('\n');
        }
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        let _ = std::fs::write(f, out);
    }

    fn restore_position(&mut self) {
        if !self.cfg.view.restore_position || self.partial {
            return;
        }
        let (Some(f), Some(path)) = (pos_file(), self.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok())) else {
            return;
        };
        let key = path.to_string_lossy();
        let s = std::fs::read_to_string(f).unwrap_or_default();
        let off = s.lines().find_map(|l| l.split_once('\t').filter(|(_, p)| *p == key).and_then(|(o, _)| o.parse::<u32>().ok()));
        let end = self.view.doc().blocks.last().map_or(0, |b| b.src.end);
        if let Some(o) = off.filter(|&o| o > 0 && o < end) {
            self.view.scroll_to_src(o);
        }
    }

    /// Index into the outline of the section at the top of the screen.
    fn current_heading(&self) -> Option<usize> {
        let ol = &self.view.doc().outline;
        let top = if self.source {
            let src = self.editor.as_ref()?.top_src() as u32;
            let blocks = &self.view.doc().blocks;
            blocks.partition_point(|b| b.src.start <= src).saturating_sub(1) as u32
        } else {
            self.view.top_block() as u32
        };
        ol.partition_point(|h| h.block <= top).checked_sub(1)
    }

    fn jump_heading(&mut self, p: &mut dyn Platform, i: usize) {
        let Some(h) = self.view.doc().outline.get(i) else { return };
        let Some(b) = self.view.doc().blocks.get(h.block as usize) else { return };
        let src = b.src.start;
        if self.source {
            if let Some(ed) = self.editor.as_mut() {
                ed.set_cursor(src as usize, false);
                ed.reveal(src as usize, editor::Align::At(0.0));
            }
        } else {
            self.view.scroll_to_src(src);
        }
        p.damage(None);
    }

    fn editor_opts(&self) -> EditorOpts {
        EditorOpts {
            scale: self.scale.max(1.0),
            font_px: self.cfg.editor.font_px * self.opts.font_px / self.cfg.view.font_px.max(1.0),
            line_spacing: 1.45,
            tab_width: self.cfg.editor.tab_width,
            wrap: self.cfg.editor.wrap,
            line_numbers: self.cfg.editor.line_numbers,
            max_width: self.opts.max_width + 80.0,
            theme: self.opts.theme.clone(),
        }
    }

    /// Create the editor on first use (needs the full source).
    fn ensure_editor(&mut self) {
        if self.editor.is_some() {
            return;
        }
        if let Some(rx) = self.full_rx.take() {
            if let Ok((src, doc)) = rx.recv() {
                self.src = src;
                self.partial = false;
                self.view.set_doc(doc, true);
            }
        }
        if let Some(s) = self.pending_src.take() {
            self.src = Arc::from(s);
        }
        let mut ed = Editor::new(&self.src, self.editor_opts());
        ed.set_viewport(self.content_rect());
        self.rendered_ver = ed.buf.version();
        self.editor = Some(ed);
        self.sync_spell();
    }

    /// Switch modes. `at` = source offset to show (double-click), else keep position.
    fn toggle_source(&mut self, p: &mut dyn Platform, at: Option<usize>) {
        if self.source {
            self.source = false;
            p.ime_enable(false);
            if let Some(ed) = self.editor.as_mut() {
                let top = ed.top_src();
                if ed.buf.version() != self.rendered_ver {
                    let src = ed.buf.text();
                    self.view.set_doc(md::parse(&src, false), false);
                    self.rendered_ver = ed.buf.version();
                }
                self.view.scroll_to_src(top as u32);
            }
        } else {
            let top = self.view.top_src() as usize;
            self.ensure_editor();
            let ed = self.editor.as_mut().unwrap();
            match at {
                Some(off) => {
                    ed.set_cursor(off, false);
                    ed.reveal(off, editor::Align::Center);
                }
                None => {
                    ed.set_cursor(top, false);
                    ed.reveal(top, editor::Align::At(0.0));
                }
            }
            self.source = true;
            self.vim.mode = edit::vim::VimMode::Normal;
            let vim = self.cfg.editor.vim;
            if let Some(ed) = self.editor.as_mut() {
                ed.set_block_caret(vim);
            }
            p.ime_enable(true);
        }
        self.update_title(p);
        p.damage(None);
    }

    fn after_edit(&mut self, p: &mut dyn Platform) {
        if let Some(ed) = &self.editor {
            let r = ed.caret_rect();
            let s = self.scale.max(1.0);
            p.ime_cursor_rect(Rect::new((r.x as f32 / s) as i32, (r.y as f32 / s) as i32, 2, (r.h as f32 / s) as i32));
        }
        self.update_title(p);
        if self.cfg.files.autosave && self.dirty() {
            p.set_timer(TIMER_AUTOSAVE, self.cfg.files.autosave_secs as u64 * 1000);
        }
        p.damage(None);
    }

    fn dirty(&self) -> bool {
        self.editor.as_ref().is_some_and(|e| e.buf.is_dirty())
    }

    fn update_title(&mut self, p: &mut dyn Platform) {
        let name = self
            .file
            .as_ref()
            .and_then(|f| f.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "untitled".into());
        let dot = if self.dirty() { "• " } else { "" };
        let mode = if self.source { " [source]" } else { "" };
        let warn = if self.quit_armed { " — unsaved! Ctrl+Q again to discard" } else { "" };
        p.set_title(&format!("{dot}{name}{mode} — Quire{warn}"));
    }

    fn ensure_portal(&mut self, p: &mut dyn Platform) -> &platform::portal::Portal {
        self.portal.get_or_insert_with(|| platform::portal::Portal::start(p.waker()))
    }

    /// Ctrl+Shift+S: system save dialog (also used for untitled files when enabled).
    fn save_as(&mut self, p: &mut dyn Platform) {
        let home = util::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let sug = self.file.clone().unwrap_or_else(|| home.join("untitled.md"));
        self.ensure_portal(p).save_file(&sug);
    }

    fn save(&mut self, p: &mut dyn Platform) {
        if self.file.is_none() && self.cfg.files.portal_dialogs {
            return self.save_as(p);
        }
        if self.file.is_none() {
            // Untitled: ~/untitled.md, untitled-2.md, ...
            self.ensure_editor();
            let home = util::home_dir().unwrap_or_else(|| PathBuf::from("."));
            let path = (1..1000)
                .map(|n| home.join(if n == 1 { "untitled.md".to_string() } else { format!("untitled-{n}.md") }))
                .find(|p| !p.exists());
            self.file = path;
            if let Some(ed) = self.editor.as_mut() {
                ed.buf.note_selection(0..0);
            }
        }
        let (Some(ed), Some(path)) = (self.editor.as_mut(), self.file.clone()) else { return };
        match editor::file::save_atomic(&path, &ed.buf) {
            Ok(()) => {
                ed.buf.mark_saved();
                self.mtime = file_mtime(&path);
            }
            Err(e) => eprintln!("quire: save {}: {e}", path.display()),
        }
        self.update_title(p);
    }

    fn try_quit(&mut self, p: &mut dyn Platform) {
        let others = self.tabs.iter().flatten().any(|d| d.editor.as_ref().is_some_and(|e| e.buf.is_dirty()));
        if (self.dirty() || others) && !self.quit_armed {
            self.quit_armed = true;
            self.update_title(p);
        } else {
            self.save_position();
            self.store_space_tabs();
            p.quit();
        }
    }

    /// Flip a task checkbox in the source and re-render.
    fn toggle_task(&mut self, p: &mut dyn Platform, off: usize) {
        self.ensure_editor();
        let ed = self.editor.as_mut().unwrap();
        let new = match ed.buf.char_at(off) {
            Some(' ') => "x",
            Some('x') | Some('X') => " ",
            _ => return,
        };
        ed.edit(off..off + 1, new);
        let src = ed.buf.text();
        self.view.set_doc(md::parse(&src, false), true);
        self.rendered_ver = ed.buf.version();
        self.update_title(p);
        p.damage(None);
    }

    fn page(&mut self, dir: i32) -> bool {
        self.view.page(dir);
        true
    }

    fn home_end(&mut self, end: bool) -> bool {
        self.view.home_end(end);
        true
    }

    fn set_cursor(&mut self, p: &mut dyn Platform, c: CursorShape) {
        if c != self.cursor {
            self.cursor = c;
            p.set_cursor(c);
        }
    }

    fn button(&mut self, p: &mut dyn Platform, btn: u8, x: f64, y: f64, pressed: bool, clicks: u8, m: u8) {
        if self.prompt.is_some() {
            if pressed {
                let (w, h) = (self.size.0 as i32, self.size.1 as i32);
                if !self.prompt.as_ref().unwrap().inside(&mut self.text, self.scale, w, h, x, y) {
                    self.prompt = None;
                    p.damage(None);
                }
            }
            return;
        }
        if btn != 1 {
            if !pressed {
                return;
            }
            if self.menu.is_some() {
                self.menu = None;
                p.damage(None);
            }
            // Tab strip: right-click menu, middle-click close.
            if let Some(&(_, i)) = self.tab_hits.iter().find(|(r, k)| *k < 1000 && ui::kit::inside(*r, x, y)) {
                if btn == 3 {
                    return self.tab_menu(p, i, (x as i32, y as i32));
                }
                if btn == 2 {
                    self.switch_tab(p, i);
                    return self.close_tab(p);
                }
            }
            if self.side.open && x <= self.side.buf_w(self.scale) as f64 {
                let n = self.view.doc().outline.len();
                let h = self.size.1 as i32;
                let act = self.side.press(&mut self.text, x, y, self.scale, h, n, btn);
                return self.side_act(p, act);
            }
            if btn == 2 && self.source {
                p.request_paste(true);
            }
            if btn == 3 {
                use ui::menu::Item;
                let items = vec![
                    Item::new(0, "Cut", "Ctrl+X"),
                    Item::new(1, "Copy", "Ctrl+C"),
                    Item::new(2, "Paste", "Ctrl+V"),
                    Item::sep(),
                    Item::new(3, "Select All", "Ctrl+A"),
                    Item::sep(),
                    Item::new(4, "Bold", "Ctrl+B"),
                    Item::new(5, "Italic", "Ctrl+I"),
                    Item::sep(),
                    Item::new(6, if self.source { "Show Preview" } else { "Edit Source" }, "Ctrl+E"),
                ];
                self.open_menu(p, items, (x as i32, y as i32), MenuFor::Doc);
            }
            return;
        }
        if let Some((menu, _)) = self.menu.as_ref() {
            if pressed {
                let win = Rect::new(0, 0, self.size.0 as i32, self.size.1 as i32);
                let id = menu.pick(&mut self.text, self.scale, win, x, y);
                let inside = menu.contains(x, y);
                let (_, what) = self.menu.take().unwrap();
                if let Some(id) = id {
                    self.menu_action(p, what, id);
                } else if inside {
                    // Separator or padding: keep it closed anyway.
                }
                p.damage(None);
            }
            return;
        }
        if let Some(b) = self.toolbar.at(x, y) {
            if pressed {
                self.toolbar.down = Some(b);
                p.damage(None);
            } else if self.toolbar.down.take() == Some(b) {
                self.tool(p, b);
            }
            return;
        }
        if !pressed && self.toolbar.down.take().is_some() {
            p.damage(None);
        }
        if let Some(l) = self.list.as_mut() {
            if pressed {
                if let Some(i) = l.row_at(self.scale, x, y) {
                    let a = l.pick(i, m);
                    self.list = None;
                    if let Some(a) = a {
                        self.ui_action(p, a);
                    }
                } else if !ui::kit::inside(l.rect, x, y) {
                    self.list = None;
                }
                p.damage(None);
            }
            return;
        }
        if self.settings.open {
            if pressed {
                let (w, h) = (self.size.0 as i32, self.size.1 as i32);
                match self.settings.press(&mut self.cfg, &mut self.text, self.scale, w, h, x, y) {
                    ui::settings::Out::Changed => self.apply_cfg(p),
                    ui::settings::Out::None => {}
                    _ => p.damage(None),
                }
            }
            return;
        }
        if !pressed && self.side.release() {
            self.save_side();
            return;
        }
        if self.find.open && pressed {
            let r = self.find_rect();
            if ui::kit::inside(r, x, y) {
                use ui::find::Part;
                let part = self.find.part_at(r, self.scale, x, y);
                self.find.focused = true;
                let a = match part {
                    Some(Part::Close) => {
                        self.find.open = false;
                        self.find.focused = false;
                        UiAction::FindClosed
                    }
                    Some(Part::Next) => UiAction::Find(self.find.req(1)),
                    Some(Part::Prev) => UiAction::Find(self.find.req(-1)),
                    Some(Part::Case) => {
                        self.find.case = !self.find.case;
                        UiAction::Find(self.find.req(0))
                    }
                    Some(Part::Word) => {
                        self.find.word = !self.find.word;
                        UiAction::Find(self.find.req(0))
                    }
                    Some(Part::ReplaceOne) => UiAction::Replace { all: false },
                    Some(Part::ReplaceAll) => UiAction::Replace { all: true },
                    Some(Part::Query) | Some(Part::Repl) => {
                        self.find.in_repl = part == Some(Part::Repl);
                        let f = ui::kit::Fonts::get(&mut self.text, self.scale);
                        let fld = if self.find.in_repl { &mut self.find.repl } else { &mut self.find.query };
                        fld.click(&mut self.text, &f, x, m & mods::SHIFT != 0, clicks);
                        UiAction::Consumed
                    }
                    None => UiAction::Consumed,
                };
                return self.find_action(p, a);
            }
            self.find.focused = false;
        }
        if pressed {
            // Close buttons are listed after their tab: take the last hit.
            if let Some(&(_, i)) = self.tab_hits.iter().rev().find(|(r, _)| ui::kit::inside(*r, x, y)) {
                if i >= 1000 {
                    self.switch_tab(p, i - 1000);
                    return self.close_tab(p);
                }
                return self.switch_tab(p, i);
            }
        }
        if pressed && self.side.open && x <= self.side.buf_w(self.scale) as f64 + 6.0 * self.scale as f64 {
            let n = self.view.doc().outline.len();
            let h = self.size.1 as i32;
            let act = self.side.press(&mut self.text, x, y, self.scale, h, n, 1);
            return self.side_act(p, act);
        }
        if self.source {
            if let Some(ed) = self.editor.as_mut() {
                let redraw = if pressed {
                    ed.press(&mut self.text, x, y, clicks, m & mods::SHIFT != 0)
                } else {
                    let r = ed.release(x, y);
                    if let Some(t) = ed.selection_text() {
                        p.set_primary(t);
                    }
                    r
                };
                if redraw {
                    p.damage(None);
                }
            }
            return;
        }
        if pressed && clicks == 2 {
            let off = self.view.src_at(x, y) as usize;
            return self.toggle_source(p, Some(off));
        }
        if pressed {
            self.press = Some((x, y));
            if self.view.press(&mut self.text, x, y, clicks, m & mods::SHIFT != 0) {
                p.damage(None);
            }
            return;
        }
        if self.view.release(x, y) {
            p.damage(None);
        }
        let Some((px, py)) = self.press.take() else { return };
        let slop = 4.0 * self.scale.max(1.0) as f64;
        let click = (x - px).abs() <= slop && (y - py).abs() <= slop;
        if click && !self.view.has_selection() {
            if let Some(link) = self.view.link_at(x, y) {
                if let Some(target) = util::resolve_link(link, self.file.as_deref()) {
                    util::open_url(&target);
                }
            } else if let Some(off) = self.view.task_at(x, y) {
                self.toggle_task(p, off as usize);
            }
        } else {
            self.publish_selection(p);
        }
    }
}

impl App for Mded {
    fn event(&mut self, p: &mut dyn Platform, e: Event) {
        match e {
            Event::Configure { w, h, scale } => {
                if !self.drawn {
                    util::trace("configure");
                }
                if scale != self.scale {
                    self.scale = scale;
                    self.opts.scale = scale;
                    self.view.set_opts(self.opts.clone());
                }
                let bw = (w as f32 * scale).round() as u32;
                let bh = (h as f32 * scale).round() as u32;
                self.size = (bw.max(1), bh.max(1));
                let eo = self.editor_opts();
                if let Some(ed) = self.editor.as_mut() {
                    ed.set_opts(eo);
                }
                self.relayout();
                p.damage(None);
            }
            Event::FirstFrame(0) => {
                util::trace("commit");
                if self.bench {
                    let now = util::now_ns();
                    eprintln!("commit {:.3} {}", util::ms(self.t0, now), now);
                }
                self.after_first_commit(p);
            }
            Event::FirstFrame(_) => {
                util::trace("present");
                if self.bench {
                    let now = util::now_ns();
                    eprintln!("present {:.3} {}", util::ms(self.t0, now), now);
                    std::process::exit(0);
                }
            }
            Event::Wake => self.on_wake(p),
            Event::Key { key, mods: m, text } => self.key(p, key, m, text),
            Event::Paste { text, .. } | Event::Commit(text) if self.source => {
                if let Some(ed) = self.editor.as_mut() {
                    ed.set_preedit(None);
                    ed.insert(&text);
                }
                self.after_edit(p);
            }
            Event::Preedit(pre) if self.source => {
                if let Some(ed) = self.editor.as_mut() {
                    ed.set_preedit(pre);
                }
                p.damage(None);
            }
            Event::Scroll { dy, .. } if self.list.is_some() => {
                if let Some(l) = self.list.as_mut() {
                    l.scroll(dy * self.scale as f64, self.scale);
                }
                p.damage(None);
            }
            Event::Scroll { dy, .. } if self.settings.open => {
                if self.settings.scroll(dy * self.scale as f64, &mut self.text, self.scale, self.size.1 as i32) {
                    p.damage(None);
                }
            }
            Event::Scroll { dy, .. } if self.side.open && self.ptr.0 < self.side.buf_w(self.scale) as f64 => {
                let n = self.view.doc().outline.len();
                if self.side.scroll(self.ptr.0, dy * self.scale as f64, self.scale, n, self.size.1 as i32) {
                    p.damage(None);
                }
            }
            Event::Scroll { dy, .. } if self.source => {
                if self.editor.as_mut().is_some_and(|e| e.scroll(dy * self.scale as f64)) {
                    p.damage(None);
                }
            }
            Event::Scroll { dy, .. } => {
                if self.view.scroll(dy * self.scale as f64) {
                    p.damage(None);
                }
            }
            Event::Button { x, y, button, pressed, clicks, mods: m } => {
                let s = self.scale as f64;
                self.button(p, button, x * s, y * s, pressed, clicks, m);
            }
            Event::Motion { x, y, left_down } => {
                let s = self.scale as f64;
                let (x, y) = (x * s, y * s);
                self.ptr = (x, y);
                if self.list.is_some() {
                    p.damage(None);
                    self.set_cursor(p, CursorShape::Default);
                    return;
                }
                if self.settings.open {
                    let (w, h) = (self.size.0 as i32, self.size.1 as i32);
                    if self.settings.motion(&mut self.text, self.scale, w, h, x, y) {
                        p.damage(None);
                    }
                    self.set_cursor(p, CursorShape::Default);
                    return;
                }
                let n = self.view.doc().outline.len();
                if let Some((m, _)) = self.menu.as_mut() {
                    let win = Rect::new(0, 0, self.size.0 as i32, self.size.1 as i32);
                    if m.motion(&mut self.text, self.scale, win, x, y) {
                        p.damage(None);
                    }
                    self.set_cursor(p, CursorShape::Default);
                    return;
                }
                if self.toolbar.motion(x, y, util::now_ns()) {
                    p.damage(None);
                    self.kick_anim(p);
                }
                if (y as i32) < self.tabbar_h() + self.toolbar_h() && x >= self.side.buf_w(self.scale) as f64 {
                    p.damage(None);
                    self.set_cursor(p, CursorShape::Default);
                    return;
                }
                if self.side.resizing() {
                    if self.side.motion(&mut self.text, x, y, self.scale, n) {
                        self.relayout();
                        p.damage(None);
                    }
                    return;
                }
                if self.side.open && x <= self.side.buf_w(self.scale) as f64 + 6.0 * s {
                    if self.side.motion(&mut self.text, x, y, self.scale, n) {
                        p.damage(None);
                    }
                    let c = if self.side.over_grip(x, self.scale) { CursorShape::EwResize } else { CursorShape::Pointer };
                    self.set_cursor(p, c);
                    return;
                }
                if self.side.leave() {
                    p.damage(None);
                }
                if self.source {
                    if self.editor.as_mut().is_some_and(|e| e.motion(&mut self.text, x, y, left_down)) {
                        p.damage(None);
                    }
                    self.set_cursor(p, CursorShape::Text);
                    return;
                }
                if self.view.motion(&mut self.text, x, y, left_down) {
                    p.damage(None);
                }
                let c = if left_down || self.view.link_at(x, y).is_none() {
                    CursorShape::Text
                } else {
                    CursorShape::Pointer
                };
                self.set_cursor(p, c);
            }
            Event::Leave => self.cursor = CursorShape::Default,
            Event::Timer(TIMER_TOAST) => {
                self.toast = None;
                p.damage(None);
            }
            Event::Timer(TIMER_ANIM) => {
                self.anim_on = false;
                p.damage(None);
                self.kick_anim(p);
            }
            Event::Timer(TIMER_AUTOSAVE) => {
                if self.dirty() {
                    self.save(p);
                }
            }
            Event::Focus(true) => self.check_disk(p),
            Event::CloseRequested => self.try_quit(p),
            _ => {}
        }
    }

    fn draw(&mut self, _p: &mut dyn Platform, canvas: &mut gfx::Canvas, damage: Rect) {
        match (self.source, self.editor.as_mut()) {
            (true, Some(ed)) => ed.draw(&mut self.text, canvas, damage),
            _ => self.view.draw(&mut self.text, canvas, damage),
        }
        self.draw_status(canvas);
        self.draw_tabbar(canvas);
        if self.cfg.view.toolbar {
            let r = self.toolbar_rect();
            self.toolbar.draw(&mut self.text, canvas, &self.opts.theme, self.scale, r, self.source, util::now_ns());
        }
        if self.find.open {
            let r = self.find_rect();
            let f = ui::kit::Fonts::get(&mut self.text, self.scale);
            canvas.set_clip(r);
            self.find.draw(&mut self.text, canvas, &f, &self.opts.theme, r, None);
            canvas.reset_clip();
        }
        if self.side.open || self.side.animating(util::now_ns()) {
            let cur = self.current_heading();
            let h = self.size.1 as i32;
            self.side.draw(&mut self.text, canvas, &self.opts.theme, h, self.scale, &self.view.doc().outline, cur, util::now_ns());
        }
        if let Some(l) = self.list.as_mut() {
            let f = ui::kit::Fonts::get(&mut self.text, self.scale);
            let win = Rect::new(0, 0, self.size.0 as i32, self.size.1 as i32);
            l.draw(&mut self.text, canvas, &f, &self.opts.theme, win, Some(self.ptr));
        }
        if self.cfg.view.toolbar && self.menu.is_none() && self.list.is_none() && !self.settings.open {
            let win = Rect::new(0, 0, self.size.0 as i32, self.size.1 as i32);
            self.toolbar.draw_tip(&mut self.text, canvas, &self.opts.theme, self.scale, win, self.source, util::now_ns());
        }
        if let Some((m, _)) = self.menu.as_mut() {
            let win = Rect::new(0, 0, self.size.0 as i32, self.size.1 as i32);
            m.draw(&mut self.text, canvas, &self.opts.theme, self.scale, win);
        }
        self.draw_toast(canvas);
        if let Some(pr) = self.prompt.as_mut() {
            let (w, h) = (self.size.0 as i32, self.size.1 as i32);
            pr.draw(&mut self.text, canvas, &self.opts.theme, self.scale, w, h);
        }
        if self.settings.open {
            let (w, h) = (self.size.0 as i32, self.size.1 as i32);
            self.settings.draw(&mut self.text, canvas, &self.opts.theme, &self.cfg, self.scale, w, h);
        }
        if !self.drawn {
            self.drawn = true;
            util::trace("first draw");
        }
    }
}

fn side_state_file() -> Option<PathBuf> {
    let base = util::state_base()?;
    Some(util::app_dir(&base).join("sidebar"))
}

/// Saved sidebar state: (open, width). Hidden on first launch.
fn load_side() -> ui::sidebar::Sidebar {
    let s = side_state_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    let mut it = s.split_whitespace();
    // Open on first launch (no saved state).
    let open = it.next().is_none_or(|v| v == "1");
    let w = it.next().and_then(|v| v.parse().ok()).unwrap_or(240.0);
    let tab = match it.next() {
        Some("0") => ui::sidebar::Tab::Outline,
        _ => ui::sidebar::Tab::Files,
    };
    let mut sb = ui::sidebar::Sidebar::new(open, w, tab);
    sb.set_tab(tab);
    sb
}

fn kit_px(v: f32, scale: f32) -> i32 {
    ui::kit::px(v, scale)
}

/// Source-mode formatting shortcuts.
fn format_cmd(key: Key, m: u8) -> Option<api::Command> {
    use api::Command as C;
    if m & mods::CTRL == 0 || m & (mods::ALT | mods::SUPER) != 0 {
        return None;
    }
    let shift = m & mods::SHIFT != 0;
    let Key::Char(c) = key else { return None };
    Some(match (shift, c.to_ascii_lowercase()) {
        (false, 'b') => C::Bold,
        (false, 'i') => C::Italic,
        (false, '`') => C::InlineCode,
        (false, 'k') => C::Link,
        (true, 'x') => C::Strike,
        (false, '1') => C::Heading1,
        (false, '2') => C::Heading2,
        (false, '3') => C::Heading3,
        (false, '4') => C::Heading4,
        (false, '5') => C::Heading5,
        (false, '6') => C::Heading6,
        (false, '0') => C::Paragraph,
        (true, '7' | '&') => C::NumberedList,
        (true, '8' | '*') => C::BulletList,
        (true, '9' | '(') => C::TaskList,
        (true, '.' | '>') => C::Quote,
        _ => return None,
    })
}

/// Matches of `req` in the rendered text: (block, byte range in Block::text).
fn find_text(doc: &Doc, req: &FindReq) -> Vec<(u32, std::ops::Range<u32>)> {
    let mut out = Vec::new();
    for (i, b) in doc.blocks.iter().enumerate() {
        for r in ui::find::search(&b.text, req) {
            out.push((i as u32, r.start as u32..r.end as u32));
        }
    }
    out
}

/// 12345 -> "12,345".
fn group(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

const TIMER_AUTOSAVE: u32 = 1;
const TIMER_ANIM: u32 = 2;
const TIMER_TOAST: u32 = 3;

fn file_mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Shortcut of a palette command: (label, key chord to synthesize). None = not offered.
fn command_key(c: api::Command) -> Option<(&'static str, (Key, u8))> {
    use api::Command as C;
    const CT: u8 = mods::CTRL;
    const CS: u8 = mods::CTRL | mods::SHIFT;
    Some(match c {
        C::ToggleMode => ("Ctrl+E", (Key::Char('e'), CT)),
        C::Save => ("Ctrl+S", (Key::Char('s'), CT)),
        C::Open => ("Ctrl+O", (Key::Char('o'), CT)),
        C::Quit => ("Ctrl+Q", (Key::Char('q'), CT)),
        C::Find => ("Ctrl+F", (Key::Char('f'), CT)),
        C::Replace => ("Ctrl+H", (Key::Char('h'), CT)),
        C::GoToHeading => ("Ctrl+G", (Key::Char('g'), CT)),
        C::ToggleOutline => ("F9", (Key::F(9), 0)),
        C::ToggleFiles => ("Ctrl+Shift+B", (Key::Char('b'), CS)),
        C::ZoomIn => ("Ctrl+=", (Key::Char('='), CT)),
        C::ZoomOut => ("Ctrl+-", (Key::Char('-'), CT)),
        C::ZoomReset => ("Ctrl+Shift+0", (Key::Char('0'), CS)),
        C::Fullscreen => ("F11", (Key::F(11), 0)),
        C::Settings => ("Ctrl+,", (Key::Char(','), CT)),
        C::ExportHtml => ("Ctrl+Shift+E", (Key::Char('e'), CS)),
        C::Undo => ("Ctrl+Z", (Key::Char('z'), CT)),
        C::Redo => ("Ctrl+Shift+Z", (Key::Char('z'), CS)),
        C::SelectAll => ("Ctrl+A", (Key::Char('a'), CT)),
        _ => return None,
    })
}

/// The last file open (first line of the positions file), if it still exists.
fn last_file() -> Option<PathBuf> {
    use std::io::{BufRead, BufReader};
    let f = std::fs::File::open(pos_file()?).ok()?;
    let mut line = String::new();
    BufReader::new(f).read_line(&mut line).ok()?;
    let p = PathBuf::from(line.trim_end().split_once('\t')?.1);
    p.is_file().then_some(p)
}

fn pos_file() -> Option<PathBuf> {
    side_state_file().map(|f| f.with_file_name("positions"))
}

/// Windows GUI programs have no console: when started from one (for --bench, --png,
/// errors), print to it anyway.
#[cfg(windows)]
fn attach_console() {
    unsafe extern "system" {
        fn AttachConsole(pid: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    // SAFETY: plain Win32 call; failing (no parent console) is fine.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}
