//! Keyboard (own xkbcommon handling, key repeat, lazy compose), pointer (clicks, wheel,
//! cursor shapes) and IME (text-input-v3).

use super::{Own, Quiet, State};
use crate::api::{CursorShape, Event, Key, Rect, mods};

use smithay_client_toolkit::dispatch2::Dispatch2;
use std::time::{Duration, Instant};
use wayland_client::globals::GlobalList;
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat};
use wayland_client::{Connection, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use xkbcommon::xkb;

/// Two presses closer than this (and `CLICK_SLOP` px) count as a double/triple click.
const CLICK_MS: u32 = 400;
const CLICK_SLOP: f64 = 4.0;
/// Logical px per wheel notch.
const NOTCH_PX: f64 = 48.0;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

#[derive(Default)]
pub(crate) struct Input {
    // Keyboard.
    keyboard: Option<(wl_seat::WlSeat, wl_keyboard::WlKeyboard)>,
    xkb_ctx: Option<xkb::Context>,
    keymap: Option<xkb::Keymap>,
    xkb_state: Option<xkb::State>,
    compose: Option<xkb::compose::State>,
    compose_tried: bool,
    mods: u8,
    /// Repeat rate (keys/s) and delay (ms); rate 0 disables repeat.
    repeat_rate: u32,
    repeat_delay: u32,
    /// Keycode being repeated and when it fires next.
    repeat: Option<(u32, Instant)>,
    /// The compositor sends repeated keys itself (wl_keyboard v10); no local repeat.
    server_repeat: bool,

    // Pointer.
    pointer: Option<(wl_seat::WlSeat, wl_pointer::WlPointer)>,
    shape_mgr: Option<WpCursorShapeManagerV1>,
    shape_dev: Option<WpCursorShapeDeviceV1>,
    cursor: Option<CursorShape>,
    enter_serial: Option<u32>,
    x: f64,
    y: f64,
    left_down: bool,
    /// Last press: button, time (ms), position, click count.
    last_press: Option<(u32, u32, f64, f64, u8)>,
    /// Axis values gathered within one wl_pointer.frame: [horizontal, vertical].
    ax_v120: [i32; 2],
    ax_discrete: [i32; 2],
    ax_smooth: [f64; 2],

    // IME.
    ti_mgr: Option<ZwpTextInputManagerV3>,
    ti: Option<(wl_seat::WlSeat, ZwpTextInputV3)>,
    ti_entered: bool,
    ime_on: bool,
    ime_rect: Rect,
    pending_preedit: Option<(String, i32, i32)>,
    pending_commit: Option<String>,
    has_preedit: bool,
}

impl Input {
    pub(super) fn bind_globals(&mut self, globals: &GlobalList, qh: &QueueHandle<State>) {
        self.shape_mgr = globals.bind::<WpCursorShapeManagerV1, State, Quiet>(qh, 1..=1, Quiet).ok();
        self.ti_mgr = globals.bind::<ZwpTextInputManagerV3, State, Quiet>(qh, 1..=1, Quiet).ok();
    }

    pub(super) fn add_seat(&mut self, seat: &wl_seat::WlSeat, qh: &QueueHandle<State>) {
        if self.ti.is_none() {
            if let Some(m) = &self.ti_mgr {
                self.ti = Some((seat.clone(), m.get_text_input(seat, qh, Own)));
            }
        }
    }

    pub(super) fn remove_seat(&mut self, seat: &wl_seat::WlSeat) {
        if self.ti.as_ref().is_some_and(|(s, _)| s == seat) {
            if let Some((_, ti)) = self.ti.take() {
                ti.destroy();
            }
            self.ti_entered = false;
        }
    }

    pub(super) fn add_keyboard(&mut self, seat: &wl_seat::WlSeat, qh: &QueueHandle<State>) {
        if self.keyboard.is_none() {
            self.keyboard = Some((seat.clone(), seat.get_keyboard(qh, Own)));
        }
    }

    pub(super) fn remove_keyboard(&mut self, seat: &wl_seat::WlSeat) {
        if self.keyboard.as_ref().is_some_and(|(s, _)| s == seat) {
            if let Some((_, kb)) = self.keyboard.take() {
                if kb.version() >= 3 {
                    kb.release();
                }
            }
            self.repeat = None;
        }
    }

    pub(super) fn add_pointer(&mut self, seat: &wl_seat::WlSeat, qh: &QueueHandle<State>) {
        if self.pointer.is_none() {
            let p = seat.get_pointer(qh, Own);
            self.shape_dev = self.shape_mgr.as_ref().map(|m| m.get_pointer(&p, qh, Quiet));
            self.pointer = Some((seat.clone(), p));
        }
    }

    pub(super) fn remove_pointer(&mut self, seat: &wl_seat::WlSeat) {
        if self.pointer.as_ref().is_some_and(|(s, _)| s == seat) {
            if let Some(d) = self.shape_dev.take() {
                d.destroy();
            }
            if let Some((_, p)) = self.pointer.take() {
                if p.version() >= 3 {
                    p.release();
                }
            }
            self.enter_serial = None;
        }
    }

    pub(super) fn set_cursor(&mut self, c: CursorShape) {
        if self.cursor == Some(c) {
            return;
        }
        self.cursor = Some(c);
        self.apply_cursor();
    }

    fn apply_cursor(&self) {
        if let (Some(dev), Some(serial)) = (&self.shape_dev, self.enter_serial) {
            let shape = match self.cursor.unwrap_or(CursorShape::Default) {
                CursorShape::Default => Shape::Default,
                CursorShape::Text => Shape::Text,
                CursorShape::Pointer => Shape::Pointer,
                CursorShape::EwResize => Shape::EwResize,
            };
            dev.set_shape(serial, shape);
        }
    }

    pub(super) fn repeat_deadline(&self) -> Option<Instant> {
        self.repeat.map(|r| r.1)
    }

    pub(super) fn repeat_due(&self, now: Instant) -> bool {
        self.repeat.is_some_and(|r| r.1 <= now)
    }

    // Reached only through Platform methods; silence dead-code until the app calls them.
    #[allow(dead_code)]
    pub(super) fn ime_enable(&mut self, on: bool) {
        if self.ime_on == on {
            return;
        }
        self.ime_on = on;
        if let (Some((_, ti)), true) = (&self.ti, self.ti_entered) {
            if on {
                enable_ti(ti, self.ime_rect);
            } else {
                ti.disable();
                ti.commit();
            }
        }
    }

    #[allow(dead_code)]
    pub(super) fn ime_cursor_rect(&mut self, r: Rect) {
        if self.ime_rect == r {
            return;
        }
        self.ime_rect = r;
        if let (Some((_, ti)), true, true) = (&self.ti, self.ti_entered, self.ime_on) {
            ti.set_cursor_rectangle(r.x, r.y, r.w, r.h);
            ti.commit();
        }
    }

    fn compute_mods(&mut self) {
        let Some(s) = &self.xkb_state else { return };
        let on = |name: &str| s.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
        let mut m = 0;
        if on(xkb::MOD_NAME_SHIFT) {
            m |= mods::SHIFT;
        }
        if on(xkb::MOD_NAME_CTRL) {
            m |= mods::CTRL;
        }
        if on(xkb::MOD_NAME_ALT) {
            m |= mods::ALT;
        }
        if on(xkb::MOD_NAME_LOGO) {
            m |= mods::SUPER;
        }
        self.mods = m;
    }

    /// Load the compose table on first use (a dead key or Multi_key), not at startup.
    fn ensure_compose(&mut self) {
        if self.compose_tried {
            return;
        }
        self.compose_tried = true;
        let Some(ctx) = &self.xkb_ctx else { return };
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .filter_map(std::env::var_os)
            .find(|v| !v.is_empty())
            .unwrap_or_else(|| "C".into());
        if let Ok(table) =
            xkb::compose::Table::new_from_locale(ctx, &locale, xkb::compose::COMPILE_NO_FLAGS)
        {
            self.compose = Some(xkb::compose::State::new(&table, xkb::compose::STATE_NO_FLAGS));
        }
    }

    /// Translate one key press into an app event (None for modifiers and swallowed
    /// compose steps).
    fn key_event(&mut self, code: u32) -> Option<Event> {
        let kc = xkb::Keycode::new(code);
        let sym = self.xkb_state.as_ref()?.key_get_one_sym(kc);
        let raw = sym.raw();
        if is_modifier(raw) {
            return None;
        }
        if self.compose.is_none() && is_compose_start(raw) {
            self.ensure_compose();
        }
        if let Some(cs) = &mut self.compose {
            if cs.feed(sym) == xkb::compose::FeedResult::Accepted {
                match cs.status() {
                    xkb::compose::Status::Composing => return None,
                    xkb::compose::Status::Composed => {
                        let t = cs.utf8();
                        cs.reset();
                        return t.filter(|t| !t.is_empty()).map(Event::Commit);
                    }
                    xkb::compose::Status::Cancelled => {
                        cs.reset();
                        return None;
                    }
                    xkb::compose::Status::Nothing => {}
                }
            }
        }
        let m = self.mods;
        if let Some(key) = named_key(raw) {
            return Some(Event::Key { key, mods: m, text: None });
        }
        let key = self.base_key(kc, raw);
        let text = if m & (mods::CTRL | mods::ALT) != 0 {
            None
        } else {
            let s = self.xkb_state.as_ref()?.key_get_utf8(kc);
            (!s.is_empty() && !s.chars().any(|c| c.is_control())).then_some(s)
        };
        Some(Event::Key { key, mods: m, text })
    }

    /// Lowercase level-0 symbol of the key for shortcuts (Ctrl+Shift+Z -> 'z',
    /// Ctrl+Shift+7 -> '7'). On non-Latin layouts, use the first layout of this key
    /// that has an ASCII symbol so Ctrl+C still works.
    fn base_key(&self, kc: xkb::Keycode, sym: u32) -> Key {
        let (Some(map), Some(st)) = (&self.keymap, &self.xkb_state) else {
            return Key::Other(sym);
        };
        let level0 = |layout| {
            map.key_get_syms_by_level(kc, layout, 0)
                .first()
                .map_or(0, |s| xkb::keysym_to_utf32(*s))
        };
        let mut c = level0(st.key_get_layout(kc));
        if !(c < 0x80 && (c as u8).is_ascii_graphic()) {
            for l in 0..map.num_layouts_for_key(kc) {
                let a = level0(l);
                if a < 0x80 && (a as u8).is_ascii_graphic() {
                    c = a;
                    break;
                }
            }
        }
        if c == 0 {
            c = xkb::keysym_to_utf32(xkb::Keysym::new(sym));
        }
        match char::from_u32(c).filter(|ch| *ch != '\0') {
            Some(ch) => Key::Char(ch.to_lowercase().next().unwrap_or(ch)),
            None => Key::Other(sym),
        }
    }
}

fn enable_ti(ti: &ZwpTextInputV3, r: Rect) {
    ti.enable();
    ti.set_content_type(
        zwp_text_input_v3::ContentHint::None,
        zwp_text_input_v3::ContentPurpose::Normal,
    );
    ti.set_cursor_rectangle(r.x, r.y, r.w, r.h);
    ti.commit();
}

fn is_modifier(sym: u32) -> bool {
    matches!(sym, 0xffe1..=0xffee | 0xfe01..=0xfe0f | 0xfe11..=0xfe13 | 0xff7e | 0xff7f)
}

fn is_compose_start(sym: u32) -> bool {
    // dead_* keys and Multi_key.
    matches!(sym, 0xfe50..=0xfe93 | 0xff20)
}

fn named_key(sym: u32) -> Option<Key> {
    Some(match sym {
        0xff0d | 0xff8d => Key::Enter,
        0xff09 | 0xfe20 => Key::Tab,
        0xff08 => Key::Backspace,
        0xffff | 0xff9f => Key::Delete,
        0xff1b => Key::Escape,
        0xff51 | 0xff96 => Key::Left,
        0xff52 | 0xff97 => Key::Up,
        0xff53 | 0xff98 => Key::Right,
        0xff54 | 0xff99 => Key::Down,
        0xff50 | 0xff95 => Key::Home,
        0xff57 | 0xff9c => Key::End,
        0xff55 | 0xff9a => Key::PageUp,
        0xff56 | 0xff9b => Key::PageDown,
        0xff63 | 0xff9e => Key::Insert,
        0xffbe..=0xffe0 => Key::F((sym - 0xffbe + 1) as u8),
        _ => return None,
    })
}

impl State {
    pub(super) fn key_repeat(&mut self, now: Instant) {
        let Some((code, _)) = self.input.repeat else { return };
        if self.input.repeat_rate == 0 {
            self.input.repeat = None;
            return;
        }
        let gap = Duration::from_micros(1_000_000 / self.input.repeat_rate as u64);
        self.input.repeat = Some((code, now + gap));
        if let Some(e) = self.input.key_event(code) {
            self.events.push(e);
        }
    }

    fn pointer_button(&mut self, serial: u32, time: u32, button: u32, pressed: bool) {
        let b = match button {
            BTN_LEFT => 1,
            BTN_MIDDLE => 2,
            BTN_RIGHT => 3,
            _ => return,
        };
        self.last_serial = serial;
        let inp = &mut self.input;
        if b == 1 {
            inp.left_down = pressed;
        }
        let clicks = if pressed {
            let n = match inp.last_press {
                Some((lb, lt, lx, ly, n))
                    if lb == button
                        && time.wrapping_sub(lt) <= CLICK_MS
                        && (inp.x - lx).abs() <= CLICK_SLOP
                        && (inp.y - ly).abs() <= CLICK_SLOP =>
                {
                    if n >= 3 { 1 } else { n + 1 }
                }
                _ => 1,
            };
            inp.last_press = Some((button, time, inp.x, inp.y, n));
            n
        } else {
            inp.last_press.map_or(1, |p| p.4)
        };
        self.events.push(Event::Button { x: inp.x, y: inp.y, button: b, pressed, clicks, mods: inp.mods });
    }

    /// Emit the scroll gathered in one pointer frame: value120 beats discrete beats smooth.
    fn pointer_flush_axis(&mut self) {
        let inp = &mut self.input;
        let mut d = [0.0f64; 2];
        for (i, v) in d.iter_mut().enumerate() {
            *v = if inp.ax_v120[i] != 0 {
                inp.ax_v120[i] as f64 / 120.0 * NOTCH_PX
            } else if inp.ax_discrete[i] != 0 {
                inp.ax_discrete[i] as f64 * NOTCH_PX
            } else {
                inp.ax_smooth[i]
            };
        }
        inp.ax_v120 = [0; 2];
        inp.ax_discrete = [0; 2];
        inp.ax_smooth = [0.0; 2];
        if d[0] != 0.0 || d[1] != 0.0 {
            self.events.push(Event::Scroll { dx: d[0], dy: d[1] });
        }
    }
}

impl Dispatch2<wl_keyboard::WlKeyboard, State> for Own {
    fn event(
        &self,
        st: &mut State,
        _: &wl_keyboard::WlKeyboard,
        ev: wl_keyboard::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let inp = &mut st.input;
        match ev {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                if format != WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) {
                    return;
                }
                let ctx = inp.xkb_ctx.get_or_insert_with(|| xkb::Context::new(xkb::CONTEXT_NO_FLAGS));
                // SAFETY: FFI; the compositor's fd holds a keymap of `size` bytes. xkbcommon
                // maps it privately read-only and copies what it needs.
                let km = unsafe {
                    xkb::Keymap::new_from_fd(
                        ctx,
                        fd,
                        size as usize,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::COMPILE_NO_FLAGS,
                    )
                };
                if let Ok(Some(km)) = km {
                    inp.xkb_state = Some(xkb::State::new(&km));
                    inp.keymap = Some(km);
                    inp.compute_mods();
                }
            }
            wl_keyboard::Event::Enter { serial, .. } => {
                st.last_serial = serial;
                st.events.push(Event::Focus(true));
            }
            wl_keyboard::Event::Leave { .. } => {
                inp.repeat = None;
                st.events.push(Event::Focus(false));
            }
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                if let Some(s) = &mut inp.xkb_state {
                    s.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
                inp.compute_mods();
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                inp.repeat_rate = rate.max(0) as u32;
                inp.repeat_delay = delay.max(0) as u32;
                if inp.repeat_rate == 0 {
                    inp.repeat = None;
                }
            }
            wl_keyboard::Event::Key { serial, key, state, .. } => {
                let code = key + 8;
                let state = match state {
                    WEnum::Value(v) => u32::from(v),
                    WEnum::Unknown(u) => u,
                };
                match state {
                    // Pressed.
                    1 => {
                        st.last_serial = serial;
                        let ev = inp.key_event(code);
                        let repeats = ev.is_some()
                            && !inp.server_repeat
                            && inp.repeat_rate > 0
                            && inp.keymap.as_ref().is_some_and(|k| k.key_repeats(xkb::Keycode::new(code)));
                        inp.repeat = repeats.then(|| {
                            (code, Instant::now() + Duration::from_millis(inp.repeat_delay as u64))
                        });
                        if let Some(e) = ev {
                            st.events.push(e);
                        }
                    }
                    // Repeated (wl_keyboard v10: the compositor repeats for us).
                    2 => {
                        inp.server_repeat = true;
                        inp.repeat = None;
                        if let Some(e) = inp.key_event(code) {
                            st.events.push(e);
                        }
                    }
                    // Released.
                    _ => {
                        if inp.repeat.is_some_and(|r| r.0 == code) {
                            inp.repeat = None;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch2<wl_pointer::WlPointer, State> for Own {
    fn event(
        &self,
        st: &mut State,
        ptr: &wl_pointer::WlPointer,
        ev: wl_pointer::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let inp = &mut st.input;
        match ev {
            wl_pointer::Event::Enter { serial, surface_x, surface_y, .. } => {
                inp.enter_serial = Some(serial);
                inp.x = surface_x;
                inp.y = surface_y;
                inp.apply_cursor();
                st.events.push(Event::Motion { x: surface_x, y: surface_y, left_down: inp.left_down });
            }
            wl_pointer::Event::Leave { .. } => {
                inp.enter_serial = None;
                st.events.push(Event::Leave);
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                inp.x = surface_x;
                inp.y = surface_y;
                st.events.push(Event::Motion { x: surface_x, y: surface_y, left_down: inp.left_down });
            }
            wl_pointer::Event::Button { serial, time, button, state } => {
                let pressed = state == WEnum::Value(wl_pointer::ButtonState::Pressed);
                st.pointer_button(serial, time, button, pressed);
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                if let Some(i) = axis_index(axis) {
                    inp.ax_smooth[i] += value;
                }
                if ptr.version() < 5 {
                    st.pointer_flush_axis();
                }
            }
            wl_pointer::Event::AxisDiscrete { axis, discrete } => {
                if let Some(i) = axis_index(axis) {
                    inp.ax_discrete[i] += discrete;
                }
            }
            wl_pointer::Event::AxisValue120 { axis, value120 } => {
                if let Some(i) = axis_index(axis) {
                    inp.ax_v120[i] += value120;
                }
            }
            wl_pointer::Event::Frame => st.pointer_flush_axis(),
            _ => {}
        }
    }
}

fn axis_index(axis: WEnum<wl_pointer::Axis>) -> Option<usize> {
    match axis {
        WEnum::Value(wl_pointer::Axis::HorizontalScroll) => Some(0),
        WEnum::Value(wl_pointer::Axis::VerticalScroll) => Some(1),
        _ => None,
    }
}

impl Dispatch2<ZwpTextInputV3, State> for Own {
    fn event(
        &self,
        st: &mut State,
        ti: &ZwpTextInputV3,
        ev: zwp_text_input_v3::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let inp = &mut st.input;
        match ev {
            zwp_text_input_v3::Event::Enter { .. } => {
                inp.ti_entered = true;
                if inp.ime_on {
                    enable_ti(ti, inp.ime_rect);
                }
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                inp.ti_entered = false;
                ti.disable();
                ti.commit();
                inp.pending_preedit = None;
                inp.pending_commit = None;
                if inp.has_preedit {
                    inp.has_preedit = false;
                    st.events.push(Event::Preedit(None));
                }
            }
            zwp_text_input_v3::Event::PreeditString { text, cursor_begin, cursor_end } => {
                inp.pending_preedit = text.map(|t| (t, cursor_begin, cursor_end));
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                inp.pending_commit = text;
            }
            zwp_text_input_v3::Event::Done { .. } => {
                // Protocol order: drop the old preedit, insert the commit, show the new preedit.
                if let Some(t) = inp.pending_commit.take() {
                    if !t.is_empty() {
                        st.events.push(Event::Commit(t));
                    }
                }
                match inp.pending_preedit.take() {
                    Some((t, b, e)) if !t.is_empty() => {
                        let cur = (b >= 0 && e >= b && e as usize <= t.len())
                            .then_some(b as usize..e as usize);
                        inp.has_preedit = true;
                        st.events.push(Event::Preedit(Some((t, cur))));
                    }
                    _ => {
                        if inp.has_preedit {
                            inp.has_preedit = false;
                            st.events.push(Event::Preedit(None));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
