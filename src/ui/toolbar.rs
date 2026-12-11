//! Top toolbar: sidebar toggle, view/edit toggle, formatting buttons, find, export,
//! settings. Hover shows a tooltip with the name and shortcut.

use crate::api::{Rect, Theme};
use crate::gfx::Canvas;
use crate::text::Text;
use crate::ui::anim::Anim;
use crate::ui::icons::{self, Icon};
use crate::ui::kit::{self, Fonts};

pub const HEIGHT: f32 = 46.0;
const BTN: f32 = 28.0;
const GAP: f32 = 2.0;
const SEP: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Btn {
    Sidebar,
    Mode,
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
    /// "+" menu: the less common blocks and marks.
    Insert,
}

/// None = group separator.
const LEFT: &[Option<Btn>] = &[
    Some(Btn::Sidebar),
    Some(Btn::Mode),
    None,
    Some(Btn::Heading),
    Some(Btn::Bold),
    Some(Btn::Italic),
    Some(Btn::Link),
    None,
    Some(Btn::Bullets),
    Some(Btn::Tasks),
    Some(Btn::Insert),
];
const RIGHT: &[Btn] = &[Btn::Find, Btn::Export, Btn::Settings];

impl Btn {
    pub fn tip(self, source: bool) -> (&'static str, &'static str) {
        match self {
            Btn::Sidebar => ("Sidebar", "F9"),
            Btn::Mode => {
                if source {
                    ("Show rendered view", "Ctrl+E")
                } else {
                    ("Edit source", "Ctrl+E")
                }
            }
            Btn::Bold => ("Bold", "Ctrl+B"),
            Btn::Italic => ("Italic", "Ctrl+I"),
            Btn::Strike => ("Strikethrough", "Ctrl+Shift+X"),
            Btn::Code => ("Inline code", "Ctrl+`"),
            Btn::Heading => ("Heading", "Ctrl+1..6"),
            Btn::Bullets => ("Bullet list", "Ctrl+Shift+8"),
            Btn::Numbers => ("Numbered list", "Ctrl+Shift+7"),
            Btn::Tasks => ("Task list", "Ctrl+Shift+9"),
            Btn::Quote => ("Quote", "Ctrl+Shift+."),
            Btn::Link => ("Link", "Ctrl+K"),
            Btn::Image => ("Image", ""),
            Btn::Table => ("Table", ""),
            Btn::CodeBlock => ("Code block", ""),
            Btn::Rule => ("Divider", ""),
            Btn::Find => ("Find and replace", "Ctrl+F"),
            Btn::Export => ("Export HTML", "Ctrl+Shift+E"),
            Btn::Settings => ("Settings", "Ctrl+,"),
            Btn::Insert => ("Insert", ""),
        }
    }

    fn icon(self, source: bool) -> Icon {
        match self {
            Btn::Sidebar => Icon::Sidebar,
            Btn::Mode => {
                if source {
                    Icon::View
                } else {
                    Icon::Edit
                }
            }
            Btn::Bold => Icon::Bold,
            Btn::Italic => Icon::Italic,
            Btn::Strike => Icon::Strike,
            Btn::Code => Icon::Code,
            Btn::Heading => Icon::Heading,
            Btn::Bullets => Icon::Bullets,
            Btn::Numbers => Icon::Numbers,
            Btn::Tasks => Icon::Tasks,
            Btn::Quote => Icon::Quote,
            Btn::Link => Icon::Link,
            Btn::Image => Icon::Image,
            Btn::Table => Icon::Table,
            Btn::CodeBlock => Icon::CodeBlock,
            Btn::Rule => Icon::Rule,
            Btn::Find => Icon::Find,
            Btn::Export => Icon::Export,
            Btn::Settings => Icon::Settings,
            Btn::Insert => Icon::Plus,
        }
    }
}

pub struct Toolbar {
    hover: Option<Btn>,
    /// Hover highlight fade-in.
    fade: Anim,
    /// Button rects from the last draw.
    rects: Vec<(Rect, Btn)>,
    /// Button pressed down (drawn darker).
    pub down: Option<Btn>,
}

impl Default for Toolbar {
    fn default() -> Self {
        Toolbar { hover: None, fade: Anim::at(0.0), rects: Vec::new(), down: None }
    }
}

impl Toolbar {
    pub fn at(&self, x: f64, y: f64) -> Option<Btn> {
        self.rects.iter().find(|(r, _)| kit::inside(*r, x, y)).map(|(_, b)| *b)
    }

    pub fn rect_of(&self, b: Btn) -> Option<Rect> {
        self.rects.iter().find(|(_, k)| *k == b).map(|(r, _)| *r)
    }

    /// Pointer moved; true = redraw.
    pub fn motion(&mut self, x: f64, y: f64, now: u64) -> bool {
        let h = self.at(x, y);
        if h == self.hover {
            return false;
        }
        self.hover = h;
        self.fade.set(0.0);
        self.fade.go(1.0, 120.0, now);
        true
    }

    pub fn leave(&mut self) -> bool {
        self.down = None;
        self.hover.take().is_some()
    }

    pub fn animating(&self, now: u64) -> bool {
        self.fade.running(now)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, t: &Theme, scale: f32, bar: Rect, source: bool, now: u64) {
        let f = Fonts::get(text, scale);
        c.set_clip(bar);
        // Same colour as the page, no border: the toolbar reads as part of the document.
        c.fill_rect(bar, t.bg);
        self.rects.clear();
        let b = f.px(BTN);
        let y = bar.y + (bar.h - b) / 2;
        let mut x = bar.x + f.px(8.0);
        for item in LEFT {
            match item {
                None => {
                    let sx = x + f.px(SEP) / 2 - f.px(GAP);
                    c.fill_rect(Rect::new(sx, y + f.px(8.0), f.px(1.0).max(1), b - f.px(16.0)), kit::alpha(t.ui_border, 160));
                    x += f.px(SEP);
                }
                Some(btn) => {
                    self.rects.push((Rect::new(x, y, b, b), *btn));
                    x += b + f.px(GAP);
                }
            }
        }
        let left_end = x;
        let mut rx = bar.x + bar.w - f.px(8.0);
        for btn in RIGHT.iter().rev() {
            rx -= b;
            if rx > left_end {
                self.rects.push((Rect::new(rx, y, b, b), *btn));
            }
            rx -= f.px(GAP);
        }
        // Hide buttons that do not fit (narrow windows): right side wins.
        let right_start = self.rects.iter().filter(|(_, k)| RIGHT.contains(k)).map(|(r, _)| r.x).min().unwrap_or(bar.x + bar.w);
        self.rects.retain(|(r, k)| RIGHT.contains(k) || r.x + r.w <= right_start - f.px(4.0));
        let fade = self.fade.get(now);
        for &(r, btn) in &self.rects {
            let on = btn == Btn::Mode && source;
            if self.down == Some(btn) {
                c.fill_round_rect(r, 6.0 * scale, kit::mix(t.ui_hover, t.ui_fg, 0.12));
            } else if self.hover == Some(btn) {
                let a = (t.ui_hover.a as f32 * fade) as u8;
                c.fill_round_rect(r, 6.0 * scale, kit::alpha(t.ui_hover, a.max(1)));
            } else if on {
                c.fill_round_rect(r, 6.0 * scale, kit::alpha(t.accent, 40));
            }
            // Quiet icons; full colour on hover.
            let col = if on {
                t.accent
            } else if self.hover == Some(btn) || self.down == Some(btn) {
                t.ui_fg
            } else {
                kit::mix(t.bg, t.ui_fg, 0.62)
            };
            icons::draw(text, c, btn.icon(source), r, scale, col);
        }
        c.reset_clip();
    }

    /// Tooltip under the hovered button (drawn last, above the content).
    pub fn draw_tip(&self, text: &mut Text, c: &mut Canvas, t: &Theme, scale: f32, win: Rect, source: bool, now: u64) {
        let Some(btn) = self.hover else { return };
        let Some(r) = self.rect_of(btn) else { return };
        let f = Fonts::get(text, scale);
        let (name, key) = btn.tip(source);
        let label = if key.is_empty() { name.to_string() } else { format!("{name}   {key}") };
        let w = kit::width(text, f.reg, &label) as i32 + f.px(20.0);
        let h = f.px(26.0);
        let x = (r.x + r.w / 2 - w / 2).clamp(win.x + f.px(4.0), win.x + win.w - w - f.px(4.0));
        let lift = ((1.0 - self.fade.get(now)) * 4.0 * scale) as i32;
        let tip = Rect::new(x, r.y + r.h + f.px(6.0) + lift, w, h);
        kit::overlay_box(c, &f, t, tip);
        let b = f.baseline(tip.y, tip.h);
        let nw = kit::width(text, f.reg, name);
        kit::draw_str(text, c, f.reg, name, (tip.x + f.px(10.0)) as f32, b, nw + 1.0, t.ui_fg);
        if !key.is_empty() {
            let kw = kit::width(text, f.reg, key);
            kit::draw_str(text, c, f.reg, key, (tip.x + tip.w - f.px(10.0)) as f32 - kw, b, kw + 1.0, kit::dim(t));
        }
    }
}
