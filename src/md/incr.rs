//! Incremental reparse: after edits in the source editor, re-parse only the top-level
//! blocks touched by the edits (widened to block boundaries, plus one block either side
//! for lazy continuation and setext headings), splice them into the old Doc and shift the
//! source offsets of the blocks after them. Falls back to a full md::parse when an edit
//! touches a construct that can change everything after it (an unclosed fence, an html
//! block, a link reference definition, a table header) or when edits cover more than a
//! quarter of the document. Owned by the `editor` builder. OS-independent.
// SKELETON: remove this allow once implemented.
#![allow(dead_code, unused_variables)]

use crate::api::{Doc, TextEdit};
use std::ops::Range;

/// `old` was parsed from the text before `edits`; `src` is the text after them.
/// Returns the new Doc and the range of block indices in it that changed (blocks before
/// the range are identical to old ones at the same index; blocks after it are identical
/// to old ones shifted by new_len - old_len, with only their source offsets moved).
/// The result must equal md::parse(src, false) exactly (tests compare them).
pub fn reparse(old: Doc, src: &str, edits: &[TextEdit]) -> (Doc, Range<usize>) {
    todo!()
}
