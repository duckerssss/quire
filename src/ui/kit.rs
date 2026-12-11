//! Drawing helpers shared by the widgets: panels, borders, labels, buttons, toggles,
//! scrollbars, text with ellipsis, fuzzy-match highlighting. Owned by the `ui` builder.

use crate::api::{Color, Rect, Theme};
use crate::gfx::Canvas;
use crate::text::{FontId, FontStyle, Glyph, ShapedRun, Text};
use std::cell::Cell;

/// UI font size in logical px.
pub const UI_PX: f32 = 13.0;
/// Title font size in logical px (prompts, settings).
pub const TITLE_PX: f32 = 15.0;

thread_local! {
    /// Glyph buffer reused by every label so drawing does not allocate per frame.
    static GLYPHS: Cell<Vec<Glyph>> = const { Cell::new(Vec::new()) };
}

/// Logical px to buffer px, rounded.
#[inline]
pub fn px(v: f32, scale: f32) -> i32 {
    (v * scale).round() as i32
}

/// Fonts used by the chrome at one scale.
#[derive(Clone, Copy, Debug)]
pub struct Fonts {
    pub reg: FontId,
    pub bold: FontId,
    pub title: FontId,
    pub mono: FontId,
    pub scale: f32,
    asc: f32,
    desc: f32,
}

impl Fonts {
    pub fn get(text: &mut Text, scale: f32) -> Fonts {
        let reg = text.font(FontStyle::Regular, UI_PX * scale);
        let bold = text.font(FontStyle::Bold, UI_PX * scale);
        let title = text.font(FontStyle::Bold, TITLE_PX * scale);
        let mono = text.font(FontStyle::Mono, UI_PX * scale);
        let m = text.metrics(reg);
        Fonts { reg, bold, title, mono, scale, asc: m.ascent, desc: m.descent }
    }
    /// Baseline that centers UI text vertically in a row starting at y with height h.
    pub fn baseline(&self, y: i32, h: i32) -> f32 {
        (y as f32 + (h as f32 - (self.asc + self.desc)) / 2.0 + self.asc).round()
    }
    /// Line height of the regular UI font.
    pub fn line_h(&self) -> f32 {
        ((self.asc + self.desc) * 1.35).ceil()
    }
    /// Logical px to buffer px.
    pub fn px(&self, v: f32) -> i32 {
        px(v, self.scale)
    }
}

/// Run `f` with a shaped run of `s` in font `f`. Uses the shared glyph buffer.
fn with_run<R>(text: &mut Text, font: FontId, s: &str, f: impl FnOnce(&mut Text, &ShapedRun) -> R) -> R {
    let mut glyphs = GLYPHS.with(|g| g.take());
    let width = text.shape_into(font, s, &mut glyphs);
    let run = ShapedRun { font, glyphs, width };
    let r = f(text, &run);
    GLYPHS.with(|g| g.set(run.glyphs));
    r
}

/// Advance width of `s`.
pub fn width(text: &mut Text, font: FontId, s: &str) -> f32 {
    text.measure(font, s)
}

/// Draw `s` in one line at (x, baseline), clipped to max_w with "…". Returns the width.
#[allow(clippy::too_many_arguments)]
pub fn label(text: &mut Text, c: &mut Canvas, style: FontStyle, px: f32, s: &str, x: f32, baseline: f32, max_w: f32, color: Color) -> f32 {
    let f = text.font(style, px);
    draw_str(text, c, f, s, x, baseline, max_w, color)
}

/// `label` with a font handle. Returns the drawn width.
#[allow(clippy::too_many_arguments)]
pub fn draw_str(text: &mut Text, c: &mut Canvas, font: FontId, s: &str, x: f32, baseline: f32, max_w: f32, color: Color) -> f32 {
    draw_hl(text, c, font, s, x, baseline, max_w, color, color, &[])
}

/// Draw `s` with the glyphs whose cluster byte offset is in `hits` (sorted) in `hl`.
/// Clipped to max_w with "…". Returns the drawn width.
#[allow(clippy::too_many_arguments)]
pub fn draw_hl(
    text: &mut Text,
    c: &mut Canvas,
    font: FontId,
    s: &str,
    x: f32,
    baseline: f32,
    max_w: f32,
    color: Color,
    hl: Color,
    hits: &[u32],
) -> f32 {
    if s.is_empty() || max_w <= 0.0 {
        return 0.0;
    }
    let ell_w = if text.measure(font, s) > max_w { text.measure(font, "…") } else { 0.0 };
    let drawn = with_run(text, font, s, |text, run| {
        // How many glyphs fit (all of them unless the ellipsis is needed).
        let mut n = run.glyphs.len();
        let mut used = run.width;
        if ell_w > 0.0 {
            let limit = max_w - ell_w;
            let mut acc = 0.0;
            n = 0;
            for g in &run.glyphs {
                if acc + g.x_adv > limit {
                    break;
                }
                acc += g.x_adv;
                n += 1;
            }
            used = acc;
        }
        // Draw in spans of equal highlight state.
        let is_hit = |g: &Glyph| !hits.is_empty() && hits.binary_search(&g.cluster).is_ok();
        let mut start = 0;
        let mut pen = x;
        let mut span_x = x;
        while start < n {
            let state = is_hit(&run.glyphs[start]);
            let mut end = start;
            while end < n && is_hit(&run.glyphs[end]) == state {
                pen += run.glyphs[end].x_adv;
                end += 1;
            }
            text.draw(c, run, start..end, span_x, baseline, if state { hl } else { color });
            span_x = pen;
            start = end;
        }
        used
    });
    if ell_w > 0.0 {
        with_run(text, font, "…", |text, run| text.draw(c, run, 0..run.glyphs.len(), x + drawn, baseline, color));
        return drawn + ell_w;
    }
    drawn
}

/// Byte offset in `s` nearest to pen position `dx` (from the start of the text).
pub fn hit_offset(text: &mut Text, font: FontId, s: &str, dx: f32) -> usize {
    with_run(text, font, s, |_, run| {
        let mut pen = 0.0;
        for g in &run.glyphs {
            if dx < pen + g.x_adv / 2.0 {
                return g.cluster as usize;
            }
            pen += g.x_adv;
        }
        s.len()
    })
}

/// Pen x of byte offset `at` in `s` (left-to-right text).
pub fn offset_x(text: &mut Text, font: FontId, s: &str, at: usize) -> f32 {
    if at == 0 {
        return 0.0;
    }
    with_run(text, font, s, |_, run| run.glyphs.iter().take_while(|g| (g.cluster as usize) < at).map(|g| g.x_adv).sum())
}

/// Panel background with a 1 px border (scaled).
pub fn panel(c: &mut Canvas, r: Rect, bg: Color, border: Color, scale: f32) {
    c.fill_rect(r, bg);
    c.stroke_rect(r, px(1.0, scale).max(1), border);
}

/// Blend two colors: t = 0 gives a, 1 gives b.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    Color { r: l(a.r, b.r), g: l(a.g, b.g), b: l(a.b, b.b), a: l(a.a, b.a) }
}

/// Color with its alpha replaced.
pub fn alpha(c: Color, a: u8) -> Color {
    Color { a, ..c }
}

/// Dim text color for the chrome (help lines, details, hints).
pub fn dim(t: &Theme) -> Color {
    mix(t.ui_bg, t.ui_fg, 0.55)
}

/// Drop shadow color under overlays.
pub fn shadow_color(t: &Theme) -> Color {
    Color::rgba(if t.dark { 0x0000_0090 } else { 0x0000_0040 })
}

/// Overlay box: shadow, border and background with rounded corners.
pub fn overlay_box(c: &mut Canvas, f: &Fonts, t: &Theme, r: Rect) {
    let rad = f.px(8.0) as f32;
    c.shadow(r, f.px(18.0), shadow_color(t));
    c.fill_round_rect(r, rad, t.ui_border);
    let bw = f.px(1.0).max(1);
    c.fill_round_rect(Rect::new(r.x + bw, r.y + bw, r.w - 2 * bw, r.h - 2 * bw), rad - bw as f32, t.ui_bg);
}

/// Point-in-rect test for f64 pointer coordinates.
pub fn inside(r: Rect, x: f64, y: f64) -> bool {
    x >= r.x as f64 && y >= r.y as f64 && x < (r.x + r.w) as f64 && y < (r.y + r.h) as f64
}

/// Text centered horizontally and vertically in r.
pub fn centered(text: &mut Text, c: &mut Canvas, f: &Fonts, font: FontId, s: &str, r: Rect, color: Color) {
    let w = text.measure(font, s).min(r.w as f32);
    draw_str(text, c, font, s, r.x as f32 + (r.w as f32 - w) / 2.0, f.baseline(r.y, r.h), r.w as f32, color);
}

/// Push button. `primary` = filled with the accent color.
#[allow(clippy::too_many_arguments)]
pub fn button(text: &mut Text, c: &mut Canvas, f: &Fonts, r: Rect, s: &str, t: &Theme, primary: bool, hover: bool, focus: bool) {
    let rad = f.px(4.0) as f32;
    let (bg, fg) = if primary {
        (if hover { mix(t.accent, t.ui_fg, 0.15) } else { t.accent }, on_accent(t))
    } else {
        (if hover { t.ui_hover } else { mix(t.ui_bg, t.ui_border, 0.35) }, t.ui_fg)
    };
    if focus {
        let o = f.px(2.0);
        c.fill_round_rect(Rect::new(r.x - o, r.y - o, r.w + 2 * o, r.h + 2 * o), rad + o as f32, alpha(t.accent, 140));
    }
    c.fill_round_rect(r, rad, bg);
    centered(text, c, f, f.reg, s, r, fg);
}

/// Text color on an accent background.
pub fn on_accent(t: &Theme) -> Color {
    let a = t.accent;
    let lum = a.r as u32 * 77 + a.g as u32 * 151 + a.b as u32 * 28;
    if lum >> 8 > 150 { Color::rgb(0x101010) } else { Color::rgb(0xffffff) }
}

/// Small toggle button with a text face ("Aa", "W"): accent when on.
pub fn toggle(text: &mut Text, c: &mut Canvas, f: &Fonts, r: Rect, s: &str, t: &Theme, on: bool, hover: bool) {
    let rad = f.px(4.0) as f32;
    if on {
        c.fill_round_rect(r, rad, alpha(t.accent, 70));
        c.stroke_rect(r, 1, t.accent);
    } else if hover {
        c.fill_round_rect(r, rad, t.ui_hover);
    }
    centered(text, c, f, f.bold, s, r, if on { t.ui_fg } else { dim(t) });
}

/// On/off switch (settings).
pub fn switch(c: &mut Canvas, r: Rect, on: bool, t: &Theme) {
    let rad = r.h as f32 / 2.0;
    c.fill_round_rect(r, rad, if on { t.accent } else { mix(t.ui_bg, t.ui_fg, 0.25) });
    let k = r.h - 2 * (r.h / 8).max(2);
    let pad = (r.h - k) / 2;
    let kx = if on { r.x + r.w - pad - k } else { r.x + pad };
    c.fill_round_rect(Rect::new(kx, r.y + pad, k, k), k as f32 / 2.0, Color::rgb(0xffffff));
}

/// "×" close icon centered at (cx, cy), `size` buffer px across.
pub fn cross(c: &mut Canvas, cx: f32, cy: f32, size: f32, width: f32, color: Color) {
    let h = size / 2.0;
    c.line(cx - h, cy - h, cx + h, cy + h, width, color);
    c.line(cx - h, cy + h, cx + h, cy - h, width, color);
}

/// Chevron arrow centered at (cx, cy). dir: 0 up, 1 down, 2 left, 3 right.
pub fn chevron(c: &mut Canvas, cx: f32, cy: f32, size: f32, width: f32, dir: u8, color: Color) {
    let h = size / 2.0;
    let q = size / 4.0;
    match dir {
        0 => {
            c.line(cx - h, cy + q, cx, cy - q, width, color);
            c.line(cx, cy - q, cx + h, cy + q, width, color);
        }
        1 => {
            c.line(cx - h, cy - q, cx, cy + q, width, color);
            c.line(cx, cy + q, cx + h, cy - q, width, color);
        }
        2 => {
            c.line(cx + q, cy - h, cx - q, cy, width, color);
            c.line(cx - q, cy, cx + q, cy + h, width, color);
        }
        _ => {
            c.line(cx - q, cy - h, cx + q, cy, width, color);
            c.line(cx + q, cy, cx - q, cy + h, width, color);
        }
    }
}

/// Filled dot (unsaved marker).
pub fn dot(c: &mut Canvas, cx: f32, cy: f32, d: f32, color: Color) {
    let r = Rect::new((cx - d / 2.0).round() as i32, (cy - d / 2.0).round() as i32, d.round() as i32, d.round() as i32);
    c.fill_round_rect(r, d / 2.0, color);
}

/// Vertical scrollbar thumb inside `track` for content of height `total` showing `view`
/// px from `offset`. Nothing when everything fits.
pub fn scrollbar(c: &mut Canvas, track: Rect, total: f32, view: f32, offset: f32, color: Color) {
    if total <= view || track.h <= 0 {
        return;
    }
    let th = ((view / total) * track.h as f32).max(track.w as f32 * 2.0).min(track.h as f32);
    let ty = track.y as f32 + (offset / (total - view)).clamp(0.0, 1.0) * (track.h as f32 - th);
    c.fill_round_rect(Rect::new(track.x, ty.round() as i32, track.w, th.round() as i32), track.w as f32 / 2.0, color);
}

/// Greedy word wrap of `s` into lines no wider than `max_w`. Pushes byte ranges.
pub fn wrap(text: &mut Text, font: FontId, s: &str, max_w: f32, out: &mut Vec<std::ops::Range<usize>>) {
    out.clear();
    for (pstart, para) in split_lines(s) {
        let mut line_start = pstart;
        let mut line_end = pstart;
        let mut i = 0;
        let bytes = para.as_bytes();
        while i < para.len() {
            // Next word (with its leading spaces) ends at the next space after a non-space.
            let mut j = i;
            while j < para.len() && bytes[j] == b' ' {
                j += 1;
            }
            while j < para.len() && bytes[j] != b' ' {
                j += 1;
            }
            let cand = &s[line_start..pstart + j];
            if line_end > line_start && text.measure(font, cand) > max_w {
                out.push(line_start..line_end);
                // Skip the spaces that start the next line.
                let mut k = line_end;
                while k < pstart + j && s.as_bytes()[k] == b' ' {
                    k += 1;
                }
                line_start = k;
            }
            line_end = pstart + j;
            i = j;
        }
        out.push(line_start..line_end.max(line_start));
    }
}

/// Lines of `s` with their start offsets.
fn split_lines(s: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut off = 0;
    s.split('\n').map(move |l| {
        let o = off;
        off += l.len() + 1;
        (o, l)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_and_inside() {
        let a = Color::rgb(0x000000);
        let b = Color::rgb(0xffffff);
        assert_eq!(mix(a, b, 0.5).r, 128);
        assert!(inside(Rect::new(0, 0, 10, 10), 9.9, 0.0));
        assert!(!inside(Rect::new(0, 0, 10, 10), 10.0, 0.0));
    }

    #[test]
    fn wrap_lines() {
        let Ok(mut t) = Text::new(None, None) else { return };
        let f = t.font(FontStyle::Regular, 13.0);
        let mut out = Vec::new();
        let s = "one two three four five six seven eight nine ten\nsecond";
        wrap(&mut t, f, s, 80.0, &mut out);
        assert!(out.len() > 2);
        for r in &out {
            assert!(t.measure(f, &s[r.clone()]) <= 80.0 || !s[r.clone()].contains(' '));
        }
        assert_eq!(&s[out.last().unwrap().clone()], "second");
    }
}
