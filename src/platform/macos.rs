//! macOS backend: one AppKit window with a layer-backed NSView. The app draws into a CPU
//! canvas (premultiplied RGBA); each frame is handed to the view's CALayer as a CGImage.
//!
//! Keys: Command and Control both map to `mods::CTRL` (so Cmd+S saves and vim's Ctrl+R
//! works), Option maps to `mods::ALT`. Text goes through NSTextInputClient, so dead keys,
//! Option-characters and IMEs work. Ctrl+click is a right click.

use super::{App, Platform, WindowOpts};
use crate::api::{mods, CursorShape, Event, Key, Rect, Waker};
use crate::gfx::Canvas;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, AllocAnyThread, ClassType, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSCursor, NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem, NSPasteboard,
    NSPasteboardTypeString, NSResponder, NSTextInputClient, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::CGFloat;
use objc2_core_foundation::CFRetained;
use objc2_io_surface::IOSurfaceRef;
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSAttributedStringKey, NSNotFound, NSNotification, NSNumber, NSObject,
    NSObjectProtocol, NSPoint, NSRange, NSRangePointer, NSRect, NSSize, NSString, NSUInteger,
};
use objc2_quartz_core::CATransaction;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

// ------------------------------------------------------------------ state

struct State {
    app: *mut dyn App,
    win: Retained<NSWindow>,
    view: Retained<View>,
    /// The app's canvas (RGBA, bw x bh), kept between frames.
    cpu: Vec<u8>,
    /// IOSurfaces shown by the layer (shared with the window server, so presenting
    /// copies nothing), each with the region it missed since it was last filled.
    surfaces: Vec<(CFRetained<IOSurfaceRef>, Option<Rect>)>,
    /// Item picked in the open context menu.
    menu_pick: Option<u32>,
    bw: u32,
    bh: u32,
    /// Logical size and backing scale.
    w: u32,
    h: u32,
    scale: f32,
    dirty: Option<Rect>,
    frame_pending: bool,
    queue: VecDeque<Event>,
    dispatching: bool,
    first_frame: bool,
    ime_rect: Rect,
    /// IME preedit text (NSTextInputClient marked text).
    marked: String,
    /// Key being interpreted by interpretKeyEvents (key, mods).
    pending_key: Option<(Key, u8)>,
    left_down: bool,
    fullscreen: bool,
    waker: Arc<MacWaker>,
}

thread_local! {
    static ST: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

/// Queue an event and, unless already inside the app, deliver everything queued.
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
        // SAFETY: `app` outlives the event loop (run never returns while it is alive) and
        // no borrow of ST is held while the app runs.
        unsafe { (*app).event(&mut Mac, e) };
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

/// Mark damage and schedule a frame on the next run loop turn (common modes, so it also
/// runs during live resize).
fn schedule() {
    let view = with(|s| {
        if s.frame_pending {
            None
        } else {
            s.frame_pending = true;
            Some(s.view.clone())
        }
    })
    .flatten();
    if let Some(v) = view {
        let modes = NSArray::from_retained_slice(&[NSString::from_str("kCFRunLoopCommonModes")]);
        unsafe {
            let _: () = msg_send![&*v, performSelector: sel!(mdedFrame), withObject: None::<&AnyObject>, afterDelay: 0.0f64, inModes: &*modes];
        }
    }
}

/// Draw the damaged region and present it.
fn frame() {
    let Some((damage, mut cpu, bw, bh, app)) = with(|s| {
        s.frame_pending = false;
        if s.dispatching {
            // A nested run loop (context menu, dialog) inside an app event: draw after it.
            return None;
        }
        let d = s.dirty.take()?;
        Some((d, std::mem::take(&mut s.cpu), s.bw, s.bh, s.app))
    })
    .flatten() else {
        return;
    };
    let t = std::time::Instant::now();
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
        unsafe { (*app).draw(&mut Mac, &mut canvas, damage) };
    }
    let t_draw = t.elapsed();
    let first = with(|s| {
        present(s, &cpu, damage);
        s.cpu = cpu;
        std::mem::replace(&mut s.first_frame, false)
    })
    .unwrap_or(false);
    if std::env::var_os("MDED_FRAMES").is_some() {
        eprintln!(
            "frame {}x{} draw {:.2} ms total {:.2} ms",
            damage.w,
            damage.h,
            t_draw.as_secs_f64() * 1000.0,
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
    if first {
        dispatch(Event::FirstFrame(0));
        dispatch(Event::FirstFrame(1));
    }
}

fn bucket(v: u32) -> u32 {
    (v + 255) & !255
}

fn new_surface(w: u32, h: u32) -> Option<CFRetained<IOSurfaceRef>> {
    use objc2_core_foundation::{CFDictionary, CFNumber, CFString};
    use objc2_io_surface::{kIOSurfaceBytesPerElement, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth};
    let bgra = i32::from_be_bytes(*b"BGRA");
    let (w, h, bpe, pf) = (CFNumber::new_i32(w as i32), CFNumber::new_i32(h as i32), CFNumber::new_i32(4), CFNumber::new_i32(bgra));
    unsafe {
        let keys: [&CFString; 4] = [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat];
        let vals: [&CFNumber; 4] = [&w, &h, &bpe, &pf];
        let dict = CFDictionary::<CFString, CFNumber>::from_slices(&keys, &vals);
        IOSurfaceRef::new(dict.as_opaque())
    }
}

/// Copy the changed part of the canvas into a surface the window server isn't showing,
/// converting R,G,B,A to B,G,R,A on the way, and show that surface.
fn present(s: &mut State, cpu: &[u8], damage: Rect) {
    use objc2_io_surface::IOSurfaceLockOptions;
    let Some(layer) = s.view.layer() else { return };
    let (bw, bh) = (s.bw, s.bh);
    let full = Rect::new(0, 0, bw as i32, bh as i32);
    // Surfaces are allocated a bit larger (rounded up to 256 px) so live resizing reuses
    // them; the layer shows the top-left part and clips the rest.
    let (sw, sh) = (bucket(bw), bucket(bh));
    s.surfaces.retain(|(sf, _)| sf.width() == sw as usize && sf.height() == sh as usize);
    let i = match s.surfaces.iter().position(|(sf, _)| !sf.is_in_use()) {
        Some(i) => i,
        None if s.surfaces.len() < 3 => match new_surface(sw, sh) {
            Some(sf) => {
                s.surfaces.push((sf, Some(full)));
                s.surfaces.len() - 1
            }
            None => return,
        },
        None => 0,
    };
    let region = match s.surfaces[i].1.take() {
        Some(st) => st.union(&damage).intersect(&full).unwrap_or(full),
        None => damage,
    };
    {
        let sf = &s.surfaces[i].0;
        unsafe {
            sf.lock(IOSurfaceLockOptions::empty(), std::ptr::null_mut());
            let base = sf.base_address().as_ptr() as *mut u8;
            let stride = sf.bytes_per_row();
            let src_stride = bw as usize * 4;
            let (x0, x1) = (region.x as usize, (region.x + region.w) as usize);
            for y in region.y as usize..(region.y + region.h) as usize {
                let src = &cpu[y * src_stride + x0 * 4..y * src_stride + x1 * 4];
                let dst = std::slice::from_raw_parts_mut(base.add(y * stride + x0 * 4) as *mut u32, x1 - x0);
                for (d, p) in dst.iter_mut().zip(src.chunks_exact(4)) {
                    // R,G,B,A bytes -> B,G,R,X (0xXXRRGGBB little-endian).
                    let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                    *d = 0xff00_0000 | (v & 0x0000_ff00) | ((v >> 16) & 0xff) | ((v & 0xff) << 16);
                }
            }
            sf.unlock(IOSurfaceLockOptions::empty(), std::ptr::null_mut());
        }
    }
    for (j, b) in s.surfaces.iter_mut().enumerate() {
        if j != i {
            b.1 = Some(b.1.map_or(damage, |r| r.union(&damage)));
        }
    }
    unsafe {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        layer.setFrame(s.view.bounds());
        layer.setContentsScale(s.scale as CGFloat);
        let obj: &AnyObject = &*(&*s.surfaces[i].0 as *const IOSurfaceRef as *const AnyObject);
        layer.setContents(Some(obj));
        CATransaction::commit();
    }
}

/// Read the view size and backing scale; resize the buffer; tell the app.
fn configure() {
    let ev = with(|s| {
        let fr = s.view.frame();
        let scale = s.win.backingScaleFactor() as f32;
        let (w, h) = (fr.size.width.max(1.0) as u32, fr.size.height.max(1.0) as u32);
        let (bw, bh) = ((w as f32 * scale).round() as u32, (h as f32 * scale).round() as u32);
        if (w, h, bw, bh) == (s.w, s.h, s.bw, s.bh) && scale == s.scale && !s.cpu.is_empty() {
            return None;
        }
        s.w = w;
        s.h = h;
        s.scale = scale;
        s.bw = bw;
        s.bh = bh;
        s.cpu = vec![0; bw as usize * bh as usize * 4];
        s.dirty = Some(Rect::new(0, 0, bw as i32, bh as i32));
        Some(Event::Configure { w, h, scale })
    })
    .flatten();
    if let Some(e) = ev {
        let t = std::time::Instant::now();
        dispatch(e);
        if std::env::var_os("MDED_FRAMES").is_some() {
            eprintln!("configure {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);
        }
        // Draw right away so live resizing doesn't show stretched frames.
        frame();
    }
}

// ------------------------------------------------------------------ Platform

struct Mac;

/// One waker for the whole run. The view pointer is filled in once the view exists; a
/// wake before that is remembered and delivered then.
struct MacWaker {
    view: AtomicUsize,
    /// A wake is already queued on the main thread.
    flag: AtomicBool,
    /// Woken before the view existed.
    early: AtomicBool,
}

// SAFETY: only performSelectorOnMainThread is called on the pointer, which is thread-safe,
// and the view lives as long as the process.
unsafe impl Send for MacWaker {}
unsafe impl Sync for MacWaker {}

impl Waker for MacWaker {
    fn wake(&self) {
        let view = self.view.load(Ordering::Acquire);
        if view == 0 {
            self.early.store(true, Ordering::Release);
            return;
        }
        if self.flag.swap(true, Ordering::AcqRel) {
            return;
        }
        unsafe {
            let obj = &*(view as *const AnyObject);
            let _: () = msg_send![obj, performSelectorOnMainThread: sel!(mdedWake), withObject: None::<&AnyObject>, waitUntilDone: false];
        }
    }
}

/// Platform handed to the app while it draws the first frame on a worker thread (before
/// AppKit is up). Records what must be replayed on the real window.
struct PreP {
    w: u32,
    h: u32,
    scale: f32,
    title: Option<String>,
    timers: Vec<(u32, u64)>,
    waker: Arc<MacWaker>,
}

impl Platform for PreP {
    fn set_title(&mut self, title: &str) {
        self.title = Some(title.to_string());
    }
    fn damage(&mut self, _r: Option<Rect>) {}
    fn set_cursor(&mut self, _c: CursorShape) {}
    fn set_clipboard(&mut self, _text: String) {}
    fn set_primary(&mut self, _text: String) {}
    fn request_paste(&mut self, _primary: bool) {}
    fn ime_enable(&mut self, _on: bool) {}
    fn ime_cursor_rect(&mut self, _r: Rect) {}
    fn set_fullscreen(&mut self, _on: bool) {}
    fn set_timer(&mut self, id: u32, ms: u64) {
        self.timers.retain(|t| t.0 != id);
        self.timers.push((id, ms));
    }
    fn cancel_timer(&mut self, id: u32) {
        self.timers.retain(|t| t.0 != id);
    }
    fn waker(&self) -> Arc<dyn Waker> {
        self.waker.clone()
    }
    fn scale(&self) -> f32 {
        self.scale
    }
    fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }
    fn quit(&mut self) {}
}

struct SendApp(*mut dyn App);
// SAFETY: the app is used by exactly one thread at a time: the worker until it is joined,
// then the main thread.
unsafe impl Send for SendApp {}

/// Backing scale of the last run (to draw the first frame before AppKit can tell us).
fn scale_file() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))?;
    Some(crate::util::app_dir(&base).join("mac-scale"))
}

// ------------------------------------------------------------------ menus

#[derive(Clone, Copy)]
enum MenuAct {
    /// Send this key chord to the app (its shortcut does the work).
    Key(Key, u8),
    /// Standard AppKit action, sent along the responder chain (or to NSApp).
    Sel(&'static str),
    Sep,
}

const CT: u8 = mods::CTRL;
const CS: u8 = mods::CTRL | mods::SHIFT;
const fn k(c: char, m: u8) -> MenuAct {
    MenuAct::Key(Key::Char(c), m)
}

/// The menu bar: (menu, [(label, key equivalent, extra modifiers, action)]). Key
/// equivalents are with Command; "o" in the modifiers adds Option, "s" Shift.
#[rustfmt::skip]
static MENU_BAR: &[(&str, &[(&str, &str, &str, MenuAct)])] = &[
    ("Quire", &[
        ("About Quire", "", "", MenuAct::Sel("orderFrontStandardAboutPanel:")),
        ("", "", "", MenuAct::Sep),
        ("Settings…", ",", "", k(',', CT)),
        ("", "", "", MenuAct::Sep),
        ("Hide Quire", "h", "", MenuAct::Sel("hide:")),
        ("Hide Others", "h", "o", MenuAct::Sel("hideOtherApplications:")),
        ("Show All", "", "", MenuAct::Sel("unhideAllApplications:")),
        ("", "", "", MenuAct::Sep),
        ("Quit Quire", "q", "", k('q', CT)),
    ]),
    ("File", &[
        ("New", "n", "", k('n', CT)),
        ("New Tab", "t", "", k('t', CT)),
        ("Open…", "o", "", k('o', CT)),
        ("", "", "", MenuAct::Sep),
        ("Save", "s", "", k('s', CT)),
        ("Save As…", "s", "s", k('s', CS)),
        ("Export HTML…", "e", "s", k('e', CS)),
        ("", "", "", MenuAct::Sep),
        ("Close Tab", "w", "", k('w', CT)),
    ]),
    ("Edit", &[
        ("Undo", "z", "", k('z', CT)),
        ("Redo", "z", "s", k('z', CS)),
        ("", "", "", MenuAct::Sep),
        ("Cut", "x", "", k('x', CT)),
        ("Copy", "c", "", k('c', CT)),
        ("Paste", "v", "", k('v', CT)),
        ("Select All", "a", "", k('a', CT)),
        ("", "", "", MenuAct::Sep),
        ("Find…", "f", "", k('f', CT)),
        ("Find and Replace…", "f", "o", k('h', CT)),
        ("Go to Heading…", "g", "", k('g', CT)),
    ]),
    ("Format", &[
        ("Paragraph", "0", "", k('0', CT)),
        ("Heading 1", "1", "", k('1', CT)),
        ("Heading 2", "2", "", k('2', CT)),
        ("Heading 3", "3", "", k('3', CT)),
    ]),
    ("View", &[
        ("Toggle Source", "e", "", k('e', CT)),
        ("Show Sidebar", "b", "s", k('b', CS)),
        ("Show Outline", "", "", MenuAct::Key(Key::F(9), 0)),
        ("Command Palette…", "p", "s", k('p', CS)),
        ("", "", "", MenuAct::Sep),
        ("Zoom In", "=", "", k('=', CT)),
        ("Zoom Out", "-", "", k('-', CT)),
        ("Actual Size", "0", "s", k('0', CS)),
        ("", "", "", MenuAct::Sep),
        ("Enter Full Screen", "f", "c", MenuAct::Sel("toggleFullScreen:")),
    ]),
    ("Window", &[
        ("Minimize", "m", "", MenuAct::Sel("performMiniaturize:")),
        ("Zoom", "", "", MenuAct::Sel("performZoom:")),
        ("", "", "", MenuAct::Sep),
        ("Next Tab", "", "", MenuAct::Key(Key::Tab, CT)),
        ("Previous Tab", "", "", MenuAct::Key(Key::Tab, CS)),
        ("", "", "", MenuAct::Sep),
        ("Bring All to Front", "", "", MenuAct::Sel("arrangeInFront:")),
    ]),
];

fn menu_item(mtm: MainThreadMarker, label: &str, action: Sel, key: &str, mask: NSEventModifierFlags) -> Retained<NSMenuItem> {
    let it = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(label), Some(action), &NSString::from_str(key))
    };
    if !key.is_empty() {
        it.setKeyEquivalentModifierMask(mask);
    }
    it
}

/// "Ctrl+Shift+E" -> ("e", Command|Shift). Hints without Ctrl show no shortcut.
fn parse_hint(hint: &str) -> (String, NSEventModifierFlags) {
    let parts: Vec<&str> = hint.split('+').collect();
    let Some((last, mods)) = parts.split_last() else { return (String::new(), NSEventModifierFlags::empty()) };
    if !mods.contains(&"Ctrl") || last.chars().count() != 1 {
        return (String::new(), NSEventModifierFlags::empty());
    }
    let mut m = NSEventModifierFlags::Command;
    if mods.contains(&"Shift") {
        m |= NSEventModifierFlags::Shift;
    }
    if mods.contains(&"Alt") {
        m |= NSEventModifierFlags::Option;
    }
    (last.to_lowercase(), m)
}

fn build_menu_bar(mtm: MainThreadMarker, nsapp: &NSApplication, view: &View) {
    let bar = NSMenu::new(mtm);
    let mut idx = 0isize;
    for (title, items) in MENU_BAR {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        for &(label, key, extra, act) in *items {
            let mut mask = NSEventModifierFlags::Command;
            for c in extra.chars() {
                mask |= match c {
                    'o' => NSEventModifierFlags::Option,
                    's' => NSEventModifierFlags::Shift,
                    _ => NSEventModifierFlags::Control,
                };
            }
            match act {
                MenuAct::Sep => menu.addItem(&NSMenuItem::separatorItem(mtm)),
                MenuAct::Key(..) => {
                    let it = menu_item(mtm, label, sel!(mdedMenuKey:), key, mask);
                    let target: &AnyObject = view;
                    unsafe { it.setTarget(Some(target)) };
                    it.setTag(idx);
                    menu.addItem(&it);
                }
                MenuAct::Sel(name) => {
                    let it = menu_item(mtm, label, Sel::register(&std::ffi::CString::new(name).unwrap()), key, mask);
                    if matches!(name, "hide:" | "hideOtherApplications:" | "unhideAllApplications:" | "orderFrontStandardAboutPanel:") {
                        let target: &AnyObject = nsapp;
                        unsafe { it.setTarget(Some(target)) };
                    }
                    menu.addItem(&it);
                }
            }
            idx += 1;
        }
        let top = NSMenuItem::new(mtm);
        top.setSubmenu(Some(&menu));
        bar.addItem(&top);
        if *title == "Window" {
            nsapp.setWindowsMenu(Some(&menu));
        }
    }
    nsapp.setMainMenu(Some(&bar));
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("main thread")
}

impl Platform for Mac {
    fn set_title(&mut self, title: &str) {
        with(|s| s.win.setTitle(&NSString::from_str(title)));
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
        let cur = match c {
            CursorShape::Default => NSCursor::arrowCursor(),
            CursorShape::Text => NSCursor::IBeamCursor(),
            CursorShape::Pointer => NSCursor::pointingHandCursor(),
            #[allow(deprecated)]
            CursorShape::EwResize => NSCursor::resizeLeftRightCursor(),
        };
        cur.set();
    }

    fn set_clipboard(&mut self, text: String) {
        unsafe {
            let pb = NSPasteboard::generalPasteboard();
            pb.clearContents();
            pb.setString_forType(&NSString::from_str(&text), NSPasteboardTypeString);
        }
    }

    fn set_primary(&mut self, _text: String) {}

    fn request_paste(&mut self, primary: bool) {
        if primary {
            return;
        }
        let text = unsafe { NSPasteboard::generalPasteboard().stringForType(NSPasteboardTypeString) };
        if let Some(t) = text {
            with(|s| s.queue.push_back(Event::Paste { primary: false, text: t.to_string() }));
        }
    }

    fn ime_enable(&mut self, on: bool) {
        if !on {
            with(|s| s.marked.clear());
        }
    }

    fn ime_cursor_rect(&mut self, r: Rect) {
        with(|s| s.ime_rect = r);
    }

    fn popup_menu(&mut self, items: &[(Option<u32>, &str, &str)], at: (i32, i32)) -> Option<Option<u32>> {
        let (view, scale) = with(|s| (s.view.clone(), s.scale))?;
        let mtm = mtm();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        for &(id, label, hint) in items {
            let Some(id) = id else {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
                continue;
            };
            let (key, mask) = parse_hint(hint);
            let it = menu_item(mtm, label, sel!(mdedMenu:), &key, mask);
            let target: &AnyObject = &view;
            unsafe { it.setTarget(Some(target)) };
            it.setTag(id as isize);
            menu.addItem(&it);
        }
        with(|s| s.menu_pick = None);
        let pt = NSPoint::new(at.0 as f64 / scale as f64, at.1 as f64 / scale as f64);
        menu.popUpMenuPositioningItem_atLocation_inView(None, pt, Some(&view));
        Some(with(|s| s.menu_pick.take()).flatten())
    }

    fn set_fullscreen(&mut self, on: bool) {
        with(|s| {
            if s.fullscreen != on {
                s.fullscreen = on;
                s.win.toggleFullScreen(None);
            }
        });
    }

    fn set_timer(&mut self, id: u32, ms: u64) {
        self.cancel_timer(id);
        with(|s| {
            let num = NSNumber::new_u32(id);
            let modes = NSArray::from_retained_slice(&[NSString::from_str("kCFRunLoopCommonModes")]);
            unsafe {
                let _: () = msg_send![&*s.view, performSelector: sel!(mdedTimer:), withObject: &*num, afterDelay: ms as f64 / 1000.0, inModes: &*modes];
            }
        });
    }

    fn cancel_timer(&mut self, id: u32) {
        with(|s| {
            let num = NSNumber::new_u32(id);
            unsafe {
                let _: () = msg_send![NSObject::class(), cancelPreviousPerformRequestsWithTarget: &*s.view, selector: sel!(mdedTimer:), object: &*num];
            }
        });
    }

    fn waker(&self) -> Arc<dyn Waker> {
        with(|s| s.waker.clone() as Arc<dyn Waker>).expect("backend running")
    }

    fn scale(&self) -> f32 {
        with(|s| s.scale).unwrap_or(1.0)
    }

    fn size(&self) -> (u32, u32) {
        with(|s| (s.w, s.h)).unwrap_or((800, 600))
    }

    fn quit(&mut self) {
        NSApplication::sharedApplication(mtm()).terminate(None);
    }
}

// ------------------------------------------------------------------ input helpers

fn mods_of(f: NSEventModifierFlags) -> u8 {
    let mut m = 0;
    if f.contains(NSEventModifierFlags::Shift) {
        m |= mods::SHIFT;
    }
    if f.contains(NSEventModifierFlags::Command) || f.contains(NSEventModifierFlags::Control) {
        m |= mods::CTRL;
    }
    if f.contains(NSEventModifierFlags::Option) {
        m |= mods::ALT;
    }
    m
}

/// Named keys by virtual key code (kVK_*).
fn named_key(code: u16) -> Option<Key> {
    Some(match code {
        36 | 76 => Key::Enter,
        48 => Key::Tab,
        51 => Key::Backspace,
        117 => Key::Delete,
        53 => Key::Escape,
        123 => Key::Left,
        124 => Key::Right,
        125 => Key::Down,
        126 => Key::Up,
        115 => Key::Home,
        119 => Key::End,
        116 => Key::PageUp,
        121 => Key::PageDown,
        114 => Key::Insert,
        122 => Key::F(1),
        120 => Key::F(2),
        99 => Key::F(3),
        118 => Key::F(4),
        96 => Key::F(5),
        97 => Key::F(6),
        98 => Key::F(7),
        100 => Key::F(8),
        101 => Key::F(9),
        109 => Key::F(10),
        103 => Key::F(11),
        111 => Key::F(12),
        _ => return None,
    })
}

/// The key without modifiers, lowercased (Cmd+Shift+Z -> 'z').
fn base_key(e: &NSEvent) -> Key {
    let s = e.charactersByApplyingModifiers(NSEventModifierFlags::empty())
        .or_else(|| e.charactersIgnoringModifiers())
        .map(|s| s.to_string())
        .unwrap_or_default();
    match s.chars().next() {
        Some(c) if !c.is_control() => Key::Char(c.to_lowercase().next().unwrap_or(c)),
        _ => Key::Other(e.keyCode() as u32),
    }
}

fn ns_to_string(obj: &AnyObject) -> String {
    if let Some(a) = obj.downcast_ref::<NSAttributedString>() {
        return a.string().to_string();
    }
    if let Some(s) = obj.downcast_ref::<NSString>() {
        return s.to_string();
    }
    String::new()
}

/// UTF-16 range (from AppKit) to a byte range in `s`.
fn utf16_to_bytes(s: &str, r: NSRange) -> std::ops::Range<usize> {
    let mut b = s.len();
    let mut e = s.len();
    let mut u = 0usize;
    for (i, c) in s.char_indices() {
        if u == r.location {
            b = i;
        }
        if u == r.location + r.length {
            e = i;
        }
        u += c.len_utf16();
    }
    b.min(e)..e
}

// ------------------------------------------------------------------ the view

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MdedView"]
    struct View;

    unsafe impl NSObjectProtocol for View {}

    impl View {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mdedMenu:))]
        fn on_menu(&self, item: &NSMenuItem) {
            let t = item.tag() as u32;
            with(|s| s.menu_pick = Some(t));
        }

        #[unsafe(method(mdedMenuKey:))]
        fn on_menu_key(&self, item: &NSMenuItem) {
            if let Some(&(_, _, _, MenuAct::Key(key, m))) = MENU_BAR.iter().flat_map(|(_, it)| it.iter()).nth(item.tag() as usize) {
                dispatch(Event::Key { key, mods: m, text: None });
            }
        }

        #[unsafe(method(mdedFrame))]
        fn on_frame(&self) {
            frame();
        }

        #[unsafe(method(mdedWake))]
        fn on_wake(&self) {
            if let Some(w) = with(|s| s.waker.clone()) {
                w.flag.store(false, Ordering::Release);
            }
            dispatch(Event::Wake);
        }

        #[unsafe(method(mdedTimer:))]
        fn on_timer(&self, id: &NSNumber) {
            dispatch(Event::Timer(id.as_u32()));
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            unsafe {
                let _: () = msg_send![super(self), setFrameSize: size];
            }
            configure();
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn backing_changed(&self) {
            configure();
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, e: &NSEvent) {
            self.handle_key(e);
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, e: &NSEvent) -> bool {
            // The menu bar gets Cmd shortcuts first (its title flashes, Cmd+H/Cmd+M work);
            // the rest go to the app like any other key.
            let cmd = e.modifierFlags().contains(NSEventModifierFlags::Command);
            let menu = cmd && NSApplication::sharedApplication(mtm()).mainMenu().is_some_and(|m| m.performKeyEquivalent(e));
            if cmd && !menu {
                self.handle_key(e);
            }
            cmd
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            let ctrl = e.modifierFlags().contains(NSEventModifierFlags::Control);
            self.button(e, if ctrl { 3 } else { 1 }, true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, e: &NSEvent) {
            let ctrl = e.modifierFlags().contains(NSEventModifierFlags::Control);
            self.button(e, if ctrl { 3 } else { 1 }, false);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_down(&self, e: &NSEvent) {
            self.button(e, 3, true);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_up(&self, e: &NSEvent) {
            self.button(e, 3, false);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_down(&self, e: &NSEvent) {
            self.button(e, 2, true);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_up(&self, e: &NSEvent) {
            self.button(e, 2, false);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, e: &NSEvent) {
            let (x, y) = self.pos(e);
            let left_down = with(|s| s.left_down).unwrap_or(false);
            dispatch(Event::Motion { x, y, left_down });
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, e: &NSEvent) {
            let (x, y) = self.pos(e);
            dispatch(Event::Motion { x, y, left_down: true });
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _e: &NSEvent) {
            dispatch(Event::Leave);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, e: &NSEvent) {
            let (mut dx, mut dy) = (-e.scrollingDeltaX(), -e.scrollingDeltaY());
            if !e.hasPreciseScrollingDeltas() {
                dx *= 48.0;
                dy *= 48.0;
            }
            if dx != 0.0 || dy != 0.0 {
                dispatch(Event::Scroll { dx, dy });
            }
        }
    }

    unsafe impl NSWindowDelegate for View {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _w: &NSWindow) -> bool {
            dispatch(Event::CloseRequested);
            false
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _n: &NSNotification) {
            dispatch(Event::Focus(true));
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _n: &NSNotification) {
            dispatch(Event::Focus(false));
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn did_enter_fs(&self, _n: &NSNotification) {
            with(|s| s.fullscreen = true);
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn did_exit_fs(&self, _n: &NSNotification) {
            with(|s| s.fullscreen = false);
        }
    }

    unsafe impl NSTextInputClient for View {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, _r: NSRange) {
            let text = ns_to_string(string);
            let (had_marked, pending) = with(|s| (!std::mem::take(&mut s.marked).is_empty(), s.pending_key.take())).unwrap_or((false, None));
            if had_marked {
                dispatch(Event::Preedit(None));
            }
            if text.is_empty() {
                return;
            }
            match pending {
                // A plain key press producing text: deliver as a key so shortcuts and vim
                // normal mode see it. Option was used to produce the character.
                Some((key, m)) if !had_marked && text.chars().all(|c| !c.is_control()) => {
                    dispatch(Event::Key { key, mods: m & !mods::ALT, text: Some(text) });
                }
                _ => dispatch(Event::Commit(text)),
            }
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command(&self, _sel: Sel) {
            if let Some((key, m)) = with(|s| s.pending_key.take()).flatten() {
                dispatch(Event::Key { key, mods: m, text: None });
            }
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked(&self, string: &AnyObject, sel: NSRange, _r: NSRange) {
            let text = ns_to_string(string);
            let range = utf16_to_bytes(&text, sel);
            with(|s| {
                s.marked = text.clone();
                s.pending_key = None;
            });
            if text.is_empty() {
                dispatch(Event::Preedit(None));
            } else {
                dispatch(Event::Preedit(Some((text, Some(range)))));
            }
        }

        #[unsafe(method(unmarkText))]
        fn unmark(&self) {
            let text = with(|s| std::mem::take(&mut s.marked)).unwrap_or_default();
            if !text.is_empty() {
                dispatch(Event::Preedit(None));
                dispatch(Event::Commit(text));
            }
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked(&self) -> bool {
            with(|s| !s.marked.is_empty()).unwrap_or(false)
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            let n = with(|s| s.marked.encode_utf16().count()).unwrap_or(0);
            if n == 0 { NSRange::new(NSNotFound as NSUInteger, 0) } else { NSRange::new(0, n) }
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            NSRange::new(NSNotFound as NSUInteger, 0)
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attrs(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn substring(&self, _r: NSRange, _actual: NSRangePointer) -> Option<Retained<NSAttributedString>> {
            None
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn char_index(&self, _p: NSPoint) -> NSUInteger {
            NSNotFound as NSUInteger
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect(&self, _r: NSRange, _actual: NSRangePointer) -> NSRect {
            let r = with(|s| s.ime_rect).unwrap_or(Rect::new(0, 0, 1, 1));
            let local = NSRect::new(NSPoint::new(r.x as f64, r.y as f64), NSSize::new(r.w.max(1) as f64, r.h.max(1) as f64));
            let in_win = self.convertRect_toView(local, None);
            match self.window() {
                Some(w) => w.convertRectToScreen(in_win),
                None => in_win,
            }
        }
    }
);

impl View {
    fn handle_key(&self, e: &NSEvent) {
        let code = e.keyCode();
        let m = mods_of(e.modifierFlags());
        let marked = with(|s| !s.marked.is_empty()).unwrap_or(false);
        let named = named_key(code);
        let key = named.unwrap_or_else(|| base_key(e));
        if !marked && (named.is_some() || m & mods::CTRL != 0) {
            return dispatch(Event::Key { key, mods: m, text: None });
        }
        with(|s| s.pending_key = Some((key, m)));
        let arr = NSArray::from_slice(&[e]);
        self.interpretKeyEvents(&arr);
        with(|s| s.pending_key = None);
    }

    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn pos(&self, e: &NSEvent) -> (f64, f64) {
        let p = self.convertPoint_fromView(e.locationInWindow(), None);
        (p.x, p.y)
    }

    fn button(&self, e: &NSEvent, button: u8, pressed: bool) {
        let (x, y) = self.pos(e);
        if button == 1 {
            with(|s| s.left_down = pressed);
        }
        let clicks = e.clickCount().clamp(1, 3) as u8;
        let m = mods_of(e.modifierFlags());
        dispatch(Event::Button { x, y, button, pressed, clicks, mods: m });
    }
}

// ------------------------------------------------------------------ run

pub fn run(opts: WindowOpts, app: &mut dyn App) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let tr = std::env::var_os("MDED_TRACE").is_some();
    let t0 = std::time::Instant::now();
    let mark = |what: &str| {
        if tr {
            let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
            eprintln!("mac {what:<14} {:8.3} ms wall {wall:.6}", t0.elapsed().as_secs_f64() * 1000.0);
        }
    };
    // Draw the first frame on a worker thread while AppKit starts (~100 ms on the main
    // thread), using the last run's backing scale. Replaced by a normal draw if the
    // window turns out to have another size or scale.
    let waker = Arc::new(MacWaker { view: AtomicUsize::new(0), flag: AtomicBool::new(false), early: AtomicBool::new(false) });
    let guess = scale_file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|s| s.trim().parse::<f32>().ok()).unwrap_or(2.0);
    // SAFETY: `app` lives on the caller's stack for the whole event loop; the process exits
    // through NSApplication.terminate, never returning to the caller while events flow.
    let app: *mut dyn App = unsafe { std::mem::transmute::<&mut dyn App, &'static mut dyn App>(app) };
    let pre = {
        let (w, h, scale, wk, sa) = (opts.w, opts.h, guess, waker.clone(), SendApp(app));
        std::thread::spawn(move || {
            let sa = sa;
            let app = unsafe { &mut *sa.0 };
            let (bw, bh) = ((w as f32 * scale).round() as u32, (h as f32 * scale).round() as u32);
            let mut p = PreP { w, h, scale, title: None, timers: Vec::new(), waker: wk };
            app.event(&mut p, Event::Configure { w, h, scale });
            let mut buf = vec![0u8; bw as usize * bh as usize * 4];
            {
                let mut c = Canvas::new(&mut buf, bw, bh);
                app.draw(&mut p, &mut c, Rect::new(0, 0, bw as i32, bh as i32));
            }
            (buf, p)
        })
    };
    let nsapp = NSApplication::sharedApplication(mtm);
    mark("app");
    // A bundled .app is already a regular app; only a bare binary needs this.
    if !std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/")) {
        nsapp.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    }
    mark("policy");

    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(opts.w as f64, opts.h as f64));
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Resizable;
    let win = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), rect, style, NSBackingStoreType::Buffered, false)
    };
    mark("window init");
    unsafe { win.setReleasedWhenClosed(false) };
    win.setTitle(&NSString::from_str(&opts.title));
    win.setMinSize(NSSize::new(320.0, 200.0));
    mark("window");

    let view = View::new(mtm, rect);
    // Layer-hosting view: our own CALayer, which AppKit never draws into (a plain
    // layer-backed view would overwrite the contents we set).
    let layer = objc2_quartz_core::CALayer::new();
    unsafe {
        // The view is flipped, so AppKit flips the layer's geometry too: "bottom" here is the
        // top of the window. The surface's first row is its top.
        layer.setContentsGravity(objc2_quartz_core::kCAGravityBottomLeft);
    }
    layer.setMasksToBounds(true);
    layer.setOpaque(true);
    view.setLayer(Some(&layer));
    view.setWantsLayer(true);
    win.setContentView(Some(&view));
    win.setDelegate(Some(ProtocolObject::from_ref(&*view)));
    win.setAcceptsMouseMovedEvents(true);
    win.makeFirstResponder(Some(&view));
    let opts_t = NSTrackingAreaOptions::MouseEnteredAndExited
        | NSTrackingAreaOptions::MouseMoved
        | NSTrackingAreaOptions::ActiveInKeyWindow
        | NSTrackingAreaOptions::InVisibleRect;
    let area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(NSTrackingArea::alloc(), rect, opts_t, Some(&view), None)
    };
    view.addTrackingArea(&area);
    mark("view");

    let (pre_buf, pre_p) = pre.join().map_err(|_| "first frame thread panicked")?;
    mark("joined");
    ST.with(|s| {
        *s.borrow_mut() = Some(State {
            app,
            win: win.clone(),
            view: view.clone(),
            cpu: Vec::new(),
            surfaces: Vec::new(),
            menu_pick: None,
            bw: 0,
            bh: 0,
            w: 0,
            h: 0,
            scale: 1.0,
            dirty: None,
            frame_pending: false,
            queue: VecDeque::new(),
            dispatching: false,
            first_frame: true,
            ime_rect: Rect::new(0, 0, 1, 1),
            marked: String::new(),
            pending_key: None,
            left_down: false,
            fullscreen: false,
            waker: waker.clone(),
        })
    });

    waker.view.store(Retained::as_ptr(&view) as usize, Ordering::Release);
    if waker.early.swap(false, Ordering::AcqRel) {
        waker.wake();
    }
    // Use the pre-drawn frame if the window matches it; else draw now. Either way the
    // window never shows empty.
    let fr = view.frame();
    let scale = win.backingScaleFactor() as f32;
    if let Some(f) = scale_file() {
        if (scale - guess).abs() > 0.001 {
            let _ = std::fs::create_dir_all(f.parent().unwrap());
            let _ = std::fs::write(f, format!("{scale}\n"));
        }
    }
    if fr.size.width as u32 == pre_p.w && fr.size.height as u32 == pre_p.h && (scale - pre_p.scale).abs() < 0.001 {
        let (bw, bh) = ((pre_p.w as f32 * scale).round() as u32, (pre_p.h as f32 * scale).round() as u32);
        with(|s| {
            s.w = pre_p.w;
            s.h = pre_p.h;
            s.scale = scale;
            s.bw = bw;
            s.bh = bh;
            present(s, &pre_buf, Rect::new(0, 0, bw as i32, bh as i32));
            s.cpu = pre_buf;
            s.first_frame = false;
        });
        if let Some(t) = &pre_p.title {
            win.setTitle(&NSString::from_str(t));
        }
        for &(id, ms) in &pre_p.timers {
            Mac.set_timer(id, ms);
        }
        mark("first frame (pre)");
        dispatch(Event::FirstFrame(0));
        dispatch(Event::FirstFrame(1));
    } else {
        configure();
        mark("first frame");
    }
    win.center();
    win.makeKeyAndOrderFront(None);
    #[allow(deprecated)]
    nsapp.activateIgnoringOtherApps(true);
    mark("shown");
    build_menu_bar(mtm, &nsapp, &view);
    nsapp.run();
    Ok(())
}
