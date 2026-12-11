//! Times md::parse on bible.md: full parse, prefix cut and prefix parse.
//! Run: cargo run --release --example md_bench [FILE]

#[allow(dead_code)]
#[path = "../src/api.rs"]
mod api;
#[allow(dead_code)]
#[path = "../src/md.rs"]
mod md;

use std::time::Instant;

fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| "bible.md".to_owned());
    let src = std::fs::read_to_string(&path).expect("read input");
    let runs = 5;

    let mut best = f64::MAX;
    let mut blocks = 0;
    for _ in 0..runs {
        let t = Instant::now();
        let doc = md::parse(&src, false);
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
        blocks = doc.blocks.len();
    }
    println!("full parse: {best:.2} ms best of {runs}, {blocks} blocks, {} bytes", src.len());

    // Baseline: pulldown-cmark alone, events counted and dropped.
    let opts = pulldown_cmark::Options::ENABLE_TABLES
        | pulldown_cmark::Options::ENABLE_STRIKETHROUGH
        | pulldown_cmark::Options::ENABLE_TASKLISTS
        | pulldown_cmark::Options::ENABLE_FOOTNOTES;
    let mut best_raw = f64::MAX;
    let mut events = 0;
    for _ in 0..runs {
        let t = Instant::now();
        events = pulldown_cmark::Parser::new_ext(&src, opts).into_offset_iter().count();
        best_raw = best_raw.min(t.elapsed().as_secs_f64() * 1e3);
    }
    println!("pulldown-cmark alone: {best_raw:.2} ms, {events} events");

    let mut best_cut = f64::MAX;
    let mut best_parse = f64::MAX;
    let mut cut = 0;
    let mut pblocks = 0;
    for _ in 0..runs {
        let t = Instant::now();
        cut = md::prefix_cut(&src, 16 * 1024);
        best_cut = best_cut.min(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let doc = md::parse(&src[..cut], true);
        best_parse = best_parse.min(t.elapsed().as_secs_f64() * 1e3);
        pblocks = doc.blocks.len();
    }
    println!("prefix_cut(16 KB): {best_cut:.3} ms -> {cut} bytes");
    println!("prefix parse: {best_parse:.3} ms, {pblocks} blocks");
}
