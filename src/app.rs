//! Application shell: everything the window shows and every event it gets. Owned by the
//! `shell` builder. OS-independent (uses only the Platform trait), so the same code runs
//! under Wayland and under the headless script runner (app/script.rs).
//!
//! Composition (see the builder prompts for the exact rules):
//! - `Mded` (moved here from main.rs) holds Text, Config, State, Ui, Keymap, the tabs and
//!   the background workers (full parse, fallback fonts, portal, spell, watcher).
//! - A `Tab` holds the path, the source (Arc<str> until the first edit, then an Editor
//!   whose Buffer is the truth), the rendered View, the mode, the vim state and the disk
//!   stamp. Editors are created lazily (first Ctrl+E / edit / checkbox click).
//! - Event routing: Ui first (UiAction::None = not handled), then the keymap (Command),
//!   then in source mode vim -> edit::on_key -> Editor::key, in rendered mode the view keys.
//! - Startup: nothing but Ui::new, config::load, state::load and the first View may run
//!   before Event::FirstFrame(0). Everything else is started after it.
// SKELETON: remove this allow once implemented.
#![allow(dead_code, unused_variables)]

pub mod keys;
pub mod script;
pub mod watch;
