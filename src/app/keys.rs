//! Key bindings: the built-in defaults plus config [keys] overrides, chord parsing and
//! labels for the palette and the help overlay. Owned by the `shell` builder.
// SKELETON: remove this allow once implemented.
#![allow(dead_code, unused_variables)]

use crate::api::{Command, Key, Mode};
use std::collections::BTreeMap;

pub struct Keymap {
    binds: Vec<(Key, u8, Command)>,
}

impl Keymap {
    /// Defaults with overrides applied. Returns the map and messages for bad entries.
    pub fn new(overrides: &BTreeMap<String, String>) -> (Keymap, Vec<String>) {
        todo!()
    }
    /// Command bound to this chord. Some chords depend on the mode (Esc = ToggleMode only
    /// in source mode; Tab = Indent only in source mode).
    pub fn lookup(&self, key: Key, mods: u8, mode: Mode) -> Option<Command> {
        todo!()
    }
    /// "Ctrl+Shift+P" style label of the first binding ("" if unbound).
    pub fn label(&self, cmd: Command) -> String {
        todo!()
    }
}

/// Parse "Ctrl+Shift+P", "F3", "Alt+1", "Ctrl+`".
pub fn parse_chord(s: &str) -> Option<(Key, u8)> {
    todo!()
}

pub fn chord_label(key: Key, mods: u8) -> String {
    todo!()
}
