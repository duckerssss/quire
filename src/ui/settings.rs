//! Settings screen (Ctrl+,): config::FIELDS grouped by section. Switches toggle, numbers
//! have − / + buttons, choices cycle on click, text fields edit inline (Enter applies).
//! Every change is written to config.toml at once. Esc closes.

use super::field::TextField;
use super::kit::{self, Fonts};
use crate::api::{mods, CfgValue, FieldKind, Key, Rect, Theme};
use crate::config::{Config, FIELDS};
use crate::gfx::Canvas;
use crate::text::Text;

const ROW: f32 = 40.0;
const HEAD: f32 = 44.0;
const BOX_W: f32 = 640.0;

#[derive(Default)]
pub struct Settings {
    pub open: bool,
    scroll: f64,
    hover: Option<(usize, u8)>,
    /// Field being edited (index into FIELDS) and its text.
    editing: Option<(usize, TextField)>,
}

/// What a click or key did.
pub enum Out {
    None,
    Redraw,
    /// A setting changed: apply and save.
    Changed,
    Closed,
}

struct Row {
    y: i32,
    /// None = section heading.
    field: Option<usize>,
}

impl Settings {
    fn panel(&self, w: i32, h: i32, f: &Fonts) -> Rect {
        let bw = f.px(BOX_W).min(w - f.px(24.0));
        let top = f.px(24.0);
        Rect::new((w - bw) / 2, top, bw, h - 2 * top)
    }

    fn rows(&self, f: &Fonts, p: Rect) -> Vec<Row> {
        let mut out = Vec::new();
        let mut y = p.y + f.px(HEAD) + f.px(8.0) - self.scroll as i32;
        let mut sec = "";
        for (i, d) in FIELDS.iter().enumerate() {
            if d.section != sec {
                sec = d.section;
                out.push(Row { y, field: None });
                y += f.px(32.0);
            }
            out.push(Row { y, field: Some(i) });
            y += f.px(ROW);
        }
        out
    }

    /// Control rects of row `i` at y: (main control, minus, plus).
    fn controls(f: &Fonts, p: Rect, y: i32, kind: FieldKind) -> (Rect, Rect, Rect) {
        let rh = f.px(ROW);
        let right = p.x + p.w - f.px(20.0);
        match kind {
            FieldKind::Bool => {
                let (w, h) = (f.px(38.0), f.px(20.0));
                (Rect::new(right - w, y + (rh - h) / 2, w, h), Rect::default(), Rect::default())
            }
            FieldKind::Num { .. } => {
                let b = f.px(26.0);
                let vw = f.px(64.0);
                let plus = Rect::new(right - b, y + (rh - b) / 2, b, b);
                let val = Rect::new(plus.x - vw, plus.y, vw, b);
                let minus = Rect::new(val.x - b, plus.y, b, b);
                (val, minus, plus)
            }
            _ => {
                let w = f.px(220.0);
                let h = f.px(28.0);
                (Rect::new(right - w, y + (rh - h) / 2, w, h), Rect::default(), Rect::default())
            }
        }
    }

    pub fn show(&mut self) {
        self.open = true;
        self.scroll = 0.0;
        self.editing = None;
    }

    pub fn scroll(&mut self, dy: f64, text: &mut Text, scale: f32, h: i32) -> bool {
        let f = Fonts::get(text, scale);
        let sections = 1 + FIELDS.windows(2).filter(|w| w[0].section != w[1].section).count();
        let total = (f.px(HEAD) + f.px(16.0) + sections as i32 * f.px(32.0) + FIELDS.len() as i32 * f.px(ROW)) as f64;
        let view = (h - 2 * f.px(24.0)) as f64;
        let s = (self.scroll + dy).clamp(0.0, (total - view).max(0.0));
        let changed = s != self.scroll;
        self.scroll = s;
        changed
    }

    fn commit_edit(&mut self, cfg: &mut Config) -> bool {
        if let Some((i, tf)) = self.editing.take() {
            return cfg.set(FIELDS[i].key, CfgValue::Text(tf.text.trim().to_string()));
        }
        false
    }

    pub fn key(&mut self, cfg: &mut Config, key: Key, m: u8, typed: Option<&str>) -> Out {
        if let Some((_, tf)) = self.editing.as_mut() {
            match key {
                Key::Escape => {
                    self.editing = None;
                    return Out::Redraw;
                }
                Key::Enter | Key::Tab => {
                    return if self.commit_edit(cfg) { Out::Changed } else { Out::Redraw };
                }
                _ => {
                    tf.key(key, m, typed);
                    return Out::Redraw;
                }
            }
        }
        match key {
            Key::Escape => {
                self.open = false;
                Out::Closed
            }
            Key::Char(',') if m & mods::CTRL != 0 => {
                self.open = false;
                Out::Closed
            }
            _ => Out::None,
        }
    }

    pub fn press(&mut self, cfg: &mut Config, text: &mut Text, scale: f32, w: i32, h: i32, x: f64, y: f64) -> Out {
        let f = Fonts::get(text, scale);
        let p = self.panel(w, h, &f);
        let mut out = if self.commit_edit(cfg) { Out::Changed } else { Out::None };
        if !kit::inside(p, x, y) {
            self.open = false;
            return Out::Closed;
        }
        // Close button.
        let close = Rect::new(p.x + p.w - f.px(40.0), p.y + f.px(8.0), f.px(28.0), f.px(28.0));
        if kit::inside(close, x, y) {
            self.open = false;
            return Out::Closed;
        }
        if y < (p.y + f.px(HEAD)) as f64 {
            return out;
        }
        for r in self.rows(&f, p) {
            let Some(i) = r.field else { continue };
            if y < r.y as f64 || y >= (r.y + f.px(ROW)) as f64 {
                continue;
            }
            let d = &FIELDS[i];
            let (main, minus, plus) = Self::controls(&f, p, r.y, d.kind);
            let cur = cfg.get(d.key);
            let changed = match (d.kind, cur) {
                (FieldKind::Bool, Some(CfgValue::Bool(b))) => cfg.set(d.key, CfgValue::Bool(!b)),
                (FieldKind::Num { step, .. }, Some(CfgValue::Num(n))) => {
                    if kit::inside(minus, x, y) {
                        cfg.set(d.key, CfgValue::Num(n - step))
                    } else if kit::inside(plus, x, y) {
                        cfg.set(d.key, CfgValue::Num(n + step))
                    } else {
                        false
                    }
                }
                (FieldKind::Choice(cs), Some(CfgValue::Text(t))) => {
                    let k = cs.iter().position(|c| *c == t).map_or(0, |k| (k + 1) % cs.len());
                    cfg.set(d.key, CfgValue::Text(cs[k].to_string()))
                }
                (FieldKind::Text | FieldKind::Font { .. }, Some(CfgValue::Text(t))) => {
                    if kit::inside(main, x, y) {
                        self.editing = Some((i, TextField::with_text(&t)));
                        if !matches!(out, Out::Changed) {
                            out = Out::Redraw;
                        }
                    }
                    false
                }
                _ => false,
            };
            if changed {
                return Out::Changed;
            }
            break;
        }
        out
    }

    pub fn motion(&mut self, text: &mut Text, scale: f32, w: i32, h: i32, x: f64, y: f64) -> bool {
        let f = Fonts::get(text, scale);
        let p = self.panel(w, h, &f);
        let mut hv = None;
        if y >= (p.y + f.px(HEAD)) as f64 {
            for r in self.rows(&f, p) {
                let Some(i) = r.field else { continue };
                if y >= r.y as f64 && y < (r.y + f.px(ROW)) as f64 {
                    let (main, minus, plus) = Self::controls(&f, p, r.y, FIELDS[i].kind);
                    let part = if kit::inside(minus, x, y) {
                        1
                    } else if kit::inside(plus, x, y) {
                        2
                    } else if kit::inside(main, x, y) {
                        3
                    } else {
                        0
                    };
                    hv = Some((i, part));
                }
            }
        }
        let ch = hv != self.hover;
        self.hover = hv;
        ch
    }

    pub fn draw(&mut self, text: &mut Text, c: &mut Canvas, t: &Theme, cfg: &Config, scale: f32, w: i32, h: i32) {
        let f = Fonts::get(text, scale);
        c.fill_rect(Rect::new(0, 0, w, h), t.overlay_dim);
        let p = self.panel(w, h, &f);
        kit::overlay_box(c, &f, t, p);
        let inner = Rect::new(p.x + 1, p.y + f.px(HEAD), p.w - 2, p.h - f.px(HEAD) - f.px(8.0));
        c.set_clip(inner);
        let pad = f.px(20.0) as f32;
        let rows = self.rows(&f, p);
        for r in &rows {
            if r.y > p.y + p.h || r.y + f.px(ROW) < inner.y {
                continue;
            }
            let Some(i) = r.field else {
                let next = rows.iter().find(|q| q.y > r.y && q.field.is_some()).and_then(|q| q.field);
                let sec = next.map_or("", |k| FIELDS[k].section);
                let b = f.baseline(r.y, f.px(32.0));
                kit::draw_str(text, c, f.bold, sec, p.x as f32 + pad, b, p.w as f32, t.accent);
                continue;
            };
            let d = &FIELDS[i];
            let rh = f.px(ROW);
            let hover = self.hover.filter(|h| h.0 == i).map(|h| h.1);
            if hover.is_some() {
                c.fill_round_rect(Rect::new(p.x + f.px(8.0), r.y, p.w - f.px(16.0), rh), 4.0 * scale, t.ui_hover);
            }
            let (main, minus, plus) = Self::controls(&f, p, r.y, d.kind);
            let label_w = (main.x.min(if minus.w > 0 { minus.x } else { main.x }) - p.x) as f32 - pad * 2.0;
            if d.help.is_empty() {
                kit::draw_str(text, c, f.reg, d.label, p.x as f32 + pad, f.baseline(r.y, rh), label_w, t.ui_fg);
            } else {
                let half = rh / 2;
                kit::draw_str(text, c, f.reg, d.label, p.x as f32 + pad, f.baseline(r.y + f.px(2.0), half), label_w, t.ui_fg);
                kit::label(text, c, crate::text::FontStyle::Regular, 12.0 * scale, d.help, p.x as f32 + pad, f.baseline(r.y + half - f.px(2.0), half), label_w, kit::dim(t));
            }
            match (d.kind, cfg.get(d.key)) {
                (FieldKind::Bool, Some(CfgValue::Bool(b))) => kit::switch(c, main, b, t),
                (FieldKind::Num { step, .. }, Some(CfgValue::Num(n))) => {
                    kit::button(text, c, &f, minus, "−", t, false, hover == Some(1), false);
                    kit::button(text, c, &f, plus, "+", t, false, hover == Some(2), false);
                    let s = if step < 1.0 { format!("{n:.2}") } else { format!("{n:.0}") };
                    kit::centered(text, c, &f, f.reg, &s, main, t.ui_fg);
                }
                (FieldKind::Choice(_), Some(CfgValue::Text(s))) => {
                    kit::button(text, c, &f, main, &s, t, false, hover == Some(3), false);
                }
                (_, Some(CfgValue::Text(s))) => match self.editing.as_mut().filter(|e| e.0 == i) {
                    Some((_, tf)) => tf.draw(text, c, &f, t, main, true, "default"),
                    None => {
                        let mut tf = TextField::with_text(&s);
                        tf.anchor = tf.caret;
                        tf.draw(text, c, &f, t, main, false, "default");
                    }
                },
                _ => {}
            }
        }
        c.reset_clip();
        // Header.
        let hb = f.baseline(p.y, f.px(HEAD));
        kit::draw_str(text, c, f.title, "Settings", p.x as f32 + pad, hb, p.w as f32, t.ui_fg);
        let cx = (p.x + p.w - f.px(26.0)) as f32;
        kit::cross(c, cx, (p.y + f.px(22.0)) as f32, f.px(12.0) as f32, f.px(1.5) as f32, kit::dim(t));
        c.fill_rect(Rect::new(p.x + 1, p.y + f.px(HEAD) - 1, p.w - 2, f.px(1.0).max(1)), t.ui_border);
    }
}
