//! Measured tables: column widths from the natural widths of all cells of a table
//! (min = longest word, max = whole cell), shrunk proportionally to the column width,
//! cells wrapped, alignment from Doc::tables. Owned by the `view` builder.
// SKELETON: remove this allow once implemented.
#![allow(dead_code, unused_variables)]

/// Column widths (buffer px) for natural `(min, max)` cell widths per column.
pub fn column_widths(natural: &[(f32, f32)], avail: f32, pad: f32) -> Vec<f32> {
    todo!()
}
