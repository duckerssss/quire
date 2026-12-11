//! Headless test of the rendered view: draws sample.md and bible.md into PNGs and times
//! the first draw, 50 page-downs and a prefix -> full document swap.
//!
//! cargo run --release --example view_demo -- [OUT_DIR]

#![allow(dead_code)]

// Pull the app modules in by path. The inline module makes nested `mod` lines inside
// view.rs and text/mod.rs resolve next to their files.
#[path = "../src"]
mod app {
    pub mod api;
    pub mod config;
    pub mod gfx;
    pub mod md;
    pub mod text;
    pub mod theme;
    pub mod util;
    pub mod view;
}
use app::{api, config, gfx, md, text, theme, util, view};

use api::Rect;
use std::time::Instant;
use view::{View, ViewOpts};

fn opts(light: bool, scale: f32) -> ViewOpts {
    ViewOpts {
        scale,
        font_px: 16.0,
        max_width: 760.0,
        line_spacing: 1.5,
        theme: if light { theme::light() } else { theme::dark() },
        block_spacing: 1.0,
        margin: 32.0,
    }
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

struct Shot {
    w: u32,
    h: u32,
    buf: Vec<u8>,
}

impl Shot {
    fn new(w: u32, h: u32) -> Shot {
        Shot { w, h, buf: vec![0; (w * h * 4) as usize] }
    }
    fn draw(&mut self, v: &mut View, t: &mut text::Text) -> f64 {
        let t0 = Instant::now();
        let mut c = gfx::Canvas::new(&mut self.buf, self.w, self.h);
        v.draw(t, &mut c, Rect::new(0, 0, self.w as i32, self.h as i32));
        ms(t0)
    }
    fn save(&self, dir: &str, name: &str) {
        let p = format!("{dir}/{name}");
        util::write_png(std::path::Path::new(&p), &self.buf, self.w, self.h).expect("png");
        println!("  wrote {p}");
    }
}

fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "/tmp".into());
    let root = env!("CARGO_MANIFEST_DIR");
    let t0 = Instant::now();
    let mut t = text::Text::new(None, None).expect("fonts");
    println!("fonts: {:.2} ms", ms(t0));
    let (w, h) = (900u32, 1000u32);

    // sample.md, dark and light, plus a 2x render.
    let sample = std::fs::read_to_string(format!("{root}/sample.md")).expect("sample.md");
    let extra = std::fs::read_to_string(format!("{dir}/demo.md")).unwrap_or_default();
    for (name, src) in [("sample", &sample), ("demo", &extra)] {
        if src.is_empty() {
            continue;
        }
        for light in [false, true] {
            let mut v = View::new(opts(light, 1.0));
            v.set_doc(md::parse(src, false), false);
            v.resize(w, h);
            let mut s = Shot::new(w, h);
            let d = s.draw(&mut v, &mut t);
            let d2 = s.draw(&mut v, &mut t);
            println!("{name} {}: first draw {d:.2} ms, redraw {d2:.2} ms", if light { "light" } else { "dark" });
            s.save(&dir, &format!("view_{name}_{}.png", if light { "light" } else { "dark" }));
            if !light {
                v.page(1);
                s.draw(&mut v, &mut t);
                s.save(&dir, &format!("view_{name}_page2.png"));
            }
        }
    }
    if !extra.is_empty() {
        let mut v = View::new(opts(false, 2.0));
        v.set_doc(md::parse(&extra, false), false);
        v.resize(w * 2, h * 2);
        let mut s = Shot::new(w * 2, h * 2);
        s.draw(&mut v, &mut t);
        s.save(&dir, "view_demo_2x.png");
        // Selection + hit testing smoke test.
        v.press(&mut t, 400.0, 300.0, 1, false);
        v.motion(&mut t, 900.0, 700.0, true);
        v.release(900.0, 700.0);
        println!("selection: {:?}", v.selection().map(|s| s.chars().take(80).collect::<String>()));
        println!("src_at(400,300) = {}", v.src_at(400.0, 300.0));
        s.draw(&mut v, &mut t);
        s.save(&dir, "view_demo_sel.png");
    }

    // bible.md: prefix first frame, swap to the full parse, page down 50 times.
    let bible = std::fs::read_to_string(format!("{root}/bible.md")).expect("bible.md");
    let t1 = Instant::now();
    let cut = md::prefix_cut(&bible, 16 * 1024);
    let doc = md::parse(&bible[..cut], true);
    let t_parse = ms(t1);
    let t2 = Instant::now();
    let mut v = View::new(opts(false, 1.0));
    v.set_doc(doc, false);
    v.resize(w, h);
    let t_set = ms(t2);
    let mut s = Shot::new(w, h);
    if std::env::var_os("SPLIT").is_some() {
        let tl = Instant::now();
        let mut c = gfx::Canvas::new(&mut s.buf, w, h);
        v.draw(&mut t, &mut c, Rect::new(0, h as i32 - 1, 1, 1));
        println!("bible prefix layout only: {:.2} ms", ms(tl));
    }
    let d = s.draw(&mut v, &mut t);
    let d2 = s.draw(&mut v, &mut t);
    println!("bible prefix: parse {t_parse:.2} ms ({} blocks), set_doc {t_set:.3} ms, first draw {d:.2} ms, redraw {d2:.2} ms", v.doc().blocks.len());
    s.save(&dir, "view_bible_top.png");
    {
        let t9 = Instant::now();
        for _ in 0..50 { s.draw(&mut v, &mut t); }
        let per = ms(t9) / 50.0;
        let t9 = Instant::now();
        for _ in 0..50 {
            let mut c = gfx::Canvas::new(&mut s.buf, w, h);
            c.fill_rect(Rect::new(0, 0, w as i32, h as i32), api::Color::rgb(0x1e1e22));
        }
        println!("bible top steady redraw {per:.2} ms; full-screen fill {:.2} ms", ms(t9) / 50.0);
        s.draw(&mut v, &mut t);
    }
    let before = s.buf.clone();

    let t3 = Instant::now();
    let full = md::parse(&bible, false);
    let t_full = ms(t3);
    let t4 = Instant::now();
    v.set_doc(full, true);
    let t_swap = ms(t4);
    let d = s.draw(&mut v, &mut t);
    // Compare everything left of the scrollbar (the thumb shrinks: the doc got longer).
    let row = (w * 4) as usize;
    let keep = ((w - 16) * 4) as usize;
    let same = before.chunks(row).zip(s.buf.chunks(row)).all(|(a, b)| a[..keep] == b[..keep]);
    println!(
        "bible full: parse {t_full:.1} ms ({} blocks), set_doc {t_swap:.2} ms, redraw {d:.2} ms, identical after swap: {same}",
        v.doc().blocks.len()
    );

    let t5 = Instant::now();
    let mut worst: f64 = 0.0;
    for _ in 0..50 {
        v.page(1);
        worst = worst.max(s.draw(&mut v, &mut t));
    }
    println!("50 page-downs: total {:.2} ms, worst frame {worst:.2} ms, top_src {}", ms(t5), v.top_src());
    s.save(&dir, "view_bible_p50.png");
    let t6 = Instant::now();
    v.home_end(true);
    let d = s.draw(&mut v, &mut t);
    println!("end: {:.2} ms (draw {d:.2})", ms(t6));
    s.save(&dir, "view_bible_end.png");
    v.scroll(-3000.0);
    s.draw(&mut v, &mut t);
    s.save(&dir, "view_bible_up.png");
    v.scroll_to_src(bible.len() as u32 / 2);
    let d = s.draw(&mut v, &mut t);
    println!("scroll_to_src(middle): draw {d:.2} ms, top_src {}", v.top_src());
    s.save(&dir, "view_bible_mid.png");
}
