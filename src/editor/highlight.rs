//! Markdown syntax highlighting for the source editor: a small line-based lexer with
//! per-line start state (inside fenced code / html comment), recomputed lazily from the
//! first changed line. Owned by the `editor` builder.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Text,
    /// "#", "*", "_", "`", ">", list markers, fences, "[ ]".
    Marker,
    Heading,
    Emph,
    Strong,
    Code,
    Link,
    Url,
    Quote,
    Html,
}

/// Line state carried from one line to the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct LineState {
    /// Inside a fenced code block opened with this fence char and length (0 = no).
    pub fence: (u8, u8),
    pub html_comment: bool,
}

type Out = Vec<(Range<u32>, Tok)>;

/// Tokenize one line (no line break). Pushes (byte range in `line`, token) sorted and
/// non-overlapping into `out` (cleared first) and returns the state for the next line.
/// Plain text gets no token (gaps between tokens are Tok::Text).
pub fn line(line: &str, state: LineState, out: &mut Vec<(Range<u32>, Tok)>) -> LineState {
    out.clear();
    let b = line.as_bytes();
    let mut st = state;
    let mut pos = 0usize;

    if st.html_comment {
        match find(b, 0, b"-->") {
            Some(e) => {
                push(out, 0, e + 3, Tok::Html);
                st.html_comment = false;
                pos = e + 3;
                inline(line, pos, b.len(), Tok::Text, &mut st, out, 0);
                return st;
            }
            None => {
                push(out, 0, b.len(), Tok::Html);
                return st;
            }
        }
    }

    if st.fence.0 != 0 {
        let (fc, flen) = st.fence;
        let ind = lead_ws(b);
        let run = b[ind..].iter().take_while(|&&c| c == fc).count();
        if run >= flen as usize && blank(&b[ind + run..]) {
            push(out, ind, ind + run, Tok::Marker);
            st.fence = (0, 0);
        } else if !b.is_empty() {
            push(out, 0, b.len(), Tok::Code);
        }
        return st;
    }

    // Block quote markers: "> > text".
    let mut base = Tok::Text;
    loop {
        let ind = pos + lead_ws(&b[pos..]).min(3);
        if b.get(ind) == Some(&b'>') {
            push(out, ind, ind + 1, Tok::Marker);
            pos = ind + 1;
            if b.get(pos) == Some(&b' ') {
                pos += 1;
            }
            base = Tok::Quote;
        } else {
            break;
        }
    }

    let ind = pos + lead_ws(&b[pos..]);
    let rest = &b[ind..];

    // Fence opening (any indentation, like md::prefix_cut).
    if let Some(&c) = rest.first().filter(|&&c| c == b'`' || c == b'~') {
        let run = rest.iter().take_while(|&&x| x == c).count();
        if run >= 3 && (c == b'~' || !rest[run..].contains(&b'`')) {
            push(out, ind, ind + run, Tok::Marker);
            let info = ind + run + lead_ws(&rest[run..]);
            if info < b.len() {
                push(out, info, b.len(), Tok::Code);
            }
            st.fence = (c, run.min(255) as u8);
            return st;
        }
    }

    // Indented 4+ spaces outside a list context are code blocks, but list item bodies
    // look the same; keep lexing inline (matches most editors).
    if ind - pos <= 3 {
        // ATX heading.
        let hashes = rest.iter().take_while(|&&c| c == b'#').count();
        if (1..=6).contains(&hashes) && (rest.len() == hashes || rest[hashes] == b' ' || rest[hashes] == b'\t') {
            push(out, ind, ind + hashes, Tok::Marker);
            // Optional closing sequence of '#'.
            let mut end = b.len();
            while end > ind + hashes && (b[end - 1] == b' ' || b[end - 1] == b'\t') {
                end -= 1;
            }
            let mut close = end;
            while close > ind + hashes && b[close - 1] == b'#' {
                close -= 1;
            }
            let text_end = if close < end && close > ind + hashes && (b[close - 1] == b' ' || b[close - 1] == b'\t') {
                close
            } else {
                end
            };
            let t0 = ind + hashes + lead_ws(&b[ind + hashes..]);
            if t0 < text_end {
                push(out, t0, text_end, Tok::Heading);
            }
            if text_end < end {
                push(out, close, end, Tok::Marker);
            }
            return st;
        }
        // Setext underline or thematic break: only '=' / '-' / '*' / '_' (and spaces).
        if let Some(&c) = rest.first().filter(|&&c| matches!(c, b'=' | b'-' | b'*' | b'_')) {
            let n = rest.iter().filter(|&&x| x == c).count();
            let only = rest.iter().all(|&x| x == c || x == b' ' || x == b'\t');
            let setext = c == b'=' || c == b'-';
            let no_inner_space = rest.iter().rposition(|&x| x == c).is_some_and(|last| !rest[..last].contains(&b' '));
            if only && ((n >= 3) || (setext && no_inner_space)) {
                push(out, ind, b.len(), Tok::Marker);
                return st;
            }
        }
    }

    // List marker: "-", "*", "+", "1.", "1)".
    let mut p = ind;
    let mut list = false;
    if let Some(&c) = b.get(p) {
        if (c == b'-' || c == b'*' || c == b'+') && b.get(p + 1).is_none_or(|&x| x == b' ' || x == b'\t') {
            push(out, p, p + 1, Tok::Marker);
            p += 1;
            list = true;
        } else if c.is_ascii_digit() {
            let d = b[p..].iter().take_while(|x| x.is_ascii_digit()).count();
            if d <= 9 {
                if let Some(&m) = b.get(p + d) {
                    if (m == b'.' || m == b')') && b.get(p + d + 1).is_none_or(|&x| x == b' ' || x == b'\t') {
                        push(out, p, p + d + 1, Tok::Marker);
                        p += d + 1;
                        list = true;
                    }
                }
            }
        }
    }
    if list {
        p += lead_ws(&b[p..]);
        // Task box "[ ]" / "[x]".
        if b.len() >= p + 3
            && b[p] == b'['
            && matches!(b[p + 1], b' ' | b'x' | b'X')
            && b[p + 2] == b']'
            && b.get(p + 3).is_none_or(|&x| x == b' ' || x == b'\t')
        {
            push(out, p, p + 3, Tok::Marker);
            p += 3;
        }
    }
    inline(line, p, b.len(), base, &mut st, out, 0);
    st
}

/// State after `line` without producing tokens. Fast path: a line without '`', '~', '<'
/// or '-' cannot change the state.
pub fn next_state(line: &str, state: LineState, scratch: &mut Vec<(Range<u32>, Tok)>) -> LineState {
    if state == LineState::default() && memchr::memchr3(b'`', b'~', b'<', line.as_bytes()).is_none() {
        return state;
    }
    if state.html_comment && memchr::memchr(b'>', line.as_bytes()).is_none() {
        return state;
    }
    self::line(line, state, scratch)
}

/// Inline tokens of `s[a..e]`. `base` colors plain text (Quote inside quotes, Emph/Strong
/// inside emphasis). May open an html comment that continues on the next line.
fn inline(s: &str, a: usize, e: usize, base: Tok, st: &mut LineState, out: &mut Out, depth: u8) {
    let b = s.as_bytes();
    let mut i = a;
    // Start of the current plain-text run.
    let mut plain = a;
    let flush = |out: &mut Out, from: usize, to: usize| {
        if base != Tok::Text && from < to {
            push(out, from, to, base);
        }
    };
    while i < e {
        let c = b[i];
        match c {
            b'\\' => {
                // Skip the escaped char whole so `i` stays on a char boundary.
                i += 1 + s[i + 1..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            b'`' => {
                let n = b[i..e].iter().take_while(|&&x| x == b'`').count();
                if let Some(close) = find_run(b, i + n, e, b'`', n) {
                    flush(out, plain, i);
                    push(out, i, close + n, Tok::Code);
                    i = close + n;
                    plain = i;
                } else {
                    i += n;
                }
                continue;
            }
            b'*' | b'_' => {
                let n = b[i..e].iter().take_while(|&&x| x == c).count();
                let prev = if i > 0 { prev_char(s, i) } else { ' ' };
                let next = s[i + n..].chars().next().unwrap_or(' ');
                let opens = !next.is_whitespace() && (c == b'*' || !prev.is_alphanumeric());
                if opens && depth < 3 {
                    let k = n.min(2);
                    if let Some(close) = find_closer(s, i + k, e, c, k) {
                        flush(out, plain, i);
                        let tok = if k == 2 { Tok::Strong } else { Tok::Emph };
                        push(out, i, i + k, Tok::Marker);
                        inline(s, i + k, close, tok, st, out, depth + 1);
                        push(out, close, close + k, Tok::Marker);
                        i = close + k;
                        plain = i;
                        continue;
                    }
                }
                i += n;
                continue;
            }
            b'!' | b'[' => {
                let lb = if c == b'!' { i + 1 } else { i };
                if b.get(lb) == Some(&b'[') {
                    if let Some(rb) = match_bracket(b, lb, e, b'[', b']') {
                        if b.get(rb + 1) == Some(&b'(') {
                            if let Some(rp) = match_bracket(b, rb + 1, e, b'(', b')') {
                                flush(out, plain, i);
                                push(out, i, lb + 1, Tok::Marker);
                                if lb + 1 < rb {
                                    inline(s, lb + 1, rb, Tok::Link, st, out, depth + 1);
                                }
                                push(out, rb, rb + 2, Tok::Marker);
                                if rb + 2 < rp {
                                    push(out, rb + 2, rp, Tok::Url);
                                }
                                push(out, rp, rp + 1, Tok::Marker);
                                i = rp + 1;
                                plain = i;
                                continue;
                            }
                        } else if b.get(rb + 1) == Some(&b'[') {
                            if let Some(rr) = match_bracket(b, rb + 1, e, b'[', b']') {
                                // Reference link [text][ref].
                                flush(out, plain, i);
                                push(out, i, lb + 1, Tok::Marker);
                                if lb + 1 < rb {
                                    push(out, lb + 1, rb, Tok::Link);
                                }
                                push(out, rb, rr + 1, Tok::Marker);
                                i = rr + 1;
                                plain = i;
                                continue;
                            }
                        }
                    }
                }
                i += 1;
                continue;
            }
            b'<' => {
                if b[i..e].starts_with(b"<!--") {
                    flush(out, plain, i);
                    match find(b, i + 4, b"-->") {
                        Some(x) if x + 3 <= e => {
                            push(out, i, x + 3, Tok::Html);
                            i = x + 3;
                        }
                        _ => {
                            push(out, i, e, Tok::Html);
                            st.html_comment = true;
                            i = e;
                        }
                    }
                    plain = i;
                    continue;
                }
                if let Some(gt) = memchr::memchr(b'>', &b[i + 1..e]).map(|x| i + 1 + x) {
                    let inner = &b[i + 1..gt];
                    if is_autolink(inner) {
                        flush(out, plain, i);
                        push(out, i, i + 1, Tok::Marker);
                        push(out, i + 1, gt, Tok::Url);
                        push(out, gt, gt + 1, Tok::Marker);
                        i = gt + 1;
                        plain = i;
                        continue;
                    }
                    if is_tag(inner) {
                        flush(out, plain, i);
                        push(out, i, gt + 1, Tok::Html);
                        i = gt + 1;
                        plain = i;
                        continue;
                    }
                }
                i += 1;
                continue;
            }
            b'h' if b[i..e].starts_with(b"http://") || b[i..e].starts_with(b"https://") => {
                let ok_before = i == 0 || !b[i - 1].is_ascii_alphanumeric();
                if ok_before {
                    let mut j = i;
                    while j < e && !b[j].is_ascii_whitespace() && b[j] != b'<' && b[j] != b'>' {
                        j += 1;
                    }
                    while j > i && matches!(b[j - 1], b'.' | b',' | b';' | b':' | b'!' | b'?' | b')' | b'*' | b'_' | b'"' | b'\'') {
                        j -= 1;
                    }
                    flush(out, plain, i);
                    push(out, i, j, Tok::Url);
                    i = j;
                    plain = i;
                    continue;
                }
                i += 1;
                continue;
            }
            _ => {
                i += 1;
            }
        }
    }
    flush(out, plain, e);
}

/// Push a token, merging with the previous one when adjacent and equal.
fn push(out: &mut Out, a: usize, e: usize, t: Tok) {
    if a >= e {
        return;
    }
    if let Some((r, lt)) = out.last_mut() {
        if *lt == t && r.end as usize == a {
            r.end = e as u32;
            return;
        }
    }
    out.push((a as u32..e as u32, t));
}

fn lead_ws(b: &[u8]) -> usize {
    b.iter().take_while(|&&c| c == b' ' || c == b'\t').count()
}

fn blank(b: &[u8]) -> bool {
    b.iter().all(|&c| c == b' ' || c == b'\t')
}

fn find(b: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    if from > b.len() {
        return None;
    }
    memchr::memmem::find(&b[from..], pat).map(|x| from + x)
}

fn prev_char(s: &str, i: usize) -> char {
    s[..i].chars().next_back().unwrap_or(' ')
}

/// Start of a run of exactly `n` `c` bytes in b[from..e].
fn find_run(b: &[u8], from: usize, e: usize, c: u8, n: usize) -> Option<usize> {
    let mut i = from;
    while i < e {
        if b[i] == c {
            let r = b[i..e].iter().take_while(|&&x| x == c).count();
            if r == n {
                return Some(i);
            }
            i += r;
        } else {
            i += 1;
        }
    }
    None
}

/// Closing emphasis delimiter: `k` `c` chars preceded by non-whitespace (and for '_' not
/// followed by a letter). Code spans are skipped.
fn find_closer(s: &str, from: usize, e: usize, c: u8, k: usize) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = from;
    while i < e {
        let x = b[i];
        if x == b'\\' {
            i += 2;
            continue;
        }
        if x == b'`' {
            let n = b[i..e].iter().take_while(|&&y| y == b'`').count();
            match find_run(b, i + n, e, b'`', n) {
                Some(cl) => i = cl + n,
                None => i += n,
            }
            continue;
        }
        if x == c {
            let n = b[i..e].iter().take_while(|&&y| y == c).count();
            let prev = prev_char(s, i);
            let next = s[i + n..].chars().next().unwrap_or(' ');
            let closes = i > from && !prev.is_whitespace() && (c == b'*' || !next.is_alphanumeric());
            if closes && n >= k && (k == 2 || n != 2) {
                // For a single '*', a "**" run belongs to strong text: skip it.
                return Some(i + n - k);
            }
            i += n;
            continue;
        }
        i += 1;
    }
    None
}

/// Matching close bracket for the open one at `o` (nesting, escapes).
fn match_bracket(b: &[u8], o: usize, e: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 0i32;
    let mut i = o;
    while i < e {
        let c = b[i];
        if c == b'\\' {
            i += 2;
            continue;
        }
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn is_autolink(inner: &[u8]) -> bool {
    if inner.is_empty() || inner.iter().any(|c| c.is_ascii_whitespace() || *c == b'<') {
        return false;
    }
    let scheme = inner.iter().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-')).count();
    let uri = (2..=32).contains(&scheme) && inner.get(scheme) == Some(&b':') && inner[0].is_ascii_alphabetic();
    let email = inner.contains(&b'@') && !inner.contains(&b':') && !inner.starts_with(b"@");
    uri || email
}

fn is_tag(inner: &[u8]) -> bool {
    let t = inner.strip_prefix(b"/").unwrap_or(inner);
    let t = t.strip_prefix(b"!").unwrap_or(t);
    t.first().is_some_and(|c| c.is_ascii_alphabetic())
        && t.iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'-').count() > 0
        && !inner.contains(&b'\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str, st: LineState) -> (Vec<(String, Tok)>, LineState) {
        let mut out = Vec::new();
        let n = line(s, st, &mut out);
        // Sorted and non-overlapping.
        for w in out.windows(2) {
            assert!(w[0].0.end <= w[1].0.start, "{s:?}: {out:?}");
        }
        (out.iter().map(|(r, t)| (s[r.start as usize..r.end as usize].to_owned(), *t)).collect(), n)
    }

    fn has(s: &str, piece: &str, t: Tok) {
        let (v, _) = toks(s, LineState::default());
        assert!(v.iter().any(|(p, k)| p == piece && *k == t), "{s:?}: want {piece:?} {t:?} in {v:?}");
    }

    #[test]
    fn headings_and_breaks() {
        has("## Title here ##", "##", Tok::Marker);
        has("## Title here ##", "Title here ", Tok::Heading);
        has("# x", "x", Tok::Heading);
        has("=====", "=====", Tok::Marker);
        has("---", "---", Tok::Marker);
        has("* * *", "* * *", Tok::Marker);
        let (v, _) = toks("#nope", LineState::default());
        assert!(v.is_empty());
    }

    #[test]
    fn inline_tokens() {
        let s = "a *em* and **strong** and _u_ `co*de*` [txt](http://x.y) <https://a.b> see https://q.r/s. <b>hi</b>";
        has(s, "em", Tok::Emph);
        has(s, "*", Tok::Marker);
        has(s, "strong", Tok::Strong);
        has(s, "**", Tok::Marker);
        has(s, "u", Tok::Emph);
        has(s, "`co*de*`", Tok::Code);
        has(s, "txt", Tok::Link);
        has(s, "http://x.y", Tok::Url);
        has(s, "](", Tok::Marker);
        has(s, "https://a.b", Tok::Url);
        has(s, "https://q.r/s", Tok::Url);
        has(s, "<b>", Tok::Html);
        has(s, "</b>", Tok::Html);
        // Intraword underscores are not emphasis.
        let (v, _) = toks("snake_case_name", LineState::default());
        assert!(v.is_empty(), "{v:?}");
        has("![alt](img.png)", "![", Tok::Marker);
        has("![alt](img.png)", "img.png", Tok::Url);
        has("[a][ref]", "a", Tok::Link);
    }

    #[test]
    fn quotes_lists_tasks() {
        has("> quoted *x*", ">", Tok::Marker);
        has("> quoted *x*", "quoted ", Tok::Quote);
        has("> quoted *x*", "x", Tok::Emph);
        has("- item", "-", Tok::Marker);
        has("  * item", "*", Tok::Marker);
        has("+ item", "+", Tok::Marker);
        has("12. item", "12.", Tok::Marker);
        has("3) item", "3)", Tok::Marker);
        has("- [ ] open", "[ ]", Tok::Marker);
        has("- [x] done", "[x]", Tok::Marker);
        has("> - [X] q", "[X]", Tok::Marker);
    }

    #[test]
    fn fences_span_lines() {
        let (v, st) = toks("```rust", LineState::default());
        assert_eq!(v, vec![("```".to_owned(), Tok::Marker), ("rust".to_owned(), Tok::Code)]);
        assert_eq!(st.fence, (b'`', 3));
        let (v, st2) = toks("let x = *y*; # not a heading", st);
        assert_eq!(v, vec![("let x = *y*; # not a heading".to_owned(), Tok::Code)]);
        assert_eq!(st2, st);
        // A shorter fence does not close.
        let (_, st3) = toks("``", st2);
        assert_eq!(st3, st);
        let (v, st4) = toks("````", st3);
        assert_eq!(v, vec![("````".to_owned(), Tok::Marker)]);
        assert_eq!(st4, LineState::default());
        // Tilde fences, closed only by tildes.
        let (_, t) = toks("~~~~ info", LineState::default());
        assert_eq!(t.fence, (b'~', 4));
        assert_eq!(toks("```", t).1, t);
        assert_eq!(toks("~~~~~", t).1, LineState::default());
        assert_eq!(next_state("```", LineState::default(), &mut Vec::new()).fence, (b'`', 3));
    }

    #[test]
    fn comments_span_lines() {
        let (v, st) = toks("text <!-- start", LineState::default());
        assert_eq!(v, vec![("<!-- start".to_owned(), Tok::Html)]);
        assert!(st.html_comment);
        let (v, st) = toks("middle *x*", st);
        assert_eq!(v, vec![("middle *x*".to_owned(), Tok::Html)]);
        assert!(st.html_comment);
        assert!(next_state("still", st, &mut Vec::new()).html_comment);
        let (v, st) = toks("end --> *after*", st);
        assert_eq!(v[0], ("end -->".to_owned(), Tok::Html));
        assert!(v.contains(&("after".to_owned(), Tok::Emph)));
        assert!(!st.html_comment);
        let (_, st) = toks("<!-- one line -->", LineState::default());
        assert!(!st.html_comment);
    }
}
