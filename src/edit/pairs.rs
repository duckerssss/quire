//! Auto-pairs: brackets, quotes, backticks, emphasis markers. Owned by the `helpers` builder.

use super::{Change, Ed, TextSrc, apply, in_fence};
use crate::editor::{Editor, Sel};

/// Handle a typed char. Returns true if it did something other than plain insertion.
pub fn typed(ed: &mut Editor, ch: char) -> bool {
    typed_ed(ed, ch)
}

/// Backspace between an empty pair "(|)" deletes both. Returns true if handled.
pub fn backspace(ed: &mut Editor) -> bool {
    backspace_ed(ed)
}

fn closer(open: char) -> Option<char> {
    Some(match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '"' => '"',
        '`' => '`',
        '*' => '*',
        '_' => '_',
        '~' => '~',
        _ => return None,
    })
}

fn is_closer(c: char) -> bool {
    matches!(c, ')' | ']' | '}' | '"' | '`' | '\'')
}

pub fn typed_ed<E: Ed + ?Sized>(e: &mut E, ch: char) -> bool {
    match typed_change(e, e.sel(), ch) {
        Some(c) => {
            apply(e, &c);
            true
        }
        None => false,
    }
}

/// Pure part of `typed`: None = plain insertion.
pub fn typed_change<T: TextSrc + ?Sized>(t: &T, sel: Sel, ch: char) -> Option<Change> {
    let r = sel.range();
    let n = ch.len_utf8();
    if !r.is_empty() {
        // Wrap the selection and keep it selected.
        let close = closer(ch)?;
        let edits = vec![(r.start..r.start, ch.to_string()), (r.end..r.end, close.to_string())];
        let sel = Sel { anchor: sel.anchor + n, head: sel.head + n };
        return Some(Change { edits, sel });
    }
    let c = r.start;
    let next = t.char_at(c);
    let prev = t.char_before(c);
    // Step over the same closer.
    if is_closer(ch) && next == Some(ch) && ch != '\'' {
        return Some(Change { edits: vec![], sel: Sel::caret(c + n) });
    }
    let next_ok = next.is_none_or(|x| x.is_whitespace() || is_closer(x) || matches!(x, ',' | '.' | ';' | ':'));
    let pair = match ch {
        '(' | '[' | '{' => next_ok,
        '"' | '`' => {
            next_ok
                && !prev.is_some_and(|p| p.is_alphanumeric() || p == ch)
                && !in_fence(t, t.line_of(c))
        }
        _ => false,
    };
    if !pair {
        return None;
    }
    let close = closer(ch)?;
    Some(Change { edits: vec![(c..c, format!("{ch}{close}"))], sel: Sel::caret(c + n) })
}

pub fn backspace_ed<E: Ed + ?Sized>(e: &mut E) -> bool {
    let s = e.sel();
    if !s.is_empty() {
        return false;
    }
    let c = s.head;
    let (Some(p), Some(n)) = (e.char_before(c), e.char_at(c)) else { return false };
    if !matches!(p, '(' | '[' | '{' | '"' | '`') || closer(p) != Some(n) {
        return false;
    }
    let a = c - p.len_utf8();
    apply(e, &Change { edits: vec![(a..c + n.len_utf8(), String::new())], sel: Sel::caret(a) });
    true
}

#[cfg(test)]
mod tests {
    use super::super::mock::Mock;
    use super::super::{EditCfg, on_key_ed};
    use super::*;
    use crate::api::Key;

    /// Type `s` char by char; chars the helpers do not handle are inserted plainly.
    fn typ(m: &str, s: &str) -> String {
        let mut e = Mock::new(m);
        for ch in s.chars() {
            let st = ch.to_string();
            if !on_key_ed(&mut e, &EditCfg::default(), Key::Char(ch), 0, Some(&st)) {
                let r = e.sel.range();
                e.replace(r.clone(), &st);
                e.sel = Sel::caret(r.start + st.len());
            }
        }
        e.marked()
    }

    #[test]
    fn brackets() {
        assert_eq!(typ("a |", "("), "a (|)");
        assert_eq!(typ("|x", "("), "(|x");
        assert_eq!(typ("|)", "["), "[|])");
        assert_eq!(typ("|", "(a)"), "(a)|");
        assert_eq!(typ("|", "{[]}"), "{[]}|");
    }

    #[test]
    fn quotes_and_backticks() {
        assert_eq!(typ("say |", "\"hi\""), "say \"hi\"|");
        assert_eq!(typ("don|", "\""), "don\"|");
        assert_eq!(typ("|", "`"), "`|`");
        // Three backticks for a fence do not end up as four.
        assert_eq!(typ("|", "```"), "```|");
        assert_eq!(typ("```\n|\n```", "`"), "```\n`|\n```");
    }

    #[test]
    fn wrap_selection() {
        assert_eq!(typ("a «word» b", "("), "a («word») b");
        assert_eq!(typ("a «word» b", "*"), "a *«word»* b");
        assert_eq!(typ("a «word» b", "**"), "a **«word»** b");
        assert_eq!(typ("a «wörd» b", "~"), "a ~«wörd»~ b");
        assert_eq!(typ("a |b", "*"), "a *|b");
    }

    #[test]
    fn backspace_pair() {
        let mut e = Mock::new("a(|)b");
        assert!(on_key_ed(&mut e, &EditCfg::default(), Key::Backspace, 0, None));
        assert_eq!(e.marked(), "a|b");
        let mut e = Mock::new("a(|x)");
        assert!(!on_key_ed(&mut e, &EditCfg::default(), Key::Backspace, 0, None));
        let cfg = EditCfg { auto_pairs: false, ..EditCfg::default() };
        let mut e = Mock::new("(|)");
        assert!(!on_key_ed(&mut e, &cfg, Key::Backspace, 0, None));
        assert!(!on_key_ed(&mut e, &cfg, Key::Char('('), 0, Some("(")));
    }
}
