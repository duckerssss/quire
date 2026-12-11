//! Inline images: png / jpeg / webp / gif (first frame) via the `image` crate, decoded on
//! a worker thread (relative to the file's folder; http(s) URLs are not fetched and show
//! the alt text), scaled to the column width, cached premultiplied RGBA. A placeholder box
//! of the guessed size is drawn until ready (the size is read from the header first so
//! the layout jumps at most once). Owned by the `view` builder.
#![allow(dead_code)]

use std::path::Path;

/// A decoded, premultiplied RGBA8 image.
pub struct Decoded {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

pub enum ImgState<'a> {
    /// Size known (from the header) or guessed; decoding in progress.
    Loading { w: u32, h: u32 },
    Ready(&'a Decoded),
    Failed,
}

/// Decode a file and scale it to at most `max_w` px wide. Blocking: worker thread only.
pub fn decode(path: &Path, max_w: u32) -> Result<Decoded, image::ImageError> {
    let img = image::open(path)?.to_rgba8();
    let (w, h) = img.dimensions();
    let img = if w > max_w && max_w > 0 {
        let nh = ((h as u64 * max_w as u64) / w as u64).max(1) as u32;
        image::imageops::resize(&img, max_w, nh, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let (w, h) = img.dimensions();
    let mut rgba = img.into_raw();
    for p in rgba.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }
    Ok(Decoded { w, h, rgba })
}
