//! Windows backend: one plain Win32 window, no toolkit. The app draws into a CPU canvas
//! (RGBA); changed regions are converted to a BGRX DIB and blitted with GDI.
//!
//! Keys: Ctrl and Alt chords and named keys arrive as WM_KEYDOWN; typed text (including
//! IME results and AltGr characters) arrives as WM_CHAR. Per-monitor DPI aware (v2).

use super::{App, Platform, WindowOpts};
use crate::api::{mods, CursorShape, Event, Key, Rect, Waker};
use crate::gfx::Canvas;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::Ime::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WM_APP_FRAME: u32 = WM_APP + 1;
const WM_APP_WAKE: u32 = WM_APP + 2;
const CF_UNICODETEXT: u32 = 13;
const WM_MOUSELEAVE: u32 = 0x02a3;

// ------------------------------------------------------------------ state

struct State {
    app: *mut dyn App,
    hwnd: HWND,
    /// The app's canvas (RGBA, bw x bh), kept between frames.
    cpu: Vec<u8>,
    /// What GDI shows (B,G,R,X, same size).
    dib: Vec<u8>,
    w: u32,
    h: u32,
    bw: u32,
    bh: u32,
    scale: f32,
    dirty: Option<Rect>,
    frame_pending: bool,
    queue: VecDeque<Event>,
    dispatching: bool,
    /// Report FirstFrame after the first WM_PAINT.
    first_frame: bool,
    cursor: CursorShape,
    waker: Arc<WinWaker>,
    tracking: bool,
    left_down: bool,
    /// Last press: (time ms, x, y, button, count) for double/triple clicks.
    last_click: (u32, i32, i32, u8, u8),
    /// High surrogate of a WM_CHAR pair.
    surrogate: u16,
    /// IME caret rectangle (logical px).
    ime_rect: Rect,
    /// Saved placement and style while fullscreen.
    fullscreen: Option<(WINDOWPLACEMENT, u32)>,
    /// Item picked in the open context menu.
    menu_pick: Option<u32>,
}

thread_local! {
    static ST: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Run `f` on the state. Never call Win32 functions that send messages to our window
/// inside `f` (they would re-enter the window procedure while ST is borrowed).
fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

fn hwnd() -> Option<HWND> {
    with(|s| s.hwnd)
}

/// Queue an event; deliver now unless the app is already handling one (nested loops).
fn dispatch(e: Event) {
    let run = with(|s| {
        s.queue.push_back(e);
        if s.dispatching {
            false
        } else {
            s.dispatching = true;
            true
        }
    })
    .unwrap_or(false);
    if !run {
        return;
    }
    loop {
        let next = with(|s| s.queue.pop_front().map(|e| (e, s.app))).flatten();
        let Some((e, app)) = next else { break };
        // SAFETY: `app` outlives the message loop and no ST borrow is held while it runs.
        unsafe { (*app).event(&mut Win, e) };
    }
    let again = with(|s| {
        s.dispatching = false;
        s.dirty.is_some()
    })
    .unwrap_or(false);
    if again {
        schedule();
    }
}

/// Post a frame message (drawn on the next loop turn; also during live resize).
fn schedule() {
    let h = with(|s| {
        if s.frame_pending {
            None
        } else {
            s.frame_pending = true;
            Some(s.hwnd)
        }
    })
    .flatten();
    if let Some(h) = h {
        unsafe { PostMessageW(h, WM_APP_FRAME, 0, 0) };
    }
}

/// Draw the damaged region and show it.
fn frame() {
    let Some((damage, mut cpu, bw, bh, app)) = with(|s| {
        s.frame_pending = false;
        if s.dispatching {
            return None;
        }
        let d = s.dirty.take()?;
        Some((d, std::mem::take(&mut s.cpu), s.bw, s.bh, s.app))
    })
    .flatten() else {
        return;
    };
    let size = bw as usize * bh as usize * 4;
    let full = Rect::new(0, 0, bw as i32, bh as i32);
    let damage = damage.intersect(&full).unwrap_or(full);
    if cpu.len() != size {
        cpu = vec![0; size];
    }
    {
        let mut canvas = Canvas::new(&mut cpu, bw, bh);
        canvas.set_clip(damage);
        // SAFETY: see dispatch.
        unsafe { (*app).draw(&mut Win, &mut canvas, damage) };
    }
    let h = with(|s| {
        if s.dib.len() != size {
            s.dib = vec![0; size];
        }
        to_bgrx(&cpu, &mut s.dib, bw, damage);
        s.cpu = cpu;
        s.hwnd
    });
    if let Some(h) = h {
        unsafe {
            if IsWindowVisible(h) != 0 {
                let dc = GetDC(h);
                blit(dc, damage);
                ReleaseDC(h, dc);
            }
        }
    }
}

/// R,G,B,A -> B,G,R,X over `r`.
fn to_bgrx(src: &[u8], dst: &mut [u8], w: u32, r: Rect) {
    let stride = w as usize * 4;
    let (x0, x1) = (r.x.max(0) as usize, (r.x + r.w).max(0) as usize);
    for y in r.y.max(0) as usize..(r.y + r.h).max(0) as usize {
        let a = y * stride + x0 * 4;
        let b = y * stride + x1 * 4;
        if b > src.len() {
            break;
        }
        for (d, p) in dst[a..b].chunks_exact_mut(4).zip(src[a..b].chunks_exact(4)) {
            d[0] = p[2];
            d[1] = p[1];
            d[2] = p[0];
            d[3] = 255;
        }
    }
}

/// Copy rows `r.y .. r.y + r.h` (full width) of the DIB to the window.
fn blit(dc: HDC, r: Rect) {
    let Some((ptr, bw, bh)) = with(|s| (s.dib.as_ptr(), s.bw, s.bh)) else { return };
    if bw == 0 || bh == 0 {
        return;
    }
    let y0 = r.y.clamp(0, bh as i32);
    let y1 = (r.y + r.h).clamp(0, bh as i32);
    if y1 <= y0 {
        return;
    }
    let rows = (y1 - y0) as u32;
    // A top-down DIB header for just the band, pointing at its first row.
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bw as i32,
            biHeight: -(rows as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
    };
    unsafe {
        let band = ptr.add(y0 as usize * bw as usize * 4);
        SetDIBitsToDevice(dc, 0, y0, bw, rows, 0, 0, 0, rows, band as *const c_void, &bmi, DIB_RGB_COLORS);
    }
}

/// Read the client size and DPI; on a change, resize buffers, tell the app and draw now.
fn configure() {
    let Some(h) = hwnd() else { return };
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let dpi = unsafe {
        GetClientRect(h, &mut rc);
        GetDpiForWindow(h)
    };
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let (pw, ph) = ((rc.right - rc.left).max(1) as f32, (rc.bottom - rc.top).max(1) as f32);
    let (w, hh) = ((pw / scale).round().max(1.0) as u32, (ph / scale).round().max(1.0) as u32);
    let (bw, bh) = ((w as f32 * scale).round() as u32, (hh as f32 * scale).round() as u32);
    let ev = with(|s| {
        if (w, hh, bw, bh) == (s.w, s.h, s.bw, s.bh) && scale == s.scale && !s.cpu.is_empty() {
            return None;
        }
        s.w = w;
        s.h = hh;
        s.scale = scale;
        s.bw = bw;
        s.bh = bh;
        s.cpu = vec![0; bw as usize * bh as usize * 4];
        s.dib = vec![0; bw as usize * bh as usize * 4];
        s.dirty = Some(Rect::new(0, 0, bw as i32, bh as i32));
        Some(Event::Configure { w, h: hh, scale })
    })
    .flatten();
    if let Some(e) = ev {
        dispatch(e);
        frame();
    }
}

// ------------------------------------------------------------------ Platform

struct Win;

/// One waker for the run; the window handle is filled in once the window exists.
struct WinWaker {
    hwnd: AtomicUsize,
    flag: AtomicBool,
    early: AtomicBool,
}

impl Waker for WinWaker {
    fn wake(&self) {
        let h = self.hwnd.load(Ordering::Acquire);
        if h == 0 {
            self.early.store(true, Ordering::Release);
            return;
        }
        if self.flag.swap(true, Ordering::AcqRel) {
            return;
        }
        unsafe { PostMessageW(h as HWND, WM_APP_WAKE, 0, 0) };
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl Platform for Win {
    fn set_title(&mut self, title: &str) {
        if let Some(h) = hwnd() {
            let t = wide(title);
            unsafe { SetWindowTextW(h, t.as_ptr()) };
        }
    }
    fn damage(&mut self, r: Option<Rect>) {
        with(|s| {
            let full = Rect::new(0, 0, s.bw as i32, s.bh as i32);
            let r = r.unwrap_or(full);
            s.dirty = Some(s.dirty.map_or(r, |d| d.union(&r)));
        });
        schedule();
    }
    fn set_cursor(&mut self, c: CursorShape) {
        if with(|s| std::mem::replace(&mut s.cursor, c) != c).unwrap_or(false) {
            apply_cursor(c);
        }
    }
    fn set_clipboard(&mut self, text: String) {
        let Some(h) = hwnd() else { return };
        let t: Vec<u16> = text.replace("\r\n", "\n").replace('\n', "\r\n").encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if OpenClipboard(h) == 0 {
                return;
            }
            EmptyClipboard();
            let mem = GlobalAlloc(GMEM_MOVEABLE, t.len() * 2);
            if !mem.is_null() {
                let p = GlobalLock(mem) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(t.as_ptr(), p, t.len());
                    GlobalUnlock(mem);
                    SetClipboardData(CF_UNICODETEXT, mem as HANDLE);
                }
            }
            CloseClipboard();
        }
    }
    fn set_primary(&mut self, _text: String) {}
    fn request_paste(&mut self, primary: bool) {
        if primary {
            return;
        }
        let Some(h) = hwnd() else { return };
        let mut text = String::new();
        unsafe {
            if OpenClipboard(h) == 0 {
                return;
            }
            let mem = GetClipboardData(CF_UNICODETEXT);
            if !mem.is_null() {
                let p = GlobalLock(mem as HGLOBAL) as *const u16;
                if !p.is_null() {
                    let mut n = 0;
                    while *p.add(n) != 0 {
                        n += 1;
                    }
                    text = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
                    GlobalUnlock(mem as HGLOBAL);
                }
            }
            CloseClipboard();
        }
        dispatch(Event::Paste { primary: false, text: text.replace("\r\n", "\n") });
    }
    fn ime_enable(&mut self, _on: bool) {}
    fn ime_cursor_rect(&mut self, r: Rect) {
        with(|s| s.ime_rect = r);
        place_ime();
    }
    fn set_fullscreen(&mut self, on: bool) {
        let Some(h) = hwnd() else { return };
        let is = with(|s| s.fullscreen.is_some()).unwrap_or(false);
        if on == is {
            return;
        }
        unsafe {
            if on {
                let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
                wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
                GetWindowPlacement(h, &mut wp);
                let style = GetWindowLongW(h, GWL_STYLE) as u32;
                with(|s| s.fullscreen = Some((wp, style)));
                let mut mi: MONITORINFO = std::mem::zeroed();
                mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi);
                let r = mi.rcMonitor;
                SetWindowLongW(h, GWL_STYLE, (style & !WS_OVERLAPPEDWINDOW) as i32);
                SetWindowPos(h, HWND_TOP, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
            } else if let Some((wp, style)) = with(|s| s.fullscreen.take()).flatten() {
                SetWindowLongW(h, GWL_STYLE, style as i32);
                SetWindowPlacement(h, &wp);
                SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
            }
        }
    }
    fn set_timer(&mut self, id: u32, ms: u64) {
        if let Some(h) = hwnd() {
            unsafe { SetTimer(h, id as usize + 1, ms.clamp(1, u32::MAX as u64) as u32, None) };
        }
    }
    fn cancel_timer(&mut self, id: u32) {
        if let Some(h) = hwnd() {
            unsafe { KillTimer(h, id as usize + 1) };
        }
    }
    fn waker(&self) -> Arc<dyn Waker> {
        with(|s| s.waker.clone() as Arc<dyn Waker>).expect("backend running")
    }
    fn scale(&self) -> f32 {
        with(|s| s.scale).unwrap_or(1.0)
    }
    fn size(&self) -> (u32, u32) {
        with(|s| (s.w, s.h)).unwrap_or((1, 1))
    }
    fn quit(&mut self) {
        if let Some(h) = hwnd() {
            unsafe { DestroyWindow(h) };
        }
    }
    fn popup_menu(&mut self, items: &[(Option<u32>, &str, &str)], at: (i32, i32)) -> Option<Option<u32>> {
        let h = hwnd()?;
        unsafe {
            let menu = CreatePopupMenu();
            for &(id, label, hint) in items {
                match id {
                    None => {
                        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                    }
                    Some(id) => {
                        let text = if hint.is_empty() { label.to_string() } else { format!("{label}\t{hint}") };
                        let t = wide(&text);
                        AppendMenuW(menu, MF_STRING, id as usize + 1, t.as_ptr());
                    }
                }
            }
            let mut pt = POINT { x: at.0, y: at.1 };
            ClientToScreen(h, &mut pt);
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, pt.x, pt.y, 0, h, std::ptr::null());
            DestroyMenu(menu);
            Some(if cmd > 0 { Some(cmd as u32 - 1) } else { None })
        }
    }
}

fn apply_cursor(c: CursorShape) {
    let id = match c {
        CursorShape::Default => IDC_ARROW,
        CursorShape::Text => IDC_IBEAM,
        CursorShape::Pointer => IDC_HAND,
        CursorShape::EwResize => IDC_SIZEWE,
    };
    unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), id)) };
}

/// Move the IME composition and candidate windows to the caret.
fn place_ime() {
    let Some((h, r, scale)) = with(|s| (s.hwnd, s.ime_rect, s.scale)) else { return };
    unsafe {
        let imc = ImmGetContext(h);
        if imc.is_null() {
            return;
        }
        let x = (r.x as f32 * scale) as i32;
        let y = (r.y as f32 * scale) as i32;
        let bottom = ((r.y + r.h) as f32 * scale) as i32;
        let cf = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: POINT { x, y }, rcArea: RECT { left: 0, top: 0, right: 0, bottom: 0 } };
        ImmSetCompositionWindow(imc, &cf);
        let cand = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: POINT { x, y: bottom },
            rcArea: RECT { left: x, top: y, right: x + 1, bottom },
        };
        ImmSetCandidateWindow(imc, &cand);
        ImmReleaseContext(h, imc);
    }
}

// ------------------------------------------------------------------ input

fn down(vk: u16) -> bool {
    unsafe { (GetKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn mods_now() -> u8 {
    let mut m = 0;
    if down(VK_SHIFT) {
        m |= mods::SHIFT;
    }
    if down(VK_CONTROL) {
        m |= mods::CTRL;
    }
    if down(VK_MENU) {
        m |= mods::ALT;
    }
    if down(VK_LWIN) || down(VK_RWIN) {
        m |= mods::SUPER;
    }
    m
}

/// AltGr shows up as Ctrl+Alt (right Alt): those keys type text, they are not shortcuts.
fn altgr() -> bool {
    down(VK_RMENU) && down(VK_CONTROL)
}

fn named_key(vk: u16) -> Option<Key> {
    Some(match vk {
        VK_RETURN => Key::Enter,
        VK_TAB => Key::Tab,
        VK_BACK => Key::Backspace,
        VK_DELETE => Key::Delete,
        VK_ESCAPE => Key::Escape,
        VK_LEFT => Key::Left,
        VK_RIGHT => Key::Right,
        VK_UP => Key::Up,
        VK_DOWN => Key::Down,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        VK_INSERT => Key::Insert,
        VK_F1..=VK_F24 => Key::F((vk - VK_F1 + 1) as u8),
        _ => return None,
    })
}

/// The unshifted character of a key, for shortcuts (Ctrl+S -> 's', Ctrl+= -> '=').
fn base_char(vk: u16) -> Option<char> {
    let c = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_CHAR) } & 0x7fff;
    char::from_u32(c).filter(|c| !c.is_control()).map(|c| c.to_ascii_lowercase())
}

fn lparam_xy(l: LPARAM) -> (i32, i32) {
    ((l & 0xffff) as i16 as i32, ((l >> 16) & 0xffff) as i16 as i32)
}

fn button(h: HWND, l: LPARAM, b: u8, pressed: bool) {
    let (x, y) = lparam_xy(l);
    let m = mods_now();
    let (scale, clicks) = with(|s| {
        if b == 1 {
            s.left_down = pressed;
        }
        let clicks;
        if pressed {
            let now = unsafe { GetMessageTime() } as u32;
            let (t, lx, ly, lb, n) = s.last_click;
            let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
            let near = (x - lx).abs() <= dx / 2 + 1 && (y - ly).abs() <= dy / 2 + 1;
            let quick = now.wrapping_sub(t) <= unsafe { GetDoubleClickTime() };
            clicks = if lb == b && near && quick { (n % 3) + 1 } else { 1 };
            s.last_click = (now, x, y, b, clicks);
        } else {
            clicks = s.last_click.4.max(1);
        }
        (s.scale, clicks)
    })
    .unwrap_or((1.0, 1));
    unsafe {
        if pressed {
            SetCapture(h);
        } else if !down(VK_LBUTTON) && !down(VK_RBUTTON) && !down(VK_MBUTTON) {
            ReleaseCapture();
        }
    }
    dispatch(Event::Button { x: x as f64 / scale as f64, y: y as f64 / scale as f64, button: b, pressed, clicks, mods: m });
}

// ------------------------------------------------------------------ window procedure

unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_APP_FRAME => {
                frame();
                0
            }
            WM_APP_WAKE => {
                if let Some(wk) = with(|s| s.waker.clone()) {
                    wk.flag.store(false, Ordering::Release);
                }
                dispatch(Event::Wake);
                0
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let dc = BeginPaint(h, &mut ps);
                let r = ps.rcPaint;
                blit(dc, Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top));
                EndPaint(h, &ps);
                if with(|s| std::mem::replace(&mut s.first_frame, false)).unwrap_or(false) {
                    dispatch(Event::FirstFrame(0));
                    dispatch(Event::FirstFrame(1));
                }
                0
            }
            WM_ERASEBKGND => 1,
            WM_SIZE => {
                if w as u32 != SIZE_MINIMIZED {
                    configure();
                }
                0
            }
            WM_DPICHANGED => {
                let r = &*(l as *const RECT);
                SetWindowPos(h, std::ptr::null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                configure();
                0
            }
            WM_CLOSE => {
                dispatch(Event::CloseRequested);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            WM_SETFOCUS => {
                dispatch(Event::Focus(true));
                0
            }
            WM_KILLFOCUS => {
                dispatch(Event::Focus(false));
                0
            }
            WM_TIMER => {
                KillTimer(h, w);
                if w > 0 {
                    dispatch(Event::Timer(w as u32 - 1));
                }
                0
            }
            WM_SETCURSOR if (l & 0xffff) as u32 == HTCLIENT => {
                apply_cursor(with(|s| s.cursor).unwrap_or(CursorShape::Default));
                1
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = w as u16;
                let m = mods_now();
                // Alt+F4 and Alt+Space stay with Windows (close, window menu).
                if msg == WM_SYSKEYDOWN && (vk == VK_F4 || vk == VK_SPACE) {
                    return DefWindowProcW(h, msg, w, l);
                }
                if let Some(k) = named_key(vk) {
                    dispatch(Event::Key { key: k, mods: m, text: None });
                    return 0;
                }
                if m & (mods::CTRL | mods::ALT) != 0 && !altgr() {
                    if let Some(c) = base_char(vk) {
                        dispatch(Event::Key { key: Key::Char(c), mods: m, text: None });
                    }
                    return 0;
                }
                // Plain typing: TranslateMessage turns it into WM_CHAR.
                if msg == WM_SYSKEYDOWN { DefWindowProcW(h, msg, w, l) } else { 0 }
            }
            WM_SYSKEYUP if w as u16 == VK_MENU || w as u16 == VK_F10 => 0,
            WM_SYSCHAR => 0,
            WM_CHAR => {
                let u = w as u16;
                // Shortcut keys already went out as WM_KEYDOWN; their control chars are noise.
                if mods_now() & mods::CTRL != 0 && !altgr() {
                    return 0;
                }
                let ch = if (0xd800..0xdc00).contains(&u) {
                    with(|s| s.surrogate = u);
                    return 0;
                } else if (0xdc00..0xe000).contains(&u) {
                    let hi = with(|s| std::mem::take(&mut s.surrogate)).unwrap_or(0);
                    char::decode_utf16([hi, u]).next().and_then(|r| r.ok())
                } else {
                    char::from_u32(u as u32)
                };
                if let Some(c) = ch.filter(|c| !c.is_control()) {
                    let m = mods_now() & mods::SHIFT;
                    dispatch(Event::Key { key: Key::Char(c), mods: m, text: Some(c.to_string()) });
                }
                0
            }
            WM_IME_STARTCOMPOSITION => {
                place_ime();
                DefWindowProcW(h, msg, w, l)
            }
            WM_LBUTTONDOWN => {
                button(h, l, 1, true);
                0
            }
            WM_LBUTTONUP => {
                button(h, l, 1, false);
                0
            }
            WM_RBUTTONDOWN => {
                button(h, l, 3, true);
                0
            }
            WM_RBUTTONUP => {
                button(h, l, 3, false);
                0
            }
            WM_MBUTTONDOWN => {
                button(h, l, 2, true);
                0
            }
            WM_MBUTTONUP => {
                button(h, l, 2, false);
                0
            }
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(l);
                let start = with(|s| !std::mem::replace(&mut s.tracking, true)).unwrap_or(false);
                if start {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    TrackMouseEvent(&mut t);
                }
                let (scale, left) = with(|s| (s.scale, s.left_down)).unwrap_or((1.0, false));
                dispatch(Event::Motion { x: x as f64 / scale as f64, y: y as f64 / scale as f64, left_down: left });
                0
            }
            WM_MOUSELEAVE => {
                with(|s| s.tracking = false);
                dispatch(Event::Leave);
                0
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let d = ((w >> 16) & 0xffff) as i16 as f64 / 120.0 * 48.0;
                if msg == WM_MOUSEWHEEL {
                    dispatch(Event::Scroll { dx: 0.0, dy: -d });
                } else {
                    dispatch(Event::Scroll { dx: d, dy: 0.0 });
                }
                0
            }
            WM_DROPFILES => {
                let drop = w as HDROP;
                let n = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
                let mut paths = Vec::new();
                for i in 0..n {
                    let len = DragQueryFileW(drop, i, std::ptr::null_mut(), 0) as usize;
                    let mut buf = vec![0u16; len + 1];
                    DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32);
                    paths.push(std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len])));
                }
                DragFinish(drop);
                if !paths.is_empty() {
                    dispatch(Event::Drop(paths));
                }
                0
            }
            _ => DefWindowProcW(h, msg, w, l),
        }
    }
}

// ------------------------------------------------------------------ run

/// Windows "apps use dark mode" setting (None if unreadable).
pub fn system_dark() -> Option<bool> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let val = wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut data as *mut u32 as *mut c_void, &mut size)
    };
    (r == 0).then_some(data == 0)
}

pub fn run(opts: WindowOpts, app: &mut dyn App) -> Result<(), String> {
    let tr = std::env::var_os("MDED_TRACE").is_some();
    let t0 = std::time::Instant::now();
    let mark = |what: &str| {
        if tr {
            eprintln!("win {what:<12} {:8.3} ms", t0.elapsed().as_secs_f64() * 1000.0);
        }
    };
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst = GetModuleHandleW(std::ptr::null());
        let class = wide("QuireWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: inst,
            hIcon: LoadIconW(inst, 1 as _),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        if RegisterClassExW(&wc) == 0 {
            return Err("RegisterClassExW failed".into());
        }
        // Outer size for the requested client size at the system DPI.
        let dpi = GetDpiForSystem().max(96);
        let scale = dpi as f32 / 96.0;
        let mut r = RECT { left: 0, top: 0, right: (opts.w as f32 * scale) as i32, bottom: (opts.h as f32 * scale) as i32 };
        AdjustWindowRectExForDpi(&mut r, WS_OVERLAPPEDWINDOW, 0, 0, dpi);
        let title = wide(&opts.title);
        mark("class");
        let h = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            r.right - r.left,
            r.bottom - r.top,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            inst,
            std::ptr::null(),
        );
        if h.is_null() {
            return Err("CreateWindowExW failed".into());
        }
        mark("window");
        if system_dark().unwrap_or(false) {
            let on: BOOL = 1;
            // DWMWA_USE_IMMERSIVE_DARK_MODE: dark title bar.
            DwmSetWindowAttribute(h, 20, &on as *const BOOL as *const c_void, 4);
        }
        DragAcceptFiles(h, 1);
        let waker = Arc::new(WinWaker { hwnd: AtomicUsize::new(h as usize), flag: AtomicBool::new(false), early: AtomicBool::new(false) });
        // SAFETY: `app` lives on the caller's stack for the whole message loop.
        let app: *mut dyn App = std::mem::transmute::<&mut dyn App, &'static mut dyn App>(app);
        ST.with(|s| {
            *s.borrow_mut() = Some(State {
                app,
                hwnd: h,
                cpu: Vec::new(),
                dib: Vec::new(),
                w: 0,
                h: 0,
                bw: 0,
                bh: 0,
                scale: 1.0,
                dirty: None,
                frame_pending: false,
                queue: VecDeque::new(),
                dispatching: false,
                first_frame: true,
                cursor: CursorShape::Default,
                waker: waker.clone(),
                tracking: false,
                left_down: false,
                last_click: (0, 0, 0, 0, 0),
                surrogate: 0,
                ime_rect: Rect::default(),
                fullscreen: None,
                menu_pick: None,
            })
        });
        // First frame into the buffer before the window shows, so it never appears empty.
        configure();
        mark("first draw");
        ShowWindow(h, SW_SHOWDEFAULT);
        UpdateWindow(h);
        mark("shown");
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = with(|s| s.menu_pick.take());
    }
    Ok(())
}
