//! Unit tests for the markdown flattener.

use super::*;
use crate::api::{BlockKind as K, Task};

/// Check the invariants every Doc must hold.
fn check(src: &str, doc: &Doc) {
    let mut prev = 0;
    for b in &doc.blocks {
        assert!(b.src.start >= prev, "block src not monotonic: {b:?}");
        assert!(b.src.start <= b.src.end && b.src.end as usize <= src.len());
        prev = b.src.start;
        let mut pos = 0;
        for s in &b.spans {
            assert_eq!(s.text.start, pos, "spans must cover text: {b:?}");
            assert!(s.text.end > s.text.start, "empty span: {b:?}");
            pos = s.text.end;
            if s.src != u32::MAX {
                assert!(
                    s.src >= b.src.start && s.src <= b.src.end,
                    "span src {} outside block {:?}: {b:?}",
                    s.src,
                    b.src
                );
            }
        }
        assert_eq!(pos as usize, b.text.len(), "spans must cover text: {b:?}");
    }
}

fn p(src: &str) -> Doc {
    let d = parse(src, false);
    check(src, &d);
    d
}

fn texts(d: &Doc) -> Vec<&str> {
    d.blocks.iter().map(|b| b.text.as_str()).collect()
}

/// Text of the span starting at byte `at` of block `b`.
fn span_at<'a>(b: &'a Block, at: u32) -> &'a Span {
    b.spans.iter().find(|s| s.text.start <= at && at < s.text.end).unwrap()
}

#[test]
fn empty_doc() {
    let d = p("");
    assert!(d.blocks.is_empty());
    assert_eq!(block_at_src(&d, 0), 0);
    assert_eq!(prefix_cut("", 10), 0);
}

#[test]
fn no_trailing_newline() {
    let d = p("# Title\n\nlast line");
    assert_eq!(texts(&d), ["Title", "last line"]);
    assert_eq!(d.blocks[1].src, 9..18);
    assert_eq!(d.outline.len(), 1);
    assert_eq!(d.outline[0].title, "Title");
    assert_eq!(d.outline[0].level, 1);
}

#[test]
fn styles_and_merge() {
    let src = "a **b *c*** ~~d~~ `e` f";
    let d = p(src);
    let b = &d.blocks[0];
    assert_eq!(b.text, "a b c d e f");
    assert_eq!(span_at(b, 0).style, 0);
    assert_eq!(span_at(b, 2).style, st::BOLD);
    assert_eq!(span_at(b, 4).style, st::BOLD | st::ITALIC);
    assert_eq!(span_at(b, 6).style, st::STRIKE);
    let e = span_at(b, 8);
    assert_eq!(e.style, st::CODE);
    assert_eq!(&src[e.src as usize..e.src as usize + 1], "e");
    // "a " is one merged span.
    assert_eq!(b.spans[0].text, 0..2);
    for s in &b.spans {
        if s.src != u32::MAX {
            let t = &b.text[s.text.start as usize..s.text.end as usize];
            assert_eq!(&src[s.src as usize..s.src as usize + t.len()], t);
        }
    }
}

#[test]
fn nested_loose_lists() {
    let src = "- a\n\n  more a\n\n  - b\n\n    - c\n\n- d\n";
    let d = p(src);
    assert_eq!(texts(&d), ["a", "more a", "b", "c", "d"]);
    let m: Vec<_> = d.blocks.iter().map(|b| (b.list, b.marker.as_str(), b.cont)).collect();
    assert_eq!(
        m,
        [(1, "•", false), (1, "", true), (2, "◦", false), (3, "▪", false), (1, "•", false)]
    );
}

#[test]
fn tight_list_text_in_item() {
    let d = p("- one\n- two\n  - nested\n- three\n");
    assert_eq!(texts(&d), ["one", "two", "nested", "three"]);
    assert!(d.blocks.iter().all(|b| b.kind == K::Para));
    assert_eq!(d.blocks[2].list, 2);
    assert_eq!(d.blocks[1].src, 8..11);
}

#[test]
fn tasks_tight_and_loose() {
    let src = "- [ ] open\n- [x] done\n\n1. [X] loose\n\n   para\n";
    let d = p(src);
    assert_eq!(texts(&d), ["open", "done", "loose", "para"]);
    assert_eq!(d.blocks[0].task, Task::Open);
    assert_eq!(d.blocks[1].task, Task::Done);
    assert_eq!(d.blocks[2].task, Task::Done);
    assert_eq!(d.blocks[3].task, Task::None);
    assert!(d.blocks[3].cont);
    for b in &d.blocks[..3] {
        assert_eq!(b.marker, "");
        let c = src.as_bytes()[b.task_src as usize];
        assert!(c == b' ' || c == b'x' || c == b'X');
        assert_eq!(src.as_bytes()[b.task_src as usize - 1], b'[');
    }
}

#[test]
fn ordered_start_7() {
    let d = p("7. a\n8. b\n9. c\n");
    let m: Vec<_> = d.blocks.iter().map(|b| b.marker.as_str()).collect();
    assert_eq!(m, ["7.", "8.", "9."]);
}

#[test]
fn quote_containing_list() {
    let d = p("> intro\n>\n> - x\n> - y\n\nafter\n");
    let m: Vec<_> = d.blocks.iter().map(|b| (b.text.as_str(), b.quote, b.list)).collect();
    assert_eq!(m, [("intro", 1, 0), ("x", 1, 1), ("y", 1, 1), ("after", 0, 0)]);
}

#[test]
fn table_with_code_and_escaped_pipe() {
    let src = "| a | `b\\|c` |\n|---|---|\n| &amp; | x \\| y |\n";
    let d = p(src);
    assert_eq!(d.blocks.len(), 2);
    assert_eq!(d.blocks[0].kind, K::TableRow { head: true });
    assert_eq!(d.blocks[0].text, "a\tb|c");
    assert_eq!(d.blocks[1].kind, K::TableRow { head: false });
    assert_eq!(d.blocks[1].text, "&\tx | y");
    assert_eq!(span_at(&d.blocks[0], 2).style, st::CODE);
}

#[test]
fn entities() {
    let src = "a &copy; &#x2192; &amp; b";
    let d = p(src);
    assert_eq!(d.blocks[0].text, "a © → & b");
}

#[test]
fn code_fence_inside_list() {
    let src = "1. item\n\n   ```rust extra\n   let x = 1;\n\n   y\n   ```\n2. next\n";
    let d = p(src);
    assert_eq!(texts(&d), ["item", "let x = 1;\n\ny", "next"]);
    let c = &d.blocks[1];
    assert_eq!(c.kind, K::Code);
    assert_eq!(c.lang, "rust");
    assert!(c.cont);
    assert_eq!(c.list, 1);
    assert_eq!(d.blocks[2].marker, "2.");
}

#[test]
fn indented_code_strips_one_newline() {
    let d = p("    a\n    b\n\npara\n");
    assert_eq!(texts(&d), ["a\nb", "para"]);
    assert_eq!(d.blocks[0].lang, "");
}

#[test]
fn hard_breaks() {
    let d = p("one  \ntwo\\\nthree\nfour\n");
    assert_eq!(d.blocks[0].text, "one\ntwo\nthree four");
}

#[test]
fn link_titles_and_autolinks() {
    let src = "[x](http://a.example \"Title\") <https://b.example> [r][ref]\n\n[ref]: /c 'T'\n";
    let d = p(src);
    assert_eq!(d.links, ["http://a.example", "https://b.example", "/c"]);
    let b = &d.blocks[0];
    assert_eq!(b.text, "x https://b.example r");
    let s = span_at(b, 0);
    assert_eq!((s.style, s.target), (st::LINK, 0));
    let s = span_at(b, 3);
    assert_eq!((s.style, s.target), (st::LINK, 1));
    assert_eq!(span_at(b, b.text.len() as u32 - 1).target, 2);
    assert_eq!(span_at(b, 1).target, u32::MAX);
}

#[test]
fn images() {
    let d = p("see ![alt *text*](img/a.png \"t\") ok\n");
    assert_eq!(d.images, ["img/a.png"]);
    let b = &d.blocks[0];
    assert_eq!(b.text, "see alt text ok");
    let s = span_at(b, 4);
    assert_eq!((s.style, s.target), (st::IMG, 0));
    assert_eq!(span_at(b, 9).style, st::IMG | st::ITALIC);
}

#[test]
fn html_blocks_and_inline() {
    let d = p("<div>\nhi\n</div>\n\ntext <b>x</b>\n");
    assert_eq!(d.blocks[0].kind, K::Html);
    assert_eq!(d.blocks[0].text, "<div>\nhi\n</div>");
    let b = &d.blocks[1];
    assert_eq!(b.text, "text <b>x</b>");
    assert_eq!(span_at(b, 5).style, st::HTML);
    assert_eq!(span_at(b, 8).style, 0);
}

#[test]
fn crlf() {
    let src = "# H\r\n\r\npara one\r\nline two\r\n\r\n```\r\ncode\r\nmore\r\n```\r\n";
    let d = p(src);
    assert_eq!(texts(&d), ["H", "para one line two", "code\nmore"]);
}

#[test]
fn footnotes() {
    let src = "Text[^n] and[^m].\n\n[^m]: Em.\n[^n]: En.\n";
    let d = p(src);
    assert_eq!(d.blocks[0].text, "Text[1] and[2].");
    assert_eq!(span_at(&d.blocks[0], 4).src, u32::MAX);
    assert_eq!(d.blocks[1].text, "[2] Em.");
    assert_eq!(d.blocks[2].text, "[1] En.");
}

#[test]
fn rules_and_headings() {
    let d = p("---\n\n## Two\n\nSetext\n======\n");
    assert_eq!(d.blocks[0].kind, K::Rule);
    assert_eq!(d.blocks[1].kind, K::Heading(2));
    assert_eq!(d.blocks[2].kind, K::Heading(1));
    assert_eq!(d.outline.len(), 2);
    assert_eq!(d.outline[1].block, 2);
}

#[test]
fn block_at_src_lookup() {
    let src = "a\n\nb\n\nc\n";
    let d = p(src);
    assert_eq!(block_at_src(&d, 0), 0);
    assert_eq!(block_at_src(&d, 2), 0);
    assert_eq!(block_at_src(&d, 3), 1);
    assert_eq!(block_at_src(&d, 6), 2);
    assert_eq!(block_at_src(&d, 999), 2);
}

#[test]
fn prefix_cut_basic() {
    let src = "aaa\nbbb\n\nccc\n\nddd\n";
    assert_eq!(prefix_cut(src, 0), 9);
    assert_eq!(prefix_cut(src, 5), 9);
    assert_eq!(prefix_cut(src, 9), 14);
    assert_eq!(prefix_cut(src, 15), src.len());
    assert_eq!(prefix_cut(src, 1000), src.len());
}

#[test]
fn prefix_cut_never_inside_fence() {
    let src = "x\n\n```\na\n\nb\n```\n\nafter\n\n~~~~\n```\n\n~~~\n\n~~~~\n\nz\n";
    for want in 0..src.len() {
        let cut = prefix_cut(src, want);
        assert!(cut >= want.min(src.len()));
        assert!(cut == src.len() || src[..cut].ends_with('\n'));
        // The prefix must not leave a fence open: parsing it gives no code block that
        // runs to the end of the prefix without a closing fence.
        let pre = &src[..cut];
        let mut open = false;
        let mut fc = ' ';
        let mut fl = 0;
        for line in pre.lines() {
            let t = line.trim_start();
            let c = t.chars().next().unwrap_or(' ');
            let n = t.chars().take_while(|&x| x == c).count();
            if (c == '`' || c == '~') && n >= 3 {
                if !open {
                    open = true;
                    fc = c;
                    fl = n;
                } else if c == fc && n >= fl && t[n..].trim().is_empty() {
                    open = false;
                }
            }
        }
        assert!(!open, "cut {cut} for want {want} is inside a fence");
    }
    // Specific: the blank line inside the first fence is skipped.
    assert_eq!(prefix_cut(src, 4), 17);
}

#[test]
fn partial_flag_and_len() {
    let d = parse("a\n", true);
    assert!(d.partial);
    assert_eq!(d.src_len, 2);
}
