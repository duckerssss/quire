//! Clipboard (wl_data_device), primary selection and file drops (text/uri-list).
//! Incoming data is read from nonblocking pipes polled by the main loop; outgoing data is
//! written by a short-lived thread so a slow reader never blocks the UI.

use super::{State, set_nonblocking};
use crate::api::Event;

use smithay_client_toolkit as sctk;
use sctk::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use sctk::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use sctk::data_device_manager::data_source::{CopyPasteSource, DataSourceHandler};
use sctk::data_device_manager::{DataDeviceManagerState, ReadPipe, WritePipe};
use sctk::primary_selection::PrimarySelectionManagerState;
use sctk::primary_selection::device::{PrimarySelectionDevice, PrimarySelectionDeviceHandler};
use sctk::primary_selection::selection::{PrimarySelectionSource, PrimarySelectionSourceHandler};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
    zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
};

const TEXT_MIMES: [&str; 4] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT"];
const URI_LIST: &str = "text/uri-list";

enum ReadKind {
    #[allow(dead_code)] // built by request_paste, see below
    Paste { primary: bool },
    Drop(DragOffer),
}

struct PipeRead {
    pipe: ReadPipe,
    buf: Vec<u8>,
    kind: ReadKind,
}

#[derive(Default)]
pub(crate) struct Clip {
    seat: Option<WlSeat>,
    data_mgr: Option<DataDeviceManagerState>,
    data_dev: Option<DataDevice>,
    prim_mgr: Option<PrimarySelectionManagerState>,
    prim_dev: Option<PrimarySelectionDevice>,
    clip_src: Option<CopyPasteSource>,
    clip_text: Option<Arc<str>>,
    prim_src: Option<PrimarySelectionSource>,
    prim_text: Option<Arc<str>>,
    reads: Vec<PipeRead>,
}

impl Clip {
    pub(super) fn bind_globals(&mut self, globals: &GlobalList, qh: &QueueHandle<State>) {
        self.data_mgr = DataDeviceManagerState::bind(globals, qh).ok();
        self.prim_mgr = PrimarySelectionManagerState::bind(globals, qh).ok();
    }

    pub(super) fn add_seat(&mut self, seat: &WlSeat, qh: &QueueHandle<State>) {
        if self.seat.is_some() {
            return;
        }
        self.seat = Some(seat.clone());
        self.data_dev = self.data_mgr.as_ref().map(|m| m.get_data_device(qh, seat));
        self.prim_dev = self.prim_mgr.as_ref().map(|m| m.get_selection_device(qh, seat));
    }

    pub(super) fn remove_seat(&mut self, seat: &WlSeat) {
        if self.seat.as_ref() == Some(seat) {
            self.seat = None;
            self.data_dev = None;
            self.prim_dev = None;
        }
    }

    pub(super) fn set_clipboard(&mut self, text: String, serial: u32, qh: &QueueHandle<State>) {
        self.clip_text = Some(Arc::from(text));
        if let (Some(m), Some(d)) = (&self.data_mgr, &self.data_dev) {
            let src = m.create_copy_paste_source(qh, TEXT_MIMES);
            src.set_selection(d, serial);
            self.clip_src = Some(src);
        }
    }

    pub(super) fn set_primary(&mut self, text: String, serial: u32, qh: &QueueHandle<State>) {
        self.prim_text = Some(Arc::from(text));
        if let (Some(m), Some(d)) = (&self.prim_mgr, &self.prim_dev) {
            let src = m.create_selection_source(qh, TEXT_MIMES);
            src.set_selection(d, serial);
            self.prim_src = Some(src);
        }
    }

    // Reached only through Platform methods; silence dead-code until the app calls them.
    #[allow(dead_code)]
    /// Start reading the clipboard or primary selection. Our own selection is answered
    /// right away without a round trip through the compositor.
    pub(super) fn request_paste(&mut self, primary: bool) -> Option<Event> {
        let own = if primary { &self.prim_text } else { &self.clip_text };
        if let Some(t) = own {
            return Some(Event::Paste { primary, text: t.to_string() });
        }
        let pipe = if primary {
            let offer = self.prim_dev.as_ref()?.data().selection_offer()?;
            let mime = offer.with_mime_types(pick_text_mime)?;
            offer.receive(mime).ok()?
        } else {
            let offer = self.data_dev.as_ref()?.data().selection_offer()?;
            let mime = offer.with_mime_types(pick_text_mime)?;
            offer.receive(mime).ok()?
        };
        self.start_read(pipe, ReadKind::Paste { primary });
        None
    }

    fn start_read(&mut self, pipe: ReadPipe, kind: ReadKind) {
        set_nonblocking(&pipe);
        self.reads.push(PipeRead { pipe, buf: Vec::new(), kind });
    }

    pub(super) fn push_pollfds(&self, fds: &mut Vec<libc::pollfd>) {
        for r in &self.reads {
            fds.push(libc::pollfd { fd: r.pipe.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
    }
}

#[allow(dead_code)]
fn pick_text_mime(mimes: &[String]) -> Option<String> {
    TEXT_MIMES.iter().find(|m| mimes.iter().any(|x| x == *m)).map(|m| m.to_string())
}

/// Serve a selection request: write the text on a thread and close the pipe.
fn serve(text: Option<&Arc<str>>, mut pipe: WritePipe) {
    let Some(t) = text.cloned() else { return };
    std::thread::spawn(move || {
        let _ = pipe.write_all(t.as_bytes());
    });
}

impl State {
    /// Read whatever the pipes have; finished reads become events.
    pub(super) fn read_pipes(&mut self) {
        let mut chunk = [0u8; 16 * 1024];
        let mut i = 0;
        while i < self.clip.reads.len() {
            let r = &mut self.clip.reads[i];
            let done = loop {
                match r.pipe.read(&mut chunk) {
                    Ok(0) => break true,
                    Ok(n) => r.buf.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break false,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(_) => break true,
                }
            };
            if !done {
                i += 1;
                continue;
            }
            let r = self.clip.reads.swap_remove(i);
            match r.kind {
                ReadKind::Paste { primary } => {
                    let text = String::from_utf8(r.buf)
                        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                    self.events.push(Event::Paste { primary, text });
                }
                ReadKind::Drop(offer) => {
                    offer.finish();
                    offer.destroy();
                    let paths = parse_uri_list(&String::from_utf8_lossy(&r.buf));
                    if !paths.is_empty() {
                        self.events.push(Event::Drop(paths));
                    }
                }
            }
        }
    }

    fn drag_offer(&self) -> Option<DragOffer> {
        self.clip.data_dev.as_ref()?.data().drag_offer()
    }
}

/// text/uri-list -> local paths (file:// URIs only, percent-decoded).
fn parse_uri_list(s: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in s.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("file://") else { continue };
        // Skip an optional host ("file://localhost/path").
        let path = match rest.find('/') {
            Some(i) => &rest[i..],
            None => continue,
        };
        out.push(PathBuf::from(percent_decode(path)));
    }
    out
}

fn percent_decode(s: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let b = s.as_bytes();
    let mut v = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = |c: u8| (c as char).to_digit(16);
            if let (Some(a), Some(c)) = (h(b[i + 1]), h(b[i + 2])) {
                v.push((a * 16 + c) as u8);
                i += 3;
                continue;
            }
        }
        v.push(b[i]);
        i += 1;
    }
    std::ffi::OsString::from_vec(v)
}

impl DataDeviceHandler for State {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64, _: &WlSurface) {
        let Some(offer) = self.drag_offer() else { return };
        if offer.with_mime_types(|m| m.iter().any(|x| x == URI_LIST)) {
            offer.set_actions(DndAction::Copy, DndAction::Copy);
            offer.accept_mime_type(offer.serial, Some(URI_LIST.to_owned()));
        } else {
            offer.accept_mime_type(offer.serial, None);
        }
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        let Some(offer) = self.drag_offer() else { return };
        if !offer.with_mime_types(|m| m.iter().any(|x| x == URI_LIST)) {
            return;
        }
        if let Ok(pipe) = offer.receive(URI_LIST.to_owned()) {
            self.clip.start_read(pipe, ReadKind::Drop(offer));
        }
    }
}

impl DataOfferHandler for State {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, offer: &mut DragOffer, _: DndAction) {
        offer.set_actions(DndAction::Copy, DndAction::Copy);
    }
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

impl DataSourceHandler for State {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        _: String,
        pipe: WritePipe,
    ) {
        if self.clip.clip_src.as_ref().is_some_and(|s| s.inner() == source) {
            serve(self.clip.clip_text.as_ref(), pipe);
        }
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self.clip.clip_src.as_ref().is_some_and(|s| s.inner() == source) {
            self.clip.clip_src = None;
            self.clip.clip_text = None;
        }
    }
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

impl PrimarySelectionDeviceHandler for State {
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &ZwpPrimarySelectionDeviceV1) {}
}

impl PrimarySelectionSourceHandler for State {
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &ZwpPrimarySelectionSourceV1,
        _: String,
        pipe: WritePipe,
    ) {
        if self.clip.prim_src.as_ref().is_some_and(|s| s.inner() == source) {
            serve(self.clip.prim_text.as_ref(), pipe);
        }
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &ZwpPrimarySelectionSourceV1) {
        if self.clip.prim_src.as_ref().is_some_and(|s| s.inner() == source) {
            self.clip.prim_src = None;
            self.clip.prim_text = None;
        }
    }
}
