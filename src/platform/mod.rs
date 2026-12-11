//! OS layer. The app talks to the window only through `Platform` and receives
//! everything through `App`. Backends: wayland.rs (Linux, sctk), macos.rs (AppKit),
//! windows.rs (Win32).

use crate::api::{CursorShape, Event, Rect, Waker};
use crate::gfx::Canvas;
use std::sync::Arc;

#[cfg(target_os = "linux")]
pub mod wayland;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(windows)]
pub mod windows;
/// xdg-desktop-portal (color scheme, file chooser). Owned by the `config` builder.
pub mod portal;

pub struct WindowOpts {
    pub title: String,
    pub app_id: String,
    /// Initial logical size.
    pub w: u32,
    pub h: u32,
}

/// What the app may ask of the window. Implemented by each backend.
#[allow(dead_code)] // some methods are for later phases (paste, IME, fullscreen)
pub trait Platform {
    fn set_title(&mut self, title: &str);
    /// Mark a region (buffer px) or everything (None) dirty; a frame is drawn at the next
    /// frame callback.
    fn damage(&mut self, r: Option<Rect>);
    fn set_cursor(&mut self, c: CursorShape);
    fn set_clipboard(&mut self, text: String);
    fn set_primary(&mut self, text: String);
    /// Ask for clipboard (primary=false) or primary selection text; arrives as Event::Paste.
    fn request_paste(&mut self, primary: bool);
    /// Enable/disable IME (text-input-v3) and report the caret rectangle in logical px.
    fn ime_enable(&mut self, on: bool);
    fn ime_cursor_rect(&mut self, r: Rect);
    fn set_fullscreen(&mut self, on: bool);
    /// One-shot timer: Event::Timer(id) after `ms`. Re-arming the same id replaces it.
    fn set_timer(&mut self, id: u32, ms: u64);
    fn cancel_timer(&mut self, id: u32);
    fn waker(&self) -> Arc<dyn Waker>;
    /// Buffer scale (1.0, 1.25, 2.0...).
    fn scale(&self) -> f32;
    /// Logical size.
    fn size(&self) -> (u32, u32);
    fn quit(&mut self);
    /// Show a native context menu at `at` (buffer px) and block until it closes. Items are
    /// (id, label, shortcut hint); id None is a separator. Returns None when the platform
    /// has no native menus (the app draws its own), else the chosen id.
    fn popup_menu(&mut self, _items: &[(Option<u32>, &str, &str)], _at: (i32, i32)) -> Option<Option<u32>> {
        None
    }
}

/// What the backend calls.
pub trait App {
    fn event(&mut self, p: &mut dyn Platform, e: Event);
    /// Paint `damage` (buffer px) into the canvas, which covers the whole window buffer.
    /// The canvas holds the previous contents of this buffer only where the backend says
    /// so; the app must fully repaint `damage`.
    fn draw(&mut self, p: &mut dyn Platform, canvas: &mut Canvas, damage: Rect);
}

/// Create the window and run the event loop until quit. Returns Err if no display.
pub fn run(opts: WindowOpts, app: &mut dyn App) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        wayland::run(opts, app)
    }
    #[cfg(target_os = "macos")]
    {
        macos::run(opts, app)
    }
    #[cfg(windows)]
    {
        windows::run(opts, app)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (opts, app);
        Err("no platform backend for this OS yet".into())
    }
}
