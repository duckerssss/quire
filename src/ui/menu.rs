//! Popup menu (toolbar dropdowns, right-click menus). Items carry an action id the app
//! interprets. Fades and slides in a little when opened (see `anim`).

use crate::api::{Rect, Theme};
use crate::gfx::Canvas;
use crate::text::Text;
use crate::ui::kit::{self, Fonts};

#[derive(Clone, Debug)]
pub struct Item {
    pub label: String,
    pub hint: String,
    /// None = separator.
    pub id: Option<u32>,
    pub danger: bool,
}

impl Item {
    pub fn new(id: u32, label: &str, hint: &str) -> Item {
        Item { label: label.into(), hint: hint.into(), id: Some(id), danger: false }
    }
    pub fn danger(id: u32, label: &str) -> Item {
        Item { label: label.into(), hint: String::new(), id: Some(id), danger: true }
    }
    pub fn sep() -> Item {
        Item { label: String::new(), hint: String::new(), id: None, danger: false }
    }
}

const ROW: f32 = 28.0;
const SEP: f32 = 9.0;
const W: f32 = 230.0;

pub struct Menu {
    pub items: Vec<Item>,
    /// Top-left anchor (buffer px).
    pub at: (i32, i32),
    pub hover: Option<usize>,
    /// Opening animation 0..1.
    pub t: f32,
    rect: Rect,
}

impl Menu {
    pub fn new(items: Vec<Item>, at: (i32, i32)) -> Menu {
        Menu { items, at, hover: None, t: 0.0, rect: Rect::default() }
    }

    fn layout(&self, f: &Fonts, win: Rect) -> (Rect, Vec<(Rect, usize)>) {
        let mut h = f.px(6.0) * 2;
        for it in &self.items {
            h += if it.id.is_some() { f.px(ROW) } else { f.px(SEP) };
        }
        let w = f.px(W);
        let x = self.at.0.min(win.x + win.w - w - f.px(4.0)).max(win.x);
        let y = if self.at.1 + h > win.y + win.h { (self.at.1 - h).max(win.y) } else { self.at.1 };
        let r = Rect::new(x, y, w, h);
        let mut rows = Vec::new();
        let mut yy = y + f.px(6.0);
        for (i, it) in self.items.iter().enumerate() {
            let rh = if it.id.is_some() { f.px(ROW) } else { f.px(SEP) };
            if it.id.is_some() {
                rows.push((Rect::new(x + f.px(5.0), yy, w - f.px(10.0), rh), i));
            }
            yy += rh;
        }
        (r, rows)
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        kit::inside(self.rect, x, y)
    }

    /// Item id under the point.
    pub fn pick(&self, text: &mut Text, scale: f32, win: Rect, x: f64, y: f64) -> Option<u32> {
        let f = Fonts::get(text, scale);
        let (_, rows) = self.layout(&f, win);
        rows.iter().find(|(r, _)| kit::inside(*r, x, y)).and_then(|(_, i)| self.items[*i].id)
    }

    pub fn motion(&mut self, text: &mut Text, scale: f32, win: Rect, x: f64, y: f64) -> bool {
        let f = Fonts::get(text, scale);
        let (_, rows) = self.layout(&f, win);
        let h = rows.iter().find(|(r, _)| kit::inside(*r, x, y)).map(|(_, i)| *i);
        let ch = h != self.hover;
        self.hover = h;
        ch
    }

    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, t: &Theme, scale: f32, win: Rect) {
        let f = Fonts::get(text, scale);
        let (r, rows) = self.layout(&f, win);
        self.rect = r;
        // Grow from 96% height while fading in.
        let e = crate::ui::anim::ease(self.t);
        let rr = Rect::new(r.x, r.y, r.w, ((r.h as f32) * (0.96 + 0.04 * e)).round() as i32);
        kit::overlay_box(c, &f, t, rr);
        c.set_clip(rr);
        let mut yy = r.y + f.px(6.0);
        for (i, it) in self.items.iter().enumerate() {
            match it.id {
                None => {
                    c.fill_rect(Rect::new(r.x + f.px(10.0), yy + f.px(SEP) / 2, r.w - f.px(20.0), f.px(1.0).max(1)), t.ui_border);
                    yy += f.px(SEP);
                }
                Some(_) => {
                    let row = rows.iter().find(|(_, k)| *k == i).map(|(r, _)| *r).unwrap_or_default();
                    if self.hover == Some(i) {
                        c.fill_round_rect(row, 5.0 * scale, if it.danger { kit::alpha(crate::api::Color::rgb(0xe5484d), 50) } else { t.ui_hover });
                    }
                    let b = f.baseline(yy, f.px(ROW));
                    let col = if it.danger { crate::api::Color::rgb(0xe5484d) } else { t.ui_fg };
                    kit::draw_str(text, c, f.reg, &it.label, (r.x + f.px(14.0)) as f32, b, (r.w - f.px(90.0)) as f32, col);
                    if !it.hint.is_empty() {
                        let w = kit::width(text, f.reg, &it.hint);
                        kit::draw_str(text, c, f.reg, &it.hint, (r.x + r.w - f.px(14.0)) as f32 - w, b, w + 1.0, kit::dim(t));
                    }
                    yy += f.px(ROW);
                }
            }
        }
        c.reset_clip();
    }
}
