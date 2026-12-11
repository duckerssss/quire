//! Remembered state: ~/.local/state/quire/state.toml ($XDG_STATE_HOME respected): recent
//! files, per-file position and mode, sidebar open/tab/width, last window size. Written
//! atomically on quit / tab close (and at most every 10 s otherwise). Owned by the
//! `config` builder. OS-independent.
//!
//! Startup: load() may run before the first frame (< 0.3 ms, capped at 200 recent and
//! 1000 positions, oldest dropped).
// SKELETON: remove this allow once implemented.
#![allow(dead_code, unused_variables)]

use crate::api::Mode;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FilePos {
    /// Source byte offset at the top of the screen.
    pub top: u32,
    /// Caret in source mode.
    pub cursor: u32,
    pub mode: Mode,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct State {
    /// Most recent first, absolute paths.
    pub recent: Vec<PathBuf>,
    pub sidebar_open: bool,
    /// 0 = outline, 1 = files.
    pub sidebar_tab: u8,
    /// Logical px.
    pub sidebar_width: f32,
    pub window: Option<(u32, u32)>,
    /// Last color scheme the portal reported, so a "system" theme can pick the right
    /// colors for the first frame before the portal thread answers.
    pub system_dark: Option<bool>,
    positions: Vec<(PathBuf, FilePos)>,
}

impl State {
    pub fn load() -> State {
        todo!()
    }
    pub fn save(&self) -> Result<(), String> {
        todo!()
    }
    pub fn position(&self, path: &Path) -> Option<FilePos> {
        todo!()
    }
    pub fn set_position(&mut self, path: &Path, pos: FilePos) {
        todo!()
    }
    /// Move `path` to the front of the recent list.
    pub fn touch_recent(&mut self, path: &Path) {
        todo!()
    }
}
