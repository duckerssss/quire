//! UI icons: glyphs from the built-in icon font (Codicons via Nerd Fonts, a 10 KB subset in
//! assets/icons.ttf). Drawn through the normal glyph cache, so they are crisp at any scale.

use crate::api::{Color, Rect};
use crate::gfx::Canvas;
use crate::text::{FontStyle, Text};
use crate::ui::kit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Sidebar,
    Edit,
    View,
    Bold,
    Italic,
    Strike,
    Code,
    Heading,
    Bullets,
    Numbers,
    Tasks,
    Quote,
    Link,
    Image,
    Table,
    CodeBlock,
    Rule,
    Find,
    Export,
    Settings,
    Pin,
    Pinned,
    Folder,
    FolderOpen,
    File,
    Tag,
    Plus,
    Space,
    Outline,
    Today,
    Recent,
    Notes,
    ChevronDown,
    ChevronRight,
    More,
    Close,
    NewFile,
    NewFolder,
    Library,
}

impl Icon {
    fn ch(self) -> char {
        let cp = match self {
            Icon::Sidebar => 0xebf3,
            Icon::Edit => 0xea73,
            Icon::View => 0xeb2f,
            Icon::Bold => 0xeaa3,
            Icon::Italic => 0xeb0d,
            Icon::Strike => 0xf0280,
            Icon::Code => 0xeac4,
            Icon::Heading => 0xf0274,
            Icon::Bullets => 0xeb17,
            Icon::Numbers => 0xeb16,
            Icon::Tasks => 0xeab3,
            Icon::Quote => 0xeb33,
            Icon::Link => 0xeb15,
            Icon::Image => 0xeaea,
            Icon::Table => 0xebb7,
            Icon::CodeBlock => 0xeae9,
            Icon::Rule => 0xeb07,
            Icon::Find => 0xea6d,
            Icon::Export => 0xebac,
            Icon::Settings => 0xeb51,
            Icon::Pin => 0xeb2b,
            Icon::Pinned => 0xeba0,
            Icon::Folder => 0xea83,
            Icon::FolderOpen => 0xeaf7,
            Icon::File => 0xea7b,
            Icon::Tag => 0xea66,
            Icon::Plus => 0xea60,
            Icon::Space => 0xebd2,
            Icon::Outline => 0xeb86,
            Icon::Today => 0xeab0,
            Icon::Recent => 0xea82,
            Icon::Notes => 0xeaf0,
            Icon::ChevronDown => 0xeab4,
            Icon::ChevronRight => 0xeab6,
            Icon::More => 0xea7c,
            Icon::Close => 0xea76,
            Icon::NewFile => 0xea7f,
            Icon::NewFolder => 0xea80,
            Icon::Library => 0xeb9c,
        };
        char::from_u32(cp).unwrap_or(' ')
    }
}

/// Draw `icon` centered in `r` (buffer px) at 16 logical px, scaled by `s`.
pub fn draw(text: &mut Text, c: &mut Canvas, icon: Icon, r: Rect, s: f32, col: Color) {
    draw_px(text, c, icon, r, 16.0 * s, col);
}

/// Draw `icon` centered in `r` at `px` buffer pixels.
pub fn draw_px(text: &mut Text, c: &mut Canvas, icon: Icon, r: Rect, px: f32, col: Color) {
    let f = text.font(FontStyle::Icon, px.round());
    let mut b = [0u8; 4];
    let g = icon.ch().encode_utf8(&mut b);
    let w = text.measure(f, g);
    let m = text.metrics(f);
    let cx = r.x as f32 + r.w as f32 / 2.0;
    let cy = r.y as f32 + r.h as f32 / 2.0;
    // Every glyph is drawn in the same em square, from 0.2 em below the baseline to 0.8 em
    // above it (-410..1638 of 2048): put that square's centre on the box centre.
    let _ = m;
    let base = cy + px * 0.3;
    kit::draw_str(text, c, f, g, (cx - w / 2.0).round(), base.round(), w + 2.0, col);
}
