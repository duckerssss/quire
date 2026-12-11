//! Wayland backend (smithay-client-toolkit 0.21). Owned by the `wl` builder.
//!
//! Startup path: connect, one registry roundtrip, bind the few globals the first frame
//! needs, create the xdg window, commit without a buffer, then wait for the first
//! configure and draw immediately. Keyboard, pointer, clipboard, IME and cursor shapes
//! are set up only after the first frame has been committed.
//!
//! The event loop is a plain `poll` on the Wayland socket, an eventfd (wakers from other
//! threads) and any clipboard/drop pipes being read. Timers are deadlines that set the
//! poll timeout. Idle means blocked in `poll` with no timeout: zero CPU.

mod clip;
mod input;

use super::{App, Platform, WindowOpts};
use crate::api::{CursorShape, Event, Rect, Waker};
use crate::gfx::Canvas;

use smithay_client_toolkit as sctk;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sctk::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use sctk::dispatch2::Dispatch2;
use sctk::output::{OutputHandler, OutputState};
use sctk::registry::{ProvidesRegistryState, RegistryState};
use sctk::seat::{Capability, SeatHandler, SeatState};
use sctk::shell::WaylandSurface;
use sctk::shell::xdg::XdgShell;
use sctk::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use sctk::shm::slot::{Buffer, SlotPool};
use sctk::shm::{Shm, ShmHandler};
use sctk::{delegate_registry, registry_handlers};
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::{wl_output, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};

/// User data for protocol objects that send no events we care about.
pub(crate) struct Quiet;

impl<I: Proxy + 'static> Dispatch2<I, State> for Quiet {
    fn event(&self, _: &mut State, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<State>) {}
}

/// User data for protocol objects whose events this backend handles itself
/// (keyboard, pointer, text input, fractional scale). Each interface has its own impl.
pub(crate) struct Own;

impl Dispatch2<WpFractionalScaleV1, State> for Own {
    fn event(
        &self,
        st: &mut State,
        _: &WpFractionalScaleV1,
        ev: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            if scale != st.frac120 {
                st.frac120 = scale;
                st.scale_changed();
            }
        }
    }
}

/// Wakes the event loop from any thread by writing to an eventfd.
struct EventFdWaker(OwnedFd);

impl Waker for EventFdWaker {
    fn wake(&self) {
        let one: u64 = 1;
        // SAFETY: FFI write of 8 bytes from a valid u64 to an eventfd we own. A failure
        // (counter overflow, EAGAIN) still leaves the fd readable, which is all we need.
        unsafe {
            libc::write(self.0.as_raw_fd(), (&one as *const u64).cast(), 8);
        }
    }
}

fn new_eventfd() -> Result<OwnedFd, String> {
    // SAFETY: plain FFI call; the returned fd is checked and then owned exactly once.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Err(format!("eventfd: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: fd is a fresh, valid descriptor not owned by anything else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// One shm buffer plus the damage it has missed since it was last drawn.
struct Buf {
    buffer: Buffer,
    w: u32,
    h: u32,
    /// Region (buffer px) that changed on screen while this buffer was not current.
    /// It is repainted together with the new damage the next time this buffer is used.
    stale: Option<Rect>,
}

pub(crate) struct State {
    conn: Connection,
    qh: QueueHandle<State>,
    globals: GlobalList,
    reg: RegistryState,
    outputs: OutputState,
    seats: SeatState,
    _compositor: CompositorState,
    _xdg: XdgShell,
    shm: Shm,
    window: Window,
    viewport: Option<WpViewport>,
    _fractional: Option<WpFractionalScaleV1>,

    // Geometry. `w`/`h` are logical px; the buffer is round(w * scale).
    w: u32,
    h: u32,
    /// wp_fractional_scale preferred scale in 120ths; 0 until the compositor sends one.
    frac120: u32,
    /// Integer scale from wl_surface.preferred_buffer_scale or the outputs.
    int_scale: i32,
    /// Scale last reported to the app.
    scale: f32,
    applied_buffer_scale: i32,
    applied_dest: Option<(u32, u32)>,
    configured: bool,
    fullscreen: bool,

    // Rendering.
    pool: Option<SlotPool>,
    bufs: Vec<Buf>,
    format: wl_shm::Format,
    swap_rb: bool,
    dirty: Option<Rect>,
    frame_pending: bool,
    first_committed: bool,
    first_presented: bool,

    // Event plumbing.
    events: Vec<Event>,
    timers: Vec<(u32, Instant)>,
    quit: bool,
    waker: Arc<EventFdWaker>,
    pollfds: Vec<libc::pollfd>,

    /// Seats and capabilities seen before the first frame; set up right after it.
    pending_caps: Vec<(wl_seat::WlSeat, Capability)>,
    /// Serial of the last input event (needed to set the clipboard).
    last_serial: u32,

    input: input::Input,
    clip: clip::Clip,
}

/// Create the window and run the event loop until quit.
pub fn run(opts: WindowOpts, app: &mut dyn App) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {e}"))?;
    let (globals, mut queue) =
        registry_queue_init::<State>(&conn).map_err(|e| format!("wayland registry: {e}"))?;
    let qh = queue.handle();

    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor: {e}"))?;
    let xdg = XdgShell::bind(&globals, &qh).map_err(|e| format!("xdg_wm_base: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm: {e}"))?;
    let surface = compositor.create_surface(&qh);

    // Fractional scaling needs both protocols; bind them now so the compositor can send
    // the preferred scale as early as it likes.
    let frac_mgr = globals.bind::<WpFractionalScaleManagerV1, State, Quiet>(&qh, 1..=1, Quiet).ok();
    let viewporter = globals.bind::<WpViewporter, State, Quiet>(&qh, 1..=1, Quiet).ok();
    let (fractional, viewport) = match (&frac_mgr, &viewporter) {
        (Some(f), Some(v)) => (
            Some(f.get_fractional_scale(&surface, &qh, Own)),
            Some(v.get_viewport(&surface, &qh, Quiet)),
        ),
        _ => (None, None),
    };

    let window = xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(opts.title.clone());
    window.set_app_id(opts.app_id.clone());
    window.commit();

    let waker = Arc::new(EventFdWaker(new_eventfd()?));
    let mut st = State {
        conn: conn.clone(),
        qh: qh.clone(),
        reg: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        seats: SeatState::new(&globals, &qh),
        globals,
        _compositor: compositor,
        _xdg: xdg,
        shm,
        window,
        viewport,
        _fractional: fractional,
        w: opts.w.max(1),
        h: opts.h.max(1),
        frac120: 0,
        int_scale: 0,
        scale: 1.0,
        applied_buffer_scale: 1,
        applied_dest: None,
        configured: false,
        fullscreen: false,
        pool: None,
        bufs: Vec::with_capacity(4),
        format: wl_shm::Format::Xrgb8888,
        swap_rb: true,
        dirty: None,
        frame_pending: false,
        first_committed: false,
        first_presented: false,
        events: Vec::with_capacity(16),
        timers: Vec::new(),
        quit: false,
        waker,
        pollfds: Vec::with_capacity(8),
        pending_caps: Vec::new(),
        last_serial: 0,
        input: input::Input::default(),
        clip: clip::Clip::default(),
    };
    drop((frac_mgr, viewporter));

    loop {
        queue.dispatch_pending(&mut st).map_err(|e| format!("wayland: {e}"))?;
        st.pump(app);
        if st.quit {
            break;
        }
        if st.configured && st.dirty.is_some() && !st.frame_pending {
            st.render(app);
            if !st.first_committed && st.frame_pending {
                st.first_committed = true;
                let _ = st.conn.flush();
                st.events.push(Event::FirstFrame(0));
                st.after_first_frame();
                st.pump(app);
                if st.quit {
                    break;
                }
            }
        }
        if let Err(e) = st.conn.flush() {
            if !matches!(&e, wayland_client::backend::WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
            {
                return Err(format!("wayland flush: {e}"));
            }
        }

        // Wait for the socket, a wakeup, a pipe or the next timer.
        let Some(guard) = queue.prepare_read() else {
            continue; // events already queued
        };
        let timeout = st.poll_timeout();
        st.pollfds.clear();
        st.pollfds.push(libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        st.pollfds.push(libc::pollfd {
            fd: st.waker.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        st.clip.push_pollfds(&mut st.pollfds);
        // SAFETY: FFI poll over a valid, exclusively borrowed pollfd array of the given length.
        let n = unsafe {
            libc::poll(st.pollfds.as_mut_ptr(), st.pollfds.len() as libc::nfds_t, timeout)
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            drop(guard);
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll: {err}"));
        }
        if st.pollfds[0].revents != 0 {
            if let Err(e) = guard.read() {
                if !matches!(&e, wayland_client::backend::WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
                {
                    return Err(format!("wayland read: {e}"));
                }
            }
        } else {
            drop(guard);
        }
        if st.pollfds[1].revents != 0 {
            let mut v = 0u64;
            // SAFETY: FFI read of 8 bytes into a valid u64 from our nonblocking eventfd.
            unsafe {
                libc::read(st.waker.0.as_raw_fd(), (&mut v as *mut u64).cast(), 8);
            }
            st.events.push(Event::Wake);
        }
        if st.pollfds.len() > 2 {
            st.read_pipes();
        }
        st.fire_timers();
    }
    Ok(())
}

impl State {
    /// Deliver queued events to the app. Events the app causes are delivered too.
    fn pump(&mut self, app: &mut dyn App) {
        while !self.events.is_empty() {
            let mut evs = std::mem::take(&mut self.events);
            for e in evs.drain(..) {
                app.event(self, e);
            }
            // Keep the allocation unless new events arrived meanwhile.
            if self.events.is_empty() {
                self.events = evs;
            }
        }
    }

    fn poll_timeout(&self) -> i32 {
        if !self.events.is_empty() {
            return 0;
        }
        let mut next: Option<Instant> = self.input.repeat_deadline();
        for &(_, t) in &self.timers {
            next = Some(next.map_or(t, |n| n.min(t)));
        }
        match next {
            None => -1,
            Some(t) => {
                let now = Instant::now();
                if t <= now {
                    0
                } else {
                    // Round up so we never wake a hair early and spin.
                    let d = t - now;
                    (d.as_micros().div_ceil(1000)).min(i32::MAX as u128) as i32
                }
            }
        }
    }

    fn fire_timers(&mut self) {
        let now = Instant::now();
        let mut i = 0;
        while i < self.timers.len() {
            if self.timers[i].1 <= now {
                let (id, _) = self.timers.swap_remove(i);
                self.events.push(Event::Timer(id));
            } else {
                i += 1;
            }
        }
        if self.input.repeat_due(now) {
            self.key_repeat(now);
        }
    }

    /// Current scale: fractional if the compositor sent one, else integer.
    fn current_scale(&self) -> f32 {
        if self.frac120 > 0 && self.viewport.is_some() {
            self.frac120 as f32 / 120.0
        } else if self.int_scale > 0 {
            self.int_scale as f32
        } else {
            1.0
        }
    }

    /// Before the compositor tells us a scale, guess it from the outputs: if they all
    /// agree, that is where the window will appear.
    fn guess_int_scale(&mut self) {
        if self.int_scale > 0 {
            return;
        }
        let mut s = 0;
        for o in self.outputs.outputs() {
            if let Some(info) = self.outputs.info(&o) {
                if s == 0 {
                    s = info.scale_factor;
                } else if s != info.scale_factor {
                    s = 1;
                }
            }
        }
        self.int_scale = s.max(1);
    }

    fn buffer_size(&self) -> (u32, u32) {
        let s = self.scale;
        if self.frac120 > 0 && self.viewport.is_some() {
            (((self.w as f32 * s).round() as u32).max(1), ((self.h as f32 * s).round() as u32).max(1))
        } else {
            let i = self.int_scale.max(1) as u32;
            (self.w * i, self.h * i)
        }
    }

    fn full_rect(&self) -> Rect {
        let (bw, bh) = self.buffer_size();
        Rect::new(0, 0, bw as i32, bh as i32)
    }

    fn scale_changed(&mut self) {
        let s = self.current_scale();
        if s != self.scale && self.configured {
            self.scale = s;
            self.events.push(Event::Configure { w: self.w, h: self.h, scale: s });
            self.dirty = Some(self.full_rect());
        }
    }

    fn add_damage(&mut self, r: Rect) {
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        self.dirty = Some(match self.dirty {
            Some(d) => d.union(&r),
            None => r,
        });
    }

    /// Draw the dirty region into a free buffer and commit it.
    fn render(&mut self, app: &mut dyn App) {
        let (bw, bh) = self.buffer_size();
        let full = Rect::new(0, 0, bw as i32, bh as i32);
        let Some(damage) = self.dirty.take().and_then(|d| d.intersect(&full)) else {
            return;
        };
        if self.pool.is_none() {
            // Room for two buffers; SlotPool grows on its own if more are needed.
            match SlotPool::new(bw as usize * bh as usize * 4 * 2, &self.shm) {
                Ok(p) => self.pool = Some(p),
                Err(e) => {
                    eprintln!("quire: shm pool: {e}");
                    return;
                }
            }
            if self.shm.formats().contains(&wl_shm::Format::Xbgr8888) {
                self.format = wl_shm::Format::Xbgr8888;
                self.swap_rb = false;
            }
        }
        let mut pool = self.pool.take().expect("pool");
        let mut bufs = std::mem::take(&mut self.bufs);
        bufs.retain(|b| b.w == bw && b.h == bh);

        // Find a buffer the compositor has released; allocate one if all are busy.
        let mut idx = bufs.iter().position(|b| b.buffer.canvas(&mut pool).is_some());
        if idx.is_none() && bufs.len() < 4 {
            match pool.create_buffer(bw as i32, bh as i32, bw as i32 * 4, self.format) {
                Ok((buffer, _)) => {
                    bufs.push(Buf { buffer, w: bw, h: bh, stale: Some(full) });
                    idx = Some(bufs.len() - 1);
                }
                Err(e) => eprintln!("quire: shm buffer: {e}"),
            }
        }
        let Some(i) = idx else {
            // Everything busy: keep the damage and try again on the next event.
            self.dirty = Some(damage);
            self.pool = Some(pool);
            self.bufs = bufs;
            return;
        };

        let repaint = match bufs[i].stale.take() {
            Some(s) => s.union(&damage).intersect(&full).unwrap_or(damage),
            None => damage,
        };
        {
            let data = bufs[i].buffer.canvas(&mut pool).expect("free buffer");
            let data = &mut data[..bw as usize * bh as usize * 4];
            {
                let mut canvas = Canvas::new(data, bw, bh);
                canvas.set_clip(repaint);
                app.draw(self, &mut canvas, repaint);
            }
            if self.swap_rb {
                swap_red_blue(data, bw, repaint);
            }
        }
        for (j, b) in bufs.iter_mut().enumerate() {
            if j != i {
                b.stale = Some(b.stale.map_or(damage, |s| s.union(&damage)));
            }
        }

        let surface = self.window.wl_surface().clone();
        self.apply_scale_state(&surface);
        if bufs[i].buffer.attach_to(&surface).is_err() {
            self.dirty = Some(damage);
        } else {
            surface.damage_buffer(damage.x, damage.y, damage.w, damage.h);
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            self.frame_pending = true;
            surface.commit();
        }
        self.pool = Some(pool);
        self.bufs = bufs;
    }

    /// Set buffer scale or viewport destination to match the buffer about to be attached.
    fn apply_scale_state(&mut self, surface: &wl_surface::WlSurface) {
        let frac = self.frac120 > 0 && self.viewport.is_some();
        let want_bs = if frac { 1 } else { self.int_scale.max(1) };
        if want_bs != self.applied_buffer_scale {
            surface.set_buffer_scale(want_bs);
            self.applied_buffer_scale = want_bs;
        }
        if let Some(vp) = &self.viewport {
            if frac {
                if self.applied_dest != Some((self.w, self.h)) {
                    vp.set_destination(self.w as i32, self.h as i32);
                    self.applied_dest = Some((self.w, self.h));
                }
            } else if self.applied_dest.is_some() {
                vp.set_destination(-1, -1);
                self.applied_dest = None;
            }
        }
    }

    /// Everything optional starts here, after the first frame is on its way.
    fn after_first_frame(&mut self) {
        self.input.bind_globals(&self.globals, &self.qh);
        self.clip.bind_globals(&self.globals, &self.qh);
        let caps = std::mem::take(&mut self.pending_caps);
        for (seat, cap) in caps {
            self.add_capability(&seat, cap);
        }
    }

    fn add_capability(&mut self, seat: &wl_seat::WlSeat, cap: Capability) {
        self.clip.add_seat(seat, &self.qh);
        self.input.add_seat(seat, &self.qh);
        match cap {
            Capability::Keyboard => self.input.add_keyboard(seat, &self.qh),
            Capability::Pointer => self.input.add_pointer(seat, &self.qh),
            _ => {}
        }
    }
}

/// Convert RGBA to BGRA in place inside `r` (for compositors without XBGR8888).
fn swap_red_blue(data: &mut [u8], w: u32, r: Rect) {
    let stride = w as usize * 4;
    for y in r.y..r.y + r.h {
        let row = y as usize * stride;
        let px = &mut data[row + r.x as usize * 4..row + (r.x + r.w) as usize * 4];
        for p in px.chunks_exact_mut(4) {
            p.swap(0, 2);
        }
    }
}

impl Platform for State {
    fn set_title(&mut self, title: &str) {
        self.window.set_title(title.to_owned());
    }
    fn damage(&mut self, r: Option<Rect>) {
        let r = r.unwrap_or_else(|| self.full_rect());
        self.add_damage(r);
    }
    fn set_cursor(&mut self, c: CursorShape) {
        self.input.set_cursor(c);
    }
    fn set_clipboard(&mut self, text: String) {
        self.clip.set_clipboard(text, self.last_serial, &self.qh);
    }
    fn set_primary(&mut self, text: String) {
        self.clip.set_primary(text, self.last_serial, &self.qh);
    }
    fn request_paste(&mut self, primary: bool) {
        if let Some(e) = self.clip.request_paste(primary) {
            self.events.push(e);
        }
    }
    fn ime_enable(&mut self, on: bool) {
        self.input.ime_enable(on);
    }
    fn ime_cursor_rect(&mut self, r: Rect) {
        self.input.ime_cursor_rect(r);
    }
    fn set_fullscreen(&mut self, on: bool) {
        if on {
            self.window.set_fullscreen(None);
        } else {
            self.window.unset_fullscreen();
        }
    }
    fn set_timer(&mut self, id: u32, ms: u64) {
        let t = Instant::now() + Duration::from_millis(ms);
        if let Some(e) = self.timers.iter_mut().find(|e| e.0 == id) {
            e.1 = t;
        } else {
            self.timers.push((id, t));
        }
    }
    fn cancel_timer(&mut self, id: u32) {
        self.timers.retain(|e| e.0 != id);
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
    fn quit(&mut self) {
        self.quit = true;
    }
}

// ------------------------------------------------------------------ sctk handlers

impl CompositorHandler for State {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        factor: i32,
    ) {
        if factor > 0 && factor != self.int_scale {
            self.int_scale = factor;
            self.scale_changed();
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        if !self.first_presented {
            self.first_presented = true;
            self.events.push(Event::FirstFrame(1));
        }
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for State {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.events.push(Event::CloseRequested);
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        c: WindowConfigure,
        _: u32,
    ) {
        let w = c.new_size.0.map_or(self.w, |v| v.get());
        let h = c.new_size.1.map_or(self.h, |v| v.get());
        self.fullscreen = c.is_fullscreen();
        if !self.configured {
            self.guess_int_scale();
        }
        let scale = self.current_scale();
        if !self.configured || w != self.w || h != self.h || scale != self.scale {
            self.w = w;
            self.h = h;
            self.scale = scale;
            self.configured = true;
            self.events.push(Event::Configure { w, h, scale });
            self.dirty = Some(self.full_rect());
        }
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if self.first_committed {
            self.add_capability(&seat, cap);
        } else {
            self.pending_caps.push((seat, cap));
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        self.pending_caps.retain(|(s, c)| !(s == &seat && *c == cap));
        match cap {
            Capability::Keyboard => self.input.remove_keyboard(&seat),
            Capability::Pointer => self.input.remove_pointer(&seat),
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        self.pending_caps.retain(|(s, _)| s != &seat);
        self.input.remove_keyboard(&seat);
        self.input.remove_pointer(&seat);
        self.input.remove_seat(&seat);
        self.clip.remove_seat(&seat);
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.reg
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(State);
sctk::delegate_dispatch2!(State);

/// Set O_NONBLOCK on a pipe we read from inside the event loop.
pub(crate) fn set_nonblocking(fd: impl AsFd) {
    let fd = fd.as_fd().as_raw_fd();
    // SAFETY: FFI fcntl on a valid descriptor borrowed for the duration of the call.
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        if fl >= 0 {
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
    }
}
