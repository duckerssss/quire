//! Canvas: premultiplied RGBA8 pixels (byte order R,G,B,A), stride = w*4.
//! Backends must hand out RGBA memory (Wayland: XBGR8888/ABGR8888 shm, or convert).
//! Owned by the `text` builder; the shape helpers at the end belong to the `ui` builder.

use crate::api::{Color, Rect};

pub struct Canvas<'a> {
    pub data: &'a mut [u8],
    pub w: u32,
    pub h: u32,
    clip: Rect,
}

/// x * y / 255, rounded, exact for all u8 inputs.
#[inline(always)]
fn mul255(x: u32, y: u32) -> u32 {
    let t = x * y + 128;
    (t + (t >> 8)) >> 8
}

/// x / 255, rounded, exact for x <= 255 * 255. Reference for the lane version in tests.
#[cfg(test)]
fn div255(x: u32) -> u32 {
    let t = x + 128;
    (t + (t >> 8)) >> 8
}

const LANES: u64 = 0x00FF_00FF_00FF_00FF;

/// Spread the 4 bytes of a pixel into the low halves of four 16-bit lanes.
#[inline(always)]
fn spread(p: u32) -> u64 {
    let x = p as u64;
    let x = (x | x << 16) & 0x0000_FFFF_0000_FFFF;
    (x | x << 8) & LANES
}

/// Inverse of `spread` (lanes must hold values <= 255).
#[inline(always)]
fn pack(x: u64) -> u32 {
    let x = (x | x >> 8) & 0x0000_FFFF_0000_FFFF;
    (x | x >> 16) as u32
}

/// `div255` on four 16-bit lanes (each lane <= 255 * 255).
#[inline(always)]
fn div255x4(x: u64) -> u64 {
    let t = x + 0x0080_0080_0080_0080;
    ((t + ((t >> 8) & LANES)) >> 8) & LANES
}

/// Identity coverage table, used by `blend_mask`.
static IDENTITY: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = i as u8;
        i += 1;
    }
    t
};

impl<'a> Canvas<'a> {
    pub fn new(data: &'a mut [u8], w: u32, h: u32) -> Canvas<'a> {
        Canvas { data, w, h, clip: Rect::new(0, 0, w as i32, h as i32) }
    }
    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.w as i32, self.h as i32)
    }
    /// Set clip (intersected with bounds). All drawing respects it.
    pub fn set_clip(&mut self, r: Rect) {
        self.clip = r.intersect(&self.bounds()).unwrap_or(Rect::new(0, 0, 0, 0));
    }
    /// Reset the clip to the whole canvas.
    #[allow(dead_code)] // Canvas API for view/editor code that may not call it yet.
    pub fn reset_clip(&mut self) {
        self.clip = self.bounds();
    }
    pub fn clip(&self) -> Rect {
        self.clip
    }
    #[inline]
    fn stride(&self) -> usize {
        self.w as usize * 4
    }
    /// Fill rect, SRC if opaque else source-over.
    pub fn fill_rect(&mut self, r: Rect, c: Color) {
        let Some(r) = r.intersect(&self.clip) else { return };
        if c.a == 0 {
            return;
        }
        let stride = self.stride();
        let x0 = r.x as usize * 4;
        let x1 = (r.x + r.w) as usize * 4;
        if c.a == 255 {
            // Fill the first row pixel by pixel, then memcpy it to the other rows.
            let px = [c.r, c.g, c.b, 255];
            let first = r.y as usize * stride;
            for p in self.data[first + x0..first + x1].chunks_exact_mut(4) {
                p.copy_from_slice(&px);
            }
            if x0 == 0 && x1 == stride {
                // Full-width rect: the region is contiguous, so copy in doubling blocks.
                let total = r.h as usize * stride;
                let mut done = stride;
                while done < total {
                    let n = done.min(total - done);
                    self.data.copy_within(first..first + n, first + done);
                    done += n;
                }
            } else {
                for y in r.y + 1..r.y + r.h {
                    let off = y as usize * stride;
                    self.data.copy_within(first + x0..first + x1, off + x0);
                }
            }
            return;
        }
        let a = c.a as u32;
        let (sr, sg, sb) = (mul255(c.r as u32, a), mul255(c.g as u32, a), mul255(c.b as u32, a));
        let ia = 255 - a;
        for y in r.y..r.y + r.h {
            let row = &mut self.data[y as usize * stride + x0..y as usize * stride + x1];
            for p in row.chunks_exact_mut(4) {
                p[0] = (sr + mul255(p[0] as u32, ia)) as u8;
                p[1] = (sg + mul255(p[1] as u32, ia)) as u8;
                p[2] = (sb + mul255(p[2] as u32, ia)) as u8;
                p[3] = (a + mul255(p[3] as u32, ia)) as u8;
            }
        }
    }
    /// Source-over `c` through an 8-bit coverage mask (glyphs, antialiased shapes).
    pub fn blend_mask(&mut self, x: i32, y: i32, mask: &[u8], mw: u32, mh: u32, c: Color) {
        self.blend_mask_lut(x, y, mask, mw, mh, c, &IDENTITY);
    }
    /// Like `blend_mask`, but every coverage value goes through `lut` first
    /// (used by the text engine for gamma / contrast correction).
    #[allow(clippy::too_many_arguments)]
    pub fn blend_mask_lut(&mut self, x: i32, y: i32, mask: &[u8], mw: u32, mh: u32, c: Color, lut: &[u8; 256]) {
        if c.a == 0 || mw == 0 || mh == 0 || mask.len() < (mw * mh) as usize {
            return;
        }
        let Some(r) = Rect::new(x, y, mw as i32, mh as i32).intersect(&self.clip) else { return };
        let stride = self.stride();
        let ca = c.a as u32;
        // Straight color with alpha 255, one channel per 16-bit lane.
        let src = spread(u32::from_le_bytes([c.r, c.g, c.b, 255]));
        let mx0 = (r.x - x) as usize;
        let w = r.w as usize;
        for row in 0..r.h {
            let my = (r.y - y + row) as usize;
            let mrow = &mask[my * mw as usize + mx0..my * mw as usize + mx0 + w];
            let off = (r.y + row) as usize * stride + r.x as usize * 4;
            let drow = &mut self.data[off..off + w * 4];
            for (p, &m) in drow.chunks_exact_mut(4).zip(mrow) {
                let sa = mul255(lut[m as usize] as u32, ca) as u64;
                // Branch-free (glyph coverage is too mixed for branches to predict well).
                // All four channels at once in 16-bit lanes: (c*sa + d*(255-sa)) / 255,
                // rounded. Each lane stays below 65536, so lanes never carry into each other.
                let d = spread(u32::from_le_bytes([p[0], p[1], p[2], p[3]]));
                let v = src * sa + d * (255 - sa);
                p.copy_from_slice(&pack(div255x4(v)).to_le_bytes());
            }
        }
    }
    /// Source-over a premultiplied RGBA image (color emoji, pictures).
    pub fn blend_rgba(&mut self, x: i32, y: i32, img: &[u8], iw: u32, ih: u32) {
        if iw == 0 || ih == 0 || img.len() < (iw * ih * 4) as usize {
            return;
        }
        let Some(r) = Rect::new(x, y, iw as i32, ih as i32).intersect(&self.clip) else { return };
        let stride = self.stride();
        let istride = iw as usize * 4;
        let ix0 = (r.x - x) as usize * 4;
        let w = r.w as usize * 4;
        for row in 0..r.h {
            let iy = (r.y - y + row) as usize;
            let srow = &img[iy * istride + ix0..iy * istride + ix0 + w];
            let off = (r.y + row) as usize * stride + r.x as usize * 4;
            let drow = &mut self.data[off..off + w];
            for (p, s) in drow.chunks_exact_mut(4).zip(srow.chunks_exact(4)) {
                let sa = s[3] as u32;
                if sa == 0 {
                    continue;
                }
                if sa == 255 {
                    p.copy_from_slice(s);
                    continue;
                }
                let ia = 255 - sa;
                p[0] = (s[0] as u32 + mul255(p[0] as u32, ia)).min(255) as u8;
                p[1] = (s[1] as u32 + mul255(p[1] as u32, ia)).min(255) as u8;
                p[2] = (s[2] as u32 + mul255(p[2] as u32, ia)).min(255) as u8;
                p[3] = (sa + mul255(p[3] as u32, ia)) as u8;
            }
        }
    }
    /// Move pixels of `src` by (dx, dy) inside the buffer (scroll blit), clipped.
    /// Both the source and the destination are clipped to the clip rect.
    #[allow(dead_code)] // Canvas API for view/editor code that may not call it yet.
    pub fn copy_within(&mut self, src: Rect, dx: i32, dy: i32) {
        let Some(s) = src.intersect(&self.clip) else { return };
        let dst = Rect::new(s.x + dx, s.y + dy, s.w, s.h);
        let Some(d) = dst.intersect(&self.clip) else { return };
        // Source rect that maps onto the clipped destination.
        let sx = d.x - dx;
        let sy = d.y - dy;
        let stride = self.stride();
        let w = d.w as usize * 4;
        let copy_row = |data: &mut [u8], row: i32| {
            let from = (sy + row) as usize * stride + sx as usize * 4;
            let to = (d.y + row) as usize * stride + d.x as usize * 4;
            data.copy_within(from..from + w, to);
        };
        // Copy in the order that never reads a row already overwritten.
        if dy > 0 {
            for row in (0..d.h).rev() {
                copy_row(self.data, row);
            }
        } else {
            for row in 0..d.h {
                copy_row(self.data, row);
            }
        }
    }
    /// tiny-skia view for vector shapes (rounded rects, check marks). Clip is the caller's job.
    #[allow(dead_code)] // Canvas API for view/editor code that may not call it yet.
    pub fn skia(&mut self) -> tiny_skia::PixmapMut<'_> {
        tiny_skia::PixmapMut::from_bytes(self.data, self.w, self.h).expect("canvas size")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul255_exact() {
        for x in 0..256u32 {
            for y in 0..256u32 {
                assert_eq!(mul255(x, y), (x * y + 127) / 255, "{x} {y}");
            }
        }
    }

    #[test]
    fn div255_exact() {
        for x in 0..=255 * 255u32 {
            assert_eq!(div255(x), (x + 127) / 255, "{x}");
        }
    }

    #[test]
    fn lanes_match_scalar() {
        let src = [200u8, 13, 255, 255];
        for d in [[0u8, 0, 0, 0], [255, 255, 255, 255], [17, 99, 3, 128], [30, 31, 34, 255]] {
            for sa in [1u32, 77, 128, 254] {
                let v = spread(u32::from_le_bytes(src)) * sa as u64 + spread(u32::from_le_bytes(d)) * (255 - sa) as u64;
                let got = pack(div255x4(v)).to_le_bytes();
                for k in 0..4 {
                    assert_eq!(got[k] as u32, div255(src[k] as u32 * sa + d[k] as u32 * (255 - sa)));
                }
            }
        }
    }

    #[test]
    fn fill_and_blend() {
        let mut buf = vec![0u8; 4 * 4 * 4];
        let mut c = Canvas::new(&mut buf, 4, 4);
        c.fill_rect(Rect::new(-2, -2, 4, 4), Color::rgb(0xff0000));
        assert_eq!(&c.data[0..4], &[255, 0, 0, 255]);
        assert_eq!(&c.data[8..12], &[0, 0, 0, 0]);
        c.fill_rect(Rect::new(0, 0, 1, 1), Color::rgba(0x0000ff80));
        assert_eq!(&c.data[0..4], &[127, 0, 128, 255]);
        c.set_clip(Rect::new(1, 1, 2, 2));
        c.blend_mask(0, 0, &[255; 16], 4, 4, Color::rgb(0x00ff00));
        assert_eq!(&c.data[0..4], &[127, 0, 128, 255]);
        assert_eq!(&c.data[20..24], &[0, 255, 0, 255]);
        c.reset_clip();
        c.copy_within(Rect::new(1, 1, 2, 2), 1, 1);
        assert_eq!(&c.data[(2 * 4 + 2) * 4..(2 * 4 + 3) * 4], &[0, 255, 0, 255]);
        assert_eq!(&c.data[(3 * 4 + 3) * 4..(3 * 4 + 4) * 4], &[0, 255, 0, 255]);
    }
}

// ---------------------------------------------------------------- shapes for the ui chrome
impl Canvas<'_> {
    /// Source-over one pixel with color `c` at coverage `cov` (0..=255). No clip check.
    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, c: Color, cov: u32) {
        let a = mul255(c.a as u32, cov);
        if a == 0 {
            return;
        }
        let off = y as usize * self.stride() + x as usize * 4;
        let p = &mut self.data[off..off + 4];
        let ia = 255 - a;
        p[0] = (mul255(c.r as u32, a) + mul255(p[0] as u32, ia)) as u8;
        p[1] = (mul255(c.g as u32, a) + mul255(p[1] as u32, ia)) as u8;
        p[2] = (mul255(c.b as u32, a) + mul255(p[2] as u32, ia)) as u8;
        p[3] = (a + mul255(p[3] as u32, ia)) as u8;
    }

    /// Filled rectangle with rounded corners (radius in buffer px), antialiased, clipped.
    pub fn fill_round_rect(&mut self, r: Rect, radius: f32, c: Color) {
        if r.w <= 0 || r.h <= 0 || c.a == 0 {
            return;
        }
        let radius = radius * radius_scale();
        let rad = radius.max(0.0).min(r.w as f32 / 2.0).min(r.h as f32 / 2.0);
        let band = rad.ceil() as i32;
        if band == 0 {
            self.fill_rect(r, c);
            return;
        }
        // Straight middle band: plain fill.
        self.fill_rect(Rect::new(r.x, r.y + band, r.w, r.h - 2 * band), c);
        let Some(clip) = r.intersect(&self.clip) else { return };
        // Corner circle centers (pixel centers are at +0.5).
        let cx0 = r.x as f32 + rad;
        let cx1 = (r.x + r.w) as f32 - rad;
        let cy0 = r.y as f32 + rad;
        let cy1 = (r.y + r.h) as f32 - rad;
        let rows = (r.y..r.y + band).chain((r.y + r.h - band).max(r.y + band)..r.y + r.h);
        for y in rows {
            if y < clip.y || y >= clip.y + clip.h {
                continue;
            }
            let py = y as f32 + 0.5;
            let dy = if py < cy0 { cy0 - py } else if py > cy1 { py - cy1 } else { 0.0 };
            for x in clip.x..clip.x + clip.w {
                let px = x as f32 + 0.5;
                let dx = if px < cx0 { cx0 - px } else if px > cx1 { px - cx1 } else { 0.0 };
                let cov = if dx == 0.0 && dy == 0.0 {
                    1.0
                } else {
                    (rad - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0)
                };
                if cov > 0.0 {
                    self.blend_px(x, y, c, (cov * 255.0 + 0.5) as u32);
                }
            }
        }
    }

    /// Rectangle outline `width` px wide, inside r.
    pub fn stroke_rect(&mut self, r: Rect, width: i32, c: Color) {
        if r.w <= 0 || r.h <= 0 || width <= 0 {
            return;
        }
        let w = width.min(r.w / 2 + 1).min(r.h / 2 + 1);
        self.fill_rect(Rect::new(r.x, r.y, r.w, w), c);
        self.fill_rect(Rect::new(r.x, r.y + r.h - w, r.w, w), c);
        self.fill_rect(Rect::new(r.x, r.y + w, w, r.h - 2 * w), c);
        self.fill_rect(Rect::new(r.x + r.w - w, r.y + w, w, r.h - 2 * w), c);
    }

    /// Soft drop shadow around r (for overlays): alpha c.a under r, fading to 0 at
    /// `radius` px outside it. Draw the panel on top afterwards.
    pub fn shadow(&mut self, r: Rect, radius: i32, c: Color) {
        if radius <= 0 {
            self.fill_rect(r, c);
            return;
        }
        let outer = Rect::new(r.x - radius, r.y - radius, r.w + 2 * radius, r.h + 2 * radius);
        let Some(clip) = outer.intersect(&self.clip) else { return };
        let rad = radius as f32;
        let (x0, x1) = (r.x as f32, (r.x + r.w) as f32);
        let (y0, y1) = (r.y as f32, (r.y + r.h) as f32);
        for y in clip.y..clip.y + clip.h {
            let py = y as f32 + 0.5;
            let dy = if py < y0 { y0 - py } else if py > y1 { py - y1 } else { 0.0 };
            let mut x = clip.x;
            while x < clip.x + clip.w {
                // Skip the interior of r in one step: the panel covers it.
                if dy == 0.0 && x >= r.x && x < r.x + r.w {
                    x = r.x + r.w;
                    continue;
                }
                let px = x as f32 + 0.5;
                let dx = if px < x0 { x0 - px } else if px > x1 { px - x1 } else { 0.0 };
                let d = (dx * dx + dy * dy).sqrt() / rad;
                if d < 1.0 {
                    let f = (1.0 - d) * (1.0 - d);
                    self.blend_px(x, y, c, (f * 255.0) as u32);
                }
                x += 1;
            }
        }
    }

    /// Antialiased line segment from (x0, y0) to (x1, y1), `width` px thick, round caps.
    /// Meant for small icons (close crosses, chevrons, check marks).
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        let hw = width / 2.0;
        let bx = Rect::new(
            (x0.min(x1) - hw - 1.0).floor() as i32,
            (y0.min(y1) - hw - 1.0).floor() as i32,
            ((x0 - x1).abs() + width + 3.0).ceil() as i32,
            ((y0 - y1).abs() + width + 3.0).ceil() as i32,
        );
        let Some(clip) = bx.intersect(&self.clip) else { return };
        let (vx, vy) = (x1 - x0, y1 - y0);
        let len2 = (vx * vx + vy * vy).max(1e-6);
        for y in clip.y..clip.y + clip.h {
            let py = y as f32 + 0.5;
            for x in clip.x..clip.x + clip.w {
                let px = x as f32 + 0.5;
                let t = (((px - x0) * vx + (py - y0) * vy) / len2).clamp(0.0, 1.0);
                let (dx, dy) = (px - (x0 + t * vx), py - (y0 + t * vy));
                let cov = (hw - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, c, (cov * 255.0 + 0.5) as u32);
                }
            }
        }
    }
}

#[cfg(test)]
mod shape_tests {
    use super::*;

    #[test]
    fn round_rect_corners_are_soft() {
        let mut buf = vec![0u8; 20 * 20 * 4];
        let mut c = Canvas::new(&mut buf, 20, 20);
        c.fill_round_rect(Rect::new(0, 0, 20, 20), 6.0, Color::rgb(0xffffff));
        let a = |x: usize, y: usize| buf[(y * 20 + x) * 4 + 3];
        assert_eq!(a(0, 0), 0);
        assert_eq!(a(10, 10), 255);
        assert_eq!(a(10, 0), 255);
        assert_eq!(a(0, 10), 255);
        assert!(a(2, 2) > 0 && a(2, 2) < 255 || a(1, 2) > 0 && a(1, 2) < 255);
    }

    #[test]
    fn shapes_respect_clip() {
        let mut buf = vec![0u8; 10 * 10 * 4];
        let mut c = Canvas::new(&mut buf, 10, 10);
        c.set_clip(Rect::new(0, 0, 5, 10));
        c.stroke_rect(Rect::new(-3, -3, 30, 30), 2, Color::rgb(0xff0000));
        c.shadow(Rect::new(2, 2, 6, 6), 4, Color::rgba(0x00000080));
        c.line(0.0, 0.0, 10.0, 10.0, 2.0, Color::rgb(0x00ff00));
        c.fill_round_rect(Rect::new(-5, -5, 40, 40), 4.0, Color::rgb(0x0000ff));
        assert!(buf.chunks_exact(4).enumerate().all(|(i, p)| i % 10 < 5 || p[3] == 0));
    }
}

/// Corner radius setting as a factor of the built-in radii (setting / 6 px). Global: the UI
/// passes its own radii everywhere and this scales them all.
static RADIUS_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3f80_0000); // 1.0

pub fn set_radius(px: f32) {
    RADIUS_SCALE.store((px.max(0.0) / 6.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

fn radius_scale() -> f32 {
    f32::from_bits(RADIUS_SCALE.load(std::sync::atomic::Ordering::Relaxed))
}
