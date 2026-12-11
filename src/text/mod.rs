//! Text engine: cached font paths, rustybuzz shaping, swash rasterising, glyph cache.
//! Main-thread only (not Send). Owned by the `text` builder.
//!
//! Faces 0..7 are the primary styles (FontStyle order), loaded lazily on first use; 6 is
//! the built-in icon font. Faces 7.. are fallbacks (emoji, CJK, symbols) installed by `poll_fallbacks`.
//! Font files are mmapped and the mappings are leaked on purpose: faces live for the
//! whole process, which lets rustybuzz and swash borrow the bytes as `'static`.

pub mod fontdb;

use crate::api::{Color, Rect, Waker};
use crate::gfx::Canvas;
use fontdb::FaceRef;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use swash::scale::image::{Content, Image};
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Angle, Format, Transform, Vector};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontStyle {
    Regular,
    Bold,
    Italic,
    BoldItalic,
    Mono,
    MonoBold,
    /// UI icons (built in: a Codicons subset, see assets/ICONS-LICENSE.txt).
    Icon,
}

/// The icon font, embedded (10 KB).
static ICON_FONT: &[u8] = include_bytes!("../../assets/icons.ttf");

impl FontStyle {
    const ALL: [FontStyle; 6] =
        [FontStyle::Regular, FontStyle::Bold, FontStyle::Italic, FontStyle::BoldItalic, FontStyle::Mono, FontStyle::MonoBold];
    fn index(self) -> usize {
        self as usize
    }
    fn name(self) -> &'static str {
        ["regular", "bold", "italic", "bolditalic", "mono", "monobold", "icon"][self.index()]
    }
    fn bold(self) -> bool {
        matches!(self, FontStyle::Bold | FontStyle::BoldItalic | FontStyle::MonoBold)
    }
    fn italic(self) -> bool {
        matches!(self, FontStyle::Italic | FontStyle::BoldItalic)
    }
}

/// Handle to a (style, pixel size) font. Cheap to copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontId(pub u32);

#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub ascent: f32,
    pub descent: f32,
    /// Recommended line height (ascent + descent + line gap).
    pub height: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Glyph {
    pub id: u16,
    /// Internal face index (primary or fallback).
    pub face: u16,
    pub x_adv: f32,
    pub x_off: f32,
    pub y_off: f32,
    /// Byte offset into the shaped string.
    pub cluster: u32,
}

#[derive(Clone, Debug)]
pub struct ShapedRun {
    pub font: FontId,
    pub glyphs: Vec<Glyph>,
    pub width: f32,
}

impl ShapedRun {
    /// True if some glyph is unresolved (drawn as a box). Such runs should be reshaped
    /// after `poll_fallbacks` returns true.
    #[allow(dead_code)] // Text API for view/editor code that may not call it yet.
    pub fn has_missing(&self) -> bool {
        self.glyphs.iter().any(|g| g.id == 0)
    }
}

/// Small multiplicative hasher for integer keys (glyph cache, font interning).
#[derive(Default)]
struct FxHasher(u64);
impl Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64)
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64)
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64)
    }
    fn write_isize(&mut self, i: isize) {
        self.write_u64(i as u64)
    }
}
type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// One parsed font face. Both parsers read the same (leaked, mmapped) bytes.
struct Face {
    rb: rustybuzz::Face<'static>,
    sw: swash::FontRef<'static>,
    upem: f32,
    ascent: f32,
    descent: f32,
    gap: f32,
    /// Synthetic bold / oblique: the style asked for it but the file lacks it.
    embolden: bool,
    skew: bool,
}

impl Face {
    fn parse(data: &'static [u8], index: u32) -> Option<Face> {
        let rb = rustybuzz::Face::from_slice(data, index)?;
        let sw = swash::FontRef::from_index(data, index as usize)?;
        let upem = rb.units_per_em() as f32;
        let ascent = rb.ascender() as f32;
        let descent = -(rb.descender() as f32);
        let gap = rb.line_gap() as f32;
        Some(Face { rb, sw, upem: upem.max(1.0), ascent, descent, gap, embolden: false, skew: false })
    }
    fn has_char(&self, c: char) -> bool {
        self.rb.glyph_index(c).is_some_and(|g| g.0 != 0)
    }
}

/// Map a font file read-only and leak the mapping (fonts are never unloaded).
fn map_file(path: &Path) -> Option<memmap2::Mmap> {
    let f = std::fs::File::open(path).ok()?;
    // SAFETY: mmap of a read-only font file. If another process truncates the file while
    // mapped we could fault, the same accepted risk every font stack (FreeType, fontconfig)
    // takes; font files are installed packages and not rewritten in place.
    unsafe { memmap2::Mmap::map(&f) }.ok()
}

struct FontInfo {
    style: FontStyle,
    px: f32,
    metrics: Metrics,
}

/// A rasterised glyph inside the glyph arena.
#[derive(Clone, Copy)]
struct CachedGlyph {
    left: i32,
    top: i32,
    w: u32,
    h: u32,
    color: bool,
    /// Byte offset in `Text::arena`; w*h bytes (mask) or w*h*4 (premultiplied RGBA).
    off: u32,
}

/// Text whose UTF-8 bytes are all <= this (code points below U+0590: Latin, Greek,
/// Cyrillic, Armenian, combining marks) is left-to-right and safe to shape per word.
const WORD_CACHE_MAX_BYTE: u8 = 0xD5;
/// Glyph count at which the word cache is dropped and refilled.
const WORD_CACHE_CAP: usize = 256 * 1024;

/// Shaped words keyed by (face, size, text). Glyph clusters are relative to the word.
#[derive(Default)]
struct WordCache {
    map: FxMap<u64, (u32, u32, u32, u32)>,
    text: String,
    glyphs: Vec<Glyph>,
}

impl WordCache {
    fn key(face_i: usize, q: u64, w: &str) -> u64 {
        let mut h = FxHasher(face_i as u64 ^ q << 8);
        let mut c = w.as_bytes().chunks_exact(8);
        for k in &mut c {
            h.write_u64(u64::from_le_bytes(k.try_into().expect("8 bytes")));
        }
        let mut last = [0u8; 8];
        last[..c.remainder().len()].copy_from_slice(c.remainder());
        h.write_u64(u64::from_le_bytes(last) ^ (w.len() as u64) << 56);
        h.finish()
    }
    /// Glyph range of a cached word, if present and the text really matches.
    fn get(&self, key: u64, w: &str) -> Option<Range<usize>> {
        let &(t0, tn, g0, gn) = self.map.get(&key)?;
        (&self.text[t0 as usize..(t0 + tn) as usize] == w).then(|| g0 as usize..(g0 + gn) as usize)
    }
    fn put(&mut self, key: u64, w: &str, glyphs: &[Glyph], base: u32) {
        if self.glyphs.len() + glyphs.len() > WORD_CACHE_CAP {
            self.map.clear();
            self.text.clear();
            self.glyphs.clear();
        }
        if self.map.contains_key(&key) {
            // Hash collision with a different word: just do not cache this one.
            return;
        }
        let v = (self.text.len() as u32, w.len() as u32, self.glyphs.len() as u32, glyphs.len() as u32);
        self.text.push_str(w);
        self.glyphs.extend(glyphs.iter().map(|g| Glyph { cluster: g.cluster - base, ..*g }));
        self.map.insert(key, v);
    }
}

/// Arena size at which the glyph cache is dropped and refilled.
const ARENA_CAP: usize = 64 << 20;

pub struct Text {
    refs: [FaceRef; 6],
    /// Faces 0..7 primary (None until loaded, 6 = icons), 7.. fallbacks.
    faces: Vec<Option<Face>>,
    /// Leaked mappings by path, so styles that resolve to the same file share one map.
    maps: Vec<(PathBuf, &'static [u8])>,
    fonts: Vec<FontInfo>,
    font_ids: FxMap<(FontStyle, u32), FontId>,
    ubuf: Option<rustybuzz::UnicodeBuffer>,
    /// Compiled shaping plans by (face, direction, script). Building a plan costs far more
    /// than shaping one line, so `rustybuzz::shape` (which builds one per call) is avoided.
    plans: Vec<(usize, rustybuzz::Direction, rustybuzz::Script, rustybuzz::ShapePlan)>,
    scratch: Vec<Glyph>,
    words: WordCache,
    scx: ScaleContext,
    img: Image,
    cache: FxMap<u64, CachedGlyph>,
    arena: Vec<u8>,
    /// Coverage correction tables for dark and light text.
    lut_dark: [u8; 256],
    lut_light: [u8; 256],
    fallback_rx: Option<Receiver<Vec<(FaceRef, memmap2::Mmap)>>>,
}

fn cache_file() -> Option<PathBuf> {
    fontdb::cache_dir().map(|d| d.join("quire").join("fonts"))
}

/// Parse the font cache. Returns None on any mismatch or missing file.
fn read_cache(path: &Path, sans: &str, mono: &str) -> Option<[FaceRef; 6]> {
    let s = std::fs::read_to_string(path).ok()?;
    let mut lines = s.lines();
    let head = lines.next()?;
    let mut h = head.split('\t');
    if h.next()? != "v1" || h.next()? != sans || h.next()? != mono {
        return None;
    }
    let mut out: [Option<FaceRef>; 6] = Default::default();
    for line in lines {
        let mut p = line.split('\t');
        let (Some(st), Some(file), Some(idx)) = (p.next(), p.next(), p.next()) else { continue };
        let Some(i) = FontStyle::ALL.iter().position(|s| s.name() == st) else { continue };
        out[i] = Some(FaceRef { path: PathBuf::from(file), index: idx.parse().ok()? });
    }
    // Every style present and every file still there (stat only, no open).
    let mut seen: Vec<&Path> = Vec::with_capacity(6);
    for f in out.iter() {
        let f = f.as_ref()?;
        if !seen.contains(&f.path.as_path()) {
            if !f.path.is_file() {
                return None;
            }
            seen.push(&f.path);
        }
    }
    Some(out.map(|f| f.expect("checked")))
}

/// Write the cache atomically (tmp + rename). Errors are ignored: the cache is optional.
fn write_cache(path: &Path, sans: &str, mono: &str, refs: &[FaceRef; 6]) {
    let mut s = format!("v1\t{sans}\t{mono}\n");
    for (st, r) in FontStyle::ALL.iter().zip(refs) {
        let Some(p) = r.path.to_str() else { return };
        s.push_str(&format!("{}\t{}\t{}\n", st.name(), p, r.index));
    }
    let Some(dir) = path.parent() else { return };
    let _ = std::fs::create_dir_all(dir);
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, s).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn build_lut(gamma: f32, contrast: f32) -> [u8; 256] {
    let mut t = [0u8; 256];
    for (i, v) in t.iter_mut().enumerate() {
        let c = i as f32 / 255.0;
        // Contrast pushes mid coverage away from 0.5, gamma shifts weight.
        let c = c.powf(gamma);
        let c = (c + contrast * c * (1.0 - c)).clamp(0.0, 1.0);
        *v = (c * 255.0 + 0.5) as u8;
    }
    t
}

/// Characters that belong to the previous character's cluster when picking a fallback face.
fn is_joiner(c: char) -> bool {
    matches!(c as u32,
        0x200C | 0x200D | 0xFE00..=0xFE0F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F | 0x20E3
        | 0x0300..=0x036F | 0xE0100..=0xE01EF)
}

impl Text {
    /// Fast path: font file paths from the cache (~/.cache/quire/fonts on Linux), files
    /// mmapped lazily. Slow path on cache miss: fontdb::resolve (fontconfig via fc-match).
    pub fn new(sans: Option<&str>, mono: Option<&str>) -> Result<Text, String> {
        let sans = sans.unwrap_or("sans-serif");
        let mono = mono.unwrap_or("monospace");
        let cpath = cache_file();
        let refs = match cpath.as_deref().and_then(|p| read_cache(p, sans, mono)) {
            Some(r) => r,
            None => {
                let r = fontdb::resolve(sans, mono)?;
                if let Some(p) = &cpath {
                    write_cache(p, sans, mono, &r);
                }
                r
            }
        };
        Ok(Text {
            refs,
            faces: (0..7).map(|_| None).collect(),
            maps: Vec::new(),
            fonts: Vec::new(),
            font_ids: FxMap::default(),
            ubuf: Some(rustybuzz::UnicodeBuffer::new()),
            plans: Vec::new(),
            scratch: Vec::new(),
            words: WordCache::default(),
            scx: ScaleContext::new(),
            img: Image::new(),
            cache: FxMap::default(),
            arena: Vec::new(),
            lut_dark: build_lut(1.0, 0.15),
            lut_light: build_lut(0.80, 0.15),
            fallback_rx: None,
        })
    }

    /// Delete the font cache file (next start re-resolves). For tests and benchmarks.
    #[allow(dead_code)] // Text API for view/editor code that may not call it yet.
    pub fn clear_font_cache() {
        if let Some(p) = cache_file() {
            let _ = std::fs::remove_file(p);
        }
    }

    fn map(&mut self, path: &Path) -> Option<&'static [u8]> {
        if let Some((_, d)) = self.maps.iter().find(|(p, _)| p == path) {
            return Some(d);
        }
        let m = map_file(path)?;
        let d: &'static [u8] = &Box::leak(Box::new(m))[..];
        self.maps.push((path.to_path_buf(), d));
        Some(d)
    }

    /// Load primary face `i` if needed. Falls back to the regular face (synthesised) and,
    /// if even that fails, to any loaded primary face.
    fn ensure_face(&mut self, style: FontStyle) {
        let i = style.index();
        if self.faces[i].is_some() {
            return;
        }
        if style == FontStyle::Icon {
            self.faces[i] = Some(Face::parse(ICON_FONT, 0).expect("built-in icon font"));
            return;
        }
        let r = self.refs[i].clone();
        let mut face = self.map(&r.path).and_then(|d| Face::parse(d, r.index));
        if face.is_none() {
            let base = if i >= 4 { 4 } else { 0 };
            for cand in [base, 0, 4] {
                let r = self.refs[cand].clone();
                face = self.map(&r.path).and_then(|d| Face::parse(d, r.index));
                if face.is_some() {
                    break;
                }
            }
        }
        // Nothing readable: the font files vanished after the cache was written.
        let mut face = face.unwrap_or_else(|| panic!("quire: no usable font file (tried {:?})", self.refs[i].path));
        face.embolden = style.bold() && face.rb.weight().to_number() < 600;
        face.skew = style.italic() && !face.rb.is_italic() && !face.rb.is_oblique();
        self.faces[i] = Some(face);
    }

    /// After the first frame: discover fallback fonts (emoji, CJK, symbols) on a thread,
    /// then call waker.wake(). Missing glyphs draw as a hollow box until then.
    pub fn start_fallbacks(&mut self, waker: Arc<dyn Waker>) {
        if self.fallback_rx.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.fallback_rx = Some(rx);
        let primary: Vec<FaceRef> = self.refs.to_vec();
        let spawned = std::thread::Builder::new().name("quire-fonts".into()).spawn(move || {
            let mut out = Vec::new();
            for r in fontdb::fallbacks() {
                if primary.contains(&r) {
                    continue;
                }
                if let Some(m) = map_file(&r.path) {
                    out.push((r, m));
                }
            }
            let _ = tx.send(out);
            waker.wake();
        });
        if spawned.is_err() {
            self.fallback_rx = None;
        }
    }

    /// On the main thread after a Wake: install ready fallbacks. True if anything changed
    /// (caller should drop layouts that contain missing glyphs and redraw).
    pub fn poll_fallbacks(&mut self) -> bool {
        let Some(rx) = &self.fallback_rx else { return false };
        let list = match rx.try_recv() {
            Ok(l) => l,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.fallback_rx = None;
                return false;
            }
        };
        self.fallback_rx = None;
        let mut changed = false;
        for (r, m) in list {
            let d: &'static [u8] = match self.maps.iter().find(|(p, _)| *p == r.path) {
                Some((_, d)) => d,
                None => {
                    let d: &'static [u8] = &Box::leak(Box::new(m))[..];
                    self.maps.push((r.path.clone(), d));
                    d
                }
            };
            if let Some(f) = Face::parse(d, r.index) {
                self.faces.push(Some(f));
                changed = true;
            }
        }
        changed
    }

    pub fn font(&mut self, style: FontStyle, px: f32) -> FontId {
        let q = (px * 64.0).round().max(64.0) as u32;
        if let Some(&id) = self.font_ids.get(&(style, q)) {
            return id;
        }
        self.ensure_face(style);
        let px = q as f32 / 64.0;
        let f = self.faces[style.index()].as_ref().expect("loaded");
        let s = px / f.upem;
        let ascent = f.ascent * s;
        let descent = f.descent * s;
        let metrics = Metrics { ascent, descent, height: (ascent + descent + f.gap * s).ceil() };
        let id = FontId(self.fonts.len() as u32);
        self.fonts.push(FontInfo { style, px, metrics });
        self.font_ids.insert((style, q), id);
        id
    }

    pub fn metrics(&self, f: FontId) -> Metrics {
        self.fonts[f.0 as usize].metrics
    }

    /// Pixel size of a font.
    #[allow(dead_code)] // Text API for view/editor code that may not call it yet.
    pub fn px(&self, f: FontId) -> f32 {
        self.fonts[f.0 as usize].px
    }

    pub fn shape(&mut self, f: FontId, s: &str) -> ShapedRun {
        let mut glyphs = Vec::new();
        let width = self.shape_into(f, s, &mut glyphs);
        ShapedRun { font: f, glyphs, width }
    }

    pub fn measure(&mut self, f: FontId, s: &str) -> f32 {
        let mut v = std::mem::take(&mut self.scratch);
        let w = self.shape_into(f, s, &mut v);
        self.scratch = v;
        w
    }

    /// Shape `s` into `out` (cleared first); returns the advance width. Allocation-free
    /// once `out` has capacity, unless glyphs need a fallback face.
    pub fn shape_into(&mut self, f: FontId, s: &str, out: &mut Vec<Glyph>) -> f32 {
        out.clear();
        let info = &self.fonts[f.0 as usize];
        let (style, px) = (info.style, info.px);
        let face_i = style.index();
        if s.len() > 24 && s.bytes().all(|b| b <= WORD_CACHE_MAX_BYTE) {
            self.shape_words(face_i, px, s, out);
        } else {
            self.shape_face(face_i, px, s, 0, out);
        }
        if self.faces.len() > 7 && style != FontStyle::Icon && out.iter().any(|g| g.id == 0) {
            self.fix_missing(px, s, out);
        }
        out.iter().map(|g| g.x_adv).sum()
    }

    /// Shape `s` with one face, appending glyphs with clusters offset by `base`.
    fn shape_face(&mut self, face_i: usize, px: f32, s: &str, base: u32, out: &mut Vec<Glyph>) {
        let face = self.faces[face_i].as_ref().expect("face loaded");
        let mut buf = self.ubuf.take().unwrap_or_default();
        buf.push_str(s);
        buf.guess_segment_properties();
        let (dir, script) = (buf.direction(), buf.script());
        let pi = match self.plans.iter().position(|p| p.0 == face_i && p.1 == dir && p.2 == script) {
            Some(i) => i,
            None => {
                let plan = rustybuzz::ShapePlan::new(&face.rb, dir, Some(script), buf.language().as_ref(), &[]);
                self.plans.push((face_i, dir, script, plan));
                self.plans.len() - 1
            }
        };
        let gb = rustybuzz::shape_with_plan(&face.rb, &self.plans[pi].3, buf);
        let sc = px / face.upem;
        out.reserve(gb.len());
        for (gi, gp) in gb.glyph_infos().iter().zip(gb.glyph_positions()) {
            out.push(Glyph {
                id: gi.glyph_id as u16,
                face: face_i as u16,
                x_adv: gp.x_advance as f32 * sc,
                x_off: gp.x_offset as f32 * sc,
                y_off: gp.y_offset as f32 * sc,
                cluster: gi.cluster + base,
            });
        }
        self.ubuf = Some(gb.clear());
    }

    /// Shape left-to-right text word by word through the word cache. Each segment is a
    /// word plus its trailing spaces, so only kerning across a segment start is lost.
    fn shape_words(&mut self, face_i: usize, px: f32, s: &str, out: &mut Vec<Glyph>) {
        let q = (px * 64.0) as u64;
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let mut j = i;
            while j < b.len() && b[j] != b' ' {
                j += 1;
            }
            while j < b.len() && b[j] == b' ' {
                j += 1;
            }
            // Segments end after ASCII spaces, so they are always on char boundaries.
            let seg = &s[i..j];
            let key = WordCache::key(face_i, q, seg);
            if let Some(r) = self.words.get(key, seg) {
                out.extend(self.words.glyphs[r].iter().map(|g| Glyph { cluster: g.cluster + i as u32, ..*g }));
            } else {
                let start = out.len();
                self.shape_face(face_i, px, seg, i as u32, out);
                self.words.put(key, seg, &out[start..], i as u32);
            }
            i = j;
        }
    }

    /// Replace runs of glyph 0 with glyphs from the first fallback face that has the
    /// characters. Characters no face covers keep their notdef glyph.
    fn fix_missing(&mut self, px: f32, s: &str, out: &mut Vec<Glyph>) {
        let orig = std::mem::take(out);
        let mut i = 0;
        // Start of the current streak of glyphs copied unchanged from `orig` into `out`.
        let mut streak = 0;
        while i < orig.len() {
            if orig[i].id != 0 {
                out.push(orig[i]);
                i += 1;
                continue;
            }
            // Pull back already copied glyphs of the same cluster (a base letter whose
            // mark is missing) so the whole cluster is reshaped together.
            while i > streak && orig[i - 1].cluster == orig[i].cluster {
                i -= 1;
                out.pop();
            }
            // Maximal run of missing glyphs (in visual order).
            // Glyphs sharing a cluster with a missing glyph, and joiners (ZWJ, variation
            // selectors, skin tones) the primary face does have, glue emoji sequences
            // together, so they join the run being replaced.
            let mut j = i + 1;
            while j < orig.len()
                && (orig[j].id == 0
                    || orig[j].cluster == orig[j - 1].cluster
                    || s[orig[j].cluster as usize..].chars().next().is_some_and(is_joiner))
            {
                j += 1;
            }
            let lo = orig[i..j].iter().map(|g| g.cluster).min().unwrap_or(0);
            let hi_c = orig[i..j].iter().map(|g| g.cluster).max().unwrap_or(0);
            // End of the last missing cluster: the next larger cluster value anywhere.
            let hi = orig.iter().map(|g| g.cluster).filter(|&c| c > hi_c).min().unwrap_or(s.len() as u32);
            let seg = &s[lo as usize..hi as usize];
            // Split the segment into sub-runs that one face covers.
            let mut start = 0usize;
            let mut cur: Option<usize> = None;
            let mut first = true;
            for (bi, ch) in seg.char_indices() {
                if is_joiner(ch) && !first {
                    continue;
                }
                let fi = (7..self.faces.len()).find(|&k| self.faces[k].as_ref().is_some_and(|f| f.has_char(ch)));
                if !first && fi != cur {
                    self.emit_sub(px, s, lo as usize + start, lo as usize + bi, cur, &orig[i..j], out);
                    start = bi;
                }
                cur = fi;
                first = false;
            }
            self.emit_sub(px, s, lo as usize + start, hi as usize, cur, &orig[i..j], out);
            i = j;
            streak = j;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_sub(&mut self, px: f32, s: &str, a: usize, b: usize, face: Option<usize>, missing: &[Glyph], out: &mut Vec<Glyph>) {
        match face {
            Some(fi) => self.shape_face(fi, px, &s[a..b], a as u32, out),
            None => out.extend(missing.iter().filter(|g| (g.cluster as usize) >= a && (g.cluster as usize) < b)),
        }
    }

    /// Rasterise (or fetch) a glyph. Returns None for empty glyphs.
    fn glyph(&mut self, face_i: u16, px: f32, id: u16, sub: u8) -> Option<CachedGlyph> {
        let q = (px * 64.0) as u64;
        let key = id as u64 | (sub as u64) << 16 | (face_i as u64) << 18 | q << 32;
        if let Some(g) = self.cache.get(&key) {
            return (g.w > 0).then_some(*g);
        }
        if self.arena.len() > ARENA_CAP {
            self.arena.clear();
            self.cache.clear();
        }
        let face = self.faces.get(face_i as usize)?.as_ref()?;
        let mut scaler = self.scx.builder(face.sw).size(px).hint(false).build();
        let sources = [Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline];
        let mut r = Render::new(&sources);
        r.format(Format::Alpha).offset(Vector::new(sub as f32 * 0.25, 0.0));
        if face.embolden {
            r.embolden(px * 0.022);
        }
        if face.skew {
            r.transform(Some(Transform::skew(Angle::from_degrees(12.0), Angle::from_degrees(0.0))));
        }
        // swash resizes but does not zero the image buffer and its rasteriser accumulates
        // coverage, so stale pixels from the previous glyph must be cleared first.
        self.img.clear();
        let ok = r.render_into(&mut scaler, id, &mut self.img);
        let p = self.img.placement;
        let mut g = CachedGlyph { left: p.left, top: p.top, w: p.width, h: p.height, color: false, off: self.arena.len() as u32 };
        if !ok || p.width == 0 || p.height == 0 {
            g.w = 0;
            self.cache.insert(key, g);
            return None;
        }
        match self.img.content {
            Content::Mask => self.arena.extend_from_slice(&self.img.data[..(p.width * p.height) as usize]),
            Content::Color => {
                g.color = true;
                // swash yields straight alpha; the canvas wants premultiplied.
                for px in self.img.data[..(p.width * p.height * 4) as usize].chunks_exact(4) {
                    let a = px[3] as u32;
                    let m = |c: u8| ((c as u32 * a + 127) / 255) as u8;
                    self.arena.extend_from_slice(&[m(px[0]), m(px[1]), m(px[2]), px[3]]);
                }
            }
            Content::SubpixelMask => {
                // Not requested (Format::Alpha); fold to alpha just in case.
                for px in self.img.data[..(p.width * p.height * 4) as usize].chunks_exact(4) {
                    self.arena.push(px[3].max(px[1]));
                }
            }
        }
        self.cache.insert(key, g);
        Some(g)
    }

    /// Draw glyphs `range` (glyph indices) with pen x at `x` on `baseline` (buffer px).
    pub fn draw(&mut self, c: &mut Canvas, run: &ShapedRun, range: Range<usize>, x: f32, baseline: f32, color: Color) {
        let info = &self.fonts[run.font.0 as usize];
        let px = info.px;
        let m = info.metrics;
        let light = (color.r as u32 * 77 + color.g as u32 * 151 + color.b as u32 * 28) >> 8 > 128;
        let clip = c.clip();
        let by = baseline.round() as i32;
        let mut pen = x;
        let end = range.end.min(run.glyphs.len());
        for g in &run.glyphs[range.start.min(end)..end] {
            let gx = pen + g.x_off;
            pen += g.x_adv;
            // Skip glyphs fully outside the clip horizontally (cheap early out).
            if gx > (clip.x + clip.w) as f32 + px || gx + g.x_adv.max(px) < clip.x as f32 - px {
                continue;
            }
            if g.id == 0 {
                // Hollow box for an unresolved character.
                let w = (g.x_adv * 0.8).round().max(3.0) as i32;
                let h = (m.ascent * 0.75).round().max(4.0) as i32;
                let bx = (gx + g.x_adv * 0.1).round() as i32;
                let top = by - h;
                c.fill_rect(Rect::new(bx, top, w, 1), color);
                c.fill_rect(Rect::new(bx, by - 1, w, 1), color);
                c.fill_rect(Rect::new(bx, top, 1, h), color);
                c.fill_rect(Rect::new(bx + w - 1, top, 1, h), color);
                continue;
            }
            let fx = gx.floor();
            let mut sub = ((gx - fx) * 4.0).round() as i32;
            let mut ix = fx as i32;
            if sub == 4 {
                sub = 0;
                ix += 1;
            }
            let gy = by - g.y_off.round() as i32;
            let Some(cg) = self.glyph(g.face, px, g.id, sub as u8) else { continue };
            let (dx, dy) = (ix + cg.left, gy - cg.top);
            let off = cg.off as usize;
            if cg.color {
                let n = (cg.w * cg.h * 4) as usize;
                c.blend_rgba(dx, dy, &self.arena[off..off + n], cg.w, cg.h);
            } else {
                let n = (cg.w * cg.h) as usize;
                let lut = if light { &self.lut_light } else { &self.lut_dark };
                c.blend_mask_lut(dx, dy, &self.arena[off..off + n], cg.w, cg.h, color, lut);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_roundtrip() {
        let dir = std::env::temp_dir().join(format!("mded-fontcache-test-{}", std::process::id()));
        let path = dir.join("quire").join("fonts");
        // Any existing file works for the stat check; use this source file.
        let file = PathBuf::from(file!()).canonicalize().unwrap_or_else(|_| PathBuf::from("/etc/hostname"));
        let r = FaceRef { path: file, index: 2 };
        let refs: [FaceRef; 6] = std::array::from_fn(|_| r.clone());
        write_cache(&path, "Sans X", "Mono Y", &refs);
        assert_eq!(read_cache(&path, "Sans X", "Mono Y").as_ref(), Some(&refs));
        assert!(read_cache(&path, "Other", "Mono Y").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shape_and_draw() {
        let Ok(mut t) = Text::new(None, None) else { return };
        let f = t.font(FontStyle::Regular, 16.0);
        let m = t.metrics(f);
        assert!(m.ascent > 8.0 && m.height >= m.ascent + m.descent);
        let run = t.shape(f, "office cafe\u{301}");
        assert!(run.width > 40.0 && !run.glyphs.is_empty());
        assert_eq!(t.measure(f, "office cafe\u{301}"), run.width);
        let mut buf = vec![0u8; 200 * 30 * 4];
        let mut c = Canvas::new(&mut buf, 200, 30);
        t.draw(&mut c, &run, 0..run.glyphs.len(), 2.0, 20.0, Color::rgb(0xffffff));
        assert!(buf.chunks_exact(4).any(|p| p[3] > 200));
    }
}

// ---------------------------------------------------------------- feature wave contract
#[allow(dead_code, unused_variables)] // SKELETON (view builder)
impl Text {
    /// Switch families at runtime (settings). None = built-in default list. Resolves
    /// through the font path cache, fontconfig only on a miss. Invalidates shaping and
    /// glyph caches; callers must invalidate layouts.
    pub fn set_fonts(&mut self, sans: Option<&str>, mono: Option<&str>) -> Result<(), String> {
        todo!()
    }
}
