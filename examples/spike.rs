// Startup spike: time to first committed frame with sctk + shm.
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{xdg::{window::{Window, WindowConfigure, WindowDecorations, WindowHandler}, XdgShell}, WaylandSurface},
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use wayland_client::{globals::registry_queue_init, protocol::{wl_output, wl_shm, wl_surface}, Connection, QueueHandle};
use std::time::Instant;

struct App { reg: RegistryState, out: OutputState, shm: Shm, pool: SlotPool, win: Window, first: bool, t0: Instant, done: bool }

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        eprintln!("present {:.1}", self.t0.elapsed().as_secs_f64() * 1e3); self.done = true;
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}
impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState { &mut self.out }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) { self.done = true; }
    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &Window, c: WindowConfigure, _: u32) {
        if !self.first { return; }
        self.first = false;
        let w = c.new_size.0.map(|v| v.get()).unwrap_or(880); let h = c.new_size.1.map(|v| v.get()).unwrap_or(960);
        let (buf, canvas) = self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Xrgb8888).unwrap();
        canvas.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[0x22, 0x1e, 0x1e, 0xff]));
        let s = self.win.wl_surface();
        s.damage_buffer(0, 0, w as i32, h as i32);
        s.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(s.clone()));
        buf.attach_to(s).unwrap();
        self.win.commit();
        eprintln!("commit {:.1}", self.t0.elapsed().as_secs_f64() * 1e3);
    }
}
impl ShmHandler for App { fn shm_state(&mut self) -> &mut Shm { &mut self.shm } }
impl ProvidesRegistryState for App { fn registry(&mut self) -> &mut RegistryState { &mut self.reg } registry_handlers![OutputState]; }
delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);

fn main() {
    let t0 = Instant::now();
    let conn = Connection::connect_to_env().unwrap();
    let (globals, mut q) = registry_queue_init(&conn).unwrap();
    let qh = q.handle();
    let comp = CompositorState::bind(&globals, &qh).unwrap();
    let xdg = XdgShell::bind(&globals, &qh).unwrap();
    let shm = Shm::bind(&globals, &qh).unwrap();
    let surf = comp.create_surface(&qh);
    let win = xdg.create_window(surf, WindowDecorations::ServerDefault, &qh);
    win.set_title("spike"); win.set_app_id("mded"); win.commit();
    let pool = SlotPool::new(880 * 960 * 4, &shm).unwrap();
    eprintln!("setup {:.1}", t0.elapsed().as_secs_f64() * 1e3);
    let mut app = App { reg: RegistryState::new(&globals), out: OutputState::new(&globals, &qh), shm, pool, win, first: true, t0, done: false };
    while !app.done { q.blocking_dispatch(&mut app).unwrap(); }
}
