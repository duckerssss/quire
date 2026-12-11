//! Text engine demo: renders sample lines into a Canvas and writes a PNG.
//! Usage: cargo run --release --example text_demo [OUT.png] [--cold] [--light]
//! Prints Text::new time (warm cache, and cold with --cold) and shape+draw time.

#![allow(dead_code)]

#[path = "../src/api.rs"]
mod api;
#[path = "../src/gfx.rs"]
mod gfx;
#[path = "../src/text/mod.rs"]
mod text;

use api::{Color, Rect, Waker};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;
use text::{FontStyle, Text};

/// Waker that signals a condvar, so the demo can wait for fallback fonts.
struct CvWaker(Mutex<bool>, Condvar);
impl Waker for CvWaker {
    fn wake(&self) {
        *self.0.lock().unwrap() = true;
        self.1.notify_all();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| "/tmp/text_demo.png".into());
    let light = args.iter().any(|a| a == "--light");
    if args.iter().any(|a| a == "--cold") {
        Text::clear_font_cache();
        let t = Instant::now();
        let _ = Text::new(None, None).expect("fonts");
        println!("Text::new cold: {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
    }
    let t = Instant::now();
    let mut tx = Text::new(None, None).expect("fonts");
    println!("Text::new warm: {:.3} ms", t.elapsed().as_secs_f64() * 1e3);

    let (w, h) = (900u32, 720u32);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let (bg, fg) = if light { (Color::rgb(0xffffff), Color::rgb(0x1f2328)) } else { (Color::rgb(0x1e1f22), Color::rgb(0xdcdcdc)) };

    // One screen of body text, first without fallbacks (cold glyph cache).
    let body = "The quick brown fox jumps over the lazy dog. Sphinx of black quartz, judge my vow. 0123456789";
    let t = Instant::now();
    let f16 = tx.font(FontStyle::Regular, 16.0);
    let mut c = gfx::Canvas::new(&mut buf, w, h);
    c.fill_rect(Rect::new(0, 0, w as i32, h as i32), bg);
    let lh = tx.metrics(f16).height;
    for i in 0..40 {
        let r = tx.shape(f16, body);
        tx.draw(&mut c, &r, 0..r.glyphs.len(), 10.0 + i as f32 * 0.25, 20.0 + i as f32 * lh, fg);
    }
    println!("first screen (40 lines, 16 px, cold cache incl. face load): {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
    let t = Instant::now();
    for i in 0..40 {
        let r = tx.shape(f16, body);
        tx.draw(&mut c, &r, 0..r.glyphs.len(), 10.0, 20.0 + i as f32 * lh, fg);
    }
    println!("screen again (warm glyph cache): {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
    let t = Instant::now();
    let runs: Vec<_> = (0..40).map(|_| tx.shape(f16, body)).collect();
    let ts = t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    for (i, r) in runs.iter().enumerate() {
        tx.draw(&mut c, r, 0..r.glyphs.len(), 10.0, 20.0 + i as f32 * lh, fg);
    }
    let td = t.elapsed().as_secs_f64() * 1e3;
    let n: usize = runs.iter().map(|r| r.glyphs.len()).sum();
    println!("split: shape {ts:.2} ms, draw {td:.2} ms for {n} glyphs");

    // Load fallbacks and wait for them.
    let wk = Arc::new(CvWaker(Mutex::new(false), Condvar::new()));
    let t = Instant::now();
    tx.start_fallbacks(wk.clone());
    {
        let mut g = wk.0.lock().unwrap();
        while !*g {
            g = wk.1.wait(g).unwrap();
        }
    }
    let changed = tx.poll_fallbacks();
    println!("fallbacks: {:.1} ms, changed={changed}", t.elapsed().as_secs_f64() * 1e3);

    if std::env::var_os("DEMO_DEBUG").is_some() {
        let f = tx.font(FontStyle::Regular, 16.0);
        for g in &tx.shape(f, "a👨\u{200d}👩\u{200d}👧b").glyphs {
            println!("{g:?}");
        }
    }
    c.fill_rect(Rect::new(0, 0, w as i32, h as i32), bg);
    let lines: &[(FontStyle, f32, &str)] = &[
        (FontStyle::Bold, 32.0, "Heading One: mded"),
        (FontStyle::Bold, 24.0, "Heading Two with Bold"),
        (FontStyle::Regular, 16.0, "Regular 16 px: The quick brown fox jumps over the lazy dog."),
        (FontStyle::Bold, 16.0, "Bold 16 px: The quick brown fox jumps over the lazy dog."),
        (FontStyle::Italic, 16.0, "Italic 16 px: The quick brown fox jumps over the lazy dog."),
        (FontStyle::BoldItalic, 16.0, "Bold italic 16 px: The quick brown fox jumps over the lazy dog."),
        (FontStyle::Mono, 15.0, "fn main() { println!(\"mono 15 px {}\", 0x1f + 'a' as u32); } // ->"),
        (FontStyle::MonoBold, 15.0, "MonoBold: let x: Vec<u8> = vec![0; 16];"),
        (FontStyle::Regular, 16.0, "Emoji: 😀 🎉 👍🏽 ❤️ 🇸🇪 👨‍👩‍👧 done"),
        (FontStyle::Regular, 16.0, "CJK: 日本語のテキスト 中文 한국어 mixed with Latin"),
        (FontStyle::Regular, 16.0, "Arrows & symbols: → ← ↑ ↓ ⇒ ✓ ✗ • ◦ ▪ ★ ∑ ∞ ≠ ≤ ≥ © ™ “quotes” — dash"),
        (FontStyle::Regular, 16.0, "Ligatures: office affine fluffy; accents: café naïve Ångström ç ñ"),
        (FontStyle::Regular, 13.0, "Small 13 px text for UI labels and status bar: Ln 12, Col 4  UTF-8"),
        (FontStyle::Regular, 20.0, "Large 20 px body: Hamburgefonstiv 1234567890"),
        (FontStyle::Regular, 16.0, "Unresolved: \u{10FFFD} (private use)"),
    ];
    let t = Instant::now();
    let mut y = 40.0;
    for &(st, px, s) in lines {
        let f = tx.font(st, px * 1.0);
        let m = tx.metrics(f);
        let r = tx.shape(f, s);
        tx.draw(&mut c, &r, 0..r.glyphs.len(), 20.0, y, fg);
        y += m.height + 8.0;
    }
    println!("demo lines (incl. fallback glyph raster): {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
    // Clip test: a box clipped half way.
    c.set_clip(Rect::new(20, y as i32 - 10, 200, 14));
    let f = tx.font(FontStyle::Regular, 16.0);
    let r = tx.shape(f, "Clipped text: only a slice is visible");
    tx.draw(&mut c, &r, 0..r.glyphs.len(), 20.0, y + 4.0, fg);
    c.reset_clip();

    let file = std::fs::File::create(&out).expect("create png");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&buf).unwrap();
    println!("wrote {out}");
}
