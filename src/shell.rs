//! Workspace features on top of the editor window: spaces (named folders with their own
//! pinned files and open tabs), pinned files and tabs, file management (new, rename,
//! duplicate, move, trash), #tag scanning and the small text prompt they use.

use crate::api::{Rect, Theme};
use crate::gfx::Canvas;
use crate::platform::Platform;
use crate::text::Text;
use crate::ui::field::TextField;
use crate::ui::kit::{self, Fonts};
use crate::ui::menu::Item;
use crate::{MenuFor, Mded};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

// ---------------------------------------------------------------- spaces state

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Space {
    pub name: String,
    /// Folder shown in the Files tab ("" = the open file's folder).
    pub root: String,
    /// Folders shown in the library (added by the user).
    pub folders: Vec<String>,
    pub pinned: Vec<String>,
    pub tabs: Vec<String>,
    pub pinned_tabs: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Spaces {
    pub active: usize,
    pub space: Vec<Space>,
}

fn spaces_file() -> Option<PathBuf> {
    crate::side_state_file().map(|f| f.with_file_name("spaces.toml"))
}

impl Spaces {
    pub fn load() -> Spaces {
        let mut s: Spaces = spaces_file()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default();
        if s.space.is_empty() {
            s.space.push(Space { name: "Default".into(), ..Default::default() });
        }
        s.active = s.active.min(s.space.len() - 1);
        for sp in &mut s.space {
            if sp.folders.is_empty() && !sp.root.is_empty() {
                sp.folders.push(std::mem::take(&mut sp.root));
            }
        }
        s
    }

    pub fn save(&self) {
        let Some(f) = spaces_file() else { return };
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        if let Ok(t) = toml::to_string_pretty(self) {
            let tmp = f.with_extension("toml.tmp");
            if std::fs::write(&tmp, t).is_ok() {
                let _ = std::fs::rename(tmp, f);
            }
        }
    }

    pub fn cur(&self) -> &Space {
        &self.space[self.active]
    }

    pub fn cur_mut(&mut self) -> &mut Space {
        &mut self.space[self.active]
    }
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// ---------------------------------------------------------------- prompt

#[derive(Clone, Debug)]
pub enum PromptFor {
    NewFile(PathBuf),
    NewFolder(PathBuf),
    Rename(PathBuf),
    Move(PathBuf),
    NewSpace,
    RenameSpace,
    AddFolder,
}

pub struct Prompt {
    pub title: String,
    pub hint: String,
    pub field: TextField,
    pub what: PromptFor,
}

impl Prompt {
    fn rect(&self, f: &Fonts, w: i32, h: i32) -> Rect {
        let pw = f.px(420.0).min(w - f.px(24.0));
        let ph = f.px(132.0);
        Rect::new((w - pw) / 2, (h as f32 * 0.22) as i32, pw, ph.min(h))
    }

    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, t: &Theme, scale: f32, w: i32, h: i32) {
        let f = Fonts::get(text, scale);
        c.fill_rect(Rect::new(0, 0, w, h), kit::alpha(t.overlay_dim, t.overlay_dim.a / 2));
        let r = self.rect(&f, w, h);
        kit::overlay_box(c, &f, t, r);
        let pad = f.px(16.0);
        kit::draw_str(text, c, f.bold, &self.title, (r.x + pad) as f32, f.baseline(r.y + f.px(8.0), f.px(30.0)), (r.w - 2 * pad) as f32, t.ui_fg);
        let fr = Rect::new(r.x + pad, r.y + f.px(44.0), r.w - 2 * pad, f.px(30.0));
        self.field.draw(text, c, &f, t, fr, true, "");
        kit::draw_str(text, c, f.reg, &self.hint, (r.x + pad) as f32, f.baseline(r.y + f.px(84.0), f.px(30.0)), (r.w - 2 * pad) as f32, kit::dim(t));
    }

    pub fn inside(&self, text: &mut Text, scale: f32, w: i32, h: i32, x: f64, y: f64) -> bool {
        let f = Fonts::get(text, scale);
        kit::inside(self.rect(&f, w, h), x, y)
    }
}

// ---------------------------------------------------------------- tags

/// #tags in markdown text (not in code, not headings). Tags: letter, then letters,
/// digits, '_', '-', '/'.
pub fn find_tags(src: &str, out: &mut Vec<String>) {
    let mut fence = false;
    for line in src.lines() {
        let tl = line.trim_start();
        if tl.starts_with("```") || tl.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if fence || line.starts_with("    ") || line.starts_with('\t') {
            continue;
        }
        let b = line.as_bytes();
        let mut i = 0;
        let mut in_code = false;
        while i < b.len() {
            match b[i] {
                b'`' => in_code = !in_code,
                b'#' if !in_code && (i == 0 || b[i - 1].is_ascii_whitespace() || b[i - 1] == b'(') => {
                    let start = i + 1;
                    let mut j = start;
                    while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'_' | b'-' | b'/') || b[j] >= 0x80) {
                        j += 1;
                    }
                    if j > start && b[start].is_ascii_alphabetic() || (j > start && b[start] >= 0x80) {
                        if let Ok(tag) = std::str::from_utf8(&b[start..j]) {
                            let tag = tag.trim_end_matches(['/', '-']);
                            if !tag.is_empty() {
                                out.push(tag.to_lowercase());
                            }
                        }
                    }
                    i = j;
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
    }
}

pub fn scan_tags(root: &Path) -> Vec<(String, Vec<PathBuf>)> {
    let mut map: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut tags = Vec::new();
    for e in crate::ui::files::scan_tree(root) {
        let Ok(meta) = std::fs::metadata(&e.path) else { continue };
        if meta.len() > 2 << 20 {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(&e.path) else { continue };
        tags.clear();
        find_tags(&src, &mut tags);
        tags.sort();
        tags.dedup();
        for t in &tags {
            map.entry(t.clone()).or_default().push(e.path.clone());
        }
    }
    map.into_iter().collect()
}

// ---------------------------------------------------------------- trash

/// Move to the XDG trash ($XDG_DATA_HOME/Trash), so deletes can be undone from the file
/// manager.
fn trash(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").ok_or("no home directory")?;
        let dir = PathBuf::from(home).join(".Trash");
        let name = path.file_name().ok_or("bad path")?.to_string_lossy().into_owned();
        let mut to = dir.join(&name);
        let mut n = 1;
        while to.exists() {
            n += 1;
            to = dir.join(format!("{name} {n}"));
        }
        return std::fs::rename(path, to).map_err(|e| e.to_string());
    }
    #[cfg(windows)]
    {
        return trash_windows(path);
    }
    #[allow(unreachable_code)]
    let data = crate::util::data_base().ok_or("no home directory")?;
    let files = data.join("Trash/files");
    let info = data.join("Trash/info");
    std::fs::create_dir_all(&files).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&info).map_err(|e| e.to_string())?;
    let name = path.file_name().ok_or("bad path")?.to_string_lossy().into_owned();
    let mut n = 1;
    let mut target = name.clone();
    while files.join(&target).exists() || info.join(format!("{target}.trashinfo")).exists() {
        n += 1;
        target = format!("{name}.{n}");
    }
    let abs = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let now = chrono_like_now();
    std::fs::write(info.join(format!("{target}.trashinfo")), format!("[Trash Info]\nPath={}\nDeletionDate={now}\n", abs.display()))
        .map_err(|e| e.to_string())?;
    std::fs::rename(&abs, files.join(&target)).map_err(|e| e.to_string())
}

/// Local time as YYYY-MM-DDThh:mm:ss (via libc, no extra crate).
fn chrono_like_now() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        crate::util::local_tm(t, &mut tm);
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

fn unique(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    for n in 1..10000 {
        let name = if n == 1 { format!("{stem}{ext}") } else { format!("{stem} {n}{ext}") };
        let p = dir.join(name);
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}{ext}"))
}

// ---------------------------------------------------------------- menu ids

const M_OPEN: u32 = 10;
const M_OPEN_TAB: u32 = 11;
const M_PIN: u32 = 12;
const M_RENAME: u32 = 13;
const M_DUP: u32 = 14;
const M_MOVE: u32 = 15;
const M_TRASH: u32 = 16;
const M_NEW_FILE: u32 = 17;
const M_NEW_DIR: u32 = 18;
const M_REFRESH: u32 = 20;
const M_TAB_PIN: u32 = 30;
const M_TAB_CLOSE: u32 = 31;
const M_TAB_OTHERS: u32 = 32;
const M_SPACE_NEW: u32 = 1;
const M_SPACE_RENAME: u32 = 2;
const M_SPACE_FOLDER: u32 = 3;
const M_REMOVE_ROOT: u32 = 21;
const M_SPACE_DELETE: u32 = 4;
const M_SPACE_BASE: u32 = 100;

impl Mded {
    // ------------------------------------------------------------ sidebar events

    pub(crate) fn side_act(&mut self, p: &mut dyn Platform, act: crate::ui::sidebar::Act) {
        use crate::ui::sidebar::Act;
        match act {
            Act::None => {}
            Act::Redraw => p.damage(None),
            Act::TabChanged => {
                self.save_side();
                self.relayout();
                p.damage(None);
            }
            Act::Filter => {
                self.load_notes(p);
                p.damage(None);
            }
            Act::Heading(i) => self.jump_heading(p, i),
            Act::Open(path, new_tab) => {
                if new_tab {
                    self.new_tab(p, path);
                } else {
                    self.open_path(p, path);
                }
            }
            Act::NewNote => match self.side.target_dir() {
                Some(dir) => self.ask(PromptFor::NewFile(dir), "New note", "Untitled", p),
                None => self.add_folder(p),
            },
            Act::AddFolder => self.add_folder(p),
            Act::Today => self.open_today(p),
            Act::ItemMenu(path, dir, at, root) => {
                let pinned = self.spaces.cur().pinned.contains(&s(&path));
                let mut items = Vec::new();
                if dir {
                    items.push(Item::new(M_NEW_FILE, "New note here", ""));
                    items.push(Item::new(M_NEW_DIR, "New folder here", ""));
                    items.push(Item::new(M_REFRESH, "Refresh", ""));
                    items.push(Item::sep());
                    if root {
                        items.push(Item::new(M_REMOVE_ROOT, "Remove from sidebar", ""));
                    } else {
                        items.push(Item::new(M_RENAME, "Rename…", ""));
                        items.push(Item::new(M_MOVE, "Move to…", ""));
                        items.push(Item::sep());
                        items.push(Item::danger(M_TRASH, "Move to trash"));
                    }
                } else {
                    items.push(Item::new(M_OPEN, "Open", ""));
                    items.push(Item::new(M_OPEN_TAB, "Open in new tab", "Middle-click"));
                    items.push(Item::new(M_PIN, if pinned { "Unpin" } else { "Pin" }, ""));
                    items.push(Item::sep());
                    items.push(Item::new(M_RENAME, "Rename…", ""));
                    items.push(Item::new(M_DUP, "Duplicate", ""));
                    items.push(Item::new(M_MOVE, "Move to…", ""));
                    items.push(Item::sep());
                    items.push(Item::danger(M_TRASH, "Move to trash"));
                }
                self.open_menu(p, items, at, MenuFor::File(path, dir));
            }
            Act::SpaceMenu(at) => {
                let mut items: Vec<Item> = self
                    .spaces
                    .space
                    .iter()
                    .enumerate()
                    .map(|(i, sp)| Item::new(M_SPACE_BASE + i as u32, &sp.name, if i == self.spaces.active { "✓" } else { "" }))
                    .collect();
                items.push(Item::sep());
                items.push(Item::new(M_SPACE_NEW, "New space…", ""));
                items.push(Item::new(M_SPACE_RENAME, "Rename space…", ""));
                items.push(Item::new(M_SPACE_FOLDER, "Add folder…", ""));
                if self.spaces.space.len() > 1 {
                    items.push(Item::sep());
                    items.push(Item::danger(M_SPACE_DELETE, "Delete space"));
                }
                self.open_menu(p, items, at, MenuFor::Space);
            }
        }
    }

    /// Right-click on a tab in the tab strip.
    pub(crate) fn tab_menu(&mut self, p: &mut dyn Platform, i: usize, at: (i32, i32)) {
        let pinned = self.tab_pinned(i);
        let items = vec![
            Item::new(M_TAB_PIN, if pinned { "Unpin tab" } else { "Pin tab" }, ""),
            Item::sep(),
            Item::new(M_TAB_CLOSE, "Close", "Ctrl+W"),
            Item::new(M_TAB_OTHERS, "Close other tabs", ""),
        ];
        self.open_menu(p, items, at, MenuFor::Tab(i));
    }

    pub(crate) fn side_menu_action(&mut self, p: &mut dyn Platform, what: MenuFor, id: u32) {
        match what {
            MenuFor::File(path, _dir) => match id {
                M_REMOVE_ROOT => {
                    let k = s(&path);
                    self.spaces.cur_mut().folders.retain(|f| *f != k);
                    self.spaces.save();
                    self.apply_space_sidebar();
                    self.rescan_tags(p);
                    self.load_notes(p);
                }
                M_REFRESH => {
                    self.side.refresh();
                        self.load_notes(p);
                    self.load_notes(p);
                }
                M_OPEN => self.open_path(p, path),
                M_OPEN_TAB => self.new_tab(p, path),
                M_PIN => self.toggle_pin(path),
                M_NEW_FILE => self.ask(PromptFor::NewFile(path), "New file", "untitled.md", p),
                M_NEW_DIR => self.ask(PromptFor::NewFolder(path), "New folder", "folder", p),
                M_RENAME => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.ask(PromptFor::Rename(path), "Rename", &name, p);
                }
                M_MOVE => {
                    let root = self.root_of(&path);
                    let rel = path.parent().and_then(|d| d.strip_prefix(&root).ok()).map(s).unwrap_or_default();
                    self.ask(PromptFor::Move(path), "Move to folder (relative to its library folder)", &rel, p);
                }
                M_DUP => {
                    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
                    let stem = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                    let to = unique(&dir, &format!("{stem} copy"), &ext);
                    match std::fs::copy(&path, &to) {
                        Ok(_) => self.side.refresh(),
                        Err(e) => self.notify(p, &format!("duplicate failed: {e}")),
                    }
                }
                M_TRASH => {
                    let open_here = self.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok()) == std::fs::canonicalize(&path).ok();
                    if open_here && self.dirty() {
                        return self.notify(p, "save or discard your changes first");
                    }
                    match trash(&path) {
                        Ok(()) => {
                            self.unpin_path(&path);
                            self.side.refresh();
                        self.load_notes(p);
                            self.notify(p, &format!("moved {} to trash", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                        }
                        Err(e) => self.notify(p, &format!("trash failed: {e}")),
                    }
                }
                _ => {}
            },
            MenuFor::Folder(dir) => match id {
                M_NEW_FILE => self.ask(PromptFor::NewFile(dir), "New file", "untitled.md", p),
                M_NEW_DIR => self.ask(PromptFor::NewFolder(dir), "New folder", "folder", p),
                M_REFRESH => self.side.refresh(),
                _ => {}
            },
            MenuFor::Tab(i) => match id {
                M_TAB_PIN => self.toggle_tab_pin(p, i),
                M_TAB_CLOSE => {
                    self.switch_tab(p, i);
                    self.close_tab(p);
                }
                M_TAB_OTHERS => self.close_other_tabs(p, i),
                _ => {}
            },
            MenuFor::Doc | MenuFor::Insert => {}
            MenuFor::Space => match id {
                M_SPACE_NEW => self.ask(PromptFor::NewSpace, "New space", "My space", p),
                M_SPACE_RENAME => {
                    let n = self.spaces.cur().name.clone();
                    self.ask(PromptFor::RenameSpace, "Rename space", &n, p);
                }
                M_SPACE_FOLDER => self.add_folder(p),
                M_SPACE_DELETE => {
                    if self.spaces.space.len() > 1 {
                        let k = self.spaces.active;
                        self.spaces.space.remove(k);
                        self.spaces.active = 0;
                        self.enter_space(p, 0, false);
                    }
                }
                n if n >= M_SPACE_BASE => self.switch_space(p, (n - M_SPACE_BASE) as usize),
                _ => {}
            },
            MenuFor::Heading => {}
        }
        p.damage(None);
    }

    // ------------------------------------------------------------ prompt

    fn ask(&mut self, what: PromptFor, title: &str, initial: &str, p: &mut dyn Platform) {
        let mut field = TextField::with_text(initial);
        // Select the name without the extension, like file managers do.
        if let Some(dot) = initial.rfind('.').filter(|&d| d > 0) {
            field.anchor = 0;
            field.caret = dot;
            let _ = &mut field;
        }
        self.prompt = Some(Prompt { title: title.into(), hint: "Enter to confirm · Esc to cancel".into(), field, what });
        p.damage(None);
    }

    /// Key while a prompt is open. Always consumes the key.
    pub(crate) fn prompt_key(&mut self, p: &mut dyn Platform, key: crate::api::Key, m: u8, typed: Option<&str>) {
        use crate::api::Key;
        let Some(pr) = self.prompt.as_mut() else { return };
        match key {
            Key::Escape => self.prompt = None,
            Key::Enter => {
                let pr = self.prompt.take().unwrap();
                let v = pr.field.text.trim().to_string();
                if !v.is_empty() {
                    self.prompt_done(p, pr.what, v);
                }
            }
            _ => {
                pr.field.key(key, m, typed);
            }
        }
        p.damage(None);
    }

    fn prompt_done(&mut self, p: &mut dyn Platform, what: PromptFor, v: String) {
        let md_name = |v: &str| if Path::new(v).extension().is_some() { v.to_string() } else { format!("{v}.md") };
        match what {
            PromptFor::NewFile(dir) => {
                let path = dir.join(md_name(&v));
                if path.exists() {
                    return self.notify(p, "a file with that name exists");
                }
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let title = Path::new(&v).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                match std::fs::write(&path, format!("# {title}\n\n")) {
                    Ok(()) => {
                        self.side.refresh();
                        self.load_notes(p);
                        self.new_tab_or_here(p, path);
                        self.toggle_source(p, None);
                        if let Some(ed) = self.editor.as_mut() {
                            let end = ed.buf.len();
                            ed.set_cursor(end, false);
                        }
                    }
                    Err(e) => self.notify(p, &format!("cannot create file: {e}")),
                }
            }
            PromptFor::NewFolder(dir) => match std::fs::create_dir_all(dir.join(&v)) {
                Ok(()) => self.side.refresh(),
                Err(e) => self.notify(p, &format!("cannot create folder: {e}")),
            },
            PromptFor::Rename(from) => {
                let to = from.with_file_name(&v);
                self.move_path(p, from, to);
            }
            PromptFor::Move(from) => {
                let root = self.root_of(&from);
                let v = shellexpand_home(&v);
                let dir = if Path::new(&v).is_absolute() { PathBuf::from(&v) } else { root.join(&v) };
                let to = dir.join(from.file_name().unwrap_or_default());
                self.move_path(p, from, to);
            }
            PromptFor::NewSpace => {
                self.store_space_tabs();
                self.spaces.space.push(Space { name: v, ..Default::default() });
                let k = self.spaces.space.len() - 1;
                self.spaces.active = k;
                self.spaces.save();
                self.apply_space_sidebar();
            }
            PromptFor::RenameSpace => {
                self.spaces.cur_mut().name = v;
                self.spaces.save();
                self.apply_space_sidebar();
            }
            PromptFor::AddFolder => {
                let dir = PathBuf::from(shellexpand_home(&v));
                self.add_folder_path(p, dir);
            }
        }
        p.damage(None);
    }

    /// Library folder containing `path` (else its parent).
    fn root_of(&self, path: &Path) -> PathBuf {
        self.side
            .roots()
            .iter()
            .find(|r| path.starts_with(r))
            .cloned()
            .or_else(|| path.parent().map(Path::to_path_buf))
            .unwrap_or_default()
    }

    pub(crate) fn add_folder(&mut self, p: &mut dyn Platform) {
        if self.cfg.files.portal_dialogs {
            self.ensure_portal(p);
            if let Some(po) = self.portal.as_ref() {
                po.pick_folder();
                return;
            }
        }
        self.ask(PromptFor::AddFolder, "Add folder", "~/", p);
    }

    pub(crate) fn add_folder_path(&mut self, p: &mut dyn Platform, dir: PathBuf) {
        let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
        if !dir.is_dir() {
            return self.notify(p, "not a folder");
        }
        let k = s(&dir);
        if !self.spaces.cur().folders.contains(&k) {
            self.spaces.cur_mut().folders.push(k);
            self.spaces.save();
        }
        self.apply_space_sidebar();
        self.side.filter = crate::ui::sidebar::Filter::Folder(dir);
        self.rescan_tags(p);
        self.load_notes(p);
        p.damage(None);
    }

    /// Open (creating if needed) today's note: <first folder>/Daily/YYYY-MM-DD.md.
    fn open_today(&mut self, p: &mut dyn Platform) {
        let Some(root) = self.side.roots().first().cloned() else { return self.add_folder(p) };
        let day = chrono_like_now();
        let day = &day[..10];
        let dir = root.join("Daily");
        let path = dir.join(format!("{day}.md"));
        if !path.exists() {
            let _ = std::fs::create_dir_all(&dir);
            if let Err(e) = std::fs::write(&path, format!("# {day}\n\n")) {
                return self.notify(p, &format!("cannot create daily note: {e}"));
            }
            self.side.refresh();
                        self.load_notes(p);
            self.load_notes(p);
        }
        self.open_path(p, path);
    }

    /// Reload the note list for the selected library item (on a thread).
    pub(crate) fn load_notes(&mut self, p: &mut dyn Platform) {
        use crate::ui::sidebar::Filter;
        let filter = self.side.filter.clone();
        let roots: Vec<PathBuf> = self.side.roots().to_vec();
        let paths: Option<Vec<PathBuf>> = match &filter {
            Filter::Pinned => Some(self.side.pinned.clone()),
            Filter::Tag(t) => Some(self.side.tags.iter().find(|(k, _)| k == t).map(|(_, v)| v.clone()).unwrap_or_default()),
            Filter::Recent => Some(
                crate::pos_file()
                    .and_then(|f| std::fs::read_to_string(f).ok())
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|l| l.split_once('\t').map(|(_, p)| PathBuf::from(p)))
                    .filter(|p| p.is_file())
                    .take(50)
                    .collect(),
            ),
            _ => None,
        };
        self.side.notes_loading = true;
        let (tx, rx) = std::sync::mpsc::channel();
        let w = p.waker();
        std::thread::spawn(move || {
            let sort = paths.is_none() || matches!(filter, Filter::Pinned | Filter::Tag(_));
            let paths = paths.unwrap_or_else(|| {
                let dirs = match &filter {
                    Filter::Folder(d) => vec![d.clone()],
                    _ => roots,
                };
                let mut v: Vec<PathBuf> = dirs.iter().flat_map(|d| crate::ui::files::scan_tree(d)).filter(|e| !e.dir).map(|e| e.path).collect();
                v.sort();
                v.dedup();
                v
            });
            let mut notes: Vec<_> = paths.iter().filter_map(|p| crate::ui::sidebar::note_meta(p)).collect();
            if sort {
                notes.sort_by(|a, b| b.mtime.cmp(&a.mtime));
            }
            if tx.send((filter, notes)).is_ok() {
                w.wake();
            }
        });
        self.notes_rx = Some(rx);
    }

    pub(crate) fn poll_notes(&mut self) -> bool {
        let Some((f, notes)) = self.notes_rx.as_ref().and_then(|rx| rx.try_recv().ok()) else { return false };
        self.notes_rx = None;
        if f == self.side.filter {
            self.side.set_notes(notes);
        }
        true
    }

    fn move_path(&mut self, p: &mut dyn Platform, from: PathBuf, to: PathBuf) {
        if to.exists() {
            return self.notify(p, "target exists");
        }
        if let Some(parent) = to.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = &p;
        let from_abs = std::fs::canonicalize(&from).ok();
        if let Err(e) = std::fs::rename(&from, &to) {
            return self.notify(p, &format!("move failed: {e}"));
        }
        // Follow the file in pins and open tabs.
        let (fs, ts) = (s(&from), s(&to));
        for pin in &mut self.spaces.cur_mut().pinned {
            if *pin == fs {
                *pin = ts.clone();
            }
        }
        self.spaces.save();
        let here = self.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok());
        if here.is_some() && here == from_abs {
            self.file = Some(to.clone());
            self.side.current = std::fs::canonicalize(&to).ok();
            self.update_title(p);
        }
        for d in self.tabs.iter_mut().flatten() {
            if d.file.as_ref().and_then(|f| std::fs::canonicalize(f).ok()).is_none() && d.file.as_deref() == Some(from.as_path()) {
                d.file = Some(to.clone());
            }
        }
        self.apply_space_sidebar();
        self.side.refresh();
    }

    pub(crate) fn notify(&mut self, p: &mut dyn Platform, msg: &str) {
        self.toast = Some((msg.to_string(), crate::util::now_ns()));
        p.damage(None);
        p.set_timer(crate::TIMER_TOAST, 2600);
    }

    // ------------------------------------------------------------ pins

    fn toggle_pin(&mut self, path: PathBuf) {
        let k = s(&path);
        let pins = &mut self.spaces.cur_mut().pinned;
        if let Some(i) = pins.iter().position(|x| *x == k) {
            pins.remove(i);
        } else {
            pins.push(k);
        }
        self.spaces.save();
        self.apply_space_sidebar();
    }

    fn unpin_path(&mut self, path: &Path) {
        let k = s(path);
        self.spaces.cur_mut().pinned.retain(|x| *x != k);
        self.spaces.save();
        self.apply_space_sidebar();
    }

    /// Push the current space's name, folders and pins into the sidebar.
    pub(crate) fn apply_space_sidebar(&mut self) {
        let sp = self.spaces.cur().clone();
        self.side.space_name = sp.name.clone();
        self.side.pinned = sp.pinned.iter().map(PathBuf::from).filter(|p| p.exists()).collect();
        self.side.set_roots(sp.folders.iter().map(PathBuf::from).filter(|p| p.is_dir()).collect());
    }

    pub(crate) fn tab_pinned(&self, i: usize) -> bool {
        self.tab_path(i).is_some_and(|f| self.spaces.cur().pinned_tabs.contains(&s(&f)))
    }

    fn tab_path(&self, i: usize) -> Option<PathBuf> {
        let f = if i == self.active { self.file.clone() } else { self.tabs.get(i)?.as_ref()?.file.clone() };
        f.map(|f| std::fs::canonicalize(&f).unwrap_or(f))
    }

    fn toggle_tab_pin(&mut self, p: &mut dyn Platform, i: usize) {
        let Some(path) = self.tab_path(i) else { return self.notify(p, "save the file first") };
        let k = s(&path);
        let pins = &mut self.spaces.cur_mut().pinned_tabs;
        let now_pinned = if let Some(j) = pins.iter().position(|x| *x == k) {
            pins.remove(j);
            false
        } else {
            pins.push(k);
            true
        };
        self.spaces.save();
        // Pinned tabs live at the left: move this one to the end of the pinned group.
        let n_pinned = (0..self.tabs.len()).filter(|&t| t != i && self.tab_pinned(t)).count();
        let target = if now_pinned { n_pinned } else { n_pinned.min(self.tabs.len() - 1) };
        self.move_tab(i, target);
        p.damage(None);
    }

    fn move_tab(&mut self, from: usize, to: usize) {
        if from == to || to >= self.tabs.len() {
            return;
        }
        let slot = self.tabs.remove(from);
        self.tabs.insert(to, slot);
        // Keep `active` pointing at the same document.
        self.active = if self.active == from {
            to
        } else if from < self.active && to >= self.active {
            self.active - 1
        } else if from > self.active && to <= self.active {
            self.active + 1
        } else {
            self.active
        };
    }

    fn close_other_tabs(&mut self, p: &mut dyn Platform, keep: usize) {
        let dirty_other = self
            .tabs
            .iter()
            .enumerate()
            .any(|(i, d)| i != keep && d.as_ref().is_some_and(|d| d.editor.as_ref().is_some_and(|e| e.buf.is_dirty())));
        if dirty_other || (keep != self.active && self.dirty()) {
            return self.notify(p, "some tabs have unsaved changes");
        }
        self.switch_tab(p, keep);
        let mut i = 0;
        let mut k = 0;
        self.tabs.retain(|_| {
            let keep_it = i == self.active;
            if keep_it {
                k = i;
            }
            i += 1;
            keep_it
        });
        let _ = k;
        self.active = 0;
        self.relayout();
        p.damage(None);
    }

    fn new_tab_or_here(&mut self, p: &mut dyn Platform, path: PathBuf) {
        if self.file.is_none() && !self.dirty() {
            self.open_path(p, path);
        } else {
            self.new_tab(p, path);
        }
    }

    // ------------------------------------------------------------ spaces

    /// Remember the open tabs of the current space.
    pub(crate) fn store_space_tabs(&mut self) {
        let tabs: Vec<String> = (0..self.tabs.len()).filter_map(|i| self.tab_path(i)).map(|p| s(&p)).collect();
        self.spaces.cur_mut().tabs = tabs;
        self.spaces.save();
    }

    fn any_dirty(&self) -> bool {
        self.dirty() || self.tabs.iter().flatten().any(|d| d.editor.as_ref().is_some_and(|e| e.buf.is_dirty()))
    }

    fn switch_space(&mut self, p: &mut dyn Platform, k: usize) {
        if k == self.spaces.active || k >= self.spaces.space.len() {
            return;
        }
        if self.any_dirty() {
            return self.notify(p, "save your changes before switching spaces");
        }
        self.store_space_tabs();
        self.spaces.active = k;
        self.spaces.save();
        self.enter_space(p, k, true);
    }

    /// Open the tabs of space k (replacing the open ones).
    fn enter_space(&mut self, p: &mut dyn Platform, k: usize, reopen: bool) {
        self.spaces.active = k.min(self.spaces.space.len() - 1);
        self.spaces.save();
        self.apply_space_sidebar();
        let tabs: Vec<PathBuf> = self.spaces.cur().tabs.iter().map(PathBuf::from).filter(|p| p.is_file()).collect();
        if reopen && !tabs.is_empty() {
            // Drop the current tabs, then open the space's.
            self.tabs = vec![None];
            self.active = 0;
            let mut it = tabs.into_iter();
            if let Some(first) = it.next() {
                self.open_path(p, first);
            }
            for t in it {
                self.new_tab(p, t);
            }
            self.switch_tab(p, 0);
        }
        self.rescan_tags(p);
        self.load_notes(p);
        self.side.refresh();
        self.relayout();
        p.damage(None);
    }

    // ------------------------------------------------------------ tags

    pub(crate) fn rescan_tags(&mut self, p: &mut dyn Platform) {
        let roots: Vec<PathBuf> = self.side.roots().to_vec();
        if roots.is_empty() {
            self.side.tags.clear();
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let w = p.waker();
        std::thread::spawn(move || {
            let mut all: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
            for r in &roots {
                for (t, fs) in scan_tags(r) {
                    all.entry(t).or_default().extend(fs);
                }
            }
            let all: Vec<_> = all.into_iter().collect();
            if tx.send(all).is_ok() {
                w.wake();
            }
        });
        self.tags_rx = Some(rx);
    }

    pub(crate) fn poll_tags(&mut self) -> bool {
        let Some(tags) = self.tags_rx.as_ref().and_then(|rx: &Receiver<_>| rx.try_recv().ok()) else { return false };
        self.tags_rx = None;
        self.side.tags = tags;
        true
    }
}

fn shellexpand_home(v: &str) -> String {
    match v.strip_prefix("~/") {
        Some(rest) => crate::util::home_dir().map(|h| h.join(rest).to_string_lossy().into_owned()).unwrap_or_else(|| v.to_string()),
        None => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags() {
        let mut v = Vec::new();
        find_tags("# Heading\nsome #idea and #Work/Plan, not a#b\n`#code`\n```\n#nope\n```\n(#paren)", &mut v);
        assert_eq!(v, vec!["idea", "work/plan", "paren"]);
    }
}

/// Windows: move to the Recycle Bin (SHFileOperationW with undo).
#[cfg(windows)]
fn trash_windows(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW};
    // Double-NUL-terminated list of one path.
    let from: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: `op` points at valid buffers for the call.
    let r = unsafe { SHFileOperationW(&mut op) };
    if r == 0 { Ok(()) } else { Err(format!("could not move to the Recycle Bin (error {r})")) }
}
