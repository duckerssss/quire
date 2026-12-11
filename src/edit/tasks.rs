//! Task checkboxes: toggle "[ ]" <-> "[x]" in the source. Used from the rendered view
//! (click on a checkbox) and from source mode (ToggleTask at the caret line).
//! Owned by the `helpers` builder.

use super::lists::parse_prefix;
use super::{Change, Ed, TextSrc, apply};
use crate::api::TextEdit;
use crate::editor::Editor;
use crate::editor::buffer::Buffer;
use std::ops::Range;

/// Toggle the checkbox whose ' ' or 'x' is at byte `task_src` (Block::task_src).
/// Returns the edit, or None if that byte is not a checkbox mark. One undo step.
pub fn toggle_at(buf: &mut Buffer, task_src: u32) -> Option<TextEdit> {
    let (r, s) = mark_toggle(buf, task_src as usize)?;
    buf.seal();
    buf.begin_group();
    let te = buf.replace(r, s);
    buf.end_group();
    buf.seal();
    Some(te)
}

/// Pure part of `toggle_at`: the one-byte replacement for the checkbox mark at `off`.
pub fn mark_toggle<T: TextSrc + ?Sized>(t: &T, off: usize) -> Option<(Range<usize>, &'static str)> {
    if off >= t.len() {
        return None;
    }
    let new = match t.char_at(off)? {
        ' ' => "x",
        'x' | 'X' => " ",
        _ => return None,
    };
    (t.char_before(off) == Some('[') && t.char_at(off + 1) == Some(']')).then_some((off..off + 1, new))
}

/// Toggle the task on the caret line. Returns false if the line has no checkbox.
pub fn toggle_caret_line(ed: &mut Editor) -> bool {
    toggle_caret_line_ed(ed)
}

pub fn toggle_caret_line_ed<E: Ed + ?Sized>(e: &mut E) -> bool {
    let sel = e.sel();
    let l = e.line_of(sel.head);
    let Some(p) = parse_prefix(&e.line_text(l)) else { return false };
    if p.task.is_none() {
        return false;
    }
    let Some((r, s)) = mark_toggle(e, e.line_start(l) + p.task_at) else { return false };
    apply(e, &Change { edits: vec![(r, s.to_string())], sel });
    true
}

#[cfg(test)]
mod tests {
    use super::super::mock::Mock;
    use super::*;

    #[test]
    fn mark_toggles() {
        let m = Mock::plain("- [ ] a\n- [x] b\n- [X] c\n[ ]x", 0);
        assert_eq!(mark_toggle(&m, 3), Some((3..4, "x")));
        assert_eq!(mark_toggle(&m, 11), Some((11..12, " ")));
        assert_eq!(mark_toggle(&m, 19), Some((19..20, " ")));
        assert_eq!(mark_toggle(&m, 2), None);
        assert_eq!(mark_toggle(&m, 0), None);
        assert_eq!(mark_toggle(&m, 999), None);
        assert_eq!(mark_toggle(&m, 25), Some((25..26, "x")));
    }

    #[test]
    fn caret_line() {
        let mut m = Mock::new("- [ ] a|b\n- c");
        assert!(toggle_caret_line_ed(&mut m));
        assert_eq!(m.marked(), "- [x] a|b\n- c");
        assert!(toggle_caret_line_ed(&mut m));
        assert_eq!(m.marked(), "- [ ] a|b\n- c");
        assert_eq!(m.undo_len(), 2);
        let mut m = Mock::new("- [ ] a\n- c|");
        assert!(!toggle_caret_line_ed(&mut m));
        let mut m = Mock::new("> 1. [x] é|");
        assert!(toggle_caret_line_ed(&mut m));
        assert_eq!(m.text, "> 1. [ ] é");
    }
}
