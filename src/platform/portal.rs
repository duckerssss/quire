//! xdg-desktop-portal over D-Bus (zbus, blocking API, on its own thread started after the
//! first frame): the org.freedesktop.appearance color-scheme setting (read once, then
//! followed through SettingChanged) and the optional FileChooser (OpenFile / SaveFile).
//! Linux only; other OSes get a stub that reports "unknown" and no dialogs.
//! Owned by the `config` builder.
#![allow(dead_code)]

use crate::api::Waker;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum PortalMsg {
    /// Some(true) = prefer dark, Some(false) = prefer light, None = no preference/unknown.
    ColorScheme(Option<bool>),
    /// FileChooser result (None = cancelled or no portal). save = it was a SaveFile.
    Picked { path: Option<PathBuf>, save: bool },
    /// Folder chooser result (None = cancelled).
    Folder(Option<PathBuf>),
}

pub struct Portal {
    rx: std::sync::mpsc::Receiver<PortalMsg>,
    tx: std::sync::mpsc::Sender<PortalMsg>,
    waker: Arc<dyn Waker>,
    /// Requests from open_file/save_file to the portal thread.
    req: Option<std::sync::mpsc::Sender<Req>>,
}

/// Request to the portal thread (the thread owns the zbus::blocking::Connection).
enum Req {
    Open(Option<PathBuf>),
    Folder,
    Save(PathBuf),
}

#[cfg(target_os = "linux")]
/// Session bus connection for the portal thread (None without a bus).
fn session() -> Option<zbus::blocking::Connection> {
    zbus::blocking::Connection::session().ok()
}

#[cfg(target_os = "linux")]
#[cfg(target_os = "linux")]
const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";

#[cfg(target_os = "linux")]
/// color-scheme value: 1 = dark, 2 = light, else no preference. Old portals wrap it in an
/// extra variant.
fn scheme(v: &zbus::zvariant::Value) -> Option<bool> {
    use zbus::zvariant::Value;
    match v {
        Value::U32(1) => Some(true),
        Value::U32(2) => Some(false),
        Value::Value(inner) => scheme(inner),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn read_scheme(p: &zbus::blocking::Proxy) -> Option<bool> {
    let args = ("org.freedesktop.appearance", "color-scheme");
    if let Ok(v) = p.call::<_, _, zbus::zvariant::OwnedValue>("ReadOne", &args) {
        return scheme(&v);
    }
    p.call::<_, _, zbus::zvariant::OwnedValue>("Read", &args).ok().and_then(|v| scheme(&v))
}

#[cfg(target_os = "linux")]
/// Thread body: send the color scheme, then every change to it.
fn follow_scheme(tx: std::sync::mpsc::Sender<PortalMsg>, waker: Arc<dyn Waker>) {
    let send = |m: PortalMsg| {
        let ok = tx.send(m).is_ok();
        waker.wake();
        ok
    };
    let Some(conn) = session() else {
        send(PortalMsg::ColorScheme(None));
        return;
    };
    let Ok(p) = zbus::blocking::Proxy::new(&conn, DEST, PATH, "org.freedesktop.portal.Settings") else {
        send(PortalMsg::ColorScheme(None));
        return;
    };
    if !send(PortalMsg::ColorScheme(read_scheme(&p))) {
        return;
    }
    let Ok(sigs) = p.receive_signal("SettingChanged") else { return };
    for m in sigs {
        let Ok((ns, key, v)) = m.body().deserialize::<(String, String, zbus::zvariant::OwnedValue)>() else { continue };
        if ns == "org.freedesktop.appearance" && key == "color-scheme" && !send(PortalMsg::ColorScheme(scheme(&v))) {
            return;
        }
    }
}

impl Portal {
    /// Start the portal thread (connects to the session bus, reads color-scheme, then
    /// listens). Never blocks the caller. Without a session bus it sends
    /// ColorScheme(None) once and exits.
    pub fn start(waker: Arc<dyn Waker>) -> Portal {
        let (tx, rx) = std::sync::mpsc::channel();
        let (t2, w2) = (tx.clone(), waker.clone());
        std::thread::spawn(move || follow_scheme(t2, w2));
        Portal { rx, tx, waker, req: None }
    }
    /// Messages since the last call.
    pub fn poll(&mut self) -> Vec<PortalMsg> {
        self.rx.try_iter().collect()
    }
    /// Ask the portal for a file to open (filters: Markdown, Text, All). Result: Picked.
    pub fn open_file(&self, dir: Option<&Path>) {
        self.spawn(Req::Open(dir.map(Path::to_path_buf)));
    }
    /// Ask for a folder. Result: Folder.
    pub fn pick_folder(&self) {
        self.spawn(Req::Folder);
    }
    /// Ask for a save path, suggesting `suggested`. Result: Picked { save: true }.
    pub fn save_file(&self, suggested: &Path) {
        self.spawn(Req::Save(suggested.to_path_buf()));
    }

    fn spawn(&self, req: Req) {
        let (tx, w) = (self.tx.clone(), self.waker.clone());
        // macOS panels must run on the main thread (modal); Linux asks D-Bus on a thread.
        #[cfg(target_os = "macos")]
        let spawn = |f: Box<dyn FnOnce()>| f();
        #[cfg(not(target_os = "macos"))]
        let spawn = |f: Box<dyn FnOnce() + Send>| {
            std::thread::spawn(f);
        };
        spawn(Box::new(move || {
            let save = matches!(req, Req::Save(_));
            let folder = matches!(req, Req::Folder);
            let path = choose(req);
            let msg = if folder { PortalMsg::Folder(path) } else { PortalMsg::Picked { path, save } };
            if tx.send(msg).is_ok() {
                w.wake();
            }
        }));
    }
}

/// macOS: color scheme from the AppleInterfaceStyle default, polled every 2 s.
#[cfg(target_os = "macos")]
fn follow_scheme(tx: std::sync::mpsc::Sender<PortalMsg>, waker: Arc<dyn Waker>) {
    use objc2_foundation::{NSString, NSUserDefaults};
    let read = || {
        let d = NSUserDefaults::standardUserDefaults();
        let v = d.stringForKey(&NSString::from_str("AppleInterfaceStyle"));
        Some(v.is_some_and(|s| s.to_string().eq_ignore_ascii_case("dark")))
    };
    let mut last = read();
    if tx.send(PortalMsg::ColorScheme(last)).is_err() {
        return;
    }
    waker.wake();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let now = read();
        if now != last {
            last = now;
            if tx.send(PortalMsg::ColorScheme(now)).is_err() {
                return;
            }
            waker.wake();
        }
    }
}

/// macOS: NSOpenPanel / NSSavePanel, run modally on the main thread.
#[cfg(target_os = "macos")]
fn choose(req: Req) -> Option<PathBuf> {
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel, NSSavePanel};
    use objc2_foundation::{MainThreadMarker, NSString, NSURL};
    let mtm = MainThreadMarker::new()?;
    let url_of = |p: &Path| NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()));
    let path_of = |u: &NSURL| u.path().map(|s| PathBuf::from(s.to_string()));
    #[allow(unused_unsafe)]
    unsafe {
        match req {
            Req::Open(dir) => {
                let panel = NSOpenPanel::openPanel(mtm);
                panel.setCanChooseFiles(true);
                panel.setCanChooseDirectories(false);
                panel.setAllowsMultipleSelection(false);
                if let Some(d) = dir {
                    panel.setDirectoryURL(Some(&url_of(&d)));
                }
                if panel.runModal() != NSModalResponseOK {
                    return None;
                }
                path_of(&*panel.URLs().firstObject()?)
            }
            Req::Folder => {
                let panel = NSOpenPanel::openPanel(mtm);
                panel.setCanChooseFiles(false);
                panel.setCanChooseDirectories(true);
                panel.setCanCreateDirectories(true);
                panel.setAllowsMultipleSelection(false);
                panel.setPrompt(Some(&NSString::from_str("Add folder")));
                if panel.runModal() != NSModalResponseOK {
                    return None;
                }
                path_of(&*panel.URLs().firstObject()?)
            }
            Req::Save(sug) => {
                let panel = NSSavePanel::savePanel(mtm);
                if let Some(n) = sug.file_name() {
                    panel.setNameFieldStringValue(&NSString::from_str(&n.to_string_lossy()));
                }
                if let Some(d) = sug.parent().filter(|d| d.is_dir()) {
                    panel.setDirectoryURL(Some(&url_of(d)));
                }
                if panel.runModal() != NSModalResponseOK {
                    return None;
                }
                path_of(&*panel.URL()?)
            }
        }
    }
}

/// Windows: the "apps use light theme" registry value, polled every 2 s.
#[cfg(windows)]
fn follow_scheme(tx: std::sync::mpsc::Sender<PortalMsg>, waker: Arc<dyn Waker>) {
    let mut last = super::windows::system_dark();
    if tx.send(PortalMsg::ColorScheme(last)).is_err() {
        return;
    }
    waker.wake();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let now = super::windows::system_dark();
        if now != last {
            last = now;
            if tx.send(PortalMsg::ColorScheme(now)).is_err() {
                return;
            }
            waker.wake();
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn follow_scheme(tx: std::sync::mpsc::Sender<PortalMsg>, waker: Arc<dyn Waker>) {
    let _ = tx.send(PortalMsg::ColorScheme(None));
    waker.wake();
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn choose(_req: Req) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "linux")]
/// Run one FileChooser request and wait for the answer. None = cancelled or no portal.
fn choose(req: Req) -> Option<PathBuf> {
    use std::collections::HashMap;
    use zbus::zvariant::{OwnedValue, Value};
    let conn = session()?;
    let token = format!("quire{}", std::process::id() ^ std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos()));
    let sender = conn.unique_name()?.as_str().trim_start_matches(':').replace('.', "_");
    let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = zbus::blocking::Proxy::new(&conn, DEST, req_path.as_str(), "org.freedesktop.portal.Request").ok()?;
    let mut answers = request.receive_signal("Response").ok()?;
    let chooser = zbus::blocking::Proxy::new(&conn, DEST, PATH, "org.freedesktop.portal.FileChooser").ok()?;
    let filters: Vec<(String, Vec<(u32, String)>)> = vec![
        ("Markdown".into(), vec![(0, "*.md".into()), (0, "*.markdown".into())]),
        ("Text".into(), vec![(0, "*.txt".into())]),
        ("All files".into(), vec![(0, "*".into())]),
    ];
    let folder = |d: &Path| {
        let mut b = d.as_os_str().as_encoded_bytes().to_vec();
        b.push(0);
        Value::from(b)
    };
    let mut opts: HashMap<&str, Value> = HashMap::new();
    opts.insert("handle_token", Value::from(token.as_str()));
    if !matches!(req, Req::Folder) {
        opts.insert("filters", Value::from(filters));
    }
    let (method, title) = match &req {
        Req::Folder => {
            opts.insert("directory", Value::from(true));
            if let Some(h) = std::env::var_os("HOME") {
                opts.insert("current_folder", folder(Path::new(&h)));
            }
            ("OpenFile", "Add folder")
        }
        Req::Open(dir) => {
            if let Some(d) = dir {
                opts.insert("current_folder", folder(d));
            }
            ("OpenFile", "Open")
        }
        Req::Save(sug) => {
            if let Some(n) = sug.file_name().and_then(|n| n.to_str()) {
                opts.insert("current_name", Value::from(n.to_string()));
            }
            if let Some(d) = sug.parent().filter(|d| d.is_dir()) {
                opts.insert("current_folder", folder(d));
            }
            ("SaveFile", "Save as")
        }
    };
    let _: zbus::zvariant::OwnedObjectPath = chooser.call(method, &("", title, opts)).ok()?;
    let msg = answers.next()?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().ok()?;
    if code != 0 {
        return None;
    }
    let uris: Vec<String> = results.get("uris")?.try_clone().ok()?.try_into().ok()?;
    uri_to_path(uris.first()?)
}

#[cfg(target_os = "linux")]
fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).ok()?, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}
