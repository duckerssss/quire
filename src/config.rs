//! ~/.config/mded/config.toml ($XDG_CONFIG_HOME respected): serde + toml. Every field has a
//! default, unknown keys are ignored, a broken file falls back to defaults plus an error
//! message (shown in the status bar). The file is not created until the user changes a
//! setting. Owned by the `config` builder. OS-independent (paths via env vars).
//!
//! Startup: load() runs before the first frame and must take < 0.3 ms for a typical file
//! (read + toml parse); no other work here before the first frame.
#![allow(dead_code)]

use crate::api::{CfgValue, FieldDesc, FieldKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub view: ViewCfg,
    pub editor: EditorCfg,
    pub files: FilesCfg,
    /// Color overrides: [colors.dark] / [colors.light], Theme field name -> "#rrggbb[aa]".
    pub colors: ColorsCfg,
    /// Key binding overrides: command id -> "Ctrl+Shift+P" (empty string unbinds).
    pub keys: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewCfg {
    /// "system" | "dark" | "light" | a name from theme::NAMES.
    pub theme: String,
    /// Sans family ("" = built-in list of known paths, no fontconfig before first frame).
    pub font: String,
    pub mono_font: String,
    /// Rendered body size in logical px (16).
    pub font_px: f32,
    /// Content column width in logical px (760).
    pub max_width: f32,
    pub line_spacing: f32,
    pub status_bar: bool,
    pub toolbar: bool,
    /// Extra space between blocks, as a multiple of the default (1.0).
    pub block_spacing: f32,
    /// Side margin around the text column in logical px.
    pub margin: f32,
    /// Remember scroll position / mode per file.
    pub restore_position: bool,
    /// Corner radius of buttons, highlights and panels in logical px (6; 0 = square).
    pub radius: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorCfg {
    pub font_px: f32,
    pub tab_width: u8,
    pub wrap: bool,
    pub line_numbers: bool,
    pub auto_pairs: bool,
    pub list_continue: bool,
    pub vim: bool,
    pub spellcheck: bool,
    /// Dictionary name ("" = from $LANG).
    pub spell_lang: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilesCfg {
    pub autosave: bool,
    pub autosave_secs: u32,
    /// Use the xdg-desktop-portal FileChooser for Open / Save As instead of the built-in
    /// fuzzy picker.
    pub portal_dialogs: bool,
    /// Reload silently when the file changes on disk and the tab has no unsaved edits.
    pub auto_reload: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorsCfg {
    pub dark: BTreeMap<String, String>,
    pub light: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            view: ViewCfg::default(),
            editor: EditorCfg::default(),
            files: FilesCfg::default(),
            colors: ColorsCfg::default(),
            keys: BTreeMap::new(),
        }
    }
}
impl Default for ViewCfg {
    fn default() -> ViewCfg {
        ViewCfg {
            theme: "system".into(),
            font: String::new(),
            mono_font: String::new(),
            font_px: 16.0,
            max_width: 760.0,
            line_spacing: 1.5,
            status_bar: true,
            toolbar: true,
            block_spacing: 1.0,
            margin: 24.0,
            restore_position: true,
            radius: 6.0,
        }
    }
}
impl Default for EditorCfg {
    fn default() -> EditorCfg {
        EditorCfg {
            font_px: 15.0,
            tab_width: 4,
            wrap: true,
            line_numbers: false,
            auto_pairs: true,
            list_continue: true,
            vim: false,
            spellcheck: false,
            spell_lang: String::new(),
        }
    }
}
impl Default for FilesCfg {
    fn default() -> FilesCfg {
        FilesCfg { autosave: false, autosave_secs: 30, portal_dialogs: false, auto_reload: true }
    }
}

const fn f(section: &'static str, key: &'static str, label: &'static str, help: &'static str, kind: FieldKind) -> FieldDesc {
    FieldDesc { key, label, help, section, kind }
}

/// The settings screen rows, in display order. Keys are "section.field" as in the file.
pub const FIELDS: &[FieldDesc] = &[
    f("Appearance", "view.theme", "Theme", "Follow the system, dark, light or a colour scheme", FieldKind::Choice(THEMES)),
    f("Appearance", "view.font_px", "Text size", "Rendered body text size", FieldKind::Num { min: 8.0, max: 40.0, step: 1.0 }),
    f("Appearance", "view.font", "Font", "Empty = default", FieldKind::Font { mono: false }),
    f("Appearance", "view.mono_font", "Code font", "Empty = default", FieldKind::Font { mono: true }),
    f("Appearance", "view.radius", "Corner radius", "Roundness of buttons and highlights (0 = square)", FieldKind::Num { min: 0.0, max: 16.0, step: 1.0 }),
    f("Appearance", "view.toolbar", "Toolbar", "Formatting buttons at the top", FieldKind::Bool),
    f("Appearance", "view.status_bar", "Status bar", "", FieldKind::Bool),
    f("Appearance", "view.restore_position", "Restore position", "Reopen files where you left off", FieldKind::Bool),
    f("Spacing", "view.max_width", "Column width", "Maximum width of the text column", FieldKind::Num { min: 400.0, max: 2000.0, step: 20.0 }),
    f("Spacing", "view.line_spacing", "Line spacing", "", FieldKind::Num { min: 1.0, max: 2.5, step: 0.05 }),
    f("Spacing", "view.block_spacing", "Paragraph spacing", "Space between paragraphs", FieldKind::Num { min: 0.5, max: 3.0, step: 0.1 }),
    f("Spacing", "view.margin", "Side margin", "Minimum space beside the text", FieldKind::Num { min: 0.0, max: 200.0, step: 4.0 }),
    f("Editor", "editor.font_px", "Editor text size", "", FieldKind::Num { min: 8.0, max: 40.0, step: 1.0 }),
    f("Editor", "editor.tab_width", "Tab width", "", FieldKind::Num { min: 1.0, max: 8.0, step: 1.0 }),
    f("Editor", "editor.wrap", "Wrap lines", "", FieldKind::Bool),
    f("Editor", "editor.line_numbers", "Line numbers", "", FieldKind::Bool),
    f("Editor", "editor.auto_pairs", "Auto pairs", "Close brackets, quotes and emphasis", FieldKind::Bool),
    f("Editor", "editor.list_continue", "Continue lists", "Enter in a list starts a new item", FieldKind::Bool),
    f("Editor", "editor.vim", "Vim keys", "", FieldKind::Bool),
    f("Editor", "editor.spellcheck", "Spellcheck", "Hunspell dictionaries", FieldKind::Bool),
    f("Editor", "editor.spell_lang", "Dictionary", "Empty = from $LANG", FieldKind::Text),
    f("Files", "files.autosave", "Autosave", "", FieldKind::Bool),
    f("Files", "files.autosave_secs", "Autosave delay (s)", "", FieldKind::Num { min: 1.0, max: 600.0, step: 1.0 }),
    f("Files", "files.portal_dialogs", "System file dialogs", "Use the desktop portal instead of the built-in picker", FieldKind::Bool),
    f("Files", "files.auto_reload", "Reload on change", "Reload when the file changes on disk and has no edits", FieldKind::Bool),
];

/// Path of config.toml (None if no home directory).
pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("mded/config.toml"))
}

/// Read config.toml. Missing file = defaults, no error. Parse error = defaults + message.
pub fn load() -> (Config, Option<String>) {
    let Some(p) = path() else { return (Config::default(), None) };
    let Ok(s) = std::fs::read_to_string(&p) else { return (Config::default(), None) };
    match toml::from_str::<Config>(&s) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(format!("config.toml: {}", e.message()))),
    }
}

/// Write config.toml atomically (creates the directory).
pub fn save(cfg: &Config) -> Result<(), String> {
    let p = path().ok_or("no home directory")?;
    let dir = p.parent().ok_or("bad path")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let s = toml::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    let tmp = p.with_extension("toml.tmp");
    std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}

impl Config {
    /// Value of a FIELDS key.
    pub fn get(&self, key: &str) -> Option<CfgValue> {
        use CfgValue::*;
        let (v, e, fl) = (&self.view, &self.editor, &self.files);
        Some(match key {
            "view.theme" => Text(v.theme.clone()),
            "view.font" => Text(v.font.clone()),
            "view.mono_font" => Text(v.mono_font.clone()),
            "view.font_px" => Num(v.font_px as f64),
            "view.max_width" => Num(v.max_width as f64),
            "view.line_spacing" => Num(v.line_spacing as f64),
            "view.status_bar" => Bool(v.status_bar),
            "view.toolbar" => Bool(v.toolbar),
            "view.block_spacing" => Num(v.block_spacing as f64),
            "view.margin" => Num(v.margin as f64),
            "view.radius" => Num(v.radius as f64),
            "view.restore_position" => Bool(v.restore_position),
            "editor.font_px" => Num(e.font_px as f64),
            "editor.tab_width" => Num(e.tab_width as f64),
            "editor.wrap" => Bool(e.wrap),
            "editor.line_numbers" => Bool(e.line_numbers),
            "editor.auto_pairs" => Bool(e.auto_pairs),
            "editor.list_continue" => Bool(e.list_continue),
            "editor.vim" => Bool(e.vim),
            "editor.spellcheck" => Bool(e.spellcheck),
            "editor.spell_lang" => Text(e.spell_lang.clone()),
            "files.autosave" => Bool(fl.autosave),
            "files.autosave_secs" => Num(fl.autosave_secs as f64),
            "files.portal_dialogs" => Bool(fl.portal_dialogs),
            "files.auto_reload" => Bool(fl.auto_reload),
            _ => return None,
        })
    }

    /// Set a FIELDS key (clamped to the field's range / choices). False if unknown or the
    /// value has the wrong type.
    pub fn set(&mut self, key: &str, v: CfgValue) -> bool {
        let Some(desc) = FIELDS.iter().find(|d| d.key == key) else { return false };
        let v = match (desc.kind, v) {
            (FieldKind::Bool, CfgValue::Bool(b)) => CfgValue::Bool(b),
            (FieldKind::Num { min, max, step }, CfgValue::Num(n)) => {
                let n = if step > 0.0 { (n / step).round() * step } else { n };
                CfgValue::Num(n.clamp(min, max))
            }
            (FieldKind::Choice(c), CfgValue::Text(t)) if c.contains(&t.as_str()) => CfgValue::Text(t),
            (FieldKind::Text | FieldKind::Font { .. }, CfgValue::Text(t)) => CfgValue::Text(t),
            _ => return false,
        };
        let (b, n, t) = match &v {
            CfgValue::Bool(b) => (*b, 0.0, String::new()),
            CfgValue::Num(n) => (false, *n, String::new()),
            CfgValue::Text(t) => (false, 0.0, t.clone()),
        };
        let (vw, e, fl) = (&mut self.view, &mut self.editor, &mut self.files);
        match key {
            "view.theme" => vw.theme = t,
            "view.font" => vw.font = t,
            "view.mono_font" => vw.mono_font = t,
            "view.font_px" => vw.font_px = n as f32,
            "view.max_width" => vw.max_width = n as f32,
            "view.line_spacing" => vw.line_spacing = n as f32,
            "view.status_bar" => vw.status_bar = b,
            "view.toolbar" => vw.toolbar = b,
            "view.block_spacing" => vw.block_spacing = n as f32,
            "view.margin" => vw.margin = n as f32,
            "view.radius" => vw.radius = n as f32,
            "view.restore_position" => vw.restore_position = b,
            "editor.font_px" => e.font_px = n as f32,
            "editor.tab_width" => e.tab_width = n as u8,
            "editor.wrap" => e.wrap = b,
            "editor.line_numbers" => e.line_numbers = b,
            "editor.auto_pairs" => e.auto_pairs = b,
            "editor.list_continue" => e.list_continue = b,
            "editor.vim" => e.vim = b,
            "editor.spellcheck" => e.spellcheck = b,
            "editor.spell_lang" => e.spell_lang = t,
            "files.autosave" => fl.autosave = b,
            "files.autosave_secs" => fl.autosave_secs = n as u32,
            "files.portal_dialogs" => fl.portal_dialogs = b,
            "files.auto_reload" => fl.auto_reload = b,
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_fields() {
        let mut c = Config::default();
        for d in FIELDS {
            assert!(c.get(d.key).is_some(), "{}", d.key);
        }
        assert!(c.set("editor.tab_width", CfgValue::Num(99.0)));
        assert_eq!(c.editor.tab_width, 8);
        assert!(!c.set("view.theme", CfgValue::Text("pink".into())));
        let s = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&s).unwrap();
        assert_eq!(back, c);
        let partial: Config = toml::from_str("[view]\nfont_px = 20\nunknown = 1\n").unwrap();
        assert_eq!(partial.view.font_px, 20.0);
        assert_eq!(partial.editor.tab_width, 4);
    }
}

/// Theme choices in the settings.
const THEMES: &[&str] = &[
    "system",
    "dark",
    "light",
    "nord",
    "dracula",
    "gruvbox-dark",
    "gruvbox-light",
    "solarized-dark",
    "solarized-light",
    "catppuccin-mocha",
    "catppuccin-latte",
    "tokyo-night",
    "rose-pine",
    "one-dark",
    "sepia",
];
