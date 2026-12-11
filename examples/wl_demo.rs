//! Wayland backend demo: fills the window, logs every event to stderr.
//! Run: cargo run --release --example wl_demo [-- --bench]
//! With --bench it prints "commit <ms>" and "present <ms>" since process start and exits
//! after the first frame is presented. Without it, Ctrl+Q or closing the window quits;
//! Ctrl+C copies "hello from wl_demo", Ctrl+V pastes, F11 toggles fullscreen, T sets a
//! 1 s timer, W wakes the loop from a thread. --selftest pastes both selections on
//! focus, checks a timer and a waker, and quits after 400 ms.

#![allow(dead_code)]

#[path = "../src/api.rs"]
mod api;
#[path = "../src/gfx.rs"]
mod gfx;
#[path = "../src/platform/mod.rs"]
mod platform;

use api::{Color, CursorShape, Event, Key, Rect, mods};
use platform::{App, Platform, WindowOpts};

fn now_ms() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: FFI call writing into a valid timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 * 1e3 + ts.tv_nsec as f64 / 1e6
}

struct Demo {
    t0: f64,
    bench: bool,
    /// --selftest: on focus, paste both selections, test a timer and a waker, then quit.
    selftest: bool,
    fullscreen: bool,
    hue: u8,
    size: (u32, u32),
    scale: f32,
}

impl App for Demo {
    fn event(&mut self, p: &mut dyn Platform, e: Event) {
        let t = now_ms() - self.t0;
        match &e {
            Event::Motion { .. } => {}
            // Clipboard contents may be private: log only the size.
            Event::Paste { primary, text } => eprintln!("{t:8.2} ms  Paste {{ primary: {primary}, {} bytes }}", text.len()),
            _ => eprintln!("{t:8.2} ms  {e:?}"),
        }
        match e {
            Event::Configure { w, h, scale } => {
                self.size = (w, h);
                self.scale = scale;
            }
            Event::FirstFrame(0) => eprintln!("commit {t:.3}"),
            Event::FirstFrame(_) => {
                eprintln!("present {t:.3}");
                if self.bench {
                    p.quit();
                }
            }
            Event::CloseRequested => p.quit(),
            Event::Focus(true) if self.selftest => {
                p.request_paste(false);
                p.request_paste(true);
                p.set_timer(1, 50);
                p.set_timer(2, 400);
                let w = p.waker();
                std::thread::spawn(move || w.wake());
            }
            Event::Timer(2) if self.selftest => p.quit(),
            Event::Key { key, mods: m, .. } => match key {
                Key::Char('q') if m & mods::CTRL != 0 => p.quit(),
                Key::Char('c') if m & mods::CTRL != 0 => {
                    p.set_clipboard("hello from wl_demo".into());
                    p.set_primary("primary from wl_demo".into());
                }
                Key::Char('v') if m & mods::CTRL != 0 => p.request_paste(false),
                Key::Char('t') => p.set_timer(7, 1000),
                Key::Char('w') => {
                    let w = p.waker();
                    std::thread::spawn(move || w.wake());
                }
                Key::Char('i') => {
                    p.ime_enable(true);
                    p.ime_cursor_rect(Rect::new(20, 20, 2, 20));
                }
                Key::F(11) => {
                    self.fullscreen = !self.fullscreen;
                    p.set_fullscreen(self.fullscreen);
                }
                _ => {
                    self.hue = self.hue.wrapping_add(16);
                    p.damage(None);
                }
            },
            Event::Button { button: 2, pressed: true, .. } => p.request_paste(true),
            Event::Motion { x, .. } => {
                p.set_cursor(if x < self.size.0 as f64 / 2.0 { CursorShape::Text } else { CursorShape::Pointer });
            }
            _ => {}
        }
    }

    fn draw(&mut self, _p: &mut dyn Platform, canvas: &mut gfx::Canvas, damage: Rect) {
        canvas.fill_rect(damage, Color { r: 0x1e, g: 0x1e, b: 0x22u8.wrapping_add(self.hue), a: 255 });
        // A bar 1/8 of the width shows the buffer scale took effect.
        let bar = Rect::new(0, 0, canvas.w as i32 / 8, canvas.h as i32);
        canvas.fill_rect(bar, Color { r: 0xc0, g: 0x40, b: 0x40, a: 255 });
    }
}

fn main() {
    let t0 = now_ms();
    let bench = std::env::args().any(|a| a == "--bench");
    let selftest = std::env::args().any(|a| a == "--selftest");
    let mut app = Demo { t0, bench, selftest, fullscreen: false, hue: 0, size: (0, 0), scale: 1.0 };
    let opts = WindowOpts { title: "wl_demo".into(), app_id: "mded-wl-demo".into(), w: 640, h: 400 };
    if let Err(e) = platform::run(opts, &mut app) {
        eprintln!("wl_demo: {e}");
        std::process::exit(1);
    }
}
