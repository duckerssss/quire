//! Headless test mode: `mded --script KEYS.txt [--png OUT.png] [--size WxH] [--scale S]
//! [--theme light] [FILE]` builds the real app (same code as the window) on a fake
//! Platform, feeds it the script's events, runs worker results synchronously, and writes
//! PNG snapshots. Owned by the `shell` builder. No Wayland is touched.
//!
//! Script format: one command per line, '#' starts a comment, blank lines ignored.
//!   key CHORD [N]        key press (+repeat N times): "key ctrl+e", "key shift+Down 3",
//!                        "key Enter", "key F3", "key alt+1", "key ctrl+shift+p"
//!   type TEXT            types TEXT (rest of the line, verbatim) as Key events with text
//!   commit TEXT          IME commit;  preedit TEXT  /  preedit   (clear)
//!   click X Y [N]        left press+release at logical X,Y; N = click count (2 = double)
//!   mclick X Y           middle click;  rclick X Y
//!   drag X0 Y0 X1 Y1     left press, motion, release
//!   move X Y             pointer motion (hover)
//!   scroll DY            wheel scroll in logical px at the window center
//!   paste TEXT           Event::Paste{primary:false} with TEXT ("\n" escapes allowed)
//!   drop PATH...         Event::Drop
//!   resize W H [SCALE]   Event::Configure
//!   cmd ID               run Command::from_id(ID) directly ("cmd file.save")
//!   wait                 block until background work (full parse, images, highlighting,
//!                        folder scans, spell load, portal) is done, delivering Wakes
//!   timer ID             fire Event::Timer(ID) now (autosave, blink)
//!   png PATH             draw the whole window and write it
//!   expect-clipboard TEXT   fail (exit 1, message with line number) if different
//!   expect-title TEXT       window title
//!   expect-file PATH TEXT   file content equals TEXT ("\n" escapes)
//!   expect-status TEXT      the status bar message contains TEXT
//!   expect-mode rendered|source
//!   echo TEXT            print to stderr
//! At the end, if --png was given, the final frame is written there. Exit code 0 = all
//! expectations held. Clipboard, primary selection, title, cursor shape, IME state and
//! timers are recorded by the fake platform (set_clipboard then Ctrl+V pastes it back).
// SKELETON: remove this allow once implemented.
#![allow(dead_code, unused_variables)]

use crate::api::{CursorShape, Rect, Waker};
use crate::platform::Platform;
use std::sync::Arc;

/// Fake platform for headless runs.
pub struct Headless {
    pub w: u32,
    pub h: u32,
    pub scale: f32,
    pub title: String,
    pub clipboard: String,
    pub primary: String,
    pub cursor: Option<CursorShape>,
    pub ime: bool,
    pub fullscreen: bool,
    pub quit: bool,
    /// Pending (id, due ms of fake time).
    pub timers: Vec<(u32, u64)>,
    /// Paste requests waiting to be answered from `clipboard` / `primary`.
    pub paste_req: Vec<bool>,
}

impl Platform for Headless {
    fn set_title(&mut self, title: &str) {
        self.title = title.to_string();
    }
    fn damage(&mut self, r: Option<Rect>) {}
    fn set_cursor(&mut self, c: CursorShape) {
        self.cursor = Some(c);
    }
    fn set_clipboard(&mut self, text: String) {
        self.clipboard = text;
    }
    fn set_primary(&mut self, text: String) {
        self.primary = text;
    }
    fn request_paste(&mut self, primary: bool) {
        self.paste_req.push(primary);
    }
    fn ime_enable(&mut self, on: bool) {
        self.ime = on;
    }
    fn ime_cursor_rect(&mut self, r: Rect) {}
    fn set_fullscreen(&mut self, on: bool) {
        self.fullscreen = on;
    }
    fn set_timer(&mut self, id: u32, ms: u64) {
        self.timers.retain(|t| t.0 != id);
        self.timers.push((id, ms));
    }
    fn cancel_timer(&mut self, id: u32) {
        self.timers.retain(|t| t.0 != id);
    }
    fn waker(&self) -> Arc<dyn Waker> {
        todo!()
    }
    fn scale(&self) -> f32 {
        self.scale
    }
    fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }
    fn quit(&mut self) {
        self.quit = true;
    }
}

/// Run a script file. Returns the process exit code.
pub fn run(script: &std::path::Path) -> i32 {
    todo!()
}
